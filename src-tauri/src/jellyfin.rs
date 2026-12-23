//! Jellyfin API client — the premier server type for server libraries.
//!
//! Mostly the reading half so far: recognise a Jellyfin server, sign in,
//! list the libraries the account can see, page through their items, fetch
//! pictures, and build the address an item plays from. Two things are
//! written to the server: the account's own favourite mark on an item, and
//! the account's playlists (made, renamed, filled, reordered, deleted).
//!
//! Sign-in is by access token: the password is sent once, to
//! `/Users/AuthenticateByName`, and never kept — the token it returns is
//! what the OS credential store holds. Every API request carries it in the
//! `Authorization: MediaBrowser …` header. A stream address carries it as
//! `ApiKey=` instead, because the player opens that address itself; such an
//! address never leaves the backend (see remote::playable).
//!
//! Responses are read leniently: every field is optional, and a null where
//! a list or a map belongs reads as empty.

use std::collections::HashMap;

use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;

/// The client name sent with every request, shown in the server's list of
/// devices. Tests that reach a real server announce a generic name instead
/// of the app's.
const CLIENT_NAME: &str = if cfg!(test) { "jellyfin-client" } else { "waverunner" };
/// Items asked for per request while paging through a library.
const PAGE: usize = 300;
/// Jellyfin counts time in 100-nanosecond ticks.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

#[derive(Debug, Clone)]
pub struct Client {
    /// Scheme + host (+ path prefix), no trailing slash.
    base: String,
    token: String,
    user_id: String,
    device_id: String,
    http: reqwest::Client,
}

/// What the server says about itself before any sign-in.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PublicInfo {
    pub server_name: Option<String>,
    pub version: Option<String>,
    pub product_name: Option<String>,
    pub id: Option<String>,
}

/// The version of the waverunner plugin's addresses this app speaks. A
/// plugin that says another number changed what an address means, so
/// nothing of it is used until this app knows that version.
pub const PLUGIN_API_VERSION: i64 = 1;
/// The plugin's name for its release groups (see `PluginInfo::features`).
pub const PLUGIN_RELEASE_GROUPS: &str = "release-groups";

/// What the waverunner plugin says about itself to the signed-in account.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PluginInfo {
    pub version: String,
    pub api_version: i64,
    /// The names of what this plugin can do; a part of it is used only
    /// when its name is listed.
    pub features: Vec<String>,
    /// The account may change what the plugin holds about the library (it
    /// is an administrator).
    pub can_edit: bool,
}

impl PluginInfo {
    /// Does this plugin offer `feature`, in a form this app speaks?
    pub fn offers(&self, feature: &str) -> bool {
        self.api_version == PLUGIN_API_VERSION && self.features.iter().any(|f| f == feature)
    }
}

/// Albums the plugin holds as releases of one album.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ReleaseGroup {
    pub id: String,
    pub albums: Vec<ReleaseGroupAlbum>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ReleaseGroupAlbum {
    /// The album's id on the server.
    pub item_id: String,
    pub name: Option<String>,
    /// The server has no such album right now; the group still remembers it.
    pub missing: bool,
}

/// What a successful sign-in returns.
#[derive(Debug, Clone)]
pub struct SignedIn {
    pub token: String,
    pub user_id: String,
    pub username: String,
    pub is_admin: bool,
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct NameId {
    pub name: Option<String>,
    pub id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Person {
    pub name: Option<String>,
    pub role: Option<String>,
    /// "Actor", "Director", "Composer", "GuestStar", "Creator", …
    #[serde(rename = "Type")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaStream {
    /// "Audio", "Video", "Subtitle", …
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    pub codec: Option<String>,
    pub bit_rate: Option<i64>,
    pub sample_rate: Option<i64>,
    /// The stream's number in the file — what the server takes to pick an
    /// audio or subtitle stream for a conversion.
    pub index: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub real_frame_rate: Option<f64>,
    /// "SDR", "HDR10", "HLG", "HDR10Plus", "DOVI", "DOVIWithHDR10", …
    pub video_range_type: Option<String>,
    pub language: Option<String>,
    /// The server's ready-made name for the stream ("English - AAC - 5.1").
    pub display_title: Option<String>,
    /// A file beside the video (a .srt), not a stream inside it.
    pub is_external: bool,
    /// A subtitle made of text (the server can hand it over as a file);
    /// false = pictures, which can only be drawn into the video.
    pub is_text_subtitle_stream: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct MediaSource {
    pub id: Option<String>,
    pub container: Option<String>,
    pub size: Option<i64>,
    pub bitrate: Option<i64>,
    #[serde(deserialize_with = "null_as_default")]
    pub media_streams: Vec<MediaStream>,
    pub default_audio_stream_index: Option<i64>,
    pub default_subtitle_stream_index: Option<i64>,
    /// Filled by a playback-plan request when the server will convert.
    pub transcoding_url: Option<String>,
}

/// The answer to a playback-plan request (`PlaybackInfo`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct PlaybackInfo {
    #[serde(deserialize_with = "null_as_default")]
    media_sources: Vec<MediaSource>,
    play_session_id: Option<String>,
    /// "NotAllowed", "NoCompatibleStream", "RateLimitExceeded".
    error_code: Option<String>,
}

/// A conversion the server agreed to make.
#[derive(Debug, Clone)]
pub struct Transcode {
    /// The stream's address (a segmented stream; its sign-in is in the query).
    pub url: String,
    /// What to quote when telling the server to stop converting.
    pub play_session: Option<String>,
}

/// One library item — a library itself, a movie, a series, a season, an
/// episode, an album or a song. Which fields are filled depends on its type
/// and on what the request asked for.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Item {
    pub id: String,
    pub name: Option<String>,
    /// "Movie", "Series", "Season", "Episode", "MusicAlbum", "Audio",
    /// "CollectionFolder", …
    #[serde(rename = "Type")]
    pub kind: Option<String>,
    /// A library's content type: "movies", "tvshows", "music", … Absent on
    /// a mixed movies-and-shows library.
    pub collection_type: Option<String>,
    pub overview: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub taglines: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub genres: Vec<String>,
    pub production_year: Option<i64>,
    pub premiere_date: Option<String>,
    pub official_rating: Option<String>,
    pub run_time_ticks: Option<i64>,
    pub index_number: Option<i64>,
    pub index_number_end: Option<i64>,
    pub parent_index_number: Option<i64>,
    #[serde(deserialize_with = "null_as_default")]
    pub provider_ids: HashMap<String, Option<String>>,
    #[serde(deserialize_with = "null_as_default")]
    pub people: Vec<Person>,
    #[serde(deserialize_with = "null_as_default")]
    pub studios: Vec<NameId>,
    pub series_id: Option<String>,
    pub season_id: Option<String>,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub album_artist: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub album_artists: Vec<NameId>,
    #[serde(deserialize_with = "null_as_default")]
    pub artists: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub image_tags: HashMap<String, Option<String>>,
    #[serde(deserialize_with = "null_as_default")]
    pub backdrop_image_tags: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub media_sources: Vec<MediaSource>,
    pub path: Option<String>,
    /// "FileSystem", "Virtual" (a placeholder for something the server
    /// knows of but has no file for), …
    pub location_type: Option<String>,
    /// What the signed-in account has marked on it. Only sent when the
    /// request asks for it.
    pub user_data: Option<UserData>,
    /// "Audio", "Video", … — on a playlist, what it is a playlist of.
    pub media_type: Option<String>,
    /// On an item read out of a playlist: the server's id for that PLACE
    /// in the playlist, which removing or moving it is addressed by.
    pub playlist_item_id: Option<String>,
}

/// One account's own marks on an item.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserData {
    /// The heart every Jellyfin app shows.
    #[serde(deserialize_with = "null_as_default")]
    pub is_favorite: bool,
    /// Watched (the server's word: played).
    #[serde(deserialize_with = "null_as_default")]
    pub played: bool,
    /// The resume point, in ticks; 0 = none.
    #[serde(deserialize_with = "null_as_default")]
    pub playback_position_ticks: i64,
    /// When it was last played or marked, as the server writes times
    /// ("2026-12-20T05:12:33.1234567Z").
    pub last_played_date: Option<String>,
    /// How many times the account has started it, in any app.
    #[serde(deserialize_with = "null_as_default")]
    pub play_count: i64,
}

