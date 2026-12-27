/**
 * Matching for the Search page (and the album picker's small box): a query's
 * words may each be found in a different place — "beatles abbey road" is an
 * artist and a title — and results come back best match first.
 *
 * Text is compared folded: case, accents and punctuation don't count. A word
 * with punctuation inside is known both ways, split and joined, so "ac dc",
 * "acdc" and "ac/dc" all find AC/DC.
 */

const LETTERS: Record<string, string> = {
  æ: "ae", œ: "oe", ø: "o", ß: "ss", ł: "l", ð: "d", đ: "d", þ: "th", ı: "i", $: "s", "&": " and ",
};

function foldLetters(text: string): string {
  return text
    .normalize("NFKD")
    .replace(/\p{M}/gu, "")
    .toLowerCase()
    .replace(/[æœøßłðđþı$&]/g, (c) => LETTERS[c])
    // P!nk; an exclamation at a word's end is punctuation.
    .replace(/(?<=\p{L})!(?=\p{L})/gu, "i")
    .replace(/['’‘‛`´ʼ′]/g, "");
}

/** A folded word: its pieces, and the pieces run together. */
interface Word {
  parts: string[];
  joined: string;
}

function wordsOf(text: string): Word[] {
  const out: Word[] = [];
  for (const token of foldLetters(text).split(/\s+/)) {
    const parts = token.split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    if (parts.length > 0) out.push({ parts, joined: parts.join("") });
  }
  return out;
}

interface Folded {
  /** The words with single spaces; for a name that is only symbols ("!!!"),
   *  the symbols themselves. */
  plain: string;
  /** What words are looked up in: every word between spaces, joined forms
   *  included. */
  hay: string;
}

function fold(text: string): Folded {
  const words = wordsOf(text);
  if (words.length === 0) {
    const raw = text.trim().toLowerCase();
    return { plain: raw, hay: ` ${raw} ` };
  }
  const plain = words.map((w) => w.parts.join(" ")).join(" ");
  const joined = words.filter((w) => w.parts.length > 1).map((w) => w.joined);
  return { plain, hay: ` ${[plain, ...joined].join(" ")} ` };
}

export interface Query {
  plain: string;
  words: Word[];
}

/** The query ready to match with, or null when there is nothing in it. */
export function parseQuery(text: string): Query | null {
  const words = wordsOf(text);
  if (words.length > 0) return { plain: words.map((w) => w.parts.join(" ")).join(" "), words };
  const raw = text.trim().toLowerCase();
  return raw ? { plain: raw, words: [{ parts: [raw], joined: raw }] } : null;
}

/** 3 a whole word, 2 the start of one, 1 inside one, 0 not there. One or two
 *  letters only count at the start of a word: inside one they are noise. */
function find(hay: string, word: string): number {
  if (hay.includes(` ${word} `)) return 3;
  if (hay.includes(` ${word}`)) return 2;
  const enough = word.length >= 3 || /[^\x20-\x7f]/.test(word);
  return enough && hay.includes(word) ? 1 : 0;
}

function findWord(hay: string, w: Word): number {
  const joined = find(hay, w.joined);
  if (joined === 3 || w.parts.length === 1) return joined;
  return Math.max(joined, Math.min(...w.parts.map((p) => find(hay, p))));
}

/** One searchable thing. */
export interface Doc<T> {
  item: T;
  name: Folded;
  /** The name without a leading "the", "a" or "an", when it has one. */
  bare: string | null;
  /** Other names it answers to. */
  aliases: { text: string; folded: Folded }[];
  /** Everything else about it: an album's artists, a track's album. */
  rest: string;
  /** Breaks ties: more is better. */
  weight: number;
}

export function makeDoc<T>(
  item: T,
  name: string,
  { aliases = [], rest = [], weight = 0 }: {
    aliases?: string[];
    rest?: (string | null | undefined)[];
    weight?: number;
  } = {},
): Doc<T> {
  const folded = fold(name);
  const bare = folded.plain.replace(/^(?:the|an?) (?=.)/, "");
  return {
    item,
    name: folded,
    bare: bare === folded.plain ? null : bare,
    aliases: aliases.map((text) => ({ text, folded: fold(text) })),
    rest: rest.map((r) => (r ? fold(r).hay : "")).join(" "),
    weight,
  };
}

function phraseScore(plain: string, q: string): number {
  if (plain === q) return 1000;
  if (plain.startsWith(`${q} `)) return 900;
  if (plain.startsWith(q)) return 850;
  if (` ${plain}`.includes(` ${q}`)) return 750;
  return 0;
}

function nameScore(name: Folded, q: Query): number {
  const phrase = phraseScore(name.plain, q.plain);
  if (phrase > 0) return phrase;
  let sum = 0;
  let inside = false;
  for (const w of q.words) {
    const f = findWord(name.hay, w);
    if (f === 0) return 0;
    if (f === 1) inside = true;
    sum += f;
  }
  // A word found only inside another ("sade" in "Palisades") is the weakest
  // there is, below the right artist or album.
  return (inside ? 100 : 500) + (sum / q.words.length) * 15;
}

export interface Hit<T> {
  item: T;
  score: number;
  /** The other name that was found, when it's why this one is here. */
  alias: string | null;
}

function scoreDoc<T>(doc: Doc<T>, q: Query): Hit<T> | null {
  let score = nameScore(doc.name, q);
  if (doc.bare) score = Math.max(score, phraseScore(doc.bare, q.plain) - 5);
  let alias: string | null = null;
  for (const a of doc.aliases) {
    const s = nameScore(a.folded, q) - 20;
    if (s > score) {
      score = s;
      alias = a.text;
    }
  }
  const byName = score > 0 ? { item: doc.item, score, alias } : null;
  if (score >= 400 || !doc.rest) return byName;
  // Each word in the name or in the rest; more of them in the name is better.
  let inName = 0;
  let sum = 0;
  let inside = false;
  for (const w of q.words) {
    const n = findWord(doc.name.hay, w);
    const f = Math.max(n, findWord(doc.rest, w));
    if (f === 0) return byName;
    if (n > 1) inName += 1;
    if (f === 1) inside = true;
    sum += f;
  }
  const byAll = (inside ? 50 : 200) + (inName / q.words.length) * 100 + (sum / q.words.length) * 15;
  return byAll > score ? { item: doc.item, score: byAll, alias: null } : byName;
}

/** Everything that matches, best first. Equal matches: the heavier, then the
 *  shorter name, then the order given. */
export function searchDocs<T>(docs: Doc<T>[], q: Query, keep?: (item: T) => boolean): Hit<T>[] {
  const hits: { hit: Hit<T>; doc: Doc<T>; at: number }[] = [];
  docs.forEach((doc, at) => {
    if (keep && !keep(doc.item)) return;
    const hit = scoreDoc(doc, q);
    if (hit) hits.push({ hit, doc, at });
  });
  hits.sort(
    (a, b) =>
      b.hit.score - a.hit.score ||
      b.doc.weight - a.doc.weight ||
      a.doc.name.plain.length - b.doc.name.plain.length ||
      a.at - b.at,
  );
  return hits.map((h) => h.hit);
}

/** Whether every word of the query is somewhere in these texts. */
export function matchesAll(q: Query, texts: (string | null | undefined)[]): boolean {
  const hay = texts.map((t) => (t ? fold(t).hay : "")).join(" ");
  return q.words.every((w) => findWord(hay, w) > 0);
}
