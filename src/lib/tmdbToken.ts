/** TMDB hands out two credentials side by side: a short "API Key" (32
 *  characters) and a long "API Read Access Token" (a JWT). The backend sends
 *  the setting as a bearer token, which TMDB only accepts for the long one. */
export const TMDB_TOKEN_SETTING = "tmdb_api_token";

/** Whether `value` has the long token's shape. Says nothing about whether
 *  TMDB still accepts it. */
export function isTmdbReadToken(value: string): boolean {
  return /^eyJ[^\s.]+\.[^\s.]+\.[^\s.]+$/.test(value.trim());
}

/** What's wrong with a token typed into Settings; null when it's empty (no
 *  TMDB at all is a valid choice) or has the right shape. */
export function tmdbTokenProblem(value: string): string | null {
  const v = value.trim();
  if (!v || isTmdbReadToken(v)) return null;
  const what = /^[0-9a-f]{32}$/i.test(v)
    ? "That's TMDB's short API Key."
    : "That isn't a TMDB API Read Access Token.";
  return `${what} Use the long API Read Access Token from the same TMDB page; it starts with "eyJ".`;
}

/** An error no other title would get past: TMDB refused the token (tmdb.rs
 *  TOKEN_REJECTED), or there isn't one. */
export function isTmdbTokenError(message: string): boolean {
  return (
    message.includes("TMDB didn't accept the access token") ||
    message.includes("No TMDB API token configured")
  );
}