impl UserData {
    /// The resume point in seconds, when there is one.
    pub fn resume_secs(&self) -> Option<f64> {
        (self.playback_position_ticks > 0).then(|| self.playback_position_ticks as f64 / TICKS_PER_SECOND as f64)
    }
}

/// One report of the video player's state to the server. The server keeps
/// the account's resume point and watched mark from these, by its own
/// rules, and shows the play on its dashboard.
#[derive(Debug, Clone, Default)]
pub struct PlayReport {
    pub item_id: String,
    /// Which of the item's files — when the app asked the server about it.
    pub source_id: Option<String>,
    /// The server's handle on a conversion, when one is playing.
    pub play_session: Option<String>,
    pub position_secs: f64,
    pub paused: bool,
    /// The server is converting the video (else the original file plays).
    pub converted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayStage {
    Started,
    Progress,
    Stopped,
}

impl Item {
    pub fn provider(&self, key: &str) -> Option<String> {
        self.provider_ids
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .and_then(|(_, v)| v.clone())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The tag of one of its pictures ("Primary" is the poster or cover).
    /// It changes when the picture does.
    pub fn image_tag(&self, kind: &str) -> Option<String> {
        self.image_tags.get(kind).cloned().flatten().filter(|t| !t.is_empty())
    }

    pub fn is_virtual(&self) -> bool {
        self.location_type.as_deref() == Some("Virtual")
    }

    /// "2011-08-08" from the server's full timestamp, or the bare year.
    pub fn date(&self) -> Option<String> {
        if let Some(d) = self.premiere_date.as_deref() {
            let day = d.get(..10).unwrap_or("");
            let b = day.as_bytes();
            if b.len() == 10 && b[4] == b'-' && b[7] == b'-' && day.chars().all(|c| c.is_ascii_digit() || c == '-') {
                return Some(day.to_string());
            }
        }
        self.production_year.filter(|y| *y > 0).map(|y| format!("{y:04}"))
    }

    pub fn seconds(&self) -> i64 {
        self.run_time_ticks.unwrap_or(0).max(0) / TICKS_PER_SECOND
    }

    /// Has the signed-in account marked it a favourite? (False when the
    /// request didn't ask for the account's marks.)
    pub fn is_favourite(&self) -> bool {
        self.user_data.as_ref().is_some_and(|u| u.is_favorite)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ItemsPage {
    #[serde(deserialize_with = "null_as_default")]
    items: Vec<Item>,
    total_record_count: Option<i64>,
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())
}

/// The name this computer shows under in the server's list of devices.
fn device_name() -> String {
    if cfg!(test) {
        return "test-device".to_string();
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Desktop".to_string())
}

/// The `Authorization` header. The server URL-decodes each value, so each
/// is percent-encoded — a computer name may hold anything.
fn auth_header(device_id: &str, token: Option<&str>) -> String {
    let enc = |s: &str| utf8_percent_encode(s, NON_ALPHANUMERIC).to_string();
    let mut h = format!(
        "MediaBrowser Client=\"{}\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
        enc(CLIENT_NAME),
        enc(&device_name()),
        enc(device_id),
        enc(env!("CARGO_PKG_VERSION")),
    );
    if let Some(token) = token {
        h.push_str(&format!(", Token=\"{}\"", enc(token)));
    }
    h
}

fn with_query(mut address: String, query: &[(&str, String)]) -> String {
    if query.is_empty() {
        return address;
    }
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in query {
        q.append_pair(k, v);
    }
    address.push('?');
    address.push_str(&q.finish());
    address
}

pub fn host_of(base: &str) -> String {
    url::Url::parse(base)
        .ok()
        .and_then(|u| {
            u.host_str().map(|h| match u.port() {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            })
        })
        .unwrap_or_else(|| base.to_string())
}

fn unreachable(base: &str, e: &reqwest::Error) -> String {
    let host = host_of(base);
    // A certificate this computer doesn't trust fails the connection too,
    // and "check the address" would send the person looking in the wrong
    // place.
    let mut chain = String::new();
    let mut source: Option<&dyn std::error::Error> = Some(e);
    while let Some(err) = source {
        chain.push_str(&err.to_string().to_lowercase());
        chain.push(' ');
        source = err.source();
    }
    if chain.contains("certificate") {
        return format!(
            "{host}'s security certificate isn't trusted by this computer (a self-signed one, for example), so the connection was refused. Use the server's http address on your own network, or give it a certificate this computer trusts."
        );
    }
    if e.is_timeout() {
        format!("{host} took too long to answer.")
    } else {
        format!("Couldn't reach {host}. Check the address and that the server is running.")
    }
}

/// Is there a Jellyfin server at this address? No sign-in involved.
///   Err        nothing answered there at all (the message says why)
///   Ok(None)   something answered, but not a Jellyfin server
///   Ok(Some)   a Jellyfin server, with the address it really answers at —
///              a redirect (http to https, say) is followed HERE, so the
///              sign-in that comes next goes straight to the final address
///              and the password is never sent to the one that redirects.
pub async fn public_info(base: &str) -> Result<Option<(String, PublicInfo)>, String> {
    const PROBE: &str = "/System/Info/Public";
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = http
        .get(format!("{base}{PROBE}"))
        .send()
        .await
        .map_err(|e| unreachable(base, &e))?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let landed = resp.url().as_str().split(['?', '#']).next().unwrap_or("").to_string();
    let Ok(info) = resp.json::<PublicInfo>().await else { return Ok(None) };
    let is_jellyfin = info
        .product_name
        .as_deref()
        .is_some_and(|p| p.to_ascii_lowercase().contains("jellyfin"));
    if !is_jellyfin || info.id.is_none() {
        return Ok(None);
    }
    let base = landed
        .strip_suffix(PROBE)
        .map(|b| b.trim_end_matches('/').to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| base.to_string());
    Ok(Some((base, info)))
}

/// Sign in with a username and password. The password goes no further
/// than this request.
pub async fn sign_in(base: &str, username: &str, password: &str, device_id: &str) -> Result<(Client, SignedIn), String> {
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "PascalCase", default)]
    struct Policy {
        is_administrator: bool,
    }
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "PascalCase", default)]
    struct User {
        id: String,
        name: Option<String>,
        #[serde(deserialize_with = "null_as_default")]
        policy: Policy,
    }
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "PascalCase", default)]
    struct AuthResult {
        access_token: Option<String>,
        #[serde(deserialize_with = "null_as_default")]
        user: User,
    }

    let http = http_client()?;
    let resp = http
        .post(format!("{base}/Users/AuthenticateByName"))
        .header(reqwest::header::AUTHORIZATION, auth_header(device_id, None))
        .json(&serde_json::json!({ "Username": username, "Pw": password }))
        .send()
        .await
        .map_err(|e| unreachable(base, &e))?;
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err("Wrong username or password.".to_string());
    }
    if !status.is_success() {
        return Err(format!("{} answered the sign-in with an error ({}).", host_of(base), status.as_u16()));
    }
    let result: AuthResult = resp
        .json()
        .await
        .map_err(|_| format!("{} answered the sign-in, but not like a Jellyfin server.", host_of(base)))?;
    let token = result.access_token.filter(|t| !t.is_empty());
    let (Some(token), false) = (token, result.user.id.is_empty()) else {
        return Err(format!("{} accepted the sign-in but sent no access token.", host_of(base)));
    };
    let signed_in = SignedIn {
        token: token.clone(),
        user_id: result.user.id.clone(),
        username: result.user.name.unwrap_or_else(|| username.to_string()),
        is_admin: result.user.policy.is_administrator,
    };
    let client = Client {
        base: base.to_string(),
        token,
        user_id: result.user.id,
        device_id: device_id.to_string(),
        http,
    };
    Ok((client, signed_in))
}

