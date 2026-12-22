//! Subsonic API client — what a server library talks to (Navidrome, Gonic,
//! LMS, Airsonic and the rest of that family).
//!
//! Only the reading half exists so far: sign in, list albums, read an
//! album's songs, fetch cover art, and build the address a song streams
//! from. Responses are read leniently — the family disagrees on details
//! (ids as numbers or strings, which optional fields exist), and the
//! OpenSubsonic additions (artist lists, MusicBrainz ids, disc titles) are
//! used when a server sends them and never required.

use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::Value;

/// The client name every request carries (`c=`), shown in the server's
/// list of players. Tests that reach a real server (the opt-in live test
/// in remote.rs) announce a generic name instead of the app's.
const CLIENT_NAME: &str = if cfg!(test) { "subsonic-client" } else { "waverunner" };
/// The API level asked for. 1.16.1 is the last classic Subsonic version
/// and what every current server implements.
const API_VERSION: &str = "1.16.1";

#[derive(Debug, Clone)]
pub struct Client {
    /// Scheme + host (+ path prefix), no trailing slash: "http://nas:4533".
    base: String,
    username: String,
    /// md5(password + salt), hex — the password itself is not kept.
    token: String,
    salt: String,
    http: reqwest::Client,
}

/// Why a call failed. `spoke` = a Subsonic server answered and refused
/// (a wrong password, say); false = nothing there spoke Subsonic at all.
#[derive(Debug, Clone)]
pub struct CallError {
    pub spoke: bool,
    pub message: String,
    /// The server's own error number when it refused (70 = no such thing,
    /// 50 = not allowed, 10 = a parameter is missing, …); 0 otherwise.
    pub code: i64,
    /// The HTTP status of whatever answered; 0 = nothing answered (not
    /// reached, or it took too long).
    pub status: u16,
}

/// "The requested data was not found."
const NOT_FOUND: i64 = 70;

/// What a successful sign-in says about the server.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ServerInfo {
    /// "navidrome", "gonic", … — empty when the server doesn't say.
    pub kind: String,
    pub version: String,
    pub open_subsonic: bool,
}

/// The address as typed, made usable: a missing scheme becomes http, and
/// a trailing slash or a pasted "/rest" tail is dropped.
pub fn normalize_base(input: &str) -> Result<String, String> {
    let mut s = input.trim().trim_end_matches('/').to_string();
    if s.is_empty() {
        return Err("Enter the server's address.".to_string());
    }
    if !s.contains("://") {
        s = format!("http://{s}");
    }
    if let Some(stripped) = s.strip_suffix("/rest") {
        s = stripped.to_string();
    }
    let parsed = url::Url::parse(&s).map_err(|_| format!("“{}” isn't a valid address.", input.trim()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!("“{}” isn't a valid address.", input.trim()));
    }
    Ok(s.trim_end_matches('/').to_string())
}

fn fresh_salt() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seed = format!("{nanos}:{}", std::process::id());
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(seed.as_bytes()))
}

