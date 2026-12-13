#!/usr/bin/env node
// Writes src-tauri/licenses/THIRD-PARTY-NOTICES.txt, which ships in the
// installer beside NOTICE.txt and GPL-3.0.txt (tauri.conf.json resources).
//
// Runs as part of `tauri build` (beforeBuildCommand) so the file always
// matches the dependencies and the libmpv binary of the build it ships in.
// It covers three things:
//   1. the bundled libmpv: its SHA-256 and the mpv / FFmpeg commits it was
//      built from, read out of the DLL itself;
//   2. every Rust crate the app links or builds with (dev-only ones left out);
//   3. every npm package under `dependencies`, with what they pull in.
// 2 and 3 are deliberately supersets of what ends up in the binary — a notice
// for a build tool is harmless, a missing notice is not.

import { execSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const tauriDir = join(root, "src-tauri");
const outFile = join(tauriDir, "licenses", "THIRD-PARTY-NOTICES.txt");
const MAX_BUFFER = 512 * 1024 * 1024;

const LICENSE_NAME = /^(licen[cs]e|copying|notice|unlicense|copyright)/i;
const CODE_EXT = new Set([
  ".js", ".cjs", ".mjs", ".ts", ".tsx", ".json", ".rs", ".py", ".sh", ".toml", ".yml", ".yaml", ".map", ".css",
]);

/** The license / notice files at the top of a package folder. */
function licenseFiles(dir) {
  let names;
  try {
    names = readdirSync(dir);
  } catch {
    return [];
  }
  const found = [];
  for (const name of names.sort()) {
    if (!LICENSE_NAME.test(name) || CODE_EXT.has(extname(name).toLowerCase())) continue;
    const path = join(dir, name);
    const stat = statSync(path);
    if (!stat.isFile() || stat.size === 0 || stat.size > 512 * 1024) continue;
    found.push({ name, text: readFileSync(path, "utf8") });
  }
  return found;
}

function hostTriple() {
  const line = execSync("rustc -vV", { encoding: "utf8" })
    .split(/\r?\n/)
    .find((l) => l.startsWith("host:"));
  if (!line) throw new Error("could not read the host triple from `rustc -vV`");
  return line.slice("host:".length).trim();
}

/** Crates reachable from the app through normal and build dependencies. */
function rustPackages(target) {
  const manifest = join(tauriDir, "Cargo.toml");
  const meta = JSON.parse(
    execSync(`cargo metadata --format-version 1 --filter-platform ${target} --manifest-path "${manifest}"`, {
      encoding: "utf8",
      maxBuffer: MAX_BUFFER,
    }),
  );
  const packages = new Map(meta.packages.map((p) => [p.id, p]));
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
  const members = new Set(meta.workspace_members);
  const seen = new Set();
  const stack = meta.resolve.root ? [meta.resolve.root] : [...members];
  while (stack.length > 0) {
    const id = stack.pop();
    if (seen.has(id)) continue;
    seen.add(id);
    for (const dep of nodes.get(id)?.deps ?? []) {
      if (dep.dep_kinds.some((k) => k.kind !== "dev")) stack.push(dep.pkg);
    }
  }
  return [...seen]
    .filter((id) => !members.has(id))
    .map((id) => packages.get(id))
    .map((p) => ({
      name: p.name,
      version: p.version,
      license: p.license ?? (p.license_file ? `see ${p.license_file}` : "not declared"),
      url: p.repository ?? p.homepage ?? "",
      authors: p.authors ?? [],
      dir: dirname(p.manifest_path),
    }));
}

/** npm packages under `dependencies`, with everything they depend on. */
function npmPackages() {
  const listed = JSON.parse(
    execSync("pnpm licenses list --prod --json", { cwd: root, encoding: "utf8", maxBuffer: MAX_BUFFER }),
  );
  const out = [];
  for (const [license, group] of Object.entries(listed)) {
    for (const p of group) {
      p.versions.forEach((version, i) => {
        out.push({
          name: p.name,
          version,
          license,
          url: p.homepage ?? "",
          authors: p.author ? [p.author] : [],
          dir: p.paths[i] ?? p.paths[0],
        });
      });
    }
  }
  return out;
}

/** What the bundled libmpv says about itself. */
function libmpvFacts() {
  const path = join(tauriDir, "lib", "libmpv-2.dll");
  if (!existsSync(path)) return null;
  const buf = readFileSync(path);
  const utf16After = (key) => {
    const at = buf.indexOf(Buffer.from(key, "utf16le"));
    if (at < 0) return "";
    return buf.subarray(at + key.length * 2, at + key.length * 2 + 400).toString("utf16le");
  };
  const ascii = buf.latin1Slice();
  return {
    sha256: createHash("sha256").update(buf).digest("hex"),
    size: buf.length,
    mpv: utf16After("FileVersion").match(/v\d+\.\d+\.\d+(?:-\d+-g[0-9a-f]+)?/)?.[0] ?? null,
    ffmpeg: ascii.match(/N-\d{5,6}-g[0-9a-f]{7,12}/)?.[0] ?? null,
    comment: utf16After("Comments").match(/mpv is distributed[^\0]*/)?.[0]?.trim() ?? null,
  };
}

const byName = (a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version);
const rule = (ch) => ch.repeat(78);

function main() {
  const version = JSON.parse(readFileSync(join(tauriDir, "tauri.conf.json"), "utf8")).version;
  const target = process.env.TAURI_ENV_TARGET_TRIPLE || hostTriple();
  const rust = rustPackages(target).sort(byName);
  const npm = npmPackages().sort(byName);
  const mpv = libmpvFacts();

  // Identical texts are printed once, with every package that uses them.
  const texts = new Map();
  const withoutFile = new Set();
  const collect = (kind, pkg) => {
    const files = licenseFiles(pkg.dir);
    if (files.length === 0) withoutFile.add(pkg);
    for (const file of files) {
      const text = file.text
        .replace(/\r\n?/g, "\n")
        .split("\n")
        .map((l) => l.trimEnd())
        .join("\n")
        .trim();
      const key = createHash("sha256").update(text).digest("hex");
      if (!texts.has(key)) texts.set(key, { text, users: [] });
      texts.get(key).users.push(`${pkg.name} ${pkg.version} (${kind}, ${file.name})`);
    }
  };
  rust.forEach((p) => collect("Rust crate", p));
  npm.forEach((p) => collect("npm package", p));

  const lines = [];
  const index = (pkgs) => {
    for (const p of pkgs) {
      lines.push(`  ${withoutFile.has(p) ? "*" : " "} ${p.name} ${p.version}  --  ${p.license}${p.url ? `  --  ${p.url}` : ""}`);
      if (withoutFile.has(p) && p.authors.length > 0) lines.push(`      by ${p.authors.join(", ")}`);
    }
  };

  lines.push(`THIRD-PARTY NOTICES for waverunner ${version} (${target})`, rule("="), "");
  lines.push(
    "waverunner itself is licensed under the GNU General Public License, version 3",
    "or later; see NOTICE.txt and GPL-3.0.txt next to this file. This file covers",
    "the software from other people that waverunner is built from or ships with.",
    "",
    "The two package lists name everything the build depends on. Some entries are",
    "build tools whose code is not part of the installed program; they are listed",
    "anyway so that nothing that is part of it can be missing.",
    "",
  );

  lines.push("", "1. libmpv (lib/libmpv-2.dll)", rule("-"), "");
  if (mpv) {
    lines.push(
      `  SHA-256       ${mpv.sha256}`,
      `  size          ${mpv.size} bytes`,
      `  mpv           ${mpv.mpv ?? "not found in the file; see its Windows file properties"}`,
      `  FFmpeg        ${mpv.ffmpeg ?? "not found in the file"}`,
      `  states        ${mpv.comment ?? "no license statement found in the file"}`,
      "",
      "  The suffix after \"-g\" in each version is the git commit it was built from.",
      "  NOTICE.txt explains the license of this library and where its source is.",
    );
  } else {
    lines.push("  No libmpv binary was present when this build was made.");
  }

  lines.push("", "", `2. Rust crates (${rust.length})`, rule("-"), "");
  index(rust);
  lines.push("", "", `3. npm packages (${npm.length})`, rule("-"), "");
  index(npm);
  if (withoutFile.size > 0) {
    lines.push(
      "",
      "  * This package ships no license file of its own. The license shown is the",
      "    one its author declared for it; the standard text of that license applies.",
    );
  }

  lines.push("", "", `4. License texts (${texts.size})`, rule("-"));
  const ordered = [...texts.values()].sort((a, b) => b.users.length - a.users.length || a.users[0].localeCompare(b.users[0]));
  for (const { text, users } of ordered) {
    lines.push("", rule("="), "Applies to:");
    for (const user of users) lines.push(`  ${user}`);
    lines.push(rule("="), "", text, "");
  }

  mkdirSync(dirname(outFile), { recursive: true });
  writeFileSync(outFile, lines.join("\n") + "\n");
  console.log(
    `third-party notices: ${rust.length} crates, ${npm.length} npm packages, ${texts.size} license texts, ` +
      `${withoutFile.size} without a license file` +
      (mpv ? `, libmpv ${mpv.mpv ?? "?"}` : ", NO libmpv binary found"),
  );
}

main();