impl Client {
    /// A client for a sign-in made earlier (the token from the OS store).
    pub fn from_token(base: &str, token: &str, user_id: &str, device_id: &str) -> Result<Self, String> {
        Ok(Self {
            base: base.to_string(),
            token: token.to_string(),
            user_id: user_id.to_string(),
            device_id: device_id.to_string(),
            http: http_client()?,
        })
    }

    pub fn host(&self) -> String {
        host_of(&self.base)
    }

    /// One signed request, with a JSON body when the endpoint takes one;
    /// an answer that isn't a success is put in words.
    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<reqwest::Response, String> {
        let mut request = self
            .http
            .request(method, with_query(format!("{}{path}", self.base), query))
            .header(reqwest::header::AUTHORIZATION, auth_header(&self.device_id, Some(&self.token)));
        if let Some(body) = body {
            request = request.json(body);
        }
        let resp = request.send().await.map_err(|e| unreachable(&self.base, &e))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(format!("{} no longer has that. Refresh the library from the server.", self.host()));
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(format!(
                "{} no longer accepts this sign-in. Open Servers and sign in again.",
                self.host()
            ));
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err("This account isn't allowed to do that on the server.".to_string());
        }
        if !status.is_success() {
            return Err(format!("{} answered with an error ({}).", self.host(), status.as_u16()));
        }
        Ok(resp)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str, query: &[(&str, String)]) -> Result<T, String> {
        self.send(reqwest::Method::GET, path, query, None)
            .await?
            .json::<T>()
            .await
            .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))
    }

    // -- Playlists. They are the ACCOUNT's (its own, plus any shared with
    // it), not a library's; a change the account isn't allowed to make
    // comes back as "isn't allowed".

    /// Every playlist the account can see. `media_type` says what each is
    /// a playlist of; `path` (where the server gives it) says where it
    /// lives — a playlist FILE in a library folder, or the server's own
    /// folder for one made in an app.
    pub async fn playlists(&self) -> Result<Vec<Item>, String> {
        let mut out: Vec<Item> = Vec::new();
        loop {
            let page: ItemsPage = self
                .get_json(
                    "/Items",
                    &[
                        ("userId", self.user_id.clone()),
                        ("includeItemTypes", "Playlist".to_string()),
                        ("recursive", "true".to_string()),
                        ("fields", "Path".to_string()),
                        ("sortBy", "SortName".to_string()),
                        ("sortOrder", "Ascending".to_string()),
                        ("enableUserData", "false".to_string()),
                        ("enableImages", "false".to_string()),
                        ("enableTotalRecordCount", "true".to_string()),
                        ("startIndex", out.len().to_string()),
                        ("limit", PAGE.to_string()),
                    ],
                )
                .await?;
            let got = page.items.len();
            out.extend(page.items);
            let total = page.total_record_count.unwrap_or(0).max(0) as usize;
            if got == 0 || got < PAGE || (total > 0 && out.len() >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// A playlist's items in order, as the account sees them — each with
    /// its `playlist_item_id`.
    pub async fn playlist_items(&self, playlist_id: &str) -> Result<Vec<Item>, String> {
        let path = format!("/Playlists/{}/Items", utf8_percent_encode(playlist_id, NON_ALPHANUMERIC));
        let mut out: Vec<Item> = Vec::new();
        loop {
            let page: ItemsPage = self
                .get_json(
                    &path,
                    &[
                        ("userId", self.user_id.clone()),
                        ("enableUserData", "false".to_string()),
                        ("enableImages", "false".to_string()),
                        ("startIndex", out.len().to_string()),
                        ("limit", PAGE.to_string()),
                    ],
                )
                .await?;
            let got = page.items.len();
            out.extend(page.items);
            let total = page.total_record_count.unwrap_or(0).max(0) as usize;
            if got == 0 || got < PAGE || (total > 0 && out.len() >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// A new, empty playlist owned by the account — of music ("Audio") or
    /// of movies and episodes ("Video") — and PRIVATE to it (said outright:
    /// left out, the server decides, and sharing a playlist with the
    /// server's other accounts is the owner's call to make there). Returns
    /// its id.
    pub async fn create_playlist(&self, name: &str, media_type: &str) -> Result<String, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Created {
            #[serde(default)]
            id: String,
        }
        let body = serde_json::json!({
            "Name": name,
            "Ids": [],
            "UserId": self.user_id,
            "MediaType": media_type,
            "IsPublic": false,
        });
        let created: Created = self
            .send(reqwest::Method::POST, "/Playlists", &[], Some(&body))
            .await?
            .json()
            .await
            .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))?;
        if created.id.is_empty() {
            return Err(format!("{} didn't say which playlist it made.", self.host()));
        }
        Ok(created.id)
    }

    /// Rename a playlist. (Fields left out of the request keep their values.)
    pub async fn rename_playlist(&self, playlist_id: &str, name: &str) -> Result<(), String> {
        let path = format!("/Playlists/{}", utf8_percent_encode(playlist_id, NON_ALPHANUMERIC));
        self.send(reqwest::Method::POST, &path, &[], Some(&serde_json::json!({ "Name": name })))
            .await
            .map(|_| ())
    }

    /// Add items to the end of a playlist.
    pub async fn add_to_playlist(&self, playlist_id: &str, item_ids: &[String]) -> Result<(), String> {
        let path = format!("/Playlists/{}/Items", utf8_percent_encode(playlist_id, NON_ALPHANUMERIC));
        self.send(
            reqwest::Method::POST,
            &path,
            &[("ids", item_ids.join(",")), ("userId", self.user_id.clone())],
            None,
        )
        .await
        .map(|_| ())
    }

    /// Take places out of a playlist, by their `playlist_item_id`.
    pub async fn remove_from_playlist(&self, playlist_id: &str, entry_ids: &[String]) -> Result<(), String> {
        let path = format!("/Playlists/{}/Items", utf8_percent_encode(playlist_id, NON_ALPHANUMERIC));
        self.send(reqwest::Method::DELETE, &path, &[("entryIds", entry_ids.join(","))], None)
            .await
            .map(|_| ())
    }

    /// Move one place (by its `playlist_item_id`) so that it ends up at
    /// `index` in the list the account sees.
    pub async fn move_playlist_item(&self, playlist_id: &str, entry_id: &str, index: usize) -> Result<(), String> {
        let path = format!(
            "/Playlists/{}/Items/{}/Move/{index}",
            utf8_percent_encode(playlist_id, NON_ALPHANUMERIC),
            utf8_percent_encode(entry_id, NON_ALPHANUMERIC)
        );
        self.send(reqwest::Method::POST, &path, &[], None).await.map(|_| ())
    }

    /// Delete a playlist. The server's delete is its general "delete an
    /// item" — the same call removes a song or a film, file and all — so
    /// the id is first confirmed to BE a playlist: the server is asked for
    /// the playlist with that id, and only if it answers with exactly that,
    /// typed a playlist, is the delete sent. Ok(false) = the account has no
    /// such playlist (any more), and nothing was deleted.
    pub async fn delete_playlist(&self, playlist_id: &str) -> Result<bool, String> {
        let page: ItemsPage = self
            .get_json(
                "/Items",
                &[
                    ("userId", self.user_id.clone()),
                    ("ids", playlist_id.to_string()),
                    ("includeItemTypes", "Playlist".to_string()),
                    ("recursive", "true".to_string()),
                    ("enableUserData", "false".to_string()),
                    ("enableImages", "false".to_string()),
                ],
            )
            .await?;
        let same = |id: &str| id.replace('-', "").eq_ignore_ascii_case(&playlist_id.replace('-', ""));
        let is_playlist = page.items.len() == 1
            && page.items.iter().all(|i| same(&i.id) && i.kind.as_deref() == Some("Playlist"));
        if !is_playlist {
            return Ok(false);
        }
        let path = format!("/Items/{}", utf8_percent_encode(playlist_id, NON_ALPHANUMERIC));
        self.send(reqwest::Method::DELETE, &path, &[], None).await.map(|_| true)
    }

    /// Mark an item a favourite of the signed-in account, or take the mark
    /// off. It is the account's own: no admin rights needed, and every
    /// other Jellyfin app shows it as the heart.
    pub async fn set_favourite(&self, item_id: &str, on: bool) -> Result<(), String> {
        let method = if on { reqwest::Method::POST } else { reqwest::Method::DELETE };
        let path = format!("/UserFavoriteItems/{}", utf8_percent_encode(item_id, NON_ALPHANUMERIC));
        self.send(method, &path, &[("userId", self.user_id.clone())], None).await.map(|_| ())
    }

    /// Does the saved sign-in still work? (Listing a server's libraries
    /// answers that in the app; only the live test asks on its own.)
    #[cfg(test)]
    pub async fn check(&self) -> Result<(), String> {
        self.get_json::<serde_json::Value>("/Users/Me", &[]).await.map(|_| ())
    }

    /// The libraries this account can see, the server's own extra views
    /// (Collections, Playlists, Live TV) included — the caller sorts out
    /// which are real libraries (`kind` == "CollectionFolder").
    pub async fn views(&self) -> Result<Vec<Item>, String> {
        let page: ItemsPage = self
            .get_json("/UserViews", &[("userId", self.user_id.clone())])
            .await?;
        Ok(page.items)
    }

    /// Every item of the given types anywhere under `parent`, paged.
    /// `marks` asks for the signed-in account's own marks on each
    /// (`Item::user_data`). `on_page` hears the running count and the total.
    pub async fn all_items(
        &self,
        parent: &str,
        kinds: &str,
        fields: &str,
        marks: bool,
        mut on_page: impl FnMut(usize, usize),
    ) -> Result<Vec<Item>, String> {
        let mut out: Vec<Item> = Vec::new();
        loop {
            let page: ItemsPage = self
                .get_json(
                    "/Items",
                    &[
                        ("userId", self.user_id.clone()),
                        ("parentId", parent.to_string()),
                        ("includeItemTypes", kinds.to_string()),
                        ("recursive", "true".to_string()),
                        ("fields", fields.to_string()),
                        ("sortBy", "SortName".to_string()),
                        ("sortOrder", "Ascending".to_string()),
                        ("enableUserData", marks.to_string()),
                        ("enableTotalRecordCount", "true".to_string()),
                        ("startIndex", out.len().to_string()),
                        ("limit", PAGE.to_string()),
                    ],
                )
                .await?;
            let got = page.items.len();
            out.extend(page.items);
            let total = page.total_record_count.unwrap_or(0).max(0) as usize;
            on_page(out.len(), total.max(out.len()));
            if got == 0 || got < PAGE || (total > 0 && out.len() >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// Every song under `parent` the account has played at least once,
    /// each with the account's marks (the play count and last-played
    /// date among them) and nothing else.
    pub async fn played_songs(&self, parent: &str) -> Result<Vec<Item>, String> {
        let mut out: Vec<Item> = Vec::new();
        loop {
            let page: ItemsPage = self
                .get_json(
                    "/Items",
                    &[
                        ("userId", self.user_id.clone()),
                        ("parentId", parent.to_string()),
                        ("includeItemTypes", "Audio".to_string()),
                        ("recursive", "true".to_string()),
                        ("filters", "IsPlayed".to_string()),
                        ("fields", String::new()),
                        ("sortBy", "SortName".to_string()),
                        ("sortOrder", "Ascending".to_string()),
                        ("enableUserData", "true".to_string()),
                        ("enableImages", "false".to_string()),
                        ("enableTotalRecordCount", "true".to_string()),
                        ("startIndex", out.len().to_string()),
                        ("limit", PAGE.to_string()),
                    ],
                )
                .await?;
            let got = page.items.len();
            out.extend(page.items);
            let total = page.total_record_count.unwrap_or(0).max(0) as usize;
            if got == 0 || got < PAGE || (total > 0 && out.len() >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// How many items of the given types sit under `parent`.
    pub async fn count(&self, parent: &str, kinds: &str) -> Result<i64, String> {
        let page: ItemsPage = self
            .get_json(
                "/Items",
                &[
                    ("userId", self.user_id.clone()),
                    ("parentId", parent.to_string()),
                    ("includeItemTypes", kinds.to_string()),
                    ("recursive", "true".to_string()),
                    ("enableTotalRecordCount", "true".to_string()),
                    ("limit", "0".to_string()),
                ],
            )
            .await?;
        Ok(page.total_record_count.unwrap_or(0))
    }

    /// One of an item's pictures, at most `max` pixels on its longer side.
    /// `kind` is "Primary" or "Backdrop". None = no such picture.
    pub async fn image(&self, item_id: &str, kind: &str, max: u32) -> Option<Vec<u8>> {
        let resp = self
            .http
            .get(with_query(
                format!("{}/Items/{}/Images/{kind}", self.base, utf8_percent_encode(item_id, NON_ALPHANUMERIC)),
                &[("maxWidth", max.to_string()), ("maxHeight", max.to_string()), ("quality", "90".to_string())],
            ))
            .header(reqwest::header::AUTHORIZATION, auth_header(&self.device_id, Some(&self.token)))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        image::guess_format(&bytes).ok()?;
        Some(bytes.to_vec())
    }

    // -- Playback at a chosen quality (quality.rs). The original file is
    // `stream_url`; everything here is for asking the server to convert.

    /// What the server knows about an item's file: its bitrate and its
    /// video, audio and subtitle streams. The first source — an item with
    /// several versions plays its first, as `stream_url` does.
    pub async fn media_source(&self, item_id: &str) -> Result<MediaSource, String> {
        let info: PlaybackInfo = self
            .get_json(
                &format!("/Items/{}/PlaybackInfo", utf8_percent_encode(item_id, NON_ALPHANUMERIC)),
                &[("userId", self.user_id.clone())],
            )
            .await?;
        info.media_sources
            .into_iter()
            .next()
            .ok_or_else(|| format!("{} has no playable file for that.", self.host()))
    }

    /// Ask the server to convert an item's video down to `bitrate` (bits a
    /// second, video and audio together) and at most `max_width` pixels
    /// wide. `audio_index` is the stream to carry (the server carries one);
    /// `burn_subtitle_index` draws a picture subtitle into the video.
    ///
    /// The app plays anything, so the plan asks for nothing but the smaller
    /// stream: HEVC where the server is set up to make it (better picture
    /// for the bits), H.264 otherwise, audio left as it is where it fits.
    /// The server always makes SDR — it tone-maps HDR when it converts.
    pub async fn transcode(
        &self,
        item_id: &str,
        source_id: &str,
        bitrate: i64,
        max_width: i64,
        audio_index: Option<i64>,
        burn_subtitle_index: Option<i64>,
    ) -> Result<Transcode, String> {
        let mut body = serde_json::json!({
            "UserId": self.user_id,
            "MediaSourceId": source_id,
            "MaxStreamingBitrate": bitrate,
            "EnableDirectPlay": false,
            "EnableDirectStream": false,
            "EnableTranscoding": true,
            "AllowVideoStreamCopy": false,
            "AllowAudioStreamCopy": true,
            "AutoOpenLiveStream": false,
            "DeviceProfile": {
                "MaxStreamingBitrate": bitrate,
                "MaxStaticBitrate": bitrate,
                "DirectPlayProfiles": [],
                "TranscodingProfiles": [{
                    "Container": "mp4",
                    "Type": "Video",
                    "VideoCodec": "hevc,h264",
                    "AudioCodec": "aac,ac3,eac3,mp3,opus,flac",
                    "Protocol": "hls",
                    "Context": "Streaming",
                    "MaxAudioChannels": "8",
                    "MinSegments": "1",
                    "BreakOnNonKeyFrames": true,
                }],
                "CodecProfiles": [],
                "ContainerProfiles": [],
                // Text subtitles are fetched as files and drawn by the
                // player, so the server is never asked to burn those in.
                "SubtitleProfiles": [
                    { "Format": "srt", "Method": "External" },
                    { "Format": "subrip", "Method": "External" },
                    { "Format": "ass", "Method": "External" },
                    { "Format": "ssa", "Method": "External" },
                    { "Format": "vtt", "Method": "External" },
                ],
            },
        });
        if let Some(index) = audio_index {
            body["AudioStreamIndex"] = serde_json::json!(index);
        }
        if let Some(index) = burn_subtitle_index {
            body["SubtitleStreamIndex"] = serde_json::json!(index);
        }
        let info: PlaybackInfo = self
            .send(
                reqwest::Method::POST,
                &format!("/Items/{}/PlaybackInfo", utf8_percent_encode(item_id, NON_ALPHANUMERIC)),
                &[("userId", self.user_id.clone())],
                Some(&body),
            )
            .await?
            .json()
            .await
            .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))?;
        let refused = |code: Option<&str>| match code {
            Some("NotAllowed") => "This account isn't allowed to play at a reduced quality on the server.".to_string(),
            Some("RateLimitExceeded") => format!("{} is converting as many streams as it allows right now.", self.host()),
            _ => format!("{} can't convert this file to a reduced quality.", self.host()),
        };
        if info.error_code.is_some() {
            return Err(refused(info.error_code.as_deref()));
        }
        let path = info
            .media_sources
            .into_iter()
            .next()
            .and_then(|source| source.transcoding_url)
            .ok_or_else(|| refused(None))?;
        // The server picks a size from the bitrate on its own; this only
        // ever lowers it (to the step that was asked for).
        let joiner = if path.contains('?') { '&' } else { '?' };
        Ok(Transcode {
            url: format!("{}{path}{joiner}MaxWidth={max_width}", self.base),
            play_session: info.play_session_id,
        })
    }

    /// Ask the server to convert a song down to Opus at `bitrate` (bits a
    /// second), stereo at most — for a connection that can't carry the
    /// original (music_quality.rs).
    ///
    /// It comes as a segmented stream, not one long download: the player
    /// knows the track's length from the start, can jump anywhere in it,
    /// and a dropped connection costs one short piece instead of ending
    /// the song early (a single converted download can't be picked up
    /// where it broke).
    ///
    /// The pieces are MPEG-TS on purpose. Asked for as MP4 pieces, the
    /// same stream stops dead in the player after a jump (seen against
    /// Jellyfin's public demo with the bundled mpv: it hangs mid-track
    /// and ends the song near the end); as TS it jumps cleanly, plays to
    /// the real end and starts sooner.
    pub async fn audio_transcode(&self, item_id: &str, bitrate: i64) -> Result<Transcode, String> {
        let body = serde_json::json!({
            "UserId": self.user_id,
            "MaxStreamingBitrate": bitrate,
            "EnableDirectPlay": false,
            "EnableDirectStream": false,
            "EnableTranscoding": true,
            "AllowAudioStreamCopy": false,
            "AutoOpenLiveStream": false,
            "DeviceProfile": {
                "MaxStreamingBitrate": bitrate,
                "MaxStaticBitrate": bitrate,
                "MusicStreamingTranscodingBitrate": bitrate,
                "DirectPlayProfiles": [],
                "TranscodingProfiles": [{
                    "Container": "ts",
                    "Type": "Audio",
                    "AudioCodec": "opus",
                    "Protocol": "hls",
                    "Context": "Streaming",
                    "MaxAudioChannels": "2",
                    "MinSegments": "1",
                    "BreakOnNonKeyFrames": true,
                }],
                "CodecProfiles": [],
                "ContainerProfiles": [],
                "SubtitleProfiles": [],
            },
        });
        let info: PlaybackInfo = self
            .send(
                reqwest::Method::POST,
                &format!("/Items/{}/PlaybackInfo", utf8_percent_encode(item_id, NON_ALPHANUMERIC)),
                &[("userId", self.user_id.clone())],
                Some(&body),
            )
            .await?
            .json()
            .await
            .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))?;
        let refused = |code: Option<&str>| match code {
            Some("NotAllowed") => "This account isn't allowed to play at a reduced quality on the server.".to_string(),
            Some("RateLimitExceeded") => format!("{} is converting as many streams as it allows right now.", self.host()),
            _ => format!("{} can't convert this track to a reduced quality.", self.host()),
        };
        if info.error_code.is_some() {
            return Err(refused(info.error_code.as_deref()));
        }
        let path = info
            .media_sources
            .into_iter()
            .next()
            .and_then(|source| source.transcoding_url)
            .ok_or_else(|| refused(None))?;
        Ok(Transcode { url: format!("{}{path}", self.base), play_session: info.play_session_id })
    }

    /// A text subtitle stream as a file the player can load beside a
    /// converted stream. `format` is "srt" or "ass".
    pub fn subtitle_url(&self, item_id: &str, source_id: &str, index: i64, format: &str) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("ApiKey", &self.token);
        format!(
            "{}/Videos/{}/{}/Subtitles/{index}/Stream.{format}?{}",
            self.base,
            utf8_percent_encode(item_id, NON_ALPHANUMERIC),
            utf8_percent_encode(source_id, NON_ALPHANUMERIC),
            query.finish()
        )
    }

    /// Tell the server a converted stream is no longer wanted, so it stops
    /// converting. Without this it carries on to the end of the file.
    pub async fn stop_transcode(&self, play_session: &str) -> Result<(), String> {
        self.send(
            reqwest::Method::DELETE,
            "/Videos/ActiveEncodings",
            &[("deviceId", self.device_id.clone()), ("playSessionId", play_session.to_string())],
            None,
        )
        .await
        .map(|_| ())
    }

    // -- The waverunner plugin (the jellyfin-plugin-waverunner repo): what
    // this app knows about a library and Jellyfin has no place for, kept
    // on the server beside Jellyfin's own API. It is optional: a server
    // without it answers its addresses with "not found".

    /// Is the plugin installed, and what can it do for this account?
    /// Ok(None) = this server doesn't have it.
    pub async fn plugin_info(&self) -> Result<Option<PluginInfo>, String> {
        let resp = self
            .http
            .get(format!("{}/Waverunner/Info", self.base))
            .header(reqwest::header::AUTHORIZATION, auth_header(&self.device_id, Some(&self.token)))
            .send()
            .await
            .map_err(|e| unreachable(&self.base, &e))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(format!("{} no longer accepts this sign-in. Open Servers and sign in again.", self.host()));
        }
        if !status.is_success() {
            return Err(format!("{} answered with an error ({}).", self.host(), status.as_u16()));
        }
        resp.json::<PluginInfo>()
            .await
            .map(Some)
            .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))
    }

    /// Every release group on the server: albums linked as releases of one
    /// album.
    pub async fn release_groups(&self) -> Result<Vec<ReleaseGroup>, String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct List {
            #[serde(default)]
            groups: Vec<ReleaseGroup>,
        }
        Ok(self.get_json::<List>("/Waverunner/ReleaseGroups", &[]).await?.groups)
    }

    /// Link albums (by their ids on the server) as releases of one album.
    /// Groups any of them were already in are folded together. Only an
    /// administrator may.
    pub async fn link_release_group(&self, album_ids: &[String]) -> Result<ReleaseGroup, String> {
        self.send(
            reqwest::Method::POST,
            "/Waverunner/ReleaseGroups",
            &[],
            Some(&serde_json::json!({ "AlbumIds": album_ids })),
        )
        .await?
        .json()
        .await
        .map_err(|e| format!("{} sent something this app can't read ({e}).", self.host()))
    }

    /// End a release group: its albums stand alone again. Only an
    /// administrator may.
    pub async fn dissolve_release_group(&self, group_id: &str) -> Result<(), String> {
        self.send(
            reqwest::Method::DELETE,
            &format!("/Waverunner/ReleaseGroups/{}", utf8_percent_encode(group_id, NON_ALPHANUMERIC)),
            &[],
            None,
        )
        .await
        .map(|_| ())
    }

    // -- Plays: what the account has watched, and how far. The server is
    // where this lives, so every app of the account sees the same.

    /// Tell the server where the video player is. A `Stopped` report is
    /// what settles the resume point and the watched mark.
    pub async fn report_play(&self, stage: PlayStage, report: &PlayReport) -> Result<(), String> {
        let path = match stage {
            PlayStage::Started => "/Sessions/Playing",
            PlayStage::Progress => "/Sessions/Playing/Progress",
            PlayStage::Stopped => "/Sessions/Playing/Stopped",
        };
        let mut body = serde_json::json!({
            "ItemId": report.item_id,
            "PositionTicks": (report.position_secs.max(0.0) * TICKS_PER_SECOND as f64) as i64,
        });
        if let Some(source) = &report.source_id {
            body["MediaSourceId"] = source.clone().into();
        }
        if let Some(session) = &report.play_session {
            body["PlaySessionId"] = session.clone().into();
        }
        if stage != PlayStage::Stopped {
            body["IsPaused"] = report.paused.into();
            body["CanSeek"] = true.into();
            body["PlayMethod"] = if report.converted { "Transcode" } else { "DirectPlay" }.into();
        }
        self.send(reqwest::Method::POST, path, &[], Some(&body)).await.map(|_| ())
    }

    fn user_data_path(item_id: &str) -> String {
        format!("/UserItems/{}/UserData", utf8_percent_encode(item_id, NON_ALPHANUMERIC))
    }

    /// The account's marks on one item.
    pub async fn user_data(&self, item_id: &str) -> Result<UserData, String> {
        self.get_json(&Self::user_data_path(item_id), &[("userId", self.user_id.clone())]).await
    }

    /// Write a play the server never heard of (it happened while the
    /// server couldn't be reached): the resume point, the watched mark and
    /// WHEN it was played (`played_at`, the server's time format).
    pub async fn set_play_state(
        &self,
        item_id: &str,
        resume_secs: Option<f64>,
        played: bool,
        played_at: &str,
    ) -> Result<(), String> {
        let body = serde_json::json!({
            "PlaybackPositionTicks": (resume_secs.unwrap_or(0.0).max(0.0) * TICKS_PER_SECOND as f64) as i64,
            "Played": played,
            "LastPlayedDate": played_at,
        });
        self.send(
            reqwest::Method::POST,
            &Self::user_data_path(item_id),
            &[("userId", self.user_id.clone())],
            Some(&body),
        )
        .await
        .map(|_| ())
    }

    /// Write a song's play count and last-played date outright — how a
    /// play the server never heard of is added to its record afterwards
    /// (`played_at` in the server's time format).
    pub async fn set_play_count(&self, item_id: &str, play_count: i64, played_at: &str) -> Result<(), String> {
        let body = serde_json::json!({
            "PlayCount": play_count.max(0),
            "Played": play_count > 0,
            "LastPlayedDate": played_at,
        });
        self.send(
            reqwest::Method::POST,
            &Self::user_data_path(item_id),
            &[("userId", self.user_id.clone())],
            Some(&body),
        )
        .await
        .map(|_| ())
    }

    /// Mark an item watched or unwatched by hand. On a show or a season
    /// the server marks every episode under it. Unwatched also clears the
    /// resume point, the play count and the last-played date — the
    /// server's rule.
    pub async fn mark_played(&self, item_id: &str, played: bool) -> Result<(), String> {
        let path = format!("/UserPlayedItems/{}", utf8_percent_encode(item_id, NON_ALPHANUMERIC));
        let method = if played { reqwest::Method::POST } else { reqwest::Method::DELETE };
        self.send(method, &path, &[("userId", self.user_id.clone())], None).await.map(|_| ())
    }

    /// How fast this connection brings data from the server, in bits a
    /// second: the time to download a test file the server makes for the
    /// purpose. A fast first megabyte is followed by a longer run, since so
    /// short a download says little.
    pub async fn measure_bitrate(&self) -> Result<f64, String> {
        let mut speed = 0.0;
        for size in [1_000_000_u64, 8_000_000] {
            let started = std::time::Instant::now();
            let got = self
                .send(reqwest::Method::GET, "/Playback/BitrateTest", &[("size", size.to_string())], None)
                .await?
                .bytes()
                .await
                .map_err(|e| unreachable(&self.base, &e))?
                .len();
            let seconds = started.elapsed().as_secs_f64().max(0.001);
            speed = got as f64 * 8.0 / seconds;
            if seconds >= 0.5 {
                break;
            }
        }
        Ok(speed)
    }

    /// Where an item plays from: the original file, never a server-side
    /// conversion. `video` picks the endpoint for the item's kind.
    pub fn stream_url(&self, item_id: &str, video: bool) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("static", "true").append_pair("ApiKey", &self.token);
        format!(
            "{}/{}/{}/stream?{}",
            self.base,
            if video { "Videos" } else { "Audio" },
            utf8_percent_encode(item_id, NON_ALPHANUMERIC),
            query.finish()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_read_leniently() {
        let v = serde_json::json!({
            "Items": [
                {"Id": "a1", "Name": "Heat", "Type": "Movie", "ProductionYear": 1995,
                 "PremiereDate": "1995-12-15T00:00:00.0000000Z", "RunTimeTicks": 102000000000i64,
                 "Genres": null, "Taglines": ["A Los Angeles crime saga"],
                 "ProviderIds": {"Tmdb": "949", "Imdb": "tt0113277", "Empty": null},
                 "People": [{"Name": "Al Pacino", "Role": "Vincent Hanna", "Type": "Actor"}],
                 "ImageTags": {"Primary": "abc"}, "BackdropImageTags": ["bd1"],
                 "UserData": {"IsFavorite": true, "PlayCount": 3, "Likes": null},
                 "SomethingNew": {"nested": true}},
                {"Id": "a2", "UserData": {"IsFavorite": null}},
                {"Id": "a3", "Type": "Audio", "MediaType": "Audio", "PlaylistItemId": "p3"},
                {"Id": "a4", "Type": "Playlist", "MediaType": null, "PlaylistItemId": null}
            ],
            "TotalRecordCount": 4
        });
        let page: ItemsPage = serde_json::from_value(v).unwrap();
        assert_eq!(page.total_record_count, Some(4));
        assert_eq!(page.items[2].media_type.as_deref(), Some("Audio"));
        assert_eq!(page.items[2].playlist_item_id.as_deref(), Some("p3"));
        assert_eq!(page.items[3].media_type, None);
        assert_eq!(page.items[3].playlist_item_id, None);
        let m = &page.items[0];
        assert_eq!(m.kind.as_deref(), Some("Movie"));
        assert_eq!(m.date().as_deref(), Some("1995-12-15"));
        assert_eq!(m.seconds(), 10200);
        assert!(m.genres.is_empty());
        assert_eq!(m.provider("tmdb").as_deref(), Some("949"));
        assert_eq!(m.provider("Empty"), None);
        assert_eq!(m.image_tag("Primary").as_deref(), Some("abc"));
        assert_eq!(m.people[0].kind.as_deref(), Some("Actor"));
        assert!(m.is_favourite());
        let bare = &page.items[1];
        assert!(!bare.is_favourite());
        assert_eq!(bare.date(), None);
        assert_eq!(bare.image_tag("Primary"), None);
        assert!(!bare.is_virtual());
    }

    #[test]
    fn a_bare_year_is_a_date() {
        let item = Item { production_year: Some(1973), ..Default::default() };
        assert_eq!(item.date().as_deref(), Some("1973"));
        let odd = Item { premiere_date: Some("not a date".into()), production_year: Some(2001), ..Default::default() };
        assert_eq!(odd.date().as_deref(), Some("2001"));
    }

    #[test]
    fn the_header_quotes_and_encodes() {
        let h = auth_header("dev 1", Some("tok/en"));
        assert!(h.starts_with("MediaBrowser Client=\"jellyfin%2Dclient\", Device=\"test%2Ddevice\", DeviceId=\"dev%201\""));
        assert!(h.ends_with("Token=\"tok%2Fen\""));
        assert!(!auth_header("d", None).contains("Token"));
    }

    #[test]
    fn stream_addresses_pick_the_endpoint() {
        let c = Client::from_token("http://nas:8096", "t0k", "u1", "d1").unwrap();
        assert_eq!(c.stream_url("abc", false), "http://nas:8096/Audio/abc/stream?static=true&ApiKey=t0k");
        assert_eq!(c.stream_url("abc", true), "http://nas:8096/Videos/abc/stream?static=true&ApiKey=t0k");
        assert_eq!(c.host(), "nas:8096");
    }

    #[test]
    fn subtitle_addresses_name_the_stream() {
        let c = Client::from_token("http://nas:8096", "t0k", "u1", "d1").unwrap();
        assert_eq!(
            c.subtitle_url("abc", "src", 3, "srt"),
            "http://nas:8096/Videos/abc/src/Subtitles/3/Stream.srt?ApiKey=t0k"
        );
    }

    /// A reduced-quality playback plan against a real server: read a
    /// video's file, ask for a conversion, see that the stream's playlist
    /// is served, stop the conversion, measure the connection. Reads only.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER and _PASS, and WR_LIVE_SERVER_ITEM to a video's id"]
    async fn live_server_converts_a_video() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(item)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_ITEM"))
        else {
            eprintln!("skipped: no server or video named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        let (client, _) = sign_in(&url, &user, &pass, "wr-live-test").await.unwrap();

        let source = client.media_source(&item).await.unwrap();
        let source_id = source.id.clone().unwrap();
        let video = source.media_streams.iter().find(|s| s.kind.as_deref() == Some("Video")).unwrap();
        eprintln!(
            "file: {:?} bps, {:?}x{:?}, range {:?}, {} streams, default audio {:?}",
            source.bitrate,
            video.width,
            video.height,
            video.video_range_type,
            source.media_streams.len(),
            source.default_audio_stream_index
        );
        assert!(video.index.is_some() && video.width.is_some());

        let made = client.transcode(&item, &source_id, 1_500_000, 854, None, None).await.unwrap();
        assert!(made.url.contains("MaxWidth=854"));
        let playlist = client.http.get(&made.url).send().await.unwrap();
        assert!(playlist.status().is_success());
        let text = playlist.text().await.unwrap();
        eprintln!("playlist: {}", text.lines().nth(1).unwrap_or(""));
        assert!(text.starts_with("#EXTM3U"));
        client.stop_transcode(made.play_session.as_deref().unwrap()).await.unwrap();

        let speed = client.measure_bitrate().await.unwrap();
        eprintln!("connection: {:.1} Mbps", speed / 1_000_000.0);
        assert!(speed > 0.0);
    }

    /// A reduced-quality SONG against a real server: ask for the Opus
    /// conversion, see that its playlist is served and names Opus, stop
    /// the conversion. Reads only.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER and _PASS, and WR_LIVE_SERVER_SONG to a song's id"]
    async fn live_server_converts_a_song() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(item)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_SONG"))
        else {
            eprintln!("skipped: no server or song named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        let (client, _) = sign_in(&url, &user, &pass, "wr-live-test").await.unwrap();

        let made = client.audio_transcode(&item, 128_000).await.unwrap();
        assert!(made.url.contains(".m3u8"), "not a segmented stream");
        let playlist = client.http.get(&made.url).send().await.unwrap();
        assert!(playlist.status().is_success());
        let text = playlist.text().await.unwrap();
        eprintln!("playlist: {}", text.lines().nth(1).unwrap_or(""));
        assert!(text.starts_with("#EXTM3U"));
        assert!(text.to_ascii_lowercase().contains("opus"), "the stream isn't Opus");
        client.stop_transcode(made.play_session.as_deref().unwrap()).await.unwrap();
    }
}