impl Client {
    /// `base` must already be normalized (normalize_base).
    pub fn new(base: &str, username: &str, password: &str) -> Result<Self, String> {
        let salt = fresh_salt();
        let token = format!("{:x}", Md5::digest(format!("{password}{salt}").as_bytes()));
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            base: base.to_string(),
            username: username.to_string(),
            token,
            salt,
            http,
        })
    }

    /// The server's host, for messages ("Couldn't reach nas:4533").
    pub fn host(&self) -> String {
        url::Url::parse(&self.base)
            .ok()
            .and_then(|u| {
                u.host_str().map(|h| match u.port() {
                    Some(p) => format!("{h}:{p}"),
                    None => h.to_string(),
                })
            })
            .unwrap_or_else(|| self.base.clone())
    }

    fn url(&self, endpoint: &str, params: &[(&str, &str)], json: bool) -> String {
        let mut u = format!("{}/rest/{}.view", self.base, endpoint);
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("u", &self.username)
            .append_pair("t", &self.token)
            .append_pair("s", &self.salt)
            .append_pair("v", API_VERSION)
            .append_pair("c", CLIENT_NAME);
        if json {
            query.append_pair("f", "json");
        }
        for (k, v) in params {
            query.append_pair(k, v);
        }
        u.push('?');
        u.push_str(&query.finish());
        u
    }

    fn unreachable(&self, e: &reqwest::Error) -> String {
        // A certificate this computer doesn't trust (self-signed, usually)
        // fails the connection too, and "check the address" would send the
        // person looking in the wrong place.
        let mut chain = String::new();
        let mut source: Option<&dyn std::error::Error> = Some(e);
        while let Some(err) = source {
            chain.push_str(&err.to_string().to_lowercase());
            chain.push(' ');
            source = err.source();
        }
        if chain.contains("certificate") {
            return format!(
                "{}'s security certificate isn't trusted by this computer (a self-signed one, for example), so the connection was refused. Use the server's http address on your own network, or give it a certificate this computer trusts.",
                self.host()
            );
        }
        if e.is_timeout() {
            format!("{} took too long to answer.", self.host())
        } else {
            format!(
                "Couldn't reach {}. Check the address and that the server is running.",
                self.host()
            )
        }
    }

    /// One API call; returns the inside of "subsonic-response" once the
    /// server has said "ok".
    async fn call(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, String> {
        self.call_checked(endpoint, params).await.map_err(|e| e.message)
    }

    async fn call_checked(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, CallError> {
        self.answer(self.http.get(self.url(endpoint, params, true))).await
    }

    /// The same call with everything in the request's BODY, not its
    /// address (OpenSubsonic's "formPost") — for a call naming so many
    /// songs that the address would outgrow what servers and the proxies
    /// in front of them accept.
    async fn call_form(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, CallError> {
        let mut form: Vec<(&str, &str)> = vec![
            ("u", self.username.as_str()),
            ("t", self.token.as_str()),
            ("s", self.salt.as_str()),
            ("v", API_VERSION),
            ("c", CLIENT_NAME),
            ("f", "json"),
        ];
        form.extend_from_slice(params);
        self.answer(self.http.post(format!("{}/rest/{}.view", self.base, endpoint)).form(&form)).await
    }

    /// A call that may name many songs: short ones go the ordinary way;
    /// a long one goes in the request's body, and falls back to the
    /// ordinary way where the server didn't read a body at all.
    async fn call_many(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value, String> {
        let length: usize = params.iter().map(|(k, v)| k.len() + v.len() + 2).sum();
        if length <= 1500 {
            return self.call(endpoint, params).await;
        }
        match self.call_form(endpoint, params).await {
            Ok(v) => Ok(v),
            // An answer that shows the request was never taken up: a
            // refusal of the request itself from whatever is there (no such
            // address, not that way, too long), or Subsonic's own saying a
            // parameter is missing (the sign-in among them). Never after
            // silence — the server may have done it, and asking again
            // would do it twice.
            Err(e) if e.spoke && matches!(e.code, 10 | 40 | 41 | 42 | 43 | 44) => self.call(endpoint, params).await,
            Err(e) if !e.spoke && (400..500).contains(&e.status) => self.call(endpoint, params).await,
            Err(e) => Err(e.message),
        }
    }

    async fn answer(&self, request: reqwest::RequestBuilder) -> Result<Value, CallError> {
        let fail = |status: u16, message: String| CallError { spoke: false, message, code: 0, status };
        let resp = request.send().await.map_err(|e| fail(0, self.unreachable(&e)))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| fail(0, self.unreachable(&e)))?;
        let parsed: Value = serde_json::from_str(&text).map_err(|_| {
            fail(
                status.as_u16(),
                if status.is_success() {
                    format!("{} answered, but not like a Subsonic server.", self.host())
                } else {
                    format!("{} answered with an error ({}).", self.host(), status.as_u16())
                },
            )
        })?;
        let Some(inner) = parsed.get("subsonic-response") else {
            return Err(fail(status.as_u16(), format!("{} answered, but not like a Subsonic server.", self.host())));
        };
        if inner.get("status").and_then(|s| s.as_str()) == Some("ok") {
            return Ok(inner.clone());
        }
        let code = inner.pointer("/error/code").and_then(|c| c.as_i64()).unwrap_or(0);
        let message = inner
            .pointer("/error/message")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        Err(CallError {
            spoke: true,
            code,
            status: status.as_u16(),
            message: match code {
                40 => "Wrong username or password.".to_string(),
                41 => "This account can't sign in with a password from an app (the server says token sign-in isn't supported for it).".to_string(),
                50 => "This account isn't allowed to do that on the server.".to_string(),
                _ if message.is_empty() => format!("{} refused the request.", self.host()),
                _ => format!("{} said: {message}", self.host()),
            },
        })
    }

    /// The sign-in check, saying on failure whether a Subsonic server was
    /// there at all — what telling server types apart needs.
    pub async fn ping_checked(&self) -> Result<ServerInfo, CallError> {
        let r = self.call_checked("ping", &[]).await?;
        let text = |key: &str| r.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
        Ok(ServerInfo {
            kind: text("type"),
            version: text("serverVersion"),
            open_subsonic: r.get("openSubsonic").and_then(|v| v.as_bool()).unwrap_or(false),
        })
    }

    /// The server's own libraries ("music folders") this account can see,
    /// as (id, name).
    pub async fn music_folders(&self) -> Result<Vec<(String, String)>, String> {
        #[derive(Deserialize, Default)]
        struct Folder {
            #[serde(default, deserialize_with = "de_id")]
            id: String,
            #[serde(default, deserialize_with = "de_opt_string")]
            name: Option<String>,
        }
        let r = self.call("getMusicFolders", &[]).await?;
        let folders: Vec<Folder> = match r.pointer("/musicFolders/musicFolder") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("{} sent a library list this app can't read ({e}).", self.host()))?,
            None => Vec::new(),
        };
        Ok(folders
            .into_iter()
            .filter(|f| !f.id.is_empty())
            .map(|f| {
                let name = f.name.unwrap_or_else(|| format!("Library {}", f.id));
                (f.id, name)
            })
            .collect())
    }

    /// Every album the account can see — in one of the server's libraries,
    /// or (None) in all of them — without songs. Paged; `on_page` hears
    /// the running count.
    pub async fn all_albums(&self, folder: Option<&str>, mut on_page: impl FnMut(usize)) -> Result<Vec<Album>, String> {
        const PAGE: usize = 500;
        let mut out: Vec<Album> = Vec::new();
        let mut offset = 0usize;
        loop {
            let size = PAGE.to_string();
            let off = offset.to_string();
            let mut params = vec![("type", "alphabeticalByName"), ("size", size.as_str()), ("offset", off.as_str())];
            if let Some(folder) = folder {
                params.push(("musicFolderId", folder));
            }
            let r = self.call("getAlbumList2", &params).await?;
            let page: Vec<Album> = match r.pointer("/albumList2/album") {
                Some(v) => serde_json::from_value(v.clone())
                    .map_err(|e| format!("{} sent an album list this app can't read ({e}).", self.host()))?,
                None => Vec::new(),
            };
            let got = page.len();
            out.extend(page);
            on_page(out.len());
            if got < PAGE {
                break;
            }
            offset += got;
        }
        Ok(out)
    }

    /// One album with its songs.
    pub async fn album(&self, id: &str) -> Result<Album, String> {
        let r = self.call("getAlbum", &[("id", id)]).await?;
        let v = r
            .get("album")
            .ok_or_else(|| format!("{} sent no album for {id}.", self.host()))?;
        serde_json::from_value(v.clone())
            .map_err(|e| format!("{} sent an album this app can't read ({e}).", self.host()))
    }

    /// Cover art bytes at up to `size` pixels; None when the server has no
    /// picture for the id (it answers with an error document, not an image).
    pub async fn cover_art(&self, id: &str, size: u32) -> Option<Vec<u8>> {
        let size = size.to_string();
        let resp = self
            .http
            .get(self.url("getCoverArt", &[("id", id), ("size", &size)], false))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let is_image = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.starts_with("image/"));
        let bytes = resp.bytes().await.ok()?;
        if !is_image && image::guess_format(&bytes).is_err() {
            return None;
        }
        Some(bytes.to_vec())
    }

    /// Star a song for the signed-in account, or take the star off. Every
    /// other Subsonic app shows it as the song's heart or star.
    pub async fn set_starred(&self, song_id: &str, on: bool) -> Result<(), String> {
        self.call(if on { "star" } else { "unstar" }, &[("id", song_id)]).await.map(|_| ())
    }

    // -- Playlists. They are the ACCOUNT's (its own, plus other accounts'
    // public ones), not a library's. A playlist is a plain list of songs:
    // a place in it has no id of its own, only its position, and the same
    // song may sit in it more than once.

    /// Every playlist the account can see, without songs.
    pub async fn playlists(&self) -> Result<Vec<Playlist>, String> {
        let r = self.call("getPlaylists", &[]).await?;
        match r.pointer("/playlists/playlist") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("{} sent a playlist list this app can't read ({e}).", self.host())),
            None => Ok(Vec::new()),
        }
    }

    /// One playlist with its songs, in order.
    pub async fn playlist(&self, id: &str) -> Result<Playlist, String> {
        let r = self.call("getPlaylist", &[("id", id)]).await?;
        let v = r
            .get("playlist")
            .ok_or_else(|| format!("{} sent no playlist for {id}.", self.host()))?;
        serde_json::from_value(v.clone())
            .map_err(|e| format!("{} sent a playlist this app can't read ({e}).", self.host()))
    }

    /// Make an empty playlist for the account, private to it, and return
    /// its id.
    pub async fn create_playlist(&self, name: &str) -> Result<String, String> {
        let r = self.call("createPlaylist", &[("name", name)]).await?;
        let made = r.pointer("/playlist/id").and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        });
        let id = match made.filter(|id| !id.is_empty()) {
            Some(id) => id,
            // An older server answers with nothing: the playlist is the
            // newest of that name this account owns.
            None => self
                .playlists()
                .await?
                .into_iter()
                .filter(|p| p.name == name && p.owner.as_deref().map_or(true, |o| o.eq_ignore_ascii_case(&self.username)))
                .max_by(|a, b| a.created.cmp(&b.created))
                .map(|p| p.id)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| format!("{} made the playlist but didn't say which one it is. Refresh the playlists.", self.host()))?,
        };
        // Private, whatever the server's default is. (One that doesn't
        // take the request keeps its default.)
        let _ = self.call("updatePlaylist", &[("playlistId", id.as_str()), ("public", "false")]).await;
        Ok(id)
    }

    pub async fn rename_playlist(&self, id: &str, name: &str) -> Result<(), String> {
        self.call("updatePlaylist", &[("playlistId", id), ("name", name)]).await.map(|_| ())
    }

    /// Delete a playlist. Ok(false) = the server no longer had it.
    pub async fn delete_playlist(&self, id: &str) -> Result<bool, String> {
        match self.call_checked("deletePlaylist", &[("id", id)]).await {
            Ok(_) => Ok(true),
            Err(e) if e.code == NOT_FOUND => Ok(false),
            Err(e) => Err(e.message),
        }
    }

    /// Add songs to the end of a playlist, in the order given.
    pub async fn add_to_playlist(&self, id: &str, song_ids: &[String]) -> Result<(), String> {
        let mut params = vec![("playlistId", id)];
        params.extend(song_ids.iter().map(|s| ("songIdToAdd", s.as_str())));
        self.call_many("updatePlaylist", &params).await.map(|_| ())
    }

    /// Take the song at `index` (counted from 0) out of a playlist.
    pub async fn remove_from_playlist(&self, id: &str, index: usize) -> Result<(), String> {
        let index = index.to_string();
        self.call("updatePlaylist", &[("playlistId", id), ("songIndexToRemove", index.as_str())]).await.map(|_| ())
    }

    /// Replace a playlist's songs with these, in this order — how a new
    /// order is saved (there is no "move"). Its name and the rest stay.
    pub async fn set_playlist_songs(&self, id: &str, song_ids: &[String]) -> Result<(), String> {
        let mut params = vec![("playlistId", id)];
        params.extend(song_ids.iter().map(|s| ("songId", s.as_str())));
        self.call_many("createPlaylist", &params).await.map(|_| ())
    }

    /// Tell the server about a play. `counted` false = "now playing": it
    /// shows the song as playing for the account and counts nothing.
    /// `counted` true = a play to keep: the server adds one to the song's
    /// play count and sets its last-played date to `at_ms` (milliseconds
    /// since 1970, UTC) — the way apps of this server type report a song
    /// that was really listened to.
    pub async fn scrobble(&self, song_id: &str, at_ms: Option<i64>, counted: bool) -> Result<(), String> {
        let time = at_ms.map(|t| t.to_string());
        let mut params = vec![("id", song_id), ("submission", if counted { "true" } else { "false" })];
        if let Some(time) = time.as_deref() {
            params.push(("time", time));
        }
        self.call("scrobble", &params).await.map(|_| ())
    }

    /// One song, with the account's marks on it.
    pub async fn song(&self, id: &str) -> Result<Song, String> {
        let r = self.call("getSong", &[("id", id)]).await?;
        let v = r
            .get("song")
            .ok_or_else(|| format!("{} sent no song for {id}.", self.host()))?;
        serde_json::from_value(v.clone()).map_err(|e| format!("{} sent a song this app can't read ({e}).", self.host()))
    }

    /// The albums the account played most recently, newest first, without
    /// songs — in one of the server's libraries, or (None) in all of them.
    pub async fn recent_albums(&self, folder: Option<&str>, size: usize, offset: usize) -> Result<Vec<Album>, String> {
        let (size, offset) = (size.to_string(), offset.to_string());
        let mut params = vec![("type", "recent"), ("size", size.as_str()), ("offset", offset.as_str())];
        if let Some(folder) = folder {
            params.push(("musicFolderId", folder));
        }
        let r = self.call("getAlbumList2", &params).await?;
        match r.pointer("/albumList2/album") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|e| format!("{} sent an album list this app can't read ({e}).", self.host())),
            None => Ok(Vec::new()),
        }
    }

    /// Where a song plays from: the original file, never a server-side
    /// conversion. Stable for the life of this client (one salt), so the
    /// player can compare addresses.
    pub fn stream_url(&self, song_id: &str) -> String {
        self.url("stream", &[("id", song_id), ("format", "raw")], false)
    }

    /// The same song converted by the server to Opus at `kbps` — for a
    /// connection that can't carry the original (music_quality.rs). The
    /// server is asked to estimate the length, so the player shows the
    /// track's real length from the start instead of one that grows as it
    /// downloads. A server with no Opus conversion set up answers with
    /// whatever it does have; the player says what actually arrived.
    pub fn reduced_stream_url(&self, song_id: &str, kbps: i64) -> String {
        let kbps = kbps.to_string();
        self.url(
            "stream",
            &[("id", song_id), ("format", "opus"), ("maxBitRate", kbps.as_str()), ("estimateContentLength", "true")],
            false,
        )
    }
}

