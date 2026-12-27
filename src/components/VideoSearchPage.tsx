import { memo, useCallback, useEffect, useMemo, useState, type ReactNode, type RefObject } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { EyeOff, Film, Folder, ListPlus, Play, Tv } from "lucide-react";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuTrigger,
} from "./ui/context-menu";
import { Spinner } from "./ui/spinner";
import { AddToPlaylistDialog } from "./AddToPlaylistDialog";
import { PersonCard, personSubtitle } from "./PeopleGrid";
import {
  FEW_CHIPS,
  GenreChips,
  PlaylistChips,
  ResultCards,
  SearchShell,
  docsFor,
  genreDoc,
  playlistDoc,
  useSearchQuery,
  type ResultSection,
} from "./SearchShell";
import { WindowedGrid } from "./WindowedGrid";
import { displayCover } from "./music/ArtistsGrid";
import { useSlowAction } from "@/hooks/useSlowAction";
import { makeDoc, matchesAll, searchDocs } from "@/lib/searchMatch";
import type {
  CastCharacter,
  EpisodeWatchInfo,
  GenreSummary,
  LibraryEpisode,
  MediaEntry,
  PersonRole,
  PersonSummary,
  PlaylistSummary,
  SearchSection,
} from "../types";

/** Episodes shown while every section is; the cards show one row. */
const FEW_EPISODES = 6;
// A poster card and a person card, until their rows are measured.
const TITLE_CARD_ESTIMATE = 285;
const PERSON_CARD_ESTIMATE = 225;

type TitleKind = "movies" | "shows" | "collections";
type CreditRole = Exclude<PersonRole, "all">;

const ROLES: { id: SearchSection; label: string; role: CreditRole }[] = [
  { id: "actors", label: "Actors", role: "actor" },
  { id: "directors", label: "Directors & Creators", role: "director_creator" },
  { id: "composers", label: "Composers", role: "composer" },
];

interface VideoLibrary {
  movies: MediaEntry[];
  shows: MediaEntry[];
  collections: MediaEntry[];
  episodes: LibraryEpisode[];
  characters: CastCharacter[];
  people: Record<CreditRole, PersonSummary[]>;
}

/** Someone found, and the line under their name: their credits, or the
 *  character they were found by. */
interface FoundPerson {
  person: PersonSummary;
  subtitle: string;
}

const titleDoc = (e: MediaEntry) => makeDoc(e, e.title, { rest: [e.year] });
const personDoc = (p: PersonSummary) => makeDoc(p, p.name, { weight: p.work_count });
/** A character's name alone, without "(voice)" and the like. */
const bareCharacter = (text: string) => text.replace(/\([^)]*\)/g, " ").trim();
const characterDoc = (c: CastCharacter) => makeDoc(c, bareCharacter(c.character));
/** One credit can hold everyone someone plays in a title ("Cleveland Brown
 *  (voice) / John Herbert (voice)"); each is found, and shown, by itself. */
function eachCharacter(credits: CastCharacter[]): CastCharacter[] {
  return credits.flatMap((c) => {
    const names = c.character.split(" / ").map((n) => n.trim());
    return [...new Set(names)].filter(bareCharacter).map((character) => ({ ...c, character }));
  });
}
const two = (n: number) => String(n).padStart(2, "0");
/** Found by its title, with its show ("office dinner party") or its number
 *  ("office s2e5"). Equal matches come in airing order, specials last. */
const episodeDoc = (e: LibraryEpisode) => {
  const s = e.season_number;
  const n = e.episode_number;
  return makeDoc(e, e.title, {
    rest: [
      e.show_title,
      s != null ? `s${s} s${two(s)}` : null,
      n != null ? `e${n} e${two(n)}` : null,
      s != null && n != null ? `s${s}e${n} s${two(s)}e${two(n)}` : null,
    ],
    weight: -((s || 999) * 10_000 + (n ?? 9_999)),
  });
};

/** "S2 E5", "S2 E5–6" for a file that holds two. */
function episodeNumber(e: LibraryEpisode): string {
  const parts: string[] = [];
  if (e.season_number != null) parts.push(e.season_number === 0 ? "Specials" : `S${e.season_number}`);
  if (e.episode_number != null) {
    const last = e.episode_number_end;
    parts.push(`E${e.episode_number}${last != null && last > e.episode_number ? `–${last}` : ""}`);
  }
  return parts.join(" ");
}