// ---------------------------------------------------------------------------
// Response shapes (lenient)
// ---------------------------------------------------------------------------

/// Ids arrive as strings on current servers and as numbers on some older
/// ones; either way they are opaque text here.
fn de_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

fn de_opt_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if !s.is_empty() => Some(s),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

/// A number that may arrive as a number or as numeric text.
fn de_opt_i64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    })
}

fn de_opt_bool<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => Some(b),
        Value::String(s) => match s.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// Text that may arrive as a number (a year in a genre slot, a numeric name).
fn de_opt_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) if !s.trim().is_empty() => Some(s),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

/// A partial date; anything that isn't the documented object reads as none.
fn de_opt_date<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ItemDate>, D::Error> {
    Ok(match Value::deserialize(d)? {
        v @ Value::Object(_) => serde_json::from_value::<ItemDate>(v).ok(),
        _ => None,
    })
}

/// A list field some servers send as null.
fn de_list<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(items) => items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<T>(v).ok())
            .collect(),
        _ => Vec::new(),
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NamedRef {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GenreRef {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DiscTitle {
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub disc: Option<i64>,
    #[serde(default)]
    pub title: String,
}

/// OpenSubsonic's partial date: any of the three parts may be missing.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ItemDate {
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub year: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub month: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub day: Option<i64>,
}

impl ItemDate {
    /// "1973", "1973-03" or "1973-03-01" — as much as the server knows.
    pub fn to_text(&self) -> Option<String> {
        let y = self.year.filter(|y| *y > 0)?;
        Some(match (self.month.filter(|m| (1..=12).contains(m)), self.day.filter(|d| (1..=31).contains(d))) {
            (Some(m), Some(d)) => format!("{y:04}-{m:02}-{d:02}"),
            (Some(m), None) => format!("{y:04}-{m:02}"),
            _ => format!("{y:04}"),
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Album {
    #[serde(default, deserialize_with = "de_id")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// The album artist's display name.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub artist: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub display_artist: Option<String>,
    /// OpenSubsonic: the album artists, one entry each.
    #[serde(default, deserialize_with = "de_list")]
    pub artists: Vec<NamedRef>,
    #[serde(default, deserialize_with = "de_opt_id")]
    pub cover_art: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub year: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub genre: Option<String>,
    #[serde(default, deserialize_with = "de_list")]
    pub genres: Vec<GenreRef>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub music_brainz_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool")]
    pub is_compilation: Option<bool>,
    #[serde(default, deserialize_with = "de_list")]
    pub disc_titles: Vec<DiscTitle>,
    #[serde(default, deserialize_with = "de_opt_date")]
    pub original_release_date: Option<ItemDate>,
    #[serde(default, deserialize_with = "de_opt_date")]
    pub release_date: Option<ItemDate>,
    /// OpenSubsonic: when the account last played anything on it.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub played: Option<String>,
    /// How many plays of its songs the server has counted for the account.
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub play_count: Option<i64>,
    #[serde(default, deserialize_with = "de_list")]
    pub song: Vec<Song>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    #[serde(default, deserialize_with = "de_id")]
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Its description. Navidrome writes "Auto-imported from '<file>'"
    /// here on a playlist it made from a playlist file in a music folder.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub comment: Option<String>,
    /// The account it belongs to.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub owner: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub created: Option<String>,
    /// Its songs, in order — only when one playlist was asked for.
    #[serde(default, deserialize_with = "de_list")]
    pub entry: Vec<Song>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Song {
    #[serde(default, deserialize_with = "de_id")]
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// The track artist's display string.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub artist: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub display_artist: Option<String>,
    /// OpenSubsonic: the track artists, one entry each.
    #[serde(default, deserialize_with = "de_list")]
    pub artists: Vec<NamedRef>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub track: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub disc_number: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub year: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub genre: Option<String>,
    #[serde(default, deserialize_with = "de_list")]
    pub genres: Vec<GenreRef>,
    /// Seconds.
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub duration: Option<i64>,
    /// File extension without the dot: "flac", "mp3", "m4a".
    #[serde(default, deserialize_with = "de_opt_string")]
    pub suffix: Option<String>,
    /// kbps.
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub bit_rate: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub sampling_rate: Option<i64>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub size: Option<i64>,
    /// The file's path as the server reports it — real only when the
    /// server is set to say so; otherwise one made up from the tags.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub path: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string")]
    pub music_brainz_id: Option<String>,
    /// When the signed-in account starred it; absent = not starred.
    #[serde(default, deserialize_with = "de_opt_string")]
    pub starred: Option<String>,
    /// How many plays the server has counted for the account.
    #[serde(default, deserialize_with = "de_opt_i64")]
    pub play_count: Option<i64>,
    /// OpenSubsonic: when the account last played it
    /// ("2026-12-20T05:12:33.123Z").
    #[serde(default, deserialize_with = "de_opt_string")]
    pub played: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_is_normalized() {
        assert_eq!(normalize_base("nas:4533").unwrap(), "http://nas:4533");
        assert_eq!(normalize_base(" http://nas:4533/ ").unwrap(), "http://nas:4533");
        assert_eq!(normalize_base("https://music.example.com/navidrome/rest").unwrap(), "https://music.example.com/navidrome");
        assert!(normalize_base("").is_err());
        assert!(normalize_base("ftp://nas").is_err());
    }

    #[test]
    fn token_is_md5_of_password_and_salt() {
        // The API's documented example: password "sesame", salt "c19b2d".
        let token = format!("{:x}", Md5::digest("sesamec19b2d".as_bytes()));
        assert_eq!(token, "26719a1196d2a940705a59634eb18eab");
    }

    #[test]
    fn stream_url_is_stable_and_signed() {
        let c = Client::new("http://nas:4533", "me", "pw").unwrap();
        let a = c.stream_url("abc 1");
        assert_eq!(a, c.stream_url("abc 1"));
        assert!(a.starts_with("http://nas:4533/rest/stream.view?u=me&t="));
        assert!(a.contains("&id=abc+1&format=raw"));
        assert!(!a.contains("f=json"));
    }

    #[test]
    fn reduced_stream_url_asks_for_opus() {
        let c = Client::new("http://nas:4533", "me", "pw").unwrap();
        let a = c.reduced_stream_url("abc 1", 128);
        assert_eq!(a, c.reduced_stream_url("abc 1", 128));
        assert!(a.starts_with("http://nas:4533/rest/stream.view?u=me&t="));
        assert!(a.contains("&id=abc+1&format=opus&maxBitRate=128&estimateContentLength=true"));
        assert_ne!(a, c.stream_url("abc 1"));
    }

    #[test]
    fn albums_read_leniently() {
        let v = serde_json::json!({
            "id": 42, "name": "Lateralus", "artist": "Tool", "coverArt": "al-42_0",
            "year": "2001", "isCompilation": false,
            "artists": [{"id": "a1", "name": "Tool"}],
            "discTitles": null,
            "originalReleaseDate": {"year": 2001, "month": 5, "day": 15},
            "releaseDate": {},
            "song": [
                {"id": "s1", "title": "The Grudge", "track": 1, "discNumber": 1, "duration": 516,
                 "suffix": "flac", "bitRate": 1010, "samplingRate": 44100, "size": 65000000,
                 "artists": [{"id": "a1", "name": "Tool"}], "musicBrainzId": "rec-1"},
                {"id": 7, "title": "Untagged"}
            ]
        });
        let a: Album = serde_json::from_value(v).unwrap();
        assert_eq!(a.id, "42");
        assert_eq!(a.year, Some(2001));
        assert_eq!(a.original_release_date.as_ref().and_then(|d| d.to_text()).as_deref(), Some("2001-05-15"));
        assert_eq!(a.release_date.as_ref().and_then(|d| d.to_text()), None);
        assert!(a.disc_titles.is_empty());
        assert_eq!(a.song.len(), 2);
        assert_eq!(a.song[0].bit_rate, Some(1010));
        assert_eq!(a.song[1].id, "7");
        assert_eq!(a.song[1].track, None);
    }
}