/** A movie, a show or a collection. */
const TitleCard = memo(function TitleCard({
  entry,
  getCoverUrl,
  onOpen,
}: {
  entry: MediaEntry;
  getCoverUrl: (filePath: string) => string;
  onOpen: (entry: MediaEntry) => void;
}) {
  const cover = displayCover(entry);
  const Icon = entry.entry_type === "movie" ? Film : entry.entry_type === "show" ? Tv : Folder;
  const years = entry.year && `${entry.year}${entry.end_year ? `–${entry.end_year}` : ""}`;
  const subtitle = [entry.season_display || entry.collection_display, years].filter(Boolean).join(", ");
  return (
    <button
      data-flip-id={String(entry.id)}
      onClick={() => onOpen(entry)}
      className="group flex w-full max-w-[184px] flex-col gap-2 rounded-md p-2 text-left transition-colors hover:bg-accent/40 focus:bg-accent/60 focus:outline-none"
    >
      <div className="relative flex aspect-[2/3] w-full items-center justify-center overflow-hidden rounded-[3px] bg-muted shadow-md ring-1 ring-foreground/10 transition-all duration-200 group-hover:ring-primary/50">
        {cover ? (
          <img
            src={getCoverUrl(cover)}
            alt=""
            loading="eager"
            decoding="async"
            // As on the library's grid: a cover with no thumbnail yet.
            onError={(e) => {
              const img = e.currentTarget;
              if (img.dataset.fullFallback) return;
              img.dataset.fullFallback = "1";
              img.src = convertFileSrc(cover, "wrimg");
            }}
            className="size-full object-cover"
            draggable={false}
          />
        ) : (
          <Icon className="size-10 text-muted-foreground" />
        )}
        {entry.unwatched && (
          <span className="absolute right-1 top-1 rounded-sm bg-black/70 p-1 text-white backdrop-blur-sm" title="Marked unwatched">
            <EyeOff size={12} />
          </span>
        )}
        {entry.watch_progress != null && (
          <span className="absolute inset-x-0 bottom-0 h-1 bg-black/50">
            <span
              className="block h-full bg-primary"
              style={{ width: `${Math.round(Math.min(1, Math.max(0, entry.watch_progress)) * 100)}%` }}
            />
          </span>
        )}
      </div>
      <div className="min-w-0">
        <span className="line-clamp-2 text-sm font-medium leading-tight">{entry.title}</span>
        {subtitle && <span className="mt-0.5 line-clamp-2 text-xs leading-tight text-muted-foreground">{subtitle}</span>}
      </div>
    </button>
  );
});

const EpisodeRow = memo(function EpisodeRow({
  episode,
  cover,
  starting,
  getCoverUrl,
  onPlay,
  onOpen,
  onMenu,
}: {
  episode: LibraryEpisode;
  /** Its show's poster. */
  cover: string | null;
  /** Play was pressed and the file is taking a moment. */
  starting: boolean;
  getCoverUrl: (filePath: string) => string;
  onPlay: (episode: LibraryEpisode) => void;
  onOpen: (episode: LibraryEpisode) => void;
  onMenu: (episode: LibraryEpisode) => void;
}) {
  return (
    <div
      onDoubleClick={() => onPlay(episode)}
      onContextMenu={() => onMenu(episode)}
      className="group/episode flex select-none items-center gap-3 rounded-md px-3 py-1.5 text-sm hover:bg-accent/50"
    >
      <button
        onClick={(ev) => {
          ev.stopPropagation();
          onPlay(episode);
        }}
        onDoubleClick={(ev) => ev.stopPropagation()}
        className={`flex w-5 shrink-0 items-center justify-center text-muted-foreground transition-opacity hover:text-foreground focus-visible:opacity-100 group-hover/episode:opacity-100 ${
          starting ? "" : "opacity-0"
        }`}
        title="Play"
      >
        {starting ? <Spinner className="size-3.5" /> : <Play size={13} className="translate-x-px" />}
      </button>
      <span className="flex h-10 w-7 shrink-0 items-center justify-center overflow-hidden rounded-[2px] bg-muted">
        {cover ? (
          <img src={getCoverUrl(cover)} alt="" loading="eager" decoding="async" className="size-full object-cover" draggable={false} />
        ) : (
          <Tv size={15} className="text-muted-foreground" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex min-w-0">
          <button
            onClick={(ev) => {
              ev.stopPropagation();
              onOpen(episode);
            }}
            onDoubleClick={(ev) => ev.stopPropagation()}
            className="truncate text-left hover:underline"
          >
            {episode.title.trim() || "Untitled"}
          </button>
        </span>
        <span className="block truncate text-xs text-muted-foreground">
          {[episode.show_title, episodeNumber(episode)].filter(Boolean).join(" · ")}
        </span>
      </span>
      <span className="w-12 shrink-0 text-right text-xs tabular-nums text-muted-foreground">{episode.year ?? ""}</span>
    </div>
  );
});

/** A video library's Search page: one box over its movies, shows, episodes,
 *  people, genres and playlists, all at once. The query and the section open
 *  belong to the visit (App keeps them), so Back returns to the same
 *  results. */
export function VideoSearchPage({
  libraryId,
  query,
  onQueryChange,
  section,
  onSectionChange,
  loadEntries,
  loadPeople,
  genres,
  playlists,
  scrollRef,
  getCoverUrl,
  onOpenEntry,
  onOpenPerson,
  onOpenGenre,
  onOpenPlaylist,
  onPlayEpisode,
  onPlaylistsChanged,
}: {
  libraryId: string;
  query: string;
  onQueryChange: (q: string) => void;
  section: SearchSection | null;
  onSectionChange: (s: SearchSection | null) => void;
  /** All of the library's, wherever they sit in it, from the grids' cache
   *  when it's there. */
  loadEntries: (libraryId: string, what: TitleKind) => Promise<MediaEntry[]>;
  loadPeople: (libraryId: string, role: CreditRole) => Promise<PersonSummary[]>;
  genres: GenreSummary[] | undefined;
  playlists: PlaylistSummary[] | undefined;
  scrollRef: RefObject<HTMLDivElement | null>;
  getCoverUrl: (filePath: string) => string;
  onOpenEntry: (entry: MediaEntry) => void;
  onOpenPerson: (person: PersonSummary, role: CreditRole) => void;
  onOpenGenre: (genre: string) => void;
  onOpenPlaylist: (playlist: PlaylistSummary) => void;
  onPlayEpisode: (args: {
    libraryId: string;
    showId: number;
    showTitle: string;
    startEpisodeId: number;
    startSecs?: number;
  }) => void | Promise<void>;
  /** Absent where the library has no playlists. */
  onPlaylistsChanged?: () => void;
}) {
  // ── The library ────────────────────────────────────────────────────────
  const [library, setLibrary] = useState<VideoLibrary | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    const load = async () => {
      try {
        const [movies, shows, collections, episodes, characters, actor, director_creator, composer] =
          await Promise.all([
            loadEntries(libraryId, "movies"),
            loadEntries(libraryId, "shows"),
            loadEntries(libraryId, "collections"),
            invoke<LibraryEpisode[]>("get_library_episodes", { libraryId }),
            invoke<CastCharacter[]>("get_cast_characters", { libraryId }),
            loadPeople(libraryId, "actor"),
            loadPeople(libraryId, "director_creator"),
            loadPeople(libraryId, "composer"),
          ]);
        if (cancelled) return;
        setLibrary({
          movies,
          shows,
          collections,
          episodes,
          characters: eachCharacter(characters),
          people: { actor, director_creator, composer },
        });
        setFailed(null);
      } catch (e) {
        if (!cancelled) setFailed(String(e));
      }
    };
    void load();
    const reload = () => void load();
    window.addEventListener("waverunner:library-rescanned", reload);
    return () => {
      cancelled = true;
      window.removeEventListener("waverunner:library-rescanned", reload);
    };
  }, [libraryId, loadEntries, loadPeople]);

  const showsById = useMemo(() => new Map((library?.shows ?? []).map((s) => [s.id, s])), [library]);
  const cast = useMemo(() => {
    const titles = new Map([...(library?.movies ?? []), ...(library?.shows ?? [])].map((e) => [e.id, e.title]));
    const actors = new Map((library?.people.actor ?? []).map((p) => [p.id, p]));
    return { titles, actors };
  }, [library]);

  // ── Matching ───────────────────────────────────────────────────────────
  const search = useSearchQuery(libraryId, query);
  const { settled, parsed, remember } = search;
  const found = useMemo(() => {
    if (!parsed || !library) return null;
    const titles = (list: MediaEntry[]) => searchDocs(docsFor(list, titleDoc), parsed).map((h) => h.item);
    // A show's name finds the show, not every one of its episodes.
    const named = new Set(library.shows.filter((s) => matchesAll(parsed, [s.title])).map((s) => s.id));
    const people = (role: CreditRole): FoundPerson[] =>
      searchDocs(docsFor(library.people[role], personDoc), parsed).map(({ item }) => ({
        person: item,
        subtitle: personSubtitle(item),
      }));

    // Actors by name, then by who they played.
    const actors = people("actor");
    const byName = new Set(actors.map((a) => a.person.id));
    const played = new Map<number, CastCharacter[]>();
    for (const { item } of searchDocs(docsFor(library.characters, characterDoc), parsed)) {
      if (byName.has(item.person_id)) continue;
      const known = played.get(item.person_id);
      if (!known) played.set(item.person_id, [item]);
      else if (!known.some((c) => c.character === item.character)) known.push(item);
    }
    for (const [personId, [best, ...others]] of played) {
      const person = cast.actors.get(personId);
      if (!person) continue;
      const title = cast.titles.get(best.entry_id);
      const more = others.length > 0 ? ` (+${others.length} more)` : "";
      actors.push({ person, subtitle: `as ${best.character}${title ? ` · ${title}` : ""}${more}` });
    }

    return {
      movies: titles(library.movies),
      shows: titles(library.shows),
      collections: titles(library.collections),
      episodes: searchDocs(
        docsFor(library.episodes, episodeDoc),
        parsed,
        (e) => !named.has(e.show_id) || matchesAll(parsed, [e.title]),
      ).map((h) => h.item),
      actors,
      directors: people("director_creator"),
      composers: people("composer"),
      genres: searchDocs(docsFor(genres, genreDoc), parsed).map((h) => h.item),
      playlists: searchDocs(docsFor(playlists, playlistDoc), parsed).map((h) => h.item),
    };
  }, [parsed, library, cast, genres, playlists]);

  // ── Using a result ─────────────────────────────────────────────────────
  const open = useCallback(
    (entry: MediaEntry) => {
      remember();
      onOpenEntry(entry);
    },
    [remember, onOpenEntry],
  );
  const openEpisode = useCallback(
    (e: LibraryEpisode) => {
      const show = showsById.get(e.show_id);
      if (show) open({ ...show, focus_episode: { season_id: e.season_id, episode_id: e.episode_id } });
    },
    [showsById, open],
  );
  const [starting, runSlowPlay] = useSlowAction();
  const playEpisode = useCallback(
    (e: LibraryEpisode) => {
      remember();
      void runSlowPlay(`ep-${e.episode_id}`, async () => {
        // From where it was left, like the show page's own play button.
        const watch = await invoke<EpisodeWatchInfo[]>("get_show_watch", { showId: e.show_id }).catch(() => []);
        await onPlayEpisode({
          libraryId,
          showId: e.show_id,
          showTitle: e.show_title,
          startEpisodeId: e.episode_id,
          startSecs: watch.find((w) => w.episode_id === e.episode_id)?.position_secs ?? undefined,
        });
      });
    },
    [remember, runSlowPlay, onPlayEpisode, libraryId],
  );
  const [menuEpisode, setMenuEpisode] = useState<LibraryEpisode | null>(null);
  const [playlistFor, setPlaylistFor] = useState<LibraryEpisode | null>(null);

  // ── Results ────────────────────────────────────────────────────────────
  const renderTitle = useCallback(
    (e: MediaEntry) => <TitleCard key={e.id} entry={e} getCoverUrl={getCoverUrl} onOpen={open} />,
    [getCoverUrl, open],
  );
  const renderPerson = useMemo(() => {
    const of = (role: CreditRole) => {
      const select = (person: PersonSummary) => {
        remember();
        onOpenPerson(person, role);
      };
      return ({ person, subtitle }: FoundPerson) => (
        <PersonCard key={person.id} person={person} subtitle={subtitle} onSelect={select} />
      );
    };
    return { actor: of("actor"), director_creator: of("director_creator"), composer: of("composer") };
  }, [remember, onOpenPerson]);
  const renderEpisode = useCallback(
    (e: LibraryEpisode) => {
      const show = showsById.get(e.show_id);
      return (
        <EpisodeRow
          key={e.episode_id}
          episode={e}
          cover={show ? displayCover(show) : null}
          starting={starting === `ep-${e.episode_id}`}
          getCoverUrl={getCoverUrl}
          onPlay={playEpisode}
          onOpen={openEpisode}
          onMenu={setMenuEpisode}
        />
      );
    },
    [showsById, starting, getCoverUrl, playEpisode, openEpisode],
  );

  const cards = <T,>(
    id: SearchSection,
    label: string,
    items: T[],
    renderItem: (item: T) => ReactNode,
    rowHeight: number,
  ): ResultSection => ({
    id,
    label,
    count: items.length,
    render: (shown) => (
      <ResultCards
        items={items}
        renderItem={renderItem}
        shown={shown}
        rowHeight={rowHeight}
        resetKey={`${id}|${settled}`}
        scrollRef={scrollRef}
      />
    ),
  });

  const sections: ResultSection[] | null = found && [
    cards("movies", "Movies", found.movies, renderTitle, TITLE_CARD_ESTIMATE),
    cards("shows", "TV", found.shows, renderTitle, TITLE_CARD_ESTIMATE),
    {
      id: "episodes",
      label: "Episodes",
      count: found.episodes.length,
      few: FEW_EPISODES,
      render: ({ open: all }) => (
        <ContextMenu>
          <ContextMenuTrigger render={<div />}>
            {all ? (
              <WindowedGrid
                items={found.episodes}
                renderItem={renderEpisode}
                scrollRef={scrollRef}
                estimateRowHeight={52}
                resetKey={`episodes|${settled}`}
                className="flex flex-col"
              />
            ) : (
              found.episodes.slice(0, FEW_EPISODES).map(renderEpisode)
            )}
          </ContextMenuTrigger>
          <ContextMenuContent>
            {menuEpisode && (
              <>
                <ContextMenuItem onClick={() => playEpisode(menuEpisode)}>
                  <Play size={14} />
                  Play
                </ContextMenuItem>
                <ContextMenuItem onClick={() => openEpisode(menuEpisode)}>
                  <Tv size={14} />
                  Go to episode
                </ContextMenuItem>
                {onPlaylistsChanged && (
                  <ContextMenuItem onClick={() => setPlaylistFor(menuEpisode)}>
                    <ListPlus size={14} />
                    Add to playlist
                  </ContextMenuItem>
                )}
              </>
            )}
          </ContextMenuContent>
        </ContextMenu>
      ),
    },
    cards("collections", "Collections", found.collections, renderTitle, TITLE_CARD_ESTIMATE),
    ...ROLES.map(({ id, label, role }) =>
      cards(id, label, found[id as "actors" | "directors" | "composers"], renderPerson[role], PERSON_CARD_ESTIMATE),
    ),
    {
      id: "genres",
      label: "Genres",
      count: found.genres.length,
      few: FEW_CHIPS,
      render: ({ open: all }) => (
        <GenreChips
          genres={found.genres}
          open={all}
          onOpen={(genre) => {
            remember();
            onOpenGenre(genre);
          }}
        />
      ),
    },
    {
      id: "playlists",
      label: "Playlists",
      count: found.playlists.length,
      few: FEW_CHIPS,
      render: ({ open: all }) => (
        <PlaylistChips
          playlists={found.playlists}
          open={all}
          onOpen={(playlist) => {
            remember();
            onOpenPlaylist(playlist);
          }}
        />
      ),
    },
  ];

  return (
    <>
      <SearchShell
        search={search}
        onQueryChange={onQueryChange}
        placeholder="Movies, TV, episodes, people, characters, genres, playlists"
        section={section}
        onSectionChange={onSectionChange}
        sections={sections}
        failed={failed}
        scrollRef={scrollRef}
      />
      <AddToPlaylistDialog
        open={playlistFor !== null}
        onOpenChange={(o) => {
          if (!o) setPlaylistFor(null);
        }}
        libraryId={libraryId}
        entryId={null}
        targets={playlistFor ? [{ kind: "episode", id: playlistFor.episode_id }] : undefined}
        entryTitle={playlistFor?.title ?? null}
        onAdded={() => onPlaylistsChanged?.()}
      />
    </>
  );
}
