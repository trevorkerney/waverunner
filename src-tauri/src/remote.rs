//! Media servers, and the libraries made from them.
//!
//! A SERVER is saved once — its address, the account, and (in the OS
//! credential store, never in the database) the secret that signs requests:
//! a Subsonic password or a Jellyfin access token. Any number of libraries
//! are then made from it. Two kinds are known: Jellyfin, the premier one,
//! and the Subsonic family (Navidrome and relatives), music only.
//!
//! A SERVER LIBRARY takes its catalogue from one or more of the server's
//! own libraries (`library_server_view`) — the part folders play for a
//! local one. The catalogue is copied into the same tables a file scan
//! fills, so the browse pages, the queue and the players read it like any
//! other library: music goes through the scanner's own build half
//! (music::reconcile_scanned); movies and shows are written by
//! remote_video.rs. Two things are written back to the server so far: a
//! track's heart (`set_track_heart`), which is the account's favourite or
//! star there and is read back on every sync; and, on Jellyfin, a
//! library's playlists (the "Playlists" section below) — tracks in a music
//! library's, movies and episodes in a video library's — which are the
//! account's own playlists there.
//!
//! Nothing synced has a file here. A track's or an episode's `file_path`
//! is a LOCATOR — `wrsrv://<library id>/<item id>` — that the read commands
//! pass through untouched and the players turn into the item's stream
//! address at the last moment (`playable`). The signed address, which is as
//! good as the sign-in itself, therefore never reaches the webview or the
//! saved queue.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use futures::StreamExt;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use sqlx::SqlitePool;

use crate::jellyfin;
use crate::music::{RescanReport, ScannedAlbum, ScannedRelease, ScannedTrack};
use crate::subsonic;
use crate::AppState;

pub const SOURCE_LOCAL: &str = "local";
pub const SOURCE_SUBSONIC: &str = "subsonic";
pub const SOURCE_JELLYFIN: &str = "jellyfin";

const SCHEME: &str = "wrsrv://";
/// How many requests run against the server at once during a sync.
pub(crate) const PARALLEL: usize = 6;
/// Longest side asked of the server for album covers.
const COVER_SIZE: u32 = 1200;

// ---------------------------------------------------------------------------
// Locators
// ---------------------------------------------------------------------------

pub fn is_locator(path: &str) -> bool {
    path.starts_with(SCHEME)
}

pub fn locator(library_id: &str, item_id: &str) -> String {
    format!("{SCHEME}{library_id}/{}", utf8_percent_encode(item_id, NON_ALPHANUMERIC))
}

pub(crate) fn parse_locator(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix(SCHEME)?;
    let (library_id, item) = rest.split_once('/')?;
    let item = percent_decode_str(item).decode_utf8().ok()?.into_owned();
    (!library_id.is_empty() && !item.is_empty()).then(|| (library_id.to_string(), item))
}

/// Does this library come from a server? (Unknown ids read as local.)
pub async fn is_remote(pool: &SqlitePool, library_id: &str) -> bool {
    sqlx::query_scalar::<_, String>("SELECT source FROM library WHERE id = ?")
        .bind(library_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .is_some_and(|s| s != SOURCE_LOCAL)
}

// ---------------------------------------------------------------------------
// Servers and their sign-ins
// ---------------------------------------------------------------------------

/// A signed-in connection to one saved server.
#[derive(Debug)]
pub enum Server {
    Subsonic(subsonic::Client),
    Jellyfin(jellyfin::Client),
}

impl Server {
    pub fn host(&self) -> String {
        match self {
            Server::Subsonic(c) => c.host(),
            Server::Jellyfin(c) => c.host(),
        }
    }

    pub(crate) fn stream_url(&self, item_id: &str, video: bool) -> String {
        match self {
            Server::Subsonic(c) => c.stream_url(item_id),
            Server::Jellyfin(c) => c.stream_url(item_id, video),
        }
    }

    /// A song converted by its server to Opus at `kbps`, for a connection
    /// that can't carry the original: the address, and the server's handle
    /// on the conversion where it has one (Jellyfin; `stop_reduced`).
    pub(crate) async fn reduced_stream(&self, item_id: &str, kbps: i64) -> Result<(String, Option<String>), String> {
        match self {
            Server::Subsonic(c) => Ok((c.reduced_stream_url(item_id, kbps), None)),
            Server::Jellyfin(c) => {
                let made = c.audio_transcode(item_id, kbps * 1000).await?;
                Ok((made.url, made.play_session))
            }
        }
    }

    /// Tell the server a conversion is no longer wanted. A Subsonic server
    /// has nothing to be told.
    pub(crate) async fn stop_reduced(&self, play_session: &str) {
        if let Server::Jellyfin(c) = self {
            let _ = c.stop_transcode(play_session).await;
        }
    }

    /// The signed-in account's heart on a song: a Jellyfin favourite, a
    /// Subsonic star.
    async fn set_heart(&self, item_id: &str, on: bool) -> Result<(), String> {
        match self {
            Server::Subsonic(c) => c.set_starred(item_id, on).await,
            Server::Jellyfin(c) => c.set_favourite(item_id, on).await,
        }
    }
}

/// One client per server for the life of the app: its stream addresses
/// stay identical from call to call, which the players rely on.
static CLIENTS: LazyLock<Mutex<HashMap<String, Arc<Server>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn credential(server_id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new("waverunner", &format!("server:{server_id}"))
        .map_err(|e| format!("Couldn't open this computer's password store ({e})."))
}

fn save_secret(server_id: &str, secret: &str) -> Result<(), String> {
    credential(server_id)?
        .set_password(secret)
        .map_err(|e| format!("Couldn't save the sign-in in this computer's password store ({e})."))
}

fn load_secret(server_id: &str) -> Option<String> {
    credential(server_id).ok()?.get_password().ok()
}

fn drop_secret(server_id: &str) {
    if let Ok(entry) = credential(server_id) {
        let _ = entry.delete_credential();
    }
}

struct ServerRow {
    id: String,
    kind: String,
    name: String,
    url: String,
    username: String,
    user_id: Option<String>,
    remote_id: Option<String>,
    device_id: Option<String>,
    product: Option<String>,
    is_admin: bool,
}

type ServerTuple = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
);

const SERVER_COLUMNS: &str = "id, kind, name, url, username, user_id, remote_id, device_id, product, is_admin";

fn server_row(t: ServerTuple) -> ServerRow {
    ServerRow {
        id: t.0,
        kind: t.1,
        name: t.2,
        url: t.3,
        username: t.4,
        user_id: t.5,
        remote_id: t.6,
        device_id: t.7,
        product: t.8,
        is_admin: t.9 != 0,
    }
}

async fn load_server(pool: &SqlitePool, server_id: &str) -> Result<ServerRow, String> {
    sqlx::query_as::<_, ServerTuple>(&format!("SELECT {SERVER_COLUMNS} FROM server WHERE id = ?"))
        .bind(server_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .map(server_row)
        .ok_or_else(|| "That server is no longer saved.".to_string())
}

fn build_client(row: &ServerRow, secret: &str) -> Result<Server, String> {
    match row.kind.as_str() {
        SOURCE_SUBSONIC => Ok(Server::Subsonic(subsonic::Client::new(&row.url, &row.username, secret)?)),
        SOURCE_JELLYFIN => Ok(Server::Jellyfin(jellyfin::Client::from_token(
            &row.url,
            secret,
            row.user_id.as_deref().unwrap_or(""),
            row.device_id.as_deref().unwrap_or(""),
        )?)),
        other => Err(format!("“{other}” isn't a kind of server this app knows.")),
    }
}

/// For a live test elsewhere in the crate: a signed-in client held in
/// memory under a server id, with nothing written to the password store.
#[cfg(test)]
pub(crate) fn hold_client_for_test(server_id: &str, server: Option<Server>) {
    let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    match server {
        Some(server) => clients.insert(server_id.to_string(), Arc::new(server)),
        None => clients.remove(server_id),
    };
}

/// The signed-in client for a saved server, from the saved sign-in.
pub async fn server_client(pool: &SqlitePool, server_id: &str) -> Result<Arc<Server>, String> {
    if let Some(c) = CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).get(server_id) {
        return Ok(c.clone());
    }
    let row = load_server(pool, server_id).await?;
    let secret = load_secret(server_id).ok_or_else(|| {
        format!("The saved sign-in for {} is missing. Open Servers and sign in again.", row.name)
    })?;
    let client = Arc::new(build_client(&row, &secret)?);
    CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(server_id.to_string(), client.clone());
    Ok(client)
}

/// The server a library comes from, and whether the library holds video.
async fn library_server(pool: &SqlitePool, library_id: &str) -> Result<(String, bool), String> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT l.source, l.format,
                (SELECT v.server_id FROM library_server_view v WHERE v.library_id = l.id LIMIT 1)
         FROM library l WHERE l.id = ?",
    )
    .bind(library_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some((source, format, server_id)) = row else {
        return Err("That library no longer exists.".to_string());
    };
    if source == SOURCE_LOCAL {
        return Err("This library doesn't come from a media server.".to_string());
    }
    // A library made by the first server build kept its own sign-in; there
    // is no server entry to find for it.
    let server_id = server_id.ok_or_else(|| {
        "This library was made before servers were saved on their own. Remove it, then add its server under Servers and create the library again.".to_string()
    })?;
    Ok((server_id, format == "video"))
}

/// The signed-in client for a library's server, and whether the library
/// holds video.
pub async fn client_for(pool: &SqlitePool, library_id: &str) -> Result<(Arc<Server>, bool), String> {
    let (server_id, video) = library_server(pool, library_id).await?;
    Ok((server_client(pool, &server_id).await?, video))
}

static DEVICE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A device id for this app on one server: random, and nothing about the
/// computer or the person goes into it.
fn fresh_device_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let n = DEVICE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let a = xxhash_rust::xxh3::xxh3_64(format!("{nanos}:{}:{n}", std::process::id()).as_bytes());
    let b = xxhash_rust::xxh3::xxh3_64(format!("{n}:{nanos}:{a}").as_bytes());
    format!("{a:016x}{b:016x}")
}

/// The addresses to try for what was typed. With a scheme, exactly that
/// one. Without, the secure address first and the plain one after it.
fn candidate_bases(input: &str) -> Result<Vec<String>, String> {
    let typed = input.trim();
    if typed.is_empty() {
        return Err("Enter the server's address.".to_string());
    }
    if typed.contains("://") {
        return Ok(vec![subsonic::normalize_base(typed)?]);
    }
    Ok(vec![
        subsonic::normalize_base(&format!("https://{typed}"))?,
        subsonic::normalize_base(&format!("http://{typed}"))?,
    ])
}

/// A server that answered and accepted the sign-in — nothing saved yet.
struct Connected {
    kind: &'static str,
    base: String,
    name: String,
    product: String,
    username: String,
    user_id: Option<String>,
    remote_id: Option<String>,
    device_id: Option<String>,
    is_admin: bool,
    secret: String,
    client: Server,
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Find out what kind of server is at an address and sign in to it.
/// Jellyfin says what it is without a sign-in; anything else is asked the
/// Subsonic way. `device_id`: the one this app already uses on the server,
/// when signing in again.
async fn connect(url: &str, username: &str, password: &str, device_id: Option<&str>) -> Result<Connected, String> {
    let username = username.trim();
    if username.is_empty() {
        return Err("Enter a username.".to_string());
    }
    let mut silent: Vec<String> = Vec::new();
    let mut unrecognised: Option<String> = None;
    for base in candidate_bases(url)? {
        match jellyfin::public_info(&base).await {
            // Nothing answers at this address: asking again the Subsonic
            // way would only wait out the same silence.
            Err(e) => {
                silent.push(e);
                continue;
            }
            Ok(Some((base, info))) => {
                let device_id = device_id.map(str::to_string).unwrap_or_else(fresh_device_id);
                let (client, me) = jellyfin::sign_in(&base, username, password, &device_id).await?;
                let version = clean(info.version).unwrap_or_default();
                return Ok(Connected {
                    kind: SOURCE_JELLYFIN,
                    name: clean(info.server_name).unwrap_or_else(|| jellyfin::host_of(&base)),
                    product: format!("Jellyfin {version}").trim().to_string(),
                    base,
                    username: me.username,
                    user_id: Some(me.user_id),
                    remote_id: info.id,
                    device_id: Some(device_id),
                    is_admin: me.is_admin,
                    secret: me.token,
                    client: Server::Jellyfin(client),
                });
            }
            Ok(None) => {}
        }
        let client = subsonic::Client::new(&base, username, password)?;
        match client.ping_checked().await {
            Ok(info) => {
                let product = format!("{} {}", info.kind, info.version).trim().to_string();
                return Ok(Connected {
                    kind: SOURCE_SUBSONIC,
                    name: client.host(),
                    product: if product.is_empty() { "Subsonic server".to_string() } else { product },
                    base,
                    username: username.to_string(),
                    user_id: None,
                    remote_id: None,
                    device_id: None,
                    is_admin: false,
                    secret: password.to_string(),
                    client: Server::Subsonic(client),
                });
            }
            // A Subsonic server is there and said no (a wrong password).
            Err(e) if e.spoke => return Err(e.message),
            Err(_) => unrecognised = Some(jellyfin::host_of(&base)),
        }
    }
    Err(match unrecognised {
        Some(host) => format!(
            "{host} answered, but not like a Jellyfin or Subsonic server. Check the address — a server kept under a path needs the path too (https://example.com/jellyfin)."
        ),
        None => silent
            .iter()
            .find(|e| e.contains("certificate"))
            .or(silent.last())
            .cloned()
            .unwrap_or_else(|| "Couldn't reach that address.".to_string()),
    })
}

/// One of a saved server's waverunner libraries.
#[derive(Serialize, Clone)]
pub struct ServerLibrary {
    pub id: String,
    pub name: String,
    pub format: String,
}

/// A saved server as the Servers dialog and the create dialog show it.
#[derive(Serialize, Clone)]
pub struct ServerSummary {
    pub id: String,
    /// "jellyfin" | "subsonic"
    pub kind: String,
    pub name: String,
    pub url: String,
    pub username: String,
    /// What the server said it is ("Jellyfin 12.4.0", "navidrome 0.65.0").
    pub product: Option<String>,
    pub is_admin: bool,
    /// The sign-in is still in this computer's password store.
    pub signed_in: bool,
    /// It had the waverunner plugin the last time it was asked (the stored
    /// answer, no request made here) — so a list can say so at once, and
    /// ask the server again behind it.
    pub plugin: bool,
    pub libraries: Vec<ServerLibrary>,
}

async fn summary(pool: &SqlitePool, row: ServerRow) -> Result<ServerSummary, String> {
    let libraries: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT l.id, l.name, l.format FROM library l
         WHERE l.id IN (SELECT library_id FROM library_server_view WHERE server_id = ?)
         ORDER BY l.name",
    )
    .bind(&row.id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let plugin: Option<i64> = sqlx::query_scalar("SELECT 1 FROM server_plugin WHERE server_id = ?")
        .bind(&row.id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(ServerSummary {
        signed_in: load_secret(&row.id).is_some(),
        plugin: plugin.is_some(),
        id: row.id,
        kind: row.kind,
        name: row.name,
        url: row.url,
        username: row.username,
        product: row.product,
        is_admin: row.is_admin,
        libraries: libraries
            .into_iter()
            .map(|(id, name, format)| ServerLibrary { id, name, format })
            .collect(),
    })
}

/// Write a connection's details onto a server row (new or existing), put
/// its secret in the OS store and keep its client.
async fn save_server(pool: &SqlitePool, server_id: &str, c: Connected, is_new: bool) -> Result<(), String> {
    if is_new {
        sqlx::query("INSERT INTO server (id, kind, name, url, username) VALUES (?, ?, ?, ?, ?)")
            .bind(server_id)
            .bind(c.kind)
            .bind(&c.name)
            .bind(&c.base)
            .bind(&c.username)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    if let Err(e) = save_secret(server_id, &c.secret) {
        if is_new {
            let _ = sqlx::query("DELETE FROM server WHERE id = ?").bind(server_id).execute(pool).await;
        }
        return Err(e);
    }
    sqlx::query(
        "UPDATE server SET name = ?, url = ?, username = ?, user_id = ?, remote_id = ?, device_id = ?,
                product = ?, is_admin = ? WHERE id = ?",
    )
    .bind(&c.name)
    .bind(&c.base)
    .bind(&c.username)
    .bind(&c.user_id)
    .bind(&c.remote_id)
    .bind(&c.device_id)
    .bind(&c.product)
    .bind(c.is_admin as i64)
    .bind(server_id)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(server_id.to_string(), Arc::new(c.client));
    Ok(())
}

/// The saved server that is this address and account already, if any.
async fn same_server(pool: &SqlitePool, c: &Connected) -> Result<Option<ServerRow>, String> {
    let rows: Vec<ServerTuple> = sqlx::query_as(&format!("SELECT {SERVER_COLUMNS} FROM server WHERE kind = ?"))
        .bind(c.kind)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(server_row).find(|row| {
        let same_account = row.username.eq_ignore_ascii_case(&c.username);
        let same_place = match (&row.remote_id, &c.remote_id) {
            (Some(a), Some(b)) => a == b,
            _ => row.url.eq_ignore_ascii_case(&c.base),
        };
        same_account && same_place
    }))
}

#[tauri::command]
pub async fn server_list(state: tauri::State<'_, AppState>) -> Result<Vec<ServerSummary>, String> {
    let rows: Vec<ServerTuple> =
        sqlx::query_as(&format!("SELECT {SERVER_COLUMNS} FROM server ORDER BY name COLLATE NOCASE, created_at"))
            .fetch_all(&state.app_db)
            .await
            .map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(summary(&state.app_db, server_row(row)).await?);
    }
    Ok(out)
}

/// Add a server: find out what it is, sign in, save it. Adding one that is
/// saved already (same server, same account) refreshes its sign-in instead
/// of making a second entry.
#[tauri::command]
pub async fn server_add(
    state: tauri::State<'_, AppState>,
    url: String,
    username: String,
    password: String,
) -> Result<ServerSummary, String> {
    let pool = &state.app_db;
    let connected = connect(&url, &username, &password, None).await?;
    let (server_id, is_new) = match same_server(pool, &connected).await? {
        Some(row) => (row.id, false),
        None => (crate::commands::uuid_simple(), true),
    };
    // Signing in again must keep the device id the server already knows
    // this app by, or every re-add would leave another device behind.
    let connected = if is_new {
        connected
    } else {
        match load_server(pool, &server_id).await?.device_id {
            Some(device_id) if connected.kind == SOURCE_JELLYFIN => {
                connect(&connected.base, &username, &password, Some(&device_id)).await?
            }
            _ => connected,
        }
    };
    save_server(pool, &server_id, connected, is_new).await?;
    summary(pool, load_server(pool, &server_id).await?).await
}

/// Sign in to a saved server again — a changed password, or a changed
/// address. The address must still lead to the same server: every library
/// made from it is addressed by that server's own ids.
#[tauri::command]
pub async fn server_sign_in(
    state: tauri::State<'_, AppState>,
    server_id: String,
    url: String,
    username: String,
    password: String,
) -> Result<ServerSummary, String> {
    let pool = &state.app_db;
    let row = load_server(pool, &server_id).await?;
    let connected = connect(&url, &username, &password, row.device_id.as_deref()).await?;
    let label = |kind: &str| if kind == SOURCE_JELLYFIN { "Jellyfin" } else { "Subsonic" };
    if connected.kind != row.kind {
        return Err(format!(
            "That address is a {} server, but “{}” is a {} server. Add it as a new server instead.",
            label(connected.kind),
            row.name,
            label(&row.kind)
        ));
    }
    if let (Some(saved), Some(found)) = (&row.remote_id, &connected.remote_id) {
        if saved != found {
            return Err(format!(
                "That address is a different Jellyfin server from “{}”. Add it as a new server instead.",
                row.name
            ));
        }
    }
    save_server(pool, &server_id, connected, false).await?;
    summary(pool, load_server(pool, &server_id).await?).await
}

/// Remove a saved server and every library made from it. Returns the ids
/// of the libraries that went with it.
#[tauri::command]
pub async fn server_remove(state: tauri::State<'_, AppState>, server_id: String) -> Result<Vec<String>, String> {
    let pool = &state.app_db;
    let libraries: Vec<(String, String)> = sqlx::query_as(
        "SELECT l.id, l.name FROM library l
         WHERE l.id IN (SELECT library_id FROM library_server_view WHERE server_id = ?)",
    )
    .bind(&server_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    if let Some((_, name)) = libraries.iter().find(|(id, _)| crate::commands::is_scanning(id)) {
        return Err(format!("“{name}” is being read from this server right now. Stop that first, then remove the server."));
    }
    let mut removed = Vec::with_capacity(libraries.len());
    for (id, _) in libraries {
        crate::commands::delete_library_inner(&state, &id, false).await?;
        removed.push(id);
    }
    sqlx::query("DELETE FROM server WHERE id = ?")
        .bind(&server_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&server_id);
    drop_secret(&server_id);
    Ok(removed)
}

// ---------------------------------------------------------------------------
// A server's own libraries
// ---------------------------------------------------------------------------

/// One of a server's own libraries, as a picker shows it.
#[derive(Serialize, Clone, Debug)]
pub struct ServerView {
    pub id: String,
    pub name: String,
    /// The server's type for it: "movies", "tvshows", "mixed", "music", or
    /// a type nothing here can take yet ("books", "musicvideos", …).
    pub kind: String,
    /// The waverunner format it can feed ("video" | "music"); None = none yet.
    pub format: Option<String>,
    /// Why it can't be used, when it can't.
    pub note: Option<String>,
    /// The waverunner libraries already made from it.
    pub used_by: Vec<String>,
}

/// A Jellyfin library as a picker entry. None = one of the server's extra
/// views (Collections, Playlists, Live TV), which aren't libraries of
/// media at all.
fn jellyfin_view(item: &jellyfin::Item) -> Option<ServerView> {
    let folder = item.kind.as_deref() == Some("CollectionFolder");
    let (kind, format, note): (&str, Option<&str>, Option<&str>) = match item.collection_type.as_deref() {
        Some("movies") => ("movies", Some("video"), None),
        Some("tvshows") => ("tvshows", Some("video"), None),
        Some("music") => ("music", Some("music"), None),
        // A "Mixed Movies and Shows" library carries no content type.
        None | Some("unknown") | Some("mixed") if folder => ("mixed", Some("video"), None),
        Some("musicvideos") => ("musicvideos", None, Some("Music videos aren't supported yet.")),
        Some("books") => ("books", None, Some("Books and audiobooks wait for the Books format.")),
        Some("homevideos") | Some("photos") => ("homevideos", None, Some("Home videos and photos aren't supported yet.")),
        _ => return None,
    };
    if item.id.is_empty() {
        return None;
    }
    Some(ServerView {
        id: item.id.clone(),
        name: clean(item.name.clone()).unwrap_or_else(|| "Library".to_string()),
        kind: kind.to_string(),
        format: format.map(str::to_string),
        note: note.map(str::to_string),
        used_by: Vec::new(),
    })
}

/// The server's own libraries this account can see, asked of the server
/// now (which also proves the saved sign-in still works).
async fn list_views(pool: &SqlitePool, server_id: &str) -> Result<Vec<ServerView>, String> {
    let server = server_client(pool, server_id).await?;
    let mut views: Vec<ServerView> = match &*server {
        Server::Jellyfin(c) => c.views().await?.iter().filter_map(jellyfin_view).collect(),
        Server::Subsonic(c) => c
            .music_folders()
            .await?
            .into_iter()
            .map(|(id, name)| ServerView {
                id,
                name,
                kind: "music".to_string(),
                format: Some("music".to_string()),
                note: None,
                used_by: Vec::new(),
            })
            .collect(),
    };
    let used: Vec<(String, String)> = sqlx::query_as(
        "SELECT v.view_id, l.name FROM library_server_view v JOIN library l ON l.id = v.library_id
         WHERE v.server_id = ? ORDER BY l.name",
    )
    .bind(server_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for view in &mut views {
        view.used_by = used.iter().filter(|(id, _)| *id == view.id).map(|(_, name)| name.clone()).collect();
    }
    Ok(views)
}

#[tauri::command]
pub async fn server_views(state: tauri::State<'_, AppState>, server_id: String) -> Result<Vec<ServerView>, String> {
    list_views(&state.app_db, &server_id).await
}

/// The chosen server libraries, checked against the server as it is now:
/// each must exist there and be something a library of this format takes.
pub async fn checked_views(
    pool: &SqlitePool,
    server_id: &str,
    format: &str,
    view_ids: &[String],
) -> Result<Vec<ServerView>, String> {
    if view_ids.is_empty() {
        return Err("Pick at least one of the server's libraries.".to_string());
    }
    let available = list_views(pool, server_id).await?;
    let mut chosen: Vec<ServerView> = Vec::new();
    for id in view_ids {
        let Some(view) = available.iter().find(|v| &v.id == id) else {
            return Err("One of the chosen libraries is no longer on the server. Open the list again.".to_string());
        };
        if view.format.as_deref() != Some(format) {
            return Err(format!(
                "“{}” can't go into {} library.",
                view.name,
                if format == "video" { "a Video" } else { "an Audio" }
            ));
        }
        if !chosen.iter().any(|c| c.id == view.id) {
            chosen.push(view.clone());
        }
    }
    Ok(chosen)
}

/// Record which server libraries feed a library, replacing what was there.
pub async fn attach_views(
    pool: &SqlitePool,
    library_id: &str,
    server_id: &str,
    views: &[ServerView],
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM library_server_view WHERE library_id = ?")
        .bind(library_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    for (i, view) in views.iter().enumerate() {
        sqlx::query(
            "INSERT INTO library_server_view (library_id, server_id, view_id, name, kind, sort_order)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(library_id)
        .bind(server_id)
        .bind(&view.id)
        .bind(&view.name)
        .bind(&view.kind)
        .bind(i as i64)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }
    // Recorded here, not left to the create dialog's follow-up write: a
    // first sync that is stopped and resumed never reaches that write, and
    // an absent row reads as "on" — which would queue this library for
    // matching it has no part in.
    sqlx::query("INSERT OR REPLACE INTO library_setting (library_id, key, value) VALUES (?, 'online_metadata', 'off')")
        .bind(library_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}

/// The kind of a saved server ("jellyfin" | "subsonic").
pub async fn server_kind(pool: &SqlitePool, server_id: &str) -> Result<String, String> {
    Ok(load_server(pool, server_id).await?.kind)
}

/// Which server a library comes from and which of its libraries feed it —
/// what "Manage server libraries…" opens on.
#[derive(Serialize)]
pub struct LibrarySource {
    pub server_id: String,
    pub server_name: String,
    pub view_ids: Vec<String>,
}

#[tauri::command]
pub async fn library_server_views(state: tauri::State<'_, AppState>, library_id: String) -> Result<LibrarySource, String> {
    let pool = &state.app_db;
    let (server_id, _) = library_server(pool, &library_id).await?;
    let server = load_server(pool, &server_id).await?;
    let view_ids: Vec<String> =
        sqlx::query_scalar("SELECT view_id FROM library_server_view WHERE library_id = ? ORDER BY sort_order")
            .bind(&library_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    Ok(LibrarySource { server_id, server_name: server.name, view_ids })
}

/// Change which server libraries feed a library. Nothing in the library
/// changes until its next refresh, which the caller starts.
#[tauri::command]
pub async fn set_library_server_views(
    state: tauri::State<'_, AppState>,
    library_id: String,
    view_ids: Vec<String>,
) -> Result<(), String> {
    let pool = &state.app_db;
    crate::music_mb::ensure_not_matching(pool, &library_id).await?;
    if crate::commands::is_scanning(&library_id) {
        return Err("This library is being read from its server right now. Try again when that finishes.".to_string());
    }
    let (server_id, video) = library_server(pool, &library_id).await?;
    let views = checked_views(pool, &server_id, if video { "video" } else { "music" }, &view_ids).await?;
    attach_views(pool, &library_id, &server_id, &views).await
}

/// The server libraries feeding a library, as (id, name, kind).
pub(crate) async fn selected_views(pool: &SqlitePool, library_id: &str) -> Result<Vec<(String, String, String)>, String> {
    sqlx::query_as("SELECT view_id, name, kind FROM library_server_view WHERE library_id = ? ORDER BY sort_order")
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------

/// Stream addresses handed to a player, back to the locator they came
/// from — a player reports what it has loaded by address.
static PLAYING: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// What a player should open for a queue path: a locator becomes its
/// item's stream address; a file path is already playable.
pub async fn playable(pool: &SqlitePool, path: &str) -> Result<String, String> {
    let Some((library_id, item_id)) = parse_locator(path) else {
        return Ok(path.to_string());
    };
    let (server, video) = client_for(pool, &library_id).await?;
    let url = server.stream_url(&item_id, video);
    remember_playing(&url, path);
    Ok(url)
}

/// Note that `url` is what a player was handed for the queue path `path`,
/// so `queue_path` can turn it back. A converted video stream's address
/// (quality.rs) is noted the same way as an original's.
pub(crate) fn remember_playing(url: &str, path: &str) {
    let mut playing = PLAYING.lock().unwrap_or_else(|e| e.into_inner());
    if playing.len() > 4096 {
        playing.clear();
    }
    playing.insert(url.to_string(), path.to_string());
}

/// The queue path for something a player says it has loaded: a stream
/// address goes back to its locator; anything else is already a queue path.
pub fn queue_path(loaded: String) -> String {
    PLAYING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&loaded)
        .cloned()
        .unwrap_or(loaded)
}

/// What may be SHOWN for something a player has loaded: a stream address
/// carries its sign-in in the query, so only the part before it is.
pub fn shown_name(loaded: String) -> String {
    if loaded.starts_with("http://") || loaded.starts_with("https://") {
        loaded.split('?').next().unwrap_or("").to_string()
    } else {
        loaded
    }
}

// ---------------------------------------------------------------------------
// Sync
// ---------------------------------------------------------------------------

/// A filesystem-safe stand-in for a server id (they are opaque text: hex on
/// one server, "al-12" on another, a path on a third). Ids that survive
/// unchanged stay readable; anything else gets a hash tail so two ids can
/// never collapse into one name.
pub(crate) fn safe_name(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(80)
        .collect();
    if cleaned == id {
        cleaned
    } else {
        format!("{cleaned}-{:08x}", xxhash_rust::xxh3::xxh3_64(id.as_bytes()) as u32)
    }
}

/// The codec name the rest of the app uses (see CodecBadge), from a file
/// extension. An .m4a says only "MP4 container" — a Subsonic server
/// doesn't tell AAC from ALAC — so it stays "mp4".
fn codec_of(suffix: &str) -> String {
    let s = suffix.trim().trim_start_matches('.').to_ascii_lowercase();
    match s.as_str() {
        "mp3" => "mpeg",
        "m4a" | "m4b" | "mp4" => "mp4",
        "ogg" | "oga" => "vorbis",
        "aif" | "aiff" => "aiff",
        "wv" => "wavpack",
        "spx" => "speex",
        other => other,
    }
    .to_string()
}

/// The same, from the codec a Jellyfin server read out of the file itself.
fn codec_of_stream(codec: &str) -> String {
    let s = codec.trim().to_ascii_lowercase();
    match s.as_str() {
        "mp3" => "mpeg",
        "musepack" | "mpc7" | "mpc8" => "mpc",
        other if other.starts_with("pcm_") => "wav",
        other => other,
    }
    .to_string()
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn push_name(out: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty() && !out.iter().any(|o| crate::music::same_name(o, name)) {
        out.push(name.to_string());
    }
}

fn names_of(list: &[subsonic::NamedRef]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in list {
        push_name(&mut out, &n.name);
    }
    out
}

/// Finish a track built from a server's record: its change stamp and its
/// tag tier.
fn seal(t: &mut ScannedTrack) {
    // The unchanged-track gate compares a (size, mtime) stamp. A server
    // gives no modification time, so the stamp's second half is a digest
    // of everything stored from this song: a re-sync rewrites exactly the
    // tracks whose record changed.
    let record = format!(
        "{:?}",
        (
            (&t.title, &t.artist, &t.album_artist, &t.album, &t.track_number, &t.disc_number),
            (&t.date, &t.genres, &t.duration_secs, &t.codec, &t.bitrate_kbps, &t.sample_rate_hz),
            (&t.disc_subtitle, &t.mb_recording_id, &t.mb_release_id, &t.mb_release_group_id, &t.flag_compilation),
            (&t.credits, &t.album_artist_credits),
        )
    );
    t.content_mtime = Some(xxhash_rust::xxh3::xxh3_64(record.as_bytes()) as i64);
    // What the server said, as the tag tier — the layer every edit surface
    // reads, here as it is for a file's tags.
    t.tag_tier = crate::tag_fields::snapshot(t);
}

/// One album as the scanner's build half takes it: one album, one release,
/// its tracks in the order given. The folder name is a single path
/// component, so no "artist folder" is ever inferred from it.
fn one_release_album(cache_base: &Path, folder_rel: String, key: String, tracks: Vec<ScannedTrack>) -> ScannedAlbum {
    let folder_abs = cache_base.join(&folder_rel);
    ScannedAlbum {
        folder_rel: folder_rel.clone(),
        folder_abs: folder_abs.clone(),
        releases: vec![ScannedRelease {
            label: None,
            folder_rel,
            folder_abs,
            tracks,
            cue_pre_emphasis: false,
        }],
        default_release: 0,
        key,
        cover_files: Some(Vec::new()),
    }
}

/// Where an album's cover comes from on its server.
#[derive(Debug, Clone, PartialEq)]
enum Cover {
    /// A Subsonic cover id.
    Subsonic(String),
    /// A Jellyfin item's own picture and its tag (which changes with it).
    Jellyfin { item: String, tag: String },
}

impl Cover {
    /// The cache file's name without its extension. New art on the server
    /// is a new name, so the old file is dropped by the cover sync.
    fn stem(&self) -> String {
        match self {
            Cover::Subsonic(id) => safe_name(id),
            Cover::Jellyfin { item, tag } => safe_name(&format!("{item}-{tag}")),
        }
    }
}

async fn fetch_cover(server: &Server, cover: &Cover) -> Option<Vec<u8>> {
    match (server, cover) {
        (Server::Subsonic(c), Cover::Subsonic(id)) => c.cover_art(id, COVER_SIZE).await,
        (Server::Jellyfin(c), Cover::Jellyfin { item, .. }) => c.image(item, "Primary", COVER_SIZE).await,
        _ => None,
    }
}

/// What the server said about one track beyond what the track row holds.
struct RemoteTrack {
    locator: String,
    remote_id: String,
    album_id: Option<String>,
    path: Option<String>,
    /// The signed-in account has it hearted on the server.
    hearted: bool,
    /// The account's plays of it, as the server counts them.
    plays: crate::play_sync::Heard,
}

/// A server's music as the build half takes it.
#[derive(Default)]
struct Catalogue {
    albums: Vec<(ScannedAlbum, Option<Cover>)>,
    /// Songs the server files under no album at all.
    loose: Vec<ScannedTrack>,
    tracks: Vec<RemoteTrack>,
    /// An album made of several of the server's albums (link_releases):
    /// the covers of its OTHER releases, by the album's key. Each is cached
    /// under its release's folder name as a prefix, which is how a release
    /// finds its own art (music.rs, release_covers).
    more_covers: HashMap<String, Vec<(String, Cover)>>,
}

/// Fold the server's albums that the plugin holds as releases of one album
/// (a release group) into ONE album with a release each — the shape a
/// combine of separate releases has in a library of files, so every page
/// shows it the same way. Returns (the server's album id, its group's id)
/// for every album folded.
///
/// The earliest release is the one the album shows first and whose row the
/// album keeps (its key stays that album's, so the build half claims that
/// row; the others' rows empty out and are swept). A group with fewer than
/// two of its albums in this library changes nothing here.
fn link_releases(catalogue: &mut Catalogue, groups: &[jellyfin::ReleaseGroup]) -> Vec<(String, String)> {
    let mut linked: Vec<(String, String)> = Vec::new();
    if groups.is_empty() {
        return linked;
    }
    let server_id = |album: &ScannedAlbum| album.key.strip_prefix("srv:").map(id_key);
    let mut slots: Vec<Option<(ScannedAlbum, Option<Cover>)>> =
        std::mem::take(&mut catalogue.albums).into_iter().map(Some).collect();
    let slot_of: HashMap<String, usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, slot)| slot.as_ref().and_then(|(album, _)| server_id(album)).map(|id| (id, i)))
        .collect();
    for group in groups {
        let mut members: Vec<usize> = group
            .albums
            .iter()
            .filter(|a| !a.missing)
            .filter_map(|a| slot_of.get(&id_key(&a.item_id)).copied())
            .filter(|i| slots[*i].is_some())
            .collect();
        members.sort_unstable();
        members.dedup();
        if members.len() < 2 {
            continue;
        }
        let mut parts: Vec<(ScannedAlbum, Option<Cover>)> = members.iter().filter_map(|i| slots[*i].take()).collect();
        // Earliest first; a release with no date after the dated ones.
        parts.sort_by_cached_key(|(album, _)| {
            let date = crate::music::album_release_date(album);
            (date.is_none(), date, crate::music::album_title_of(album).to_lowercase(), album.key.clone())
        });
        for (album, _) in &parts {
            if let Some(id) = server_id(album) {
                linked.push((id, group.id.clone()));
            }
        }
        let mut parts = parts.into_iter();
        let Some((mut album, cover)) = parts.next() else { continue };
        let mut more: Vec<(String, Cover)> = Vec::new();
        for (n, (part, part_cover)) in parts.enumerate() {
            if let Some(c) = part_cover {
                more.push((part.folder_rel.clone(), c));
            }
            for mut release in part.releases {
                // The first release is "1" by convention and stores no label.
                release.label = Some((n + 2).to_string());
                album.releases.push(release);
            }
        }
        album.default_release = 0;
        if !more.is_empty() {
            catalogue.more_covers.insert(album.key.clone(), more);
        }
        slots[members[0]] = Some((album, cover));
    }
    catalogue.albums = slots.into_iter().flatten().collect();
    catalogue
        .albums
        .sort_by(|(a, _), (b, _)| (crate::music::album_title_of(a).to_lowercase(), &a.key).cmp(&(crate::music::album_title_of(b).to_lowercase(), &b.key)));
    linked
}

// ---------------------------------------------------------------------------
// The waverunner plugin (Jellyfin) and its release groups
// ---------------------------------------------------------------------------
//
// A Jellyfin server may run the waverunner plugin, which holds what the
// server itself has no place for. Its first part: RELEASE GROUPS — albums
// the server keeps apart that are releases of one album. They live in the
// plugin, so no other app of the server can break them and every waverunner
// signed in to the server sees the same; here they are only mirrored
// (`server_release_group`), for the pages to read without asking.

/// What a library's server offers through the plugin, as last heard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct PluginState {
    /// The server has the plugin, with release groups in a form this app
    /// speaks.
    pub release_groups: bool,
    /// The signed-in account may change what the plugin holds (it is an
    /// administrator).
    pub can_edit: bool,
}

impl PluginState {
    fn of(info: Option<&jellyfin::PluginInfo>) -> PluginState {
        match info {
            Some(p) => PluginState {
                release_groups: p.offers(jellyfin::PLUGIN_RELEASE_GROUPS),
                can_edit: p.can_edit,
            },
            None => PluginState::default(),
        }
    }
}

/// Ask a library's server about the plugin and remember the answer (no
/// plugin there = nothing remembered).
async fn refresh_plugin(
    pool: &SqlitePool,
    library_id: &str,
    client: &jellyfin::Client,
) -> Result<Option<jellyfin::PluginInfo>, String> {
    let (server_id, _) = library_server(pool, library_id).await?;
    refresh_server_plugin(pool, &server_id, client).await
}

/// Ask a saved server about the plugin and remember the answer (no plugin
/// there = nothing remembered).
async fn refresh_server_plugin(
    pool: &SqlitePool,
    server_id: &str,
    client: &jellyfin::Client,
) -> Result<Option<jellyfin::PluginInfo>, String> {
    let info = client.plugin_info().await?;
    match &info {
        Some(p) => {
            let features = serde_json::to_string(&p.features).map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO server_plugin (server_id, version, api_version, features, can_edit, checked_at)
                 VALUES (?, ?, ?, ?, ?, datetime('now'))
                 ON CONFLICT(server_id) DO UPDATE SET
                   version = excluded.version, api_version = excluded.api_version,
                   features = excluded.features, can_edit = excluded.can_edit,
                   checked_at = excluded.checked_at",
            )
            .bind(server_id)
            .bind(&p.version)
            .bind(p.api_version)
            .bind(&features)
            .bind(p.can_edit)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        }
        None => {
            sqlx::query("DELETE FROM server_plugin WHERE server_id = ?")
                .bind(server_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(info)
}

/// What the library's server offers through the plugin, from what was last
/// heard — the server isn't asked. A library of files, a Subsonic library
/// and a server never asked all read as "nothing".
pub(crate) async fn plugin_state(pool: &SqlitePool, library_id: &str) -> PluginState {
    let row: Option<(String, i64, String, bool)> = sqlx::query_as(
        "SELECT p.version, p.api_version, p.features, p.can_edit FROM server_plugin p
         WHERE p.server_id = (SELECT v.server_id FROM library_server_view v WHERE v.library_id = ? LIMIT 1)",
    )
    .bind(library_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let info = row.map(|(version, api_version, features, can_edit)| jellyfin::PluginInfo {
        version,
        api_version,
        features: serde_json::from_str(&features).unwrap_or_default(),
        can_edit,
    });
    PluginState::of(info.as_ref())
}

/// Replace the library's mirror of the plugin's release groups: (the
/// server's album id, its group's id) for every album built as a release
/// of a larger one.
async fn save_release_groups(pool: &SqlitePool, library_id: &str, linked: &[(String, String)]) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM server_release_group WHERE library_id = ?")
        .bind(library_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    for (album, group) in linked {
        sqlx::query(
            "INSERT OR REPLACE INTO server_release_group (library_id, remote_album_id, group_id) VALUES (?, ?, ?)",
        )
        .bind(library_id)
        .bind(id_key(album))
        .bind(group)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())
}

/// The server's album ids behind each album here (an album built from a
/// release group has several), in the form `id_key` gives.
async fn server_albums_of(pool: &SqlitePool, library_id: &str) -> Result<HashMap<i64, Vec<String>>, String> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT DISTINCT me.parent_id, lower(replace(rt.remote_album_id, '-', ''))
         FROM remote_track rt
         JOIN media_entry me ON me.id = rt.track_id
         WHERE me.library_id = ? AND me.parent_id IS NOT NULL
           AND rt.remote_album_id IS NOT NULL AND rt.remote_album_id <> ''
         ORDER BY 1, 2",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut out: HashMap<i64, Vec<String>> = HashMap::new();
    for (album_id, remote) in rows {
        out.entry(album_id).or_default().push(remote);
    }
    Ok(out)
}

/// The release groups each album here is in, by album id — only albums in
/// one at all. Empty for a library with nothing linked (every library of
/// files).
pub(crate) async fn album_groups(pool: &SqlitePool, library_id: &str) -> Result<HashMap<i64, HashSet<String>>, String> {
    let mirror: Vec<(String, String)> =
        sqlx::query_as("SELECT remote_album_id, group_id FROM server_release_group WHERE library_id = ?")
            .bind(library_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    if mirror.is_empty() {
        return Ok(HashMap::new());
    }
    let group_of: HashMap<String, String> = mirror.into_iter().collect();
    let mut out: HashMap<i64, HashSet<String>> = HashMap::new();
    for (album_id, remotes) in server_albums_of(pool, library_id).await? {
        for remote in remotes {
            if let Some(group) = group_of.get(&remote) {
                out.entry(album_id).or_default().insert(group.clone());
            }
        }
    }
    Ok(out)
}

/// The Jellyfin client of a library whose server holds release groups this
/// account may change — or why not, in words for the person.
async fn release_group_editor(pool: &SqlitePool, library_id: &str) -> Result<Arc<Server>, String> {
    if crate::commands::is_scanning(library_id) {
        return Err("This library is being read from its server right now. Try again when that finishes.".to_string());
    }
    let (server, video) = client_for(pool, library_id).await?;
    if video || !matches!(&*server, Server::Jellyfin(_)) {
        return Err("Releases can only be linked in a music library from a Jellyfin server.".to_string());
    }
    let state = plugin_state(pool, library_id).await;
    if !state.release_groups {
        return Err(format!(
            "{} doesn't have the waverunner plugin, which is where linked releases are kept.",
            server.host()
        ));
    }
    if !state.can_edit {
        return Err("Only an administrator of the server can link or separate releases.".to_string());
    }
    Ok(server)
}

/// The plugin on a server, as the Servers dialog shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PluginSeen {
    pub version: String,
    /// Can this app work with it? "ok"; "newer" = the plugin speaks a later
    /// form than this app knows (the app wants updating); "older" = an
    /// earlier one (the plugin does).
    pub fit: &'static str,
}

impl PluginSeen {
    fn of(info: &jellyfin::PluginInfo) -> PluginSeen {
        let fit = match info.api_version.cmp(&jellyfin::PLUGIN_API_VERSION) {
            std::cmp::Ordering::Equal => "ok",
            std::cmp::Ordering::Greater => "newer",
            std::cmp::Ordering::Less => "older",
        };
        PluginSeen { version: info.version.clone(), fit }
    }
}

/// Ask a saved server, now, whether it has the plugin — for the Servers
/// dialog, which says so on the server's row. The answer is remembered, so
/// the server's libraries go by it without waiting for their next refresh.
/// None = no plugin there (or not a Jellyfin server, which can't have it).
#[tauri::command]
pub async fn server_plugin_ask(state: tauri::State<'_, AppState>, server_id: String) -> Result<Option<PluginSeen>, String> {
    let pool = &state.app_db;
    let server = server_client(pool, &server_id).await?;
    let Server::Jellyfin(client) = &*server else {
        return Ok(None);
    };
    let info = refresh_server_plugin(pool, &server_id, client).await?;
    Ok(info.as_ref().map(PluginSeen::of))
}

/// What the library's server offers through the plugin, as last heard.
#[tauri::command]
pub async fn server_plugin_state(state: tauri::State<'_, AppState>, library_id: String) -> Result<PluginState, String> {
    Ok(plugin_state(&state.app_db, &library_id).await)
}

/// Ask the library's server about the plugin now (it may have been
/// installed, updated or removed since the last refresh) and say what it
/// offers. A library with no Jellyfin server behind it offers nothing.
#[tauri::command]
pub async fn server_plugin_check(state: tauri::State<'_, AppState>, library_id: String) -> Result<PluginState, String> {
    let pool = &state.app_db;
    if !is_remote(pool, &library_id).await {
        return Ok(PluginState::default());
    }
    let (server, _) = client_for(pool, &library_id).await?;
    let Server::Jellyfin(client) = &*server else {
        return Ok(PluginState::default());
    };
    let info = refresh_plugin(pool, &library_id, client).await?;
    Ok(PluginState::of(info.as_ref()))
}

/// Link albums of a Jellyfin library as releases of ONE album, in the
/// server's plugin. The library shows them as one album after its next
/// refresh from the server; until then they stand apart here, and are no
/// longer suggested.
#[tauri::command]
pub async fn server_link_releases(
    state: tauri::State<'_, AppState>,
    library_id: String,
    album_ids: Vec<i64>,
) -> Result<(), String> {
    link_on_server(&state.app_db, &library_id, &album_ids).await
}

/// The command's body.
async fn link_on_server(pool: &SqlitePool, library_id: &str, album_ids: &[i64]) -> Result<(), String> {
    let server = release_group_editor(pool, library_id).await?;
    let Server::Jellyfin(client) = &*server else { unreachable!("release_group_editor checked") };
    let behind = server_albums_of(pool, library_id).await?;
    let mut remote: Vec<String> = Vec::new();
    for id in album_ids {
        match behind.get(id) {
            Some(ids) => remote.extend(ids.iter().cloned()),
            None => {
                return Err(
                    "One of these albums isn't on the server any more. Refresh the library from the server and try again."
                        .to_string(),
                )
            }
        }
    }
    remote.sort();
    remote.dedup();
    if remote.len() < 2 {
        return Err("Linking needs two albums or more.".to_string());
    }
    let group = client.link_release_group(&remote).await?;
    // The mirror, so the suggestion goes now and not at the next refresh.
    // Linking folds every group these albums were in into this one, so its
    // members are all the rows there are to write.
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    for album in group.albums.iter().filter(|a| !a.missing) {
        sqlx::query(
            "INSERT OR REPLACE INTO server_release_group (library_id, remote_album_id, group_id) VALUES (?, ?, ?)",
        )
        .bind(library_id)
        .bind(id_key(&album.item_id))
        .bind(&group.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    crate::music_shape::refresh_hints(pool, library_id).await?;
    Ok(())
}

/// Take apart an album built from linked releases: its release group ends
/// in the server's plugin, and the server's albums stand alone again here
/// after the library's next refresh from the server.
#[tauri::command]
pub async fn server_unlink_releases(
    state: tauri::State<'_, AppState>,
    library_id: String,
    album_id: i64,
) -> Result<(), String> {
    unlink_on_server(&state.app_db, &library_id, album_id).await
}

/// The command's body.
async fn unlink_on_server(pool: &SqlitePool, library_id: &str, album_id: i64) -> Result<(), String> {
    let server = release_group_editor(pool, library_id).await?;
    let Server::Jellyfin(client) = &*server else { unreachable!("release_group_editor checked") };
    let behind = server_albums_of(pool, library_id).await?.remove(&album_id).unwrap_or_default();
    // The server's word on which groups hold them — the mirror may be a
    // refresh behind.
    let groups = client.release_groups().await?;
    for group in groups.iter().filter(|g| g.albums.iter().any(|a| behind.contains(&id_key(&a.item_id)))) {
        client.dissolve_release_group(&group.id).await?;
        sqlx::query("DELETE FROM server_release_group WHERE library_id = ? AND group_id = ?")
            .bind(library_id)
            .bind(&group.id)
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One Subsonic album as the build half takes it. None = no songs.
fn subsonic_album(library_id: &str, cache_base: &Path, album: &subsonic::Album, seen: &mut HashSet<String>) -> Option<ScannedAlbum> {
    // Whose album: the server's own list when it sends one, else its
    // display name, else the first song's artist.
    let mut album_artists = names_of(&album.artists);
    if album_artists.is_empty() {
        if let Some(name) = non_empty(&album.display_artist).or_else(|| non_empty(&album.artist)) {
            album_artists.push(name);
        }
    }
    if album_artists.is_empty() {
        if let Some(name) = album.song.iter().find_map(|s| non_empty(&s.artist)) {
            album_artists.push(name);
        }
    }
    let album_artist = album_artists.first().cloned().unwrap_or_default();
    let album_date = album
        .original_release_date
        .as_ref()
        .and_then(|d| d.to_text())
        .or_else(|| album.release_date.as_ref().and_then(|d| d.to_text()))
        .or_else(|| album.year.filter(|y| *y > 0).map(|y| format!("{y:04}")));
    let album_genres: Vec<String> = {
        let mut g: Vec<String> = album.genres.iter().map(|g| g.name.trim().to_string()).filter(|g| !g.is_empty()).collect();
        if g.is_empty() {
            g.extend(non_empty(&album.genre));
        }
        g
    };
    let disc_titles: HashMap<i64, String> = album
        .disc_titles
        .iter()
        .filter_map(|d| Some((d.disc?, d.title.trim().to_string())))
        .filter(|(_, t)| !t.is_empty())
        .collect();
    let mb_release_id = non_empty(&album.music_brainz_id);

    let mut tracks: Vec<ScannedTrack> = Vec::new();
    for song in &album.song {
        if song.id.is_empty() || !seen.insert(song.id.clone()) {
            continue;
        }
        let title = song.title.trim().to_string();
        let display_artist = non_empty(&song.display_artist)
            .or_else(|| non_empty(&song.artist))
            .unwrap_or_else(|| album_artist.clone());
        // The server's own artist list is the credit list; the display
        // string is parsed (features and all) only when there is none.
        let listed = names_of(&song.artists);
        let credits = match listed.split_first() {
            Some((first, rest)) => crate::music::parse_credits(first, rest, &title),
            None => crate::music::parse_credits(&display_artist, &[], &title),
        };
        let mut genres: Vec<String> = song.genres.iter().map(|g| g.name.trim().to_string()).filter(|g| !g.is_empty()).collect();
        if genres.is_empty() {
            genres.extend(non_empty(&song.genre));
        }
        if genres.is_empty() {
            genres = album_genres.clone();
        }
        let disc_number = song.disc_number.filter(|d| *d > 0).unwrap_or(1);
        let mut t = ScannedTrack {
            rel: locator(library_id, &song.id),
            abs: PathBuf::new(),
            title,
            artist: Some(display_artist),
            album_artist: album_artist.clone(),
            album: album.name.trim().to_string(),
            track_number: song.track.filter(|n| *n > 0),
            disc_number,
            date: album_date.clone().or_else(|| song.year.filter(|y| *y > 0).map(|y| format!("{y:04}"))),
            genres,
            duration_secs: song.duration.unwrap_or(0).max(0),
            codec: codec_of(song.suffix.as_deref().unwrap_or("")),
            bitrate_kbps: song.bit_rate.filter(|b| *b > 0),
            sample_rate_hz: song.sampling_rate.filter(|r| *r > 0),
            disc_subtitle: disc_titles.get(&disc_number).cloned(),
            mb_recording_id: non_empty(&song.music_brainz_id),
            mb_release_id: mb_release_id.clone(),
            flag_compilation: album.is_compilation == Some(true),
            credits,
            album_artist_credits: if album_artists.len() >= 2 { album_artists.clone() } else { Vec::new() },
            content_size: Some(song.size.unwrap_or(0)),
            ..Default::default()
        };
        seal(&mut t);
        tracks.push(t);
    }
    if tracks.is_empty() {
        return None;
    }
    Some(one_release_album(
        cache_base,
        format!("srv-{}", safe_name(&album.id)),
        format!("srv:{}", album.id),
        tracks,
    ))
}

/// A Subsonic server's albums (already fetched with their songs) as a
/// catalogue.
fn subsonic_catalogue(library_id: &str, cache_base: &Path, fetched: &[subsonic::Album]) -> Catalogue {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Catalogue::default();
    for album in fetched {
        let Some(scanned) = subsonic_album(library_id, cache_base, album, &mut seen) else { continue };
        out.albums.push((scanned, album.cover_art.clone().map(Cover::Subsonic)));
        for song in &album.song {
            if song.id.is_empty() {
                continue;
            }
            out.tracks.push(RemoteTrack {
                locator: locator(library_id, &song.id),
                remote_id: song.id.clone(),
                album_id: Some(album.id.clone()),
                path: non_empty(&song.path),
                hearted: song.starred.is_some(),
                plays: crate::play_sync::Heard::subsonic(song),
            });
        }
    }
    out
}

/// One Jellyfin song as a scanned track. `album` is the album it is filed
/// under on the server (None = no album), with that album's own title and
/// artists already worked out.
fn jellyfin_track(
    library_id: &str,
    song: &jellyfin::Item,
    album: Option<&jellyfin::Item>,
    album_title: &str,
    album_artists: &[String],
) -> ScannedTrack {
    let title = non_empty(&song.name).unwrap_or_default();
    let mut artists: Vec<String> = Vec::new();
    for a in &song.artists {
        push_name(&mut artists, a);
    }
    let album_artist = album_artists
        .first()
        .cloned()
        .or_else(|| non_empty(&song.album_artist))
        .or_else(|| artists.first().cloned())
        .unwrap_or_default();
    // The server has already split the artist tag into names; they are the
    // credit list, and their joined form is all there is to show.
    let display_artist = if artists.is_empty() { album_artist.clone() } else { artists.join(", ") };
    let credits = match artists.split_first() {
        Some((first, rest)) => crate::music::parse_credits(first, rest, &title),
        None => crate::music::parse_credits(&display_artist, &[], &title),
    };
    let genres = if song.genres.is_empty() {
        album.map(|a| a.genres.clone()).unwrap_or_default()
    } else {
        song.genres.clone()
    };
    let source = song.media_sources.first();
    let stream = source.and_then(|s| s.media_streams.iter().find(|m| m.kind.as_deref() == Some("Audio")));
    let codec = match stream.and_then(|s| non_empty(&s.codec)) {
        Some(c) => codec_of_stream(&c),
        None => codec_of(source.and_then(|s| s.container.as_deref()).unwrap_or("")),
    };
    let bits = stream.and_then(|s| s.bit_rate).or_else(|| source.and_then(|s| s.bitrate));
    let mut t = ScannedTrack {
        rel: locator(library_id, &song.id),
        abs: PathBuf::new(),
        title,
        artist: Some(display_artist),
        album_artist,
        album: album_title.to_string(),
        track_number: song.index_number.filter(|n| *n > 0),
        disc_number: song.parent_index_number.filter(|d| *d > 0).unwrap_or(1),
        date: album.and_then(|a| a.date()).or_else(|| song.date()),
        genres: genres.iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect(),
        duration_secs: song.seconds(),
        codec,
        bitrate_kbps: bits.filter(|b| *b > 0).map(|b| (b + 500) / 1000),
        sample_rate_hz: stream.and_then(|s| s.sample_rate).filter(|r| *r > 0),
        mb_recording_id: song.provider("MusicBrainzRecording"),
        mb_release_id: album
            .and_then(|a| a.provider("MusicBrainzAlbum"))
            .or_else(|| song.provider("MusicBrainzAlbum")),
        mb_release_group_id: album
            .and_then(|a| a.provider("MusicBrainzReleaseGroup"))
            .or_else(|| song.provider("MusicBrainzReleaseGroup")),
        credits,
        album_artist_credits: if album_artists.len() >= 2 { album_artists.to_vec() } else { Vec::new() },
        content_size: Some(source.and_then(|s| s.size).unwrap_or(0)),
        ..Default::default()
    };
    seal(&mut t);
    t
}

/// A Jellyfin server's albums and songs as a catalogue. Songs are filed
/// the way the server files them: under the album it puts them in; else
/// under their own album tag; else as loose tracks.
fn jellyfin_catalogue(
    library_id: &str,
    cache_base: &Path,
    albums: &[jellyfin::Item],
    songs: &[jellyfin::Item],
) -> Catalogue {
    let album_by_id: HashMap<&str, &jellyfin::Item> = albums.iter().map(|a| (a.id.as_str(), a)).collect();
    let mut out = Catalogue::default();
    let mut seen: HashSet<&str> = HashSet::new();
    // Group key → its songs, in first-seen order.
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<&jellyfin::Item>> = HashMap::new();
    for song in songs {
        if song.id.is_empty() || !seen.insert(song.id.as_str()) {
            continue;
        }
        out.tracks.push(RemoteTrack {
            locator: locator(library_id, &song.id),
            remote_id: song.id.clone(),
            album_id: non_empty(&song.album_id),
            path: non_empty(&song.path),
            hearted: song.is_favourite(),
            plays: crate::play_sync::Heard::jellyfin(song.user_data.as_ref()),
        });
        let key = match (non_empty(&song.album_id), non_empty(&song.album)) {
            (Some(id), _) => format!("id:{id}"),
            (None, Some(tag)) => {
                let artist = non_empty(&song.album_artist)
                    .or_else(|| song.artists.first().cloned())
                    .unwrap_or_default();
                format!("tag:{}\u{1f}{}", artist.to_lowercase(), tag.to_lowercase())
            }
            (None, None) => {
                out.loose.push(jellyfin_track(library_id, song, None, "", &[]));
                continue;
            }
        };
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(song);
    }

    for key in order {
        let mut members = groups.remove(&key).unwrap_or_default();
        members.sort_by(|a, b| {
            let pos = |s: &jellyfin::Item| {
                (
                    s.parent_index_number.unwrap_or(1),
                    s.index_number.is_none(),
                    s.index_number.unwrap_or(0),
                    s.name.clone().unwrap_or_default().to_lowercase(),
                )
            };
            pos(a).cmp(&pos(b))
        });
        let first = members[0];
        let album = key.strip_prefix("id:").and_then(|id| album_by_id.get(id).copied());
        let album_title = album
            .and_then(|a| non_empty(&a.name))
            .or_else(|| non_empty(&first.album))
            .unwrap_or_default();
        // Whose album: the album's own artist list, else its display name,
        // else what its first song says.
        let mut album_artists: Vec<String> = Vec::new();
        for a in album.map(|a| a.album_artists.as_slice()).unwrap_or(&[]) {
            push_name(&mut album_artists, a.name.as_deref().unwrap_or(""));
        }
        if album_artists.is_empty() {
            if let Some(name) = album.and_then(|a| non_empty(&a.album_artist)) {
                album_artists.push(name);
            }
        }
        if album_artists.is_empty() {
            for a in &first.album_artists {
                push_name(&mut album_artists, a.name.as_deref().unwrap_or(""));
            }
        }
        if album_artists.is_empty() {
            if let Some(name) = non_empty(&first.album_artist).or_else(|| first.artists.first().cloned()) {
                push_name(&mut album_artists, &name);
            }
        }
        let tracks: Vec<ScannedTrack> = members
            .iter()
            .map(|song| jellyfin_track(library_id, song, album, &album_title, &album_artists))
            .collect();
        // The album's own picture; without one, its first song's (the art
        // inside the file, as the server shows it).
        let cover = match album.and_then(|a| a.image_tag("Primary").map(|tag| (a.id.clone(), tag))) {
            Some((item, tag)) => Some(Cover::Jellyfin { item, tag }),
            None => members
                .iter()
                .find_map(|s| s.image_tag("Primary").map(|tag| Cover::Jellyfin { item: s.id.clone(), tag })),
        };
        let (folder_rel, album_key) = match key.strip_prefix("id:") {
            Some(id) => (format!("srv-{}", safe_name(id)), format!("srv:{id}")),
            None => {
                let digest = xxhash_rust::xxh3::xxh3_64(key.as_bytes());
                (format!("srv-t-{digest:016x}"), format!("srv:{key}"))
            }
        };
        out.albums.push((one_release_album(cache_base, folder_rel, album_key, tracks), cover));
    }
    // A stable order whatever order the server answered in.
    out.albums
        .sort_by(|(a, _), (b, _)| (crate::music::album_title_of(a).to_lowercase(), &a.key).cmp(&(crate::music::album_title_of(b).to_lowercase(), &b.key)));
    out
}

/// A music catalogue as a SOUNDS library takes it
/// (commands::library_is_sounds): no albums and no artists. Every song is a
/// sound in the library's one pool, carrying its OWN genres — its
/// categories — and not the ones its album lent it (`own_genres`, by
/// locator: what the server said of the song itself).
fn sounds_catalogue(catalogue: Catalogue, own_genres: &HashMap<String, Vec<String>>) -> Catalogue {
    let Catalogue { albums, loose, tracks, more_covers: _ } = catalogue;
    let mut pool: Vec<ScannedTrack> = albums
        .into_iter()
        .flat_map(|(album, _)| album.releases.into_iter().flat_map(|r| r.tracks))
        .chain(loose)
        .collect();
    for t in &mut pool {
        t.sound = true;
        t.album = String::new();
        t.album_artist = String::new();
        t.album_artist_credits.clear();
        t.track_number = None;
        t.disc_number = 1;
        t.disc_subtitle = None;
        t.mb_release_id = None;
        t.mb_release_group_id = None;
        t.flag_compilation = false;
        t.genres = own_genres.get(&t.rel).cloned().unwrap_or_default();
    }
    crate::music::drop_sound_creators(&mut pool);
    for t in &mut pool {
        seal(t);
    }
    // A stable order whatever order the server answered in.
    pool.sort_by(|a, b| (a.title.to_lowercase(), &a.rel).cmp(&(b.title.to_lowercase(), &b.rel)));
    Catalogue { albums: Vec::new(), loose: pool, tracks, more_covers: HashMap::new() }
}

fn clean_genres<'a>(genres: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for g in genres {
        push_name(&mut out, g);
    }
    out
}

/// The cover already fetched for a server cover, if any (the picture's
/// real format decides the extension, so every candidate is tried).
fn cached_cover(dir: &Path, stem: &str) -> Option<(String, PathBuf)> {
    ["jpg", "png", "webp", "gif"].iter().find_map(|ext| {
        let name = format!("{stem}.{ext}");
        let path = dir.join(&name);
        path.is_file().then_some((name, path))
    })
}

pub(crate) fn image_extension(bytes: &[u8]) -> &'static str {
    match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::WebP) => "webp",
        Ok(image::ImageFormat::Gif) => "gif",
        _ => "jpg",
    }
}

/// Copy a server library's catalogue into its tables — the first sync and
/// every refresh. Rows already here are claimed (ids, plays and watch
/// history survive), rewritten where they changed, and what the server no
/// longer has is swept.
///
/// Nothing is swept unless the WHOLE catalogue was read: anything that
/// can't be fetched ends the sync with the library as it was.
///
/// Returns notes for the person (items left out, and why).
pub async fn sync_library(
    app: &tauri::AppHandle,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
) -> Result<Vec<String>, String> {
    let (server, video) = client_for(pool, library_id).await?;
    let views = selected_views(pool, library_id).await?;
    if views.is_empty() {
        return Err("This library has none of its server's libraries chosen. Pick some under “Manage server libraries…”.".to_string());
    }
    if video {
        return match &*server {
            Server::Jellyfin(client) => {
                let mut notes =
                    crate::remote_video::sync(app, pool, library_id, cache_base, cancel, client, &views).await?;
                crate::commands::emit_scan_progress_phased(app, library_id, "Reading playlists", "finish", 0, 0);
                notes.extend(sync_playlists(pool, library_id, &server, true).await);
                Ok(notes)
            }
            Server::Subsonic(_) => Err("A Subsonic server only has music.".to_string()),
        };
    }
    sync_music(&RescanReport::Scan(app), pool, library_id, cache_base, cancel, &server, &views).await
}

/// A music (or sounds) library's sync: read the server's whole catalogue,
/// build it, then the account's playlists. `report`: where progress is
/// shown — the scan view for a real sync.
async fn sync_music(
    report: &RescanReport<'_>,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    server: &Arc<Server>,
    views: &[(String, String, String)],
) -> Result<Vec<String>, String> {
    let emit = |label: &str, phase: &str, done: usize, total: usize| match report {
        RescanReport::Scan(app) => {
            crate::commands::emit_scan_progress_phased(app, library_id, label, phase, done, total)
        }
        RescanReport::Callback(f) => f(label, phase, done, total),
        RescanReport::Silent => {}
    };
    let progress = |label: &str, done: usize, total: usize| emit(label, "fetch", done, total);
    let cancelled = || cancel.load(Ordering::SeqCst);
    progress("", 0, 0);
    let read_from = Instant::now();
    // A Sounds library reads the same songs as sounds (sounds_catalogue).
    let sounds = crate::commands::library_is_sounds(pool, library_id).await?;
    let mut own_genres: HashMap<String, Vec<String>> = HashMap::new();
    // (the server's album id, its release group's id) of every album built
    // as a release of a larger one — see link_releases.
    let mut linked: Vec<(String, String)> = Vec::new();
    let catalogue = match &**server {
        Server::Subsonic(client) => {
            // The album list of each chosen library, then each album's songs.
            let mut listed: Vec<subsonic::Album> = Vec::new();
            let mut listed_ids: HashSet<String> = HashSet::new();
            for (view_id, _, _) in views {
                for album in client.all_albums(Some(view_id), |_| {}).await? {
                    if listed_ids.insert(album.id.clone()) {
                        listed.push(album);
                    }
                }
                if cancelled() {
                    return Err("Sync cancelled".to_string());
                }
            }
            let total = listed.len();
            let mut fetched: Vec<subsonic::Album> = Vec::with_capacity(total);
            {
                let mut jobs = futures::stream::iter(listed.into_iter().map(|album| async move {
                    // One retry: a single hiccup shouldn't cost the whole sync.
                    let got = match client.album(&album.id).await {
                        Ok(a) => Ok(a),
                        Err(_) => client.album(&album.id).await,
                    };
                    (album, got)
                }))
                .buffer_unordered(PARALLEL);
                while let Some((listed, got)) = jobs.next().await {
                    if cancelled() {
                        return Err("Sync cancelled".to_string());
                    }
                    let mut album = got.map_err(|e| {
                        format!("Couldn't read “{}” from the server, so nothing was changed. {e}", listed.name)
                    })?;
                    // The list entry fills anything the full album left out.
                    if album.id.is_empty() {
                        album.id = listed.id.clone();
                    }
                    if album.name.trim().is_empty() {
                        album.name = listed.name.clone();
                    }
                    if album.cover_art.is_none() {
                        album.cover_art = listed.cover_art.clone();
                    }
                    if album.artist.is_none() {
                        album.artist = listed.artist.clone();
                    }
                    progress(&album.name, fetched.len() + 1, total);
                    fetched.push(album);
                }
            }
            // A stable order whatever order the answers came back in.
            fetched.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
            if sounds {
                for song in fetched.iter().flat_map(|album| &album.song) {
                    let mut genres = clean_genres(song.genres.iter().map(|g| g.name.as_str()));
                    if genres.is_empty() {
                        genres = clean_genres(song.genre.as_deref().into_iter());
                    }
                    own_genres.insert(locator(library_id, &song.id), genres);
                }
            }
            subsonic_catalogue(library_id, cache_base, &fetched)
        }
        Server::Jellyfin(client) => {
            // Every album and every song of each chosen library; the songs
            // say which album they belong to.
            let mut albums: Vec<jellyfin::Item> = Vec::new();
            let mut songs: Vec<jellyfin::Item> = Vec::new();
            for (view_id, view_name, _) in views {
                albums.extend(client.all_items(view_id, "MusicAlbum", "ProviderIds,Genres", false, |_, _| {}).await?);
                if cancelled() {
                    return Err("Sync cancelled".to_string());
                }
                let before = songs.len();
                // Songs come with the account's own marks: its favourites
                // are this library's hearts.
                let page = client
                    .all_items(view_id, "Audio", "ProviderIds,Genres,MediaSources,Path", true, |done, total| {
                        progress(view_name, before + done, before + total)
                    })
                    .await?;
                songs.extend(page);
                if cancelled() {
                    return Err("Sync cancelled".to_string());
                }
            }
            if sounds {
                for song in &songs {
                    own_genres
                        .insert(locator(library_id, &song.id), clean_genres(song.genres.iter().map(String::as_str)));
                }
            }
            let mut catalogue = jellyfin_catalogue(library_id, cache_base, &albums, &songs);
            // The plugin's release groups, when the server has the plugin:
            // albums it holds as releases of one album are built as one.
            // They are part of the catalogue, so failing to read them ends
            // the sync like any other part would — built without them, the
            // albums linked so far would fall apart again.
            let plugin = refresh_plugin(pool, library_id, client).await?;
            if !sounds && plugin.is_some_and(|p| p.offers(jellyfin::PLUGIN_RELEASE_GROUPS)) {
                let groups = client.release_groups().await.map_err(|e| {
                    format!("Couldn't read the release groups from the server, so nothing was changed. {e}")
                })?;
                linked = link_releases(&mut catalogue, &groups);
            }
            catalogue
        }
    };
    let catalogue = if sounds { sounds_catalogue(catalogue, &own_genres) } else { catalogue };
    build_music(report, pool, library_id, cache_base, cancel, server, catalogue, read_from).await?;
    save_release_groups(pool, library_id, &linked).await?;
    // Albums that look like one album. The build half leaves this to the
    // sync: what is suggested depends on what is already linked.
    crate::music_shape::refresh_hints(pool, library_id).await?;
    // Last, the account's playlists — they name tracks, so the tracks
    // come first.
    emit("Reading playlists", "finish", 0, 0);
    Ok(sync_playlists(pool, library_id, server, false).await)
}

/// The second half of a music sync: fetch the covers not yet cached, hand
/// the catalogue to the scanner's build half, and keep what the server
/// said about each track — its hearts included. `read_from` is when the
/// sync began reading the server. `report`: where progress is shown — the
/// scan view for a real sync.
#[allow(clippy::too_many_arguments)]
async fn build_music(
    report: &RescanReport<'_>,
    pool: &SqlitePool,
    library_id: &str,
    cache_base: &Path,
    cancel: &AtomicBool,
    server: &Arc<Server>,
    catalogue: Catalogue,
    read_from: Instant,
) -> Result<(), String> {
    let progress = |label: &str, phase: &str, done: usize, total: usize| match report {
        RescanReport::Scan(app) => {
            crate::commands::emit_scan_progress_phased(app, library_id, label, phase, done, total)
        }
        RescanReport::Callback(f) => f(label, phase, done, total),
        RescanReport::Silent => {}
    };
    let Catalogue { mut albums, loose, tracks, more_covers } = catalogue;

    // A server that answers with nothing (mid-restart, mid-scan, the wrong
    // account) must not read as "everything was deleted".
    if albums.is_empty() && loose.is_empty() {
        let have: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM track t JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        if have > 0 {
            return Err(format!(
                "{} returned no music, so nothing was changed. If it is still scanning, try again when it finishes.",
                server.host()
            ));
        }
    }

    // Covers: one per album — and one more per further release of an album
    // made of several (link_releases) — straight into the album's cover
    // cache, where the build half expects to find the bytes. `place` is the
    // picture's position among its album's covers: the album's own first.
    let mut held: Vec<Vec<(usize, (String, PathBuf))>> = vec![Vec::new(); albums.len()];
    let mut wanted: Vec<(usize, usize, Cover, PathBuf, String)> = Vec::new();
    for (i, (album, cover)) in albums.iter().enumerate() {
        let dir = cache_base.join(&album.folder_rel).join("covers");
        let own = cover.clone().map(|c| {
            let stem = c.stem();
            (c, stem)
        });
        let others = more_covers
            .get(&album.key)
            .into_iter()
            .flatten()
            .map(|(prefix, c)| (c.clone(), format!("{prefix}_{}", c.stem())));
        for (place, (cover, stem)) in own.into_iter().chain(others).enumerate() {
            match cached_cover(&dir, &stem) {
                Some(found) => held[i].push((place, found)),
                None => wanted.push((i, place, cover, dir.clone(), stem)),
            }
        }
    }
    // Albums with a picture that couldn't be fetched this time.
    let mut short: HashSet<usize> = HashSet::new();
    let cover_total = wanted.len();
    if cover_total > 0 {
        progress("", "covers", 0, cover_total);
        let mut jobs = futures::stream::iter(wanted.into_iter().map(|(i, place, cover, dir, stem)| {
            let server = server.clone();
            async move {
                let saved = match fetch_cover(&server, &cover).await {
                    Some(bytes) => {
                        let name = format!("{stem}.{}", image_extension(&bytes));
                        let path = dir.join(&name);
                        (std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&path, &bytes).is_ok())
                            .then_some((name, path))
                    }
                    None => None,
                };
                (i, place, saved)
            }
        }))
        .buffer_unordered(PARALLEL);
        let mut done = 0usize;
        while let Some((i, place, saved)) = jobs.next().await {
            if cancel.load(Ordering::SeqCst) {
                return Err("Sync cancelled".to_string());
            }
            done += 1;
            progress(&crate::music::album_title_of(&albums[i].0), "covers", done, cover_total);
            match saved {
                Some(found) => held[i].push((place, found)),
                None => {
                    short.insert(i);
                }
            }
        }
    }
    for (i, mut found) in held.into_iter().enumerate() {
        let (album, cover) = &mut albums[i];
        if cover.is_none() && !more_covers.contains_key(&album.key) {
            continue; // an album with no picture on the server: as it was made
        }
        found.sort_by_key(|(place, _)| *place);
        let mut files: Vec<(String, PathBuf)> = found.into_iter().map(|(_, f)| f).collect();
        if short.contains(&i) {
            // No picture this time: keep whatever is cached already rather
            // than blanking the card over one failed request.
            for old in existing_covers(pool, library_id, &album.folder_rel).await {
                if !files.iter().any(|(name, _)| *name == old.0) {
                    files.push(old);
                }
            }
        }
        album.cover_files = Some(files);
    }

    let albums: Vec<ScannedAlbum> = albums.into_iter().map(|(a, _)| a).collect();
    crate::music::reconcile_scanned(report, pool, library_id, cache_base, cancel, None, albums, loose, true).await?;

    // What the server said about each file, kept for later matching (its
    // ids can change; a path, when it reports real ones, doesn't).
    progress("Saving the server's track details", "finish", 0, 0);
    record_remote_tracks(pool, library_id, &tracks).await?;
    progress("Applying hearts", "finish", 0, 0);
    record_hearts(pool, library_id, &tracks, read_from).await?;
    // And its plays: the server's count and last-played date of each.
    let plays = tracks.into_iter().map(|t| (t.locator, t.plays)).collect();
    crate::play_sync::keep_refreshed(pool, library_id, plays, read_from).await
}

/// Track id → when this app last changed its heart on the server. A sync
/// that began reading before that moment may be holding the older answer,
/// so it leaves that track's heart as the click left it.
static HEART_WRITES: LazyLock<Mutex<HashMap<i64, Instant>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// A heart click on a track. Ok(false) = the track is a file of a local
/// library, so there is no server to tell. Ok(true) = the server took it
/// (a Jellyfin favourite, a Subsonic star); an Err means it did not, and
/// the heart here must not change either.
pub async fn set_track_heart(pool: &SqlitePool, track_id: i64, on: bool) -> Result<bool, String> {
    let path = sqlx::query_scalar::<_, Option<String>>("SELECT file_path FROM track WHERE id = ?")
        .bind(track_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .flatten();
    let Some((library_id, item_id)) = path.as_deref().and_then(parse_locator) else {
        return Ok(false);
    };
    let (server, _) = client_for(pool, &library_id).await?;
    server.set_heart(&item_id, on).await?;
    HEART_WRITES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(track_id, Instant::now());
    Ok(true)
}

/// Make the library's hearts the server's: a track the account has hearted
/// there is liked here, and no other track is. (One level only — the
/// server holds a yes or a no.) `read_from` is when the sync began reading
/// the server.
async fn record_hearts(
    pool: &SqlitePool,
    library_id: &str,
    tracks: &[RemoteTrack],
    read_from: Instant,
) -> Result<(), String> {
    let rows: Vec<(i64, String, bool)> = sqlx::query_as(
        "SELECT t.id, t.file_path, EXISTS(SELECT 1 FROM track_loved tl WHERE tl.track_id = t.id)
         FROM track t JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let hearted: HashSet<&str> = tracks.iter().filter(|t| t.hearted).map(|t| t.locator.as_str()).collect();
    // Hearts clicked since the read began stand; older clicks are in what
    // was read, so their notes can go.
    let clicked: HashSet<i64> = {
        let mut writes = HEART_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let mut keep = HashSet::new();
        for (id, _, _) in &rows {
            match writes.get(id) {
                Some(at) if *at >= read_from => {
                    keep.insert(*id);
                }
                Some(_) => {
                    writes.remove(id);
                }
                None => {}
            }
        }
        keep
    };
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    for (track_id, path, has) in &rows {
        if clicked.contains(track_id) {
            continue;
        }
        let statement = match (hearted.contains(path.as_str()), *has) {
            (true, false) => "INSERT OR IGNORE INTO track_loved (track_id, level) VALUES (?, 'liked')",
            // A row from before this library had one level.
            (true, true) => "UPDATE track_loved SET level = 'liked' WHERE track_id = ? AND level <> 'liked'",
            (false, true) => "DELETE FROM track_loved WHERE track_id = ?",
            (false, false) => continue,
        };
        sqlx::query(statement)
            .bind(track_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())
}

async fn existing_covers(pool: &SqlitePool, library_id: &str, entry_rel: &str) -> Vec<(String, PathBuf)> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT source_filename, cached_path FROM cached_images
         WHERE library_id = ? AND entry_folder_path = ? AND image_type = 'cover' AND origin = 'library'",
    )
    .bind(library_id)
    .bind(entry_rel)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .map(|(name, path)| (name, PathBuf::from(path)))
    .collect()
}

async fn record_remote_tracks(pool: &SqlitePool, library_id: &str, tracks: &[RemoteTrack]) -> Result<(), String> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT t.id, t.file_path FROM track t JOIN media_entry me ON me.id = t.id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let by_locator: HashMap<String, i64> = rows.into_iter().map(|(id, path)| (path, id)).collect();
    // What is already on record, so a refresh writes only what differs
    // (on a steady library that is nothing, where it used to be every track).
    let known: HashMap<i64, (String, Option<String>, Option<String>)> =
        sqlx::query_as::<_, (i64, String, Option<String>, Option<String>)>(
            "SELECT rt.track_id, rt.remote_id, rt.remote_album_id, rt.path FROM remote_track rt
             JOIN media_entry me ON me.id = rt.track_id WHERE me.library_id = ?",
        )
        .bind(library_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(id, remote, album, path)| (id, (remote, album, path)))
        .collect();
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    for track in tracks {
        let Some(track_id) = by_locator.get(&track.locator) else { continue };
        if known
            .get(track_id)
            .is_some_and(|(remote, album, path)| *remote == track.remote_id && *album == track.album_id && *path == track.path)
        {
            continue;
        }
        sqlx::query(
            "INSERT INTO remote_track (track_id, remote_id, remote_album_id, path) VALUES (?, ?, ?, ?)
             ON CONFLICT(track_id) DO UPDATE SET
                remote_id = excluded.remote_id,
                remote_album_id = excluded.remote_album_id,
                path = excluded.path",
        )
        .bind(track_id)
        .bind(&track.remote_id)
        .bind(&track.album_id)
        .bind(&track.path)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Playlists
// ---------------------------------------------------------------------------
//
// A server library's playlists are the SERVER's (a Jellyfin library's,
// music or video; a Subsonic library's, music), mirrored into
// media_playlist / media_link so the pages read them like any
// other playlist. The server is the truth: every change is made THERE
// first, the playlist is then read back, and the local copy is made to
// match what came back — so the copy can never hold something the server
// doesn't. A refresh does the same for every playlist.
//
// Only what the server's own playlists can hold is offered: a name and
// items in an order — tracks in a music library's, movies and episodes in
// a video library's. Folders inside a playlist, saved orders and playlist
// covers have nowhere to live there, so a server library doesn't have them.
//
// Playlists belong to the ACCOUNT, not to one of the server's libraries. A
// library shows the playlists of its kind (music or video) holding at
// least one of its items, and the empty ones; an item of a playlist that
// isn't in this library keeps its place on the server and simply isn't
// listed here.
//
// The two server types differ in how a playlist is held. Jellyfin gives
// every place in a playlist its own id (what a move or a removal names),
// moves places one at a time, and keeps one of each item. A Subsonic
// playlist is a plain list of songs: a place is known only by its
// position, the same song may sit in it more than once, and a new order
// is saved by sending the whole list again. Here a Subsonic place is
// named "<song id>#<n>" — the n-th time that song appears — which stays
// the same place however the rest of the list changes.

/// What a playlist item points at: a media entry (a movie or a track) or
/// an episode. Never a show — a show goes into a playlist as its episodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkTarget {
    Entry(i64),
    Episode(i64),
}

impl LinkTarget {
    /// (`target_entry_id`, `target_episode_id`) as the link row holds them.
    pub fn columns(self) -> (Option<i64>, Option<i64>) {
        match self {
            LinkTarget::Entry(id) => (Some(id), None),
            LinkTarget::Episode(id) => (None, Some(id)),
        }
    }

    fn from_columns(entry: Option<i64>, episode: Option<i64>) -> Option<Self> {
        match (entry, episode) {
            (Some(id), None) => Some(LinkTarget::Entry(id)),
            (None, Some(id)) => Some(LinkTarget::Episode(id)),
            _ => None,
        }
    }
}

/// One place in a server playlist, as the signed-in account sees it.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    /// What names the place: Jellyfin's own id for it (what a move or a
    /// removal names); on a Subsonic server "<song id>#<n>".
    entry: String,
    /// The item sitting there, as the server's ids are compared here
    /// (`Server::key`).
    item: String,
}

/// A Jellyfin id compares without case or dashes: the same id is written
/// both ways.
fn id_key(id: &str) -> String {
    id.chars().filter(|c| *c != '-').flat_map(char::to_lowercase).collect()
}

/// How one kind of server's ids are compared: a Jellyfin id by `id_key`,
/// a Subsonic id exactly as written (they tell capitals apart).
fn key_for(jellyfin: bool, id: &str) -> String {
    if jellyfin {
        id_key(id)
    } else {
        id.to_string()
    }
}

impl Server {
    fn key(&self, id: &str) -> String {
        key_for(matches!(self, Server::Jellyfin(_)), id)
    }
}

/// A Subsonic playlist's songs as places: each named by its song and
/// which appearance of that song it is.
fn subsonic_places(songs: &[subsonic::Song]) -> Vec<Place> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    songs
        .iter()
        .filter(|s| !s.id.is_empty())
        .map(|s| {
            let n = seen.entry(s.id.as_str()).or_insert(0);
            *n += 1;
            Place { entry: format!("{}#{n}", s.id), item: s.id.clone() }
        })
        .collect()
}

async fn read_places(server: &Server, remote_id: &str) -> Result<Vec<Place>, String> {
    match server {
        Server::Jellyfin(client) => Ok(client
            .playlist_items(remote_id)
            .await?
            .into_iter()
            .filter(|i| !i.id.is_empty())
            .map(|i| Place {
                entry: i.playlist_item_id.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| i.id.clone()),
                item: id_key(&i.id),
            })
            .collect()),
        Server::Subsonic(client) => Ok(subsonic_places(&client.playlist(remote_id).await?.entry)),
    }
}

/// Server item id (as its server's ids are compared, `key_for`) → what it
/// is in this library: a track, a movie or an episode. (A show or an album
/// is not something a playlist holds, so neither is listed.)
async fn targets_by_remote(pool: &SqlitePool, library_id: &str) -> Result<HashMap<String, LinkTarget>, String> {
    let jellyfin = sqlx::query_scalar::<_, String>("SELECT source FROM library WHERE id = ?")
        .bind(library_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .is_some_and(|source| source == SOURCE_JELLYFIN);
    let key = |id: &str| key_for(jellyfin, id);
    let mut out: HashMap<String, LinkTarget> = HashMap::new();
    let tracks: Vec<(String, i64)> = sqlx::query_as(
        "SELECT rt.remote_id, rt.track_id FROM remote_track rt
         JOIN media_entry me ON me.id = rt.track_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    out.extend(tracks.into_iter().map(|(remote, track)| (key(&remote), LinkTarget::Entry(track))));
    let movies: Vec<(String, i64)> = sqlx::query_as(
        "SELECT re.remote_id, re.entry_id FROM remote_entry re
         JOIN media_entry me ON me.id = re.entry_id
         JOIN media_entry_type met ON met.id = me.entry_type_id
         WHERE me.library_id = ? AND met.name = 'movie'",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    out.extend(movies.into_iter().map(|(remote, movie)| (key(&remote), LinkTarget::Entry(movie))));
    // An episode's server id is the one inside its locator.
    let episodes: Vec<(i64, String)> = sqlx::query_as(
        "SELECT e.id, e.file_path FROM episode e
         JOIN season s ON s.id = e.season_id
         JOIN media_entry me ON me.id = s.show_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    for (episode, path) in episodes {
        if let Some((_, item)) = parse_locator(&path) {
            out.insert(key(&item), LinkTarget::Episode(episode));
        }
    }
    Ok(out)
}

/// A playlist's library and its id on the server. None = not a server
/// playlist (a local library's, or no such playlist).
async fn playlist_home(pool: &SqlitePool, playlist_id: i64) -> Result<Option<(String, String)>, String> {
    sqlx::query_as(
        "SELECT p.library_id, rp.remote_id FROM media_playlist p
         JOIN remote_playlist rp ON rp.playlist_id = p.id WHERE p.id = ?",
    )
    .bind(playlist_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Make a local playlist's links the server's places: a place already
/// linked keeps its row (and so its id), new places get rows, and links
/// the server no longer has go. Places holding something that isn't an
/// item of this library are skipped. Says whether anything changed.
async fn write_places(
    pool: &SqlitePool,
    playlist_id: i64,
    places: &[Place],
    targets: &HashMap<String, LinkTarget>,
) -> Result<bool, String> {
    let mut changed = false;
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let rows: Vec<(i64, Option<i64>, Option<i64>, i64, Option<String>)> = sqlx::query_as(
        "SELECT ml.id, ml.target_entry_id, ml.target_episode_id, ml.sort_order, rl.remote_entry_id
         FROM media_link ml
         LEFT JOIN remote_link rl ON rl.link_id = ml.id WHERE ml.parent_playlist_id = ?",
    )
    .bind(playlist_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    // (place id, item) → the link standing for it, with its position.
    let mut have: HashMap<(String, LinkTarget), (i64, i64)> = HashMap::new();
    let mut spare: Vec<i64> = Vec::new();
    for (link, entry_id, episode_id, order, entry) in rows {
        match (entry, LinkTarget::from_columns(entry_id, episode_id)) {
            (Some(entry), Some(target)) if !have.contains_key(&(entry.clone(), target)) => {
                have.insert((entry, target), (link, order));
            }
            _ => spare.push(link),
        }
    }
    let mut position = 0i64;
    for place in places {
        let Some(target) = targets.get(&place.item).copied() else { continue };
        match have.remove(&(place.entry.clone(), target)) {
            Some((link, order)) => {
                if order != position {
                    sqlx::query("UPDATE media_link SET sort_order = ? WHERE id = ?")
                        .bind(position)
                        .bind(link)
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| e.to_string())?;
                    changed = true;
                }
            }
            None => {
                changed = true;
                let (entry_id, episode_id) = target.columns();
                let link = sqlx::query(
                    "INSERT INTO media_link (target_entry_id, target_episode_id, sort_order, parent_playlist_id)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(entry_id)
                .bind(episode_id)
                .bind(position)
                .bind(playlist_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?
                .last_insert_rowid();
                sqlx::query("INSERT INTO remote_link (link_id, remote_entry_id) VALUES (?, ?)")
                    .bind(link)
                    .bind(&place.entry)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        position += 1;
    }
    for link in have.into_values().map(|(link, _)| link).chain(spare) {
        sqlx::query("DELETE FROM media_link WHERE id = ?")
            .bind(link)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        changed = true;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(changed)
}

/// Read one playlist back from the server and make the local copy match.
async fn pull_playlist(
    pool: &SqlitePool,
    library_id: &str,
    server: &Server,
    playlist_id: i64,
    remote_id: &str,
) -> Result<Vec<Place>, String> {
    let places = read_places(server, remote_id).await?;
    let targets = targets_by_remote(pool, library_id).await?;
    write_places(pool, playlist_id, &places, &targets).await?;
    Ok(places)
}

async fn insert_playlist_row(pool: &SqlitePool, library_id: &str, title: &str, remote_id: &str) -> Result<i64, String> {
    let (max_order,): (i64,) =
        sqlx::query_as("SELECT COALESCE(MAX(sort_order), 0) FROM media_playlist WHERE library_id = ?")
            .bind(library_id)
            .fetch_one(pool)
            .await
            .map_err(|e| e.to_string())?;
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let id = sqlx::query("INSERT INTO media_playlist (library_id, title, sort_title, sort_order) VALUES (?, ?, ?, ?)")
        .bind(library_id)
        .bind(title)
        .bind(title.to_lowercase())
        .bind(max_order + 1)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?
        .last_insert_rowid();
    sqlx::query("INSERT INTO remote_playlist (playlist_id, remote_id) VALUES (?, ?)")
        .bind(id)
        .bind(remote_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(id)
}

async fn drop_playlist_row(pool: &SqlitePool, playlist_id: i64) -> Result<(), String> {
    sqlx::query("DELETE FROM sort_preset WHERE scope_key = ?")
        .bind(format!("pl-root:{playlist_id}"))
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM media_playlist WHERE id = ?")
        .bind(playlist_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Create a playlist in a library. None = a local library, for the caller
/// to make its own row. Some(id) = a server library: the playlist was
/// made on the server and its local row (returned) stands for it.
pub async fn create_playlist(pool: &SqlitePool, library_id: &str, title: &str) -> Result<Option<i64>, String> {
    if !is_remote(pool, library_id).await {
        return Ok(None);
    }
    let (server, video) = client_for(pool, library_id).await?;
    // Held from the server making it until its row is here, so a reading
    // of the playlists in between can't give it a second row.
    let _one_at_a_time = PLAYLIST_SYNC.lock().await;
    let remote_id = match &*server {
        // The server files a playlist as music or as video; this library's
        // kind says which, so it comes back to this library on a refresh.
        Server::Jellyfin(client) => client.create_playlist(title, if video { "Video" } else { "Audio" }).await?,
        Server::Subsonic(client) => client.create_playlist(title).await?,
    };
    insert_playlist_row(pool, library_id, title, &remote_id).await.map(Some)
}

/// Rename a playlist on its server. Ok(false) = not a server playlist.
pub async fn rename_playlist(pool: &SqlitePool, playlist_id: i64, title: &str) -> Result<bool, String> {
    let Some((library_id, remote_id)) = playlist_home(pool, playlist_id).await? else { return Ok(false) };
    let (server, _) = client_for(pool, &library_id).await?;
    match &*server {
        Server::Jellyfin(client) => client.rename_playlist(&remote_id, title).await?,
        Server::Subsonic(client) => client.rename_playlist(&remote_id, title).await?,
    }
    Ok(true)
}

/// Delete a playlist on its server. Ok(false) = not a server playlist.
/// Ok(true) also when the server no longer had it: either way it is gone
/// there, and the caller drops the copy here.
pub async fn delete_playlist(pool: &SqlitePool, playlist_id: i64) -> Result<bool, String> {
    let Some((library_id, remote_id)) = playlist_home(pool, playlist_id).await? else { return Ok(false) };
    let (server, _) = client_for(pool, &library_id).await?;
    match &*server {
        Server::Jellyfin(client) => client.delete_playlist(&remote_id).await.map(|_| ())?,
        Server::Subsonic(client) => client.delete_playlist(&remote_id).await.map(|_| ())?,
    }
    Ok(true)
}

/// Is this a playlist whose server keeps ONE of each item (a Jellyfin
/// library's)? There, what a playlist already holds is never added again.
/// A Subsonic server's playlist, like a local one, takes the same song as
/// often as it is added.
pub async fn keeps_one_of_each(pool: &SqlitePool, playlist_id: i64) -> Result<bool, String> {
    let source: Option<String> = sqlx::query_scalar(
        "SELECT l.source FROM media_playlist p
         JOIN remote_playlist rp ON rp.playlist_id = p.id
         JOIN library l ON l.id = p.library_id WHERE p.id = ?",
    )
    .bind(playlist_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(source.as_deref() == Some(SOURCE_JELLYFIN))
}

/// What each of this library's items is called on its server, to name it
/// in a request: a track's id exactly as the server wrote it.
async fn remote_ids(pool: &SqlitePool, library_id: &str) -> Result<HashMap<LinkTarget, String>, String> {
    let mut out: HashMap<LinkTarget, String> =
        targets_by_remote(pool, library_id).await?.into_iter().map(|(remote, target)| (target, remote)).collect();
    let tracks: Vec<(i64, String)> = sqlx::query_as(
        "SELECT rt.track_id, rt.remote_id FROM remote_track rt
         JOIN media_entry me ON me.id = rt.track_id WHERE me.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    out.extend(tracks.into_iter().map(|(track, remote)| (LinkTarget::Entry(track), remote)));
    Ok(out)
}

/// How many ids go in one "add these" request (they travel in its address).
const ADD_CHUNK: usize = 100;

/// Add items to the end of a playlist, in the order given. None = not a
/// server playlist. Some(n) = the server was asked, and the playlist now
/// holds n more of this library's items than before — fewer than asked
/// when the server left some out (Jellyfin keeps one of each item).
pub async fn add_to_playlist(
    pool: &SqlitePool,
    playlist_id: i64,
    targets: &[LinkTarget],
) -> Result<Option<usize>, String> {
    let Some((library_id, remote_id)) = playlist_home(pool, playlist_id).await? else { return Ok(None) };
    if targets.is_empty() {
        return Ok(Some(0));
    }
    // This library's items by what they are here → their ids on the server.
    let remote_of = remote_ids(pool, &library_id).await?;
    let mut items: Vec<String> = Vec::with_capacity(targets.len());
    for target in targets {
        items.push(
            remote_of
                .get(target)
                .cloned()
                .ok_or("Only this library's own movies, episodes and tracks can go in its playlists.")?,
        );
    }

    let held = |pool: &SqlitePool| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_link WHERE parent_playlist_id = ?")
                .bind(playlist_id)
                .fetch_one(&pool)
                .await
                .map_err(|e| e.to_string())
        }
    };
    let (server, _) = client_for(pool, &library_id).await?;
    // Brought up to date first, so the count before is the server's.
    pull_playlist(pool, &library_id, &server, playlist_id, &remote_id).await?;
    let before = held(pool).await?;
    let mut failure = None;
    for chunk in items.chunks(ADD_CHUNK) {
        let sent = match &*server {
            Server::Jellyfin(client) => client.add_to_playlist(&remote_id, chunk).await,
            Server::Subsonic(client) => client.add_to_playlist(&remote_id, chunk).await,
        };
        if let Err(e) = sent {
            failure = Some(e);
            break;
        }
    }
    // Whatever happened, show what the server now holds.
    pull_playlist(pool, &library_id, &server, playlist_id, &remote_id).await?;
    let added = (held(pool).await? - before).max(0) as usize;
    match failure {
        Some(e) if added == 0 => Err(e),
        Some(e) => Err(format!("{added} of {} were added before the server stopped. {e}", items.len())),
        None if added == 0 => Err(match &*server {
            Server::Jellyfin(_) => format!(
                "{} didn't add anything to the playlist. It keeps one of each item, so what is already there isn't added again.",
                server.host()
            ),
            Server::Subsonic(_) => format!("{} didn't add anything to the playlist.", server.host()),
        }),
        None => Ok(Some(added)),
    }
}

/// Take one link out of its playlist. Ok(false) = not a server playlist's.
pub async fn remove_link(pool: &SqlitePool, link_id: i64) -> Result<bool, String> {
    let row: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT ml.parent_playlist_id, rl.remote_entry_id FROM media_link ml
         JOIN remote_playlist rp ON rp.playlist_id = ml.parent_playlist_id
         LEFT JOIN remote_link rl ON rl.link_id = ml.id WHERE ml.id = ?",
    )
    .bind(link_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some((playlist_id, entry)) = row else { return Ok(false) };
    let Some((library_id, remote_id)) = playlist_home(pool, playlist_id).await? else { return Ok(false) };
    let entry = entry.ok_or("This item's place on the server isn't known. Refresh the library from the server.")?;
    let (server, _) = client_for(pool, &library_id).await?;
    match &*server {
        Server::Jellyfin(client) => client.remove_from_playlist(&remote_id, &[entry]).await?,
        Server::Subsonic(client) => {
            // The server takes a song out by its position, so the position
            // is looked up in the playlist as it is on the server NOW.
            let places = read_places(&server, &remote_id).await?;
            let Some(index) = places.iter().position(|p| p.entry == entry) else {
                // Another app already took it out: show what is there.
                let targets = targets_by_remote(pool, &library_id).await?;
                write_places(pool, playlist_id, &places, &targets).await?;
                return Ok(true);
            };
            client.remove_from_playlist(&remote_id, index).await?;
        }
    }
    pull_playlist(pool, &library_id, &server, playlist_id, &remote_id).await?;
    Ok(true)
}

/// The moves that turn `current` into `wanted` (the same places in another
/// order), each "put this place at this index". Moving a place UP to its
/// index is the plain case and always enough, one move per place at most.
/// `down` also allows sending a place straight DOWN, so that one track
/// dragged down the list is one move rather than one per track it passed.
fn moves_between(current: &[String], wanted: &[String], down: bool) -> Vec<(String, usize)> {
    let mut list: Vec<String> = current.to_vec();
    let mut moves = Vec::new();
    let mut i = 0;
    while i < wanted.len() && i < list.len() {
        if list[i] == wanted[i] {
            i += 1;
            continue;
        }
        // The one here was carried DOWN the list (what follows it is what
        // belongs here): send it straight to where it belongs.
        let to = if down && list.get(i + 1) == Some(&wanted[i]) {
            wanted.iter().position(|w| *w == list[i]).filter(|to| *to > i)
        } else {
            None
        };
        let (from, to) = match to {
            Some(to) => (i, to),
            None => match list.iter().skip(i + 1).position(|l| *l == wanted[i]) {
                Some(off) => (i + 1 + off, i),
                None => break,
            },
        };
        let place = list.remove(from);
        list.insert(to.min(list.len()), place.clone());
        moves.push((place, to));
    }
    moves
}

/// Put a playlist's tracks in a new order (`link_ids`, every link of the
/// playlist). Ok(false) = not a server playlist.
pub async fn reorder_playlist(pool: &SqlitePool, playlist_id: i64, link_ids: &[i64]) -> Result<bool, String> {
    let Some((library_id, remote_id)) = playlist_home(pool, playlist_id).await? else { return Ok(false) };
    let known: HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>(
        "SELECT ml.id, rl.remote_entry_id FROM media_link ml
         JOIN remote_link rl ON rl.link_id = ml.id WHERE ml.parent_playlist_id = ?",
    )
    .bind(playlist_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?
    .into_iter()
    .collect();
    let mut order: Vec<String> = Vec::with_capacity(link_ids.len());
    for link in link_ids {
        order.push(known.get(link).cloned().ok_or("That order names something this playlist doesn't hold.")?);
    }

    let (server, _) = client_for(pool, &library_id).await?;
    // The order is worked out against the playlist as it is on the server
    // NOW. The places this library lists are permuted among the slots they
    // hold; anything else in the playlist stays exactly where it is.
    let places = read_places(&server, &remote_id).await?;
    let current: Vec<String> = places.iter().map(|p| p.entry.clone()).collect();
    let listed: HashSet<&str> = order.iter().map(String::as_str).collect();
    let on_server: HashSet<&str> = current.iter().map(String::as_str).filter(|e| listed.contains(e)).collect();
    if on_server.len() != listed.len() || listed.len() != order.len() {
        // Another app changed the playlist since it was last read here.
        let targets = targets_by_remote(pool, &library_id).await?;
        write_places(pool, playlist_id, &places, &targets).await?;
        return Err("This playlist was changed on the server, so the new order wasn't saved. It now shows the server's version.".to_string());
    }
    let mut next = order.iter();
    let wanted: Vec<String> = current
        .iter()
        .map(|e| if listed.contains(e.as_str()) { next.next().cloned().unwrap_or_else(|| e.clone()) } else { e.clone() })
        .collect();

    if current == wanted {
        // The server already holds this order; only the copy here was behind.
        let targets = targets_by_remote(pool, &library_id).await?;
        write_places(pool, playlist_id, &places, &targets).await?;
        return Ok(true);
    }

    let client = match &*server {
        Server::Jellyfin(client) => client,
        Server::Subsonic(client) => {
            // A Subsonic server has no "move": the playlist's whole song
            // list is sent again in the new order. (A song another app adds
            // between the reading above and this is the one thing lost.)
            let song_at: HashMap<&str, &str> = places.iter().map(|p| (p.entry.as_str(), p.item.as_str())).collect();
            let songs: Vec<String> =
                wanted.iter().filter_map(|e| song_at.get(e.as_str()).map(|song| song.to_string())).collect();
            // Two places of one song changing places is no change at all.
            let sent = if places.iter().map(|p| &p.item).eq(songs.iter()) {
                Ok(())
            } else {
                client.set_playlist_songs(&remote_id, &songs).await
            };
            // Whatever happened, show what the server now holds.
            let now = pull_playlist(pool, &library_id, &server, playlist_id, &remote_id).await?;
            sent?;
            if !now.iter().map(|p| &p.item).eq(songs.iter()) {
                return Err(format!(
                    "{} didn't keep the new order. The playlist shows what it holds now.",
                    server.host()
                ));
            }
            return Ok(true);
        }
    };

    // Move, read back, compare. The first round may send a place straight
    // down the list; if what comes back isn't the order asked for (servers
    // have differed on where a downward move lands), the rounds after it
    // finish the job with upward moves only, which leave no room for doubt.
    let mut now = current;
    let mut failure = None;
    for round in 0..3 {
        if now == wanted {
            break;
        }
        for (entry, index) in moves_between(&now, &wanted, round == 0) {
            if let Err(e) = client.move_playlist_item(&remote_id, &entry, index).await {
                failure = Some(e);
                break;
            }
        }
        // Whatever happened, show what the server now holds.
        now = pull_playlist(pool, &library_id, &server, playlist_id, &remote_id)
            .await?
            .into_iter()
            .map(|p| p.entry)
            .collect();
        if failure.is_some() {
            break;
        }
    }
    match failure {
        Some(e) => Err(e),
        None if now != wanted => Err(format!(
            "{} didn't keep the new order. The playlist shows what it holds now.",
            server.host()
        )),
        None => Ok(true),
    }
}

/// Folders inside a playlist exist only here; a server playlist has none.
pub async fn refuse_playlist_folders(pool: &SqlitePool, playlist_id: i64) -> Result<(), String> {
    match playlist_home(pool, playlist_id).await? {
        Some(_) => Err("A server library's playlists can't hold folders: the server has nowhere to keep them.".to_string()),
        None => Ok(()),
    }
}

/// Make the library's playlists the server's, at the end of a refresh.
/// Never fails the refresh: what couldn't be read is left as it was and
/// said in a note.
pub(crate) async fn sync_playlists(pool: &SqlitePool, library_id: &str, server: &Server, video: bool) -> Vec<String> {
    match sync_playlists_inner(pool, library_id, server, video).await {
        // Right after the whole catalogue was read, a playlist item that
        // isn't here belongs to another library — nothing to say about it.
        Ok(sync) => sync.notes,
        Err(e) => vec![format!("The server's playlists couldn't be read, so they are as they were. {e}")],
    }
}

/// What reading the account's playlists did to a library's copy of them.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct PlaylistSync {
    /// Did the copy here change at all (a playlist added, renamed or gone;
    /// an item added, removed or moved)?
    pub changed: bool,
    /// Places in this library's playlists holding something that isn't an
    /// item of the library: another library's, or one added to the server
    /// since the library was last refreshed.
    pub unplaced: usize,
    /// For the person: what couldn't be read.
    pub notes: Vec<String>,
}

/// Bring ONE thing up to date with the server — the library's playlists —
/// without reading its catalogue again: the playlist step a refresh ends
/// with, on its own. For changes made in another app of the server.
///
/// It can only place what the library already holds: an item added to the
/// server since the last refresh is counted in `unplaced` and shows up
/// after the next one.
#[tauri::command]
pub async fn refresh_server_playlists(
    state: tauri::State<'_, AppState>,
    library_id: String,
) -> Result<PlaylistSync, String> {
    let pool = &state.app_db;
    if crate::commands::is_scanning(&library_id) {
        // That refresh ends with this very step.
        return Err("This library is being read from its server right now. Its playlists come with that.".to_string());
    }
    let (server, video) = client_for(pool, &library_id).await?;
    sync_playlists_inner(pool, &library_id, &server, video).await
}

/// One reading of the account's playlists at a time. Two at once (a
/// refresh ending while the playlists page asks for its own, or a playlist
/// being made meanwhile) could each give the same new playlist a row.
static PLAYLIST_SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The playlist-file kinds Jellyfin turns into playlists when it finds
/// them in a music folder (its `Playlist.SupportedExtensions`).
const PLAYLIST_FILE_ENDINGS: [&str; 5] = [".m3u", ".m3u8", ".pls", ".wpl", ".zpl"];

/// Was this playlist made by the SERVER from a playlist file lying in a
/// library folder, and not by a person in an app?
///
/// The server says where each playlist lives: a file-made one's path IS
/// the file; one made in an app is a plain folder among the server's own
/// data. Such files usually come one per album folder, written by whatever
/// ripped or tagged the album, so a library can hold hundreds — each just
/// its album again. And a change to one (add, remove, reorder, rename) is
/// written by the server back INTO that file.
///
/// So they are never listed, and there is no setting to list them (their
/// call, 2026-12-20): all-or-nothing would bring the album ones back with
/// any real one, and editing one here would rewrite a file on the server's
/// disk.
///
/// No path from the server = not known, so not called file-made. (A
/// playlist made in an app and NAMED like a file — "Mix.m3u" — reads as
/// file-made and is left out too, until it is renamed on the server.)
fn made_from_file(playlist: &jellyfin::Item) -> bool {
    let Some(path) = playlist.path.as_deref() else { return false };
    let path = path.trim_end().to_lowercase();
    PLAYLIST_FILE_ENDINGS.iter().any(|ending| path.ends_with(ending))
}

/// Does a library take this playlist of the account's at all (before
/// looking at what it holds)? Its own kind — music or video, or one the
/// server couldn't put a kind to — and never a file-made one.
fn takes_playlist(playlist: &jellyfin::Item, video: bool) -> bool {
    let own_kind = if video { "Video" } else { "Audio" };
    let kind = playlist.media_type.as_deref();
    !playlist.id.is_empty()
        && (kind.is_none() || kind == Some("Unknown") || kind == Some(own_kind))
        && !made_from_file(playlist)
}

/// The same question (`made_from_file`) asked of a Subsonic server, which
/// has no field for it. Navidrome — the one that makes playlists from the
/// files it finds — writes "Auto-imported from '<file>'" as the playlist's
/// description, and that is all there is to go by. So it is a best guess:
/// a description changed by hand makes such a playlist show up here, and
/// one typed in that shape by hand keeps a playlist out.
fn imported_from_file(playlist: &subsonic::Playlist) -> bool {
    let comment = playlist.comment.as_deref().unwrap_or("").trim();
    comment.len() > "Auto-imported from ''".len()
        && comment.starts_with("Auto-imported from '")
        && comment.ends_with('\'')
}

/// The account's playlists a library may take, as (id on the server,
/// name): its own kind of server's, less the file-made ones.
async fn listed_playlists(server: &Server, video: bool) -> Result<Vec<(String, Option<String>)>, String> {
    Ok(match server {
        Server::Jellyfin(client) => client
            .playlists()
            .await?
            .into_iter()
            .filter(|playlist| takes_playlist(playlist, video))
            .map(|playlist| (playlist.id, playlist.name))
            .collect(),
        Server::Subsonic(client) => client
            .playlists()
            .await?
            .into_iter()
            .filter(|playlist| !playlist.id.is_empty() && !imported_from_file(playlist))
            .map(|playlist| (playlist.id, Some(playlist.name)))
            .collect(),
    })
}

async fn sync_playlists_inner(
    pool: &SqlitePool,
    library_id: &str,
    server: &Server,
    video: bool,
) -> Result<PlaylistSync, String> {
    let _one_at_a_time = PLAYLIST_SYNC.lock().await;
    // One this library doesn't take isn't listed at all — and a copy of it
    // made by an earlier refresh goes with the leftovers below.
    let listed = listed_playlists(server, video).await?;
    let targets = targets_by_remote(pool, library_id).await?;
    let local: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT p.id, rp.remote_id, p.title FROM media_playlist p
         JOIN remote_playlist rp ON rp.playlist_id = p.id WHERE p.library_id = ?",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut by_remote: HashMap<String, (i64, String)> =
        local.into_iter().map(|(id, remote, title)| (server.key(&remote), (id, title))).collect();

    let mut sync = PlaylistSync::default();
    let mut unread = 0usize;
    for (remote_id, name) in listed {
        let key = server.key(&remote_id);
        let places = match read_places(server, &remote_id).await {
            Ok(places) => places,
            Err(_) => {
                // Unreadable this time: the copy here stays as it is.
                unread += 1;
                by_remote.remove(&key);
                continue;
            }
        };
        // This library's playlist if it holds one of its items, or nothing
        // at all yet.
        let mine = places.is_empty() || places.iter().any(|p| targets.contains_key(&p.item));
        if !mine {
            continue;
        }
        sync.unplaced += places.iter().filter(|p| !targets.contains_key(&p.item)).count();
        let title = name.unwrap_or_default().trim().to_string();
        let title = if title.is_empty() { "Untitled playlist".to_string() } else { title };
        let playlist_id = match by_remote.remove(&key) {
            Some((id, old_title)) => {
                if old_title != title {
                    sqlx::query("UPDATE media_playlist SET title = ?, sort_title = ? WHERE id = ?")
                        .bind(&title)
                        .bind(title.to_lowercase())
                        .bind(id)
                        .execute(pool)
                        .await
                        .map_err(|e| e.to_string())?;
                    sync.changed = true;
                }
                id
            }
            None => {
                sync.changed = true;
                insert_playlist_row(pool, library_id, &title, &remote_id).await?
            }
        };
        sync.changed |= write_places(pool, playlist_id, &places, &targets).await?;
    }
    // What is left is no longer on the server, or no longer this library's
    // (a file-made one, from before those were left out). Only the copy
    // here goes.
    for (playlist_id, _) in by_remote.into_values() {
        drop_playlist_row(pool, playlist_id).await?;
        sync.changed = true;
    }
    sync.notes = match unread {
        0 => Vec::new(),
        1 => vec!["1 playlist couldn't be read from the server, so it is as it was.".to_string()],
        n => vec![format!("{n} playlists couldn't be read from the server, so they are as they were.")],
    };
    Ok(sync)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn locators_round_trip() {
        let l = locator("18e1d7", "al/12 34");
        assert!(is_locator(&l));
        assert_eq!(parse_locator(&l), Some(("18e1d7".to_string(), "al/12 34".to_string())));
        assert_eq!(parse_locator(r"D:\Music\a.flac"), None);
        assert!(!is_locator("http://nas/rest/stream.view?id=1"));
    }

    #[test]
    fn safe_names_never_collide() {
        assert_eq!(safe_name("0aB9-x_y"), "0aB9-x_y");
        let a = safe_name("a/b");
        let b = safe_name("a?b");
        assert_ne!(a, b);
        assert!(a.starts_with("a_b-"));
    }

    #[test]
    fn codecs_use_the_apps_names() {
        assert_eq!(codec_of("mp3"), "mpeg");
        assert_eq!(codec_of("FLAC"), "flac");
        assert_eq!(codec_of("m4a"), "mp4");
        assert_eq!(codec_of("ogg"), "vorbis");
        assert_eq!(codec_of("opus"), "opus");
        assert_eq!(codec_of(""), "");
        assert_eq!(codec_of_stream("MP3"), "mpeg");
        assert_eq!(codec_of_stream("alac"), "alac");
        assert_eq!(codec_of_stream("pcm_s16le"), "wav");
    }

    #[test]
    fn a_typed_address_gets_its_candidates() {
        assert_eq!(candidate_bases("http://nas:8096/").unwrap(), vec!["http://nas:8096"]);
        assert_eq!(
            candidate_bases(" media.example.com/jellyfin ").unwrap(),
            vec!["https://media.example.com/jellyfin", "http://media.example.com/jellyfin"]
        );
        assert!(candidate_bases("  ").is_err());
        assert!(candidate_bases("ftp://nas").is_err());
    }

    #[test]
    fn shown_names_drop_the_sign_in() {
        assert_eq!(shown_name("http://nas/Videos/a1/stream?static=true&ApiKey=secret".into()), "http://nas/Videos/a1/stream");
        assert_eq!(shown_name(r"D:\Movies\Heat\Heat.mkv".into()), r"D:\Movies\Heat\Heat.mkv");
    }

    #[test]
    fn jellyfin_libraries_map_to_formats() {
        let view = |json: serde_json::Value| jellyfin_view(&serde_json::from_value::<jellyfin::Item>(json).unwrap());
        let movies = view(serde_json::json!({"Id": "1", "Name": "Movies", "Type": "CollectionFolder", "CollectionType": "movies"})).unwrap();
        assert_eq!((movies.kind.as_str(), movies.format.as_deref()), ("movies", Some("video")));
        let tv = view(serde_json::json!({"Id": "2", "Name": "TV", "Type": "CollectionFolder", "CollectionType": "tvshows"})).unwrap();
        assert_eq!((tv.kind.as_str(), tv.format.as_deref()), ("tvshows", Some("video")));
        let mixed = view(serde_json::json!({"Id": "3", "Name": "Everything", "Type": "CollectionFolder"})).unwrap();
        assert_eq!((mixed.kind.as_str(), mixed.format.as_deref()), ("mixed", Some("video")));
        let music = view(serde_json::json!({"Id": "4", "Name": "Music", "Type": "CollectionFolder", "CollectionType": "music"})).unwrap();
        assert_eq!(music.format.as_deref(), Some("music"));
        let books = view(serde_json::json!({"Id": "5", "Name": "Books", "Type": "CollectionFolder", "CollectionType": "books"})).unwrap();
        assert!(books.format.is_none() && books.note.is_some());
        // The server's own extra views are not libraries of media.
        assert!(view(serde_json::json!({"Id": "6", "Name": "Collections", "Type": "CollectionFolder", "CollectionType": "boxsets"})).is_none());
        assert!(view(serde_json::json!({"Id": "7", "Name": "Playlists", "Type": "ManualPlaylistsFolder", "CollectionType": "playlists"})).is_none());
        assert!(view(serde_json::json!({"Id": "8", "Name": "Live TV", "Type": "UserView", "CollectionType": "livetv"})).is_none());
        assert!(view(serde_json::json!({"Id": "9", "Name": "Odd", "Type": "UserView"})).is_none());
    }

    fn album(json: serde_json::Value) -> subsonic::Album {
        serde_json::from_value(json).unwrap()
    }

    fn items(json: serde_json::Value) -> Vec<jellyfin::Item> {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn a_subsonic_album_becomes_one_release() {
        let a = album(serde_json::json!({
            "id": "al1", "name": "Watch the Throne", "coverArt": "al-al1_0",
            "artists": [{"id": "a", "name": "JAY-Z"}, {"id": "b", "name": "Kanye West"}],
            "displayArtist": "JAY-Z & Kanye West", "musicBrainzId": "rel-1",
            "originalReleaseDate": {"year": 2011, "month": 8, "day": 8},
            "discTitles": [{"disc": 1, "title": "Side A"}],
            "song": [
                {"id": "s1", "title": "No Church in the Wild (feat. Frank Ocean)", "track": 1, "discNumber": 1,
                 "duration": 272, "suffix": "flac", "bitRate": 980, "samplingRate": 44100, "size": 1,
                 "artists": [{"name": "JAY-Z"}, {"name": "Kanye West"}], "displayArtist": "JAY-Z & Kanye West",
                 "musicBrainzId": "rec-1", "genres": [{"name": "Hip-Hop"}]},
                {"id": "s2", "title": "Otis", "track": 4, "artist": "JAY-Z & Kanye West feat. Otis Redding"},
                {"id": "s1", "title": "duplicate id"}
            ]
        }));
        let mut seen = HashSet::new();
        let s = subsonic_album("lib", Path::new("C:/cache"), &a, &mut seen).unwrap();
        assert_eq!(s.key, "srv:al1");
        assert_eq!(s.folder_rel, "srv-al1");
        assert_eq!(s.releases.len(), 1);
        let tracks = &s.releases[0].tracks;
        assert_eq!(tracks.len(), 2, "a repeated song id is taken once");
        let t = &tracks[0];
        assert_eq!(t.rel, "wrsrv://lib/s1");
        assert_eq!(t.album_artist, "JAY-Z");
        assert_eq!(t.album_artist_credits, vec!["JAY-Z", "Kanye West"]);
        assert_eq!(t.credits, vec!["JAY-Z", "Kanye West", "Frank Ocean"]);
        assert_eq!(t.date.as_deref(), Some("2011-08-08"));
        assert_eq!(t.disc_subtitle.as_deref(), Some("Side A"));
        assert_eq!(t.mb_release_id.as_deref(), Some("rel-1"));
        assert_eq!(t.codec, "flac");
        assert!(t.content_mtime.is_some() && !t.tag_tier.is_empty());
        // No artist list: the display string is parsed like a file's tag.
        assert_eq!(tracks[1].credits, vec!["JAY-Z & Kanye West", "Otis Redding"]);
        assert_eq!(crate::music::album_artist_of(&s), "JAY-Z");
        assert_eq!(crate::music::album_credit_names(&s), vec!["JAY-Z", "Kanye West"]);
    }

    #[test]
    fn jellyfin_songs_are_filed_as_the_server_files_them() {
        let albums = items(serde_json::json!([
            {"Id": "alb1", "Name": "Lateralus", "Type": "MusicAlbum", "AlbumArtist": "Tool",
             "AlbumArtists": [{"Name": "Tool", "Id": "ar1"}], "PremiereDate": "2001-05-15T00:00:00.0000000Z",
             "Genres": ["Progressive Metal"], "ImageTags": {"Primary": "tagA"},
             "ProviderIds": {"MusicBrainzAlbum": "rel-1", "MusicBrainzReleaseGroup": "rg-1"}}
        ]));
        let songs = items(serde_json::json!([
            {"Id": "s2", "Name": "The Patient", "Type": "Audio", "AlbumId": "alb1", "Album": "Lateralus",
             "IndexNumber": 3, "ParentIndexNumber": 1, "Artists": ["Tool"], "RunTimeTicks": 4340000000i64,
             "MediaSources": [{"Container": "flac", "Size": 55, "Bitrate": 1010000,
                "MediaStreams": [{"Type": "Audio", "Codec": "flac", "SampleRate": 44100, "BitRate": 1009600}]}],
             "Path": "/music/Tool/Lateralus/03.flac", "ProviderIds": {"MusicBrainzRecording": "rec-3"}},
            {"Id": "s1", "Name": "The Grudge", "Type": "Audio", "AlbumId": "alb1", "Album": "Lateralus",
             "IndexNumber": 1, "ParentIndexNumber": 1, "Artists": ["Tool"]},
            {"Id": "s3", "Name": "Loose One", "Type": "Audio", "Artists": ["Somebody"]},
            {"Id": "s4", "Name": "Tagged Only", "Type": "Audio", "Album": "Demos", "AlbumArtist": "Somebody",
             "Artists": ["Somebody", "A Guest"], "ImageTags": {"Primary": "tagS"}},
            {"Id": "s1", "Name": "repeat"}
        ]));
        let c = jellyfin_catalogue("lib", Path::new("C:/cache"), &albums, &songs);
        assert_eq!(c.tracks.len(), 4, "a repeated song id is taken once");
        assert_eq!(c.loose.len(), 1);
        assert_eq!(c.loose[0].title, "Loose One");
        assert_eq!(c.loose[0].album, "");
        assert_eq!(c.albums.len(), 2);

        let (demos, demos_cover) = &c.albums[0];
        assert!(demos.key.starts_with("srv:tag:") && demos.folder_rel.starts_with("srv-t-"));
        assert_eq!(demos.releases[0].tracks[0].credits, vec!["Somebody", "A Guest"]);
        assert_eq!(demos.releases[0].tracks[0].artist.as_deref(), Some("Somebody, A Guest"));
        assert_eq!(demos_cover, &Some(Cover::Jellyfin { item: "s4".into(), tag: "tagS".into() }));

        let (lateralus, cover) = &c.albums[1];
        assert_eq!(lateralus.key, "srv:alb1");
        assert_eq!(lateralus.folder_rel, "srv-alb1");
        assert_eq!(cover, &Some(Cover::Jellyfin { item: "alb1".into(), tag: "tagA".into() }));
        let tracks = &lateralus.releases[0].tracks;
        assert_eq!(tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), vec!["The Grudge", "The Patient"]);
        let t = &tracks[1];
        assert_eq!(t.rel, "wrsrv://lib/s2");
        assert_eq!(t.album, "Lateralus");
        assert_eq!(t.album_artist, "Tool");
        assert_eq!(t.date.as_deref(), Some("2001-05-15"));
        assert_eq!(t.genres, vec!["Progressive Metal"]);
        assert_eq!(t.duration_secs, 434);
        assert_eq!((t.codec.as_str(), t.bitrate_kbps, t.sample_rate_hz), ("flac", Some(1010), Some(44100)));
        assert_eq!(t.mb_recording_id.as_deref(), Some("rec-3"));
        assert_eq!(t.mb_release_id.as_deref(), Some("rel-1"));
        assert_eq!(t.mb_release_group_id.as_deref(), Some("rg-1"));
        assert_eq!(c.tracks[0].path.as_deref(), Some("/music/Tool/Lateralus/03.flac"));
    }

    /// A fresh database with one saved server and one library made from it.
    pub(crate) async fn test_library(dir: &Path, kind: &str, format: &str) -> SqlitePool {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();
        sqlx::query("INSERT INTO server (id, kind, name, url, username) VALUES ('srv1', ?, 'S', 'http://nas', 'me')")
            .bind(kind)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES ('lib1', 'L', ?, ?)")
            .bind(format)
            .bind(kind)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO library_server_view (library_id, server_id, view_id, name, kind) VALUES ('lib1', 'srv1', 'v1', 'V', 'music')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    /// What each of the server's item ids is in this library.
    pub(crate) async fn remote_targets(pool: &SqlitePool, library_id: &str) -> HashMap<String, LinkTarget> {
        targets_by_remote(pool, library_id).await.unwrap()
    }

    /// A server playlist's copy, made from (place id, item id) pairs the
    /// way a read-back from the server makes it.
    pub(crate) async fn mirrored_playlist(pool: &SqlitePool, library_id: &str, places: &[(&str, &str)]) -> i64 {
        let playlist = insert_playlist_row(pool, library_id, "Mirrored", "PL-V").await.unwrap();
        let places: Vec<Place> =
            places.iter().map(|(entry, item)| Place { entry: entry.to_string(), item: id_key(item) }).collect();
        write_places(pool, playlist, &places, &targets_by_remote(pool, library_id).await.unwrap()).await.unwrap();
        playlist
    }

    /// The whole build path against a REAL sqlite database: a catalogue
    /// lands as artists, albums, tracks and a cached cover; a second sync
    /// rewrites what changed IN PLACE (ids survive), and sweeps what the
    /// server no longer has.
    #[tokio::test]
    async fn a_catalogue_builds_then_resyncs_in_place() {
        let dir = std::env::temp_dir().join(format!("wr-remote-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_SUBSONIC, "music").await;
        assert!(is_remote(&pool, "lib1").await);
        assert_eq!(library_server(&pool, "lib1").await.unwrap(), ("srv1".to_string(), false));

        let catalogue = |first_title: &str, with_second: bool| {
            let mut out = vec![album(serde_json::json!({
                "id": "al1", "name": "First", "artist": "Solo Artist", "year": 1999,
                "song": [
                    {"id": "s1", "title": first_title, "track": 1, "duration": 100, "suffix": "mp3", "bitRate": 320},
                    {"id": "s2", "title": "Two", "track": 2, "duration": 200, "suffix": "mp3", "bitRate": 320}
                ]
            }))];
            if with_second {
                out.push(album(serde_json::json!({
                    "id": "al2", "name": "Joint", "artists": [{"name": "Left"}, {"name": "Right"}],
                    "song": [{"id": "s3", "title": "Three", "track": 1, "artists": [{"name": "Left"}, {"name": "Right"}]}]
                })));
            }
            out
        };
        let build = |fetched: &[subsonic::Album], cover: Option<(String, PathBuf)>| {
            let c = subsonic_catalogue("lib1", &dir, fetched);
            let mut albums: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
            albums[0].cover_files = Some(cover.into_iter().collect());
            (albums, c.tracks)
        };
        let cancel = AtomicBool::new(false);

        // The sync puts the cover's bytes into the album's cache folder.
        let cover_dir = dir.join("srv-al1").join("covers");
        std::fs::create_dir_all(&cover_dir).unwrap();
        let cover = cover_dir.join("c1.png");
        image::RgbImage::new(4, 4).save(&cover).unwrap();

        let (albums, tracks_said) = build(&catalogue("One", true), Some(("c1.png".to_string(), cover.clone())));
        crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, albums, Vec::new(), true)
            .await
            .unwrap();
        record_remote_tracks(&pool, "lib1", &tracks_said).await.unwrap();

        let artists: Vec<(String,)> = sqlx::query_as("SELECT title FROM artist ORDER BY title").fetch_all(&pool).await.unwrap();
        assert_eq!(
            artists.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(),
            vec!["Left", "Right", "Solo Artist"]
        );
        let tracks: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT id, title, file_path FROM track ORDER BY file_path").fetch_all(&pool).await.unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].2, "wrsrv://lib1/s1");
        let (album1,): (i64,) = sqlx::query_as("SELECT id FROM album WHERE title = 'First'").fetch_one(&pool).await.unwrap();
        let joint: Vec<(String,)> = sqlx::query_as(
            "SELECT ac.name FROM album_artist_credit ac JOIN album al ON al.id = ac.album_id
             WHERE al.title = 'Joint' ORDER BY ac.position",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(joint.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), vec!["Left", "Right"]);
        let (covers,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM cached_images WHERE library_id = 'lib1' AND entry_folder_path = 'srv-al1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(covers, 1);
        assert!(dir.join("srv-al1").join("covers_thumb").join("c1.png").is_file());
        let (stored,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM remote_track").fetch_one(&pool).await.unwrap();
        assert_eq!(stored, 3);

        // Second sync: a song was retitled on the server, an album is gone.
        let (albums, _) = build(&catalogue("One (Remastered)", false), Some(("c1.png".to_string(), cover.clone())));
        crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, albums, Vec::new(), true)
            .await
            .unwrap();
        let after: Vec<(i64, String, String)> =
            sqlx::query_as("SELECT id, title, file_path FROM track ORDER BY file_path").fetch_all(&pool).await.unwrap();
        assert_eq!(after.len(), 2, "the vanished album's track is swept");
        assert_eq!(after[0].0, tracks[0].0, "a track keeps its row across syncs");
        assert_eq!(after[0].1, "One (Remastered)");
        assert_eq!(after[1].0, tracks[1].0);
        let (album1_again,): (i64,) = sqlx::query_as("SELECT id FROM album WHERE title = 'First'").fetch_one(&pool).await.unwrap();
        assert_eq!(album1_again, album1, "an album keeps its row across syncs");
        let artists: Vec<(String,)> = sqlx::query_as("SELECT title FROM artist ORDER BY title").fetch_all(&pool).await.unwrap();
        assert_eq!(artists.iter().map(|a| a.0.as_str()).collect::<Vec<_>>(), vec!["Solo Artist"]);
        assert!(cover.is_file(), "an unchanged cover is left alone");

        // A file rescan must refuse: with no folders it would sweep everything.
        let refused = crate::music::rescan_music_library(RescanReport::Silent, &pool, "lib1", &[], &dir, &cancel, None).await;
        assert!(refused.is_err());
        let (left,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM track").fetch_one(&pool).await.unwrap();
        assert_eq!(left, 2);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sync makes the library's hearts the server's — one level — and
    /// leaves alone a heart clicked while the server was being read.
    #[tokio::test]
    async fn hearts_follow_the_server() {
        async fn sync(pool: &SqlitePool, dir: &Path, starred: &[&str], read_from: Instant) {
            let songs: Vec<serde_json::Value> = ["s1", "s2", "s3"]
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    let mut song = serde_json::json!({"id": id, "title": format!("Song {id}"), "track": i + 1});
                    if starred.contains(id) {
                        song["starred"] = "2024-05-01T10:00:00Z".into();
                    }
                    song
                })
                .collect();
            let fetched = vec![album(serde_json::json!({"id": "al1", "name": "First", "artist": "Solo", "song": songs}))];
            let c = subsonic_catalogue("lib1", dir, &fetched);
            let albums: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
            let cancel = AtomicBool::new(false);
            crate::music::reconcile_scanned(&RescanReport::Silent, pool, "lib1", dir, &cancel, None, albums, Vec::new(), true)
                .await
                .unwrap();
            record_remote_tracks(pool, "lib1", &c.tracks).await.unwrap();
            record_hearts(pool, "lib1", &c.tracks, read_from).await.unwrap();
        }
        async fn hearts(pool: &SqlitePool) -> Vec<(String, String)> {
            sqlx::query_as(
                "SELECT t.file_path, tl.level FROM track_loved tl JOIN track t ON t.id = tl.track_id ORDER BY t.file_path",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        }
        let liked = |ids: &[&str]| -> Vec<(String, String)> {
            ids.iter().map(|id| (format!("wrsrv://lib1/{id}"), "liked".to_string())).collect()
        };

        let dir = std::env::temp_dir().join(format!("wr-remote-hearts-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_SUBSONIC, "music").await;

        sync(&pool, &dir, &["s1", "s2"], Instant::now()).await;
        assert_eq!(hearts(&pool).await, liked(&["s1", "s2"]));

        // The server is the truth: a heart it doesn't have goes, and a
        // level it can't hold becomes the one it can.
        sqlx::query("UPDATE track_loved SET level = 'loved'").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO track_loved (track_id, level) SELECT id, 'loved' FROM track WHERE file_path = 'wrsrv://lib1/s3'")
            .execute(&pool)
            .await
            .unwrap();
        sync(&pool, &dir, &["s2"], Instant::now()).await;
        assert_eq!(hearts(&pool).await, liked(&["s2"]));

        // A heart clicked after the sync began reading: what was read is
        // older than the click, so the click stands.
        let read_from = Instant::now();
        let (s1,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE file_path = 'wrsrv://lib1/s1'").fetch_one(&pool).await.unwrap();
        sqlx::query("INSERT INTO track_loved (track_id, level) VALUES (?, 'liked')").bind(s1).execute(&pool).await.unwrap();
        HEART_WRITES.lock().unwrap().insert(s1, Instant::now());
        sync(&pool, &dir, &[], read_from).await;
        assert_eq!(hearts(&pool).await, liked(&["s1"]));
        // The next sync read the server after the click, so its answer wins.
        sync(&pool, &dir, &[], Instant::now()).await;
        assert!(hearts(&pool).await.is_empty());
        assert!(!HEART_WRITES.lock().unwrap().contains_key(&s1));

        // A local file's heart is nobody else's business.
        assert_eq!(set_track_heart(&pool, 999_999, true).await, Ok(false));

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Jellyfin catalogue through the same build: albums, a tag-only
    /// album and loose tracks all land, and a second sync keeps their rows.
    #[tokio::test]
    async fn a_jellyfin_catalogue_builds_with_loose_tracks() {
        let dir = std::env::temp_dir().join(format!("wr-remote-jf-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        let albums = items(serde_json::json!([
            {"Id": "alb1", "Name": "Lateralus", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Tool"}], "ProductionYear": 2001}
        ]));
        let songs = items(serde_json::json!([
            {"Id": "s1", "Name": "The Grudge", "AlbumId": "alb1", "Album": "Lateralus", "IndexNumber": 1, "Artists": ["Tool"]},
            {"Id": "s2", "Name": "Loose One", "Artists": ["Somebody"]}
        ]));
        let cancel = AtomicBool::new(false);
        let mut ids: Vec<Vec<(i64, String)>> = Vec::new();
        for _ in 0..2 {
            let c = jellyfin_catalogue("lib1", &dir, &albums, &songs);
            let scanned: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
            crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, scanned, c.loose, true)
                .await
                .unwrap();
            record_remote_tracks(&pool, "lib1", &c.tracks).await.unwrap();
            ids.push(sqlx::query_as("SELECT id, title FROM track ORDER BY title").fetch_all(&pool).await.unwrap());
        }
        assert_eq!(ids[0].iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), vec!["Loose One", "The Grudge"]);
        assert_eq!(ids[0], ids[1], "tracks keep their rows across syncs");
        let (albums_built,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM album WHERE title = 'Lateralus' AND release_date = '2001'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(albums_built, 1);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Release groups, without a server: two of the server's albums whose
    /// tags name one MusicBrainz release group are SUGGESTED (only where the
    /// plugin can take the answer); linked, they build as one album with a
    /// release each — the earliest one's row kept, every track's row kept —
    /// and come apart again when the group ends.
    #[tokio::test]
    async fn linked_releases_build_as_one_album_and_come_apart() {
        let dir = std::env::temp_dir().join(format!("wr-remote-groups-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        // Titles and years nothing else would pair: only the tags do.
        let albums = items(serde_json::json!([
            {"Id": "ALB2", "Name": "Erstes Licht", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Aurora Vale"}],
             "ProductionYear": 2011, "ImageTags": {"Primary": "t2"},
             "ProviderIds": {"MusicBrainzAlbum": "rel-2", "MusicBrainzReleaseGroup": "rg-1"}},
            {"Id": "alb1", "Name": "First Light", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Aurora Vale"}],
             "ProductionYear": 2001, "ImageTags": {"Primary": "t1"},
             "ProviderIds": {"MusicBrainzAlbum": "rel-1", "MusicBrainzReleaseGroup": "rg-1"}},
            {"Id": "alb3", "Name": "Collected", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Aurora Vale"}],
             "ProductionYear": 2015,
             "ProviderIds": {"MusicBrainzAlbum": "rel-3", "MusicBrainzReleaseGroup": "rg-2"}}
        ]));
        let songs = items(serde_json::json!([
            {"Id": "s1", "Name": "Dawn", "AlbumId": "alb1", "Album": "First Light", "IndexNumber": 1, "Artists": ["Aurora Vale"]},
            {"Id": "s2", "Name": "Noon", "AlbumId": "alb1", "Album": "First Light", "IndexNumber": 2, "Artists": ["Aurora Vale"]},
            {"Id": "s3", "Name": "Dawn", "AlbumId": "ALB2", "Album": "Erstes Licht", "IndexNumber": 1, "Artists": ["Aurora Vale"]},
            {"Id": "s4", "Name": "Noon", "AlbumId": "ALB2", "Album": "Erstes Licht", "IndexNumber": 2, "Artists": ["Aurora Vale"]},
            {"Id": "s5", "Name": "Dusk (Demo)", "AlbumId": "ALB2", "Album": "Erstes Licht", "IndexNumber": 3, "Artists": ["Aurora Vale"]},
            {"Id": "s6", "Name": "Dawn", "AlbumId": "alb3", "Album": "Collected", "IndexNumber": 1, "Artists": ["Aurora Vale"]}
        ]));
        let cancel = AtomicBool::new(false);
        // One sync, as sync_library runs it after reading the server.
        let sync = |groups: Vec<jellyfin::ReleaseGroup>| {
            let (pool, dir, albums, songs, cancel) = (&pool, &dir, &albums, &songs, &cancel);
            async move {
                let mut c = jellyfin_catalogue("lib1", dir, albums, songs);
                let linked = link_releases(&mut c, &groups);
                let more = c.more_covers.clone();
                let scanned: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
                let shape: Vec<(String, Vec<Option<String>>)> = scanned
                    .iter()
                    .map(|a| (a.key.clone(), a.releases.iter().map(|r| r.label.clone()).collect()))
                    .collect();
                crate::music::reconcile_scanned(&RescanReport::Silent, pool, "lib1", dir, cancel, None, scanned, c.loose, true)
                    .await
                    .unwrap();
                record_remote_tracks(pool, "lib1", &c.tracks).await.unwrap();
                save_release_groups(pool, "lib1", &linked).await.unwrap();
                crate::music_shape::refresh_hints(pool, "lib1").await.unwrap();
                (linked, shape, more)
            }
        };
        let album_id = |title: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT id FROM album WHERE title = ?").bind(title).fetch_optional(&pool).await.unwrap()
            }
        };
        let tracks = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i64, String)>("SELECT id, file_path FROM track ORDER BY file_path").fetch_all(&pool).await.unwrap()
            }
        };
        let hinted = || {
            let pool = pool.clone();
            async move {
                let hints = crate::music_shape::lite_hints(&pool, "lib1").await.unwrap();
                hints.into_iter().map(|h| (h.kind, h.confidence, h.member_ids)).collect::<Vec<_>>()
            }
        };

        // Nothing linked: three albums, as the server has them.
        let (linked, shape, _) = sync(Vec::new()).await;
        assert!(linked.is_empty());
        assert_eq!(shape.len(), 3);
        let (first, deluxe) = (album_id("First Light").await.unwrap(), album_id("Erstes Licht").await.unwrap());
        let before = tracks().await;
        assert_eq!(before.len(), 6);

        // The suggestion is there, and shown only where it has somewhere to
        // go: a server with the plugin, signed in as an administrator.
        assert_eq!(plugin_state(&pool, "lib1").await, PluginState::default());
        assert!(hinted().await.is_empty(), "no plugin, no banner");
        let heard = |can_edit: bool| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT OR REPLACE INTO server_plugin (server_id, version, api_version, features, can_edit)
                     VALUES ('srv1', '0.1.0.0', ?, '[\"release-groups\"]', ?)",
                )
                .bind(jellyfin::PLUGIN_API_VERSION)
                .bind(can_edit)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        heard(false).await;
        assert_eq!(plugin_state(&pool, "lib1").await, PluginState { release_groups: true, can_edit: false });
        assert!(hinted().await.is_empty(), "an ordinary account can't link, so it isn't asked");
        heard(true).await;
        let mut pair = vec![first, deluxe];
        pair.sort_unstable();
        assert_eq!(hinted().await, vec![("editions".to_string(), "high".to_string(), pair.clone())]);

        // Linked on the server, not yet refreshed here: the mirror alone
        // takes the suggestion away.
        save_release_groups(&pool, "lib1", &[("alb1".into(), "g1".into()), ("ALB2".into(), "g1".into())]).await.unwrap();
        let groups = album_groups(&pool, "lib1").await.unwrap();
        assert_eq!(groups.len(), 2);
        assert!(groups[&first].contains("g1") && groups[&deluxe].contains("g1"));
        crate::music_shape::refresh_hints(&pool, "lib1").await.unwrap();
        assert!(hinted().await.is_empty());

        // The refresh: one album, the earliest release first, the other as
        // release "2" — and a member the server no longer has is passed over.
        let group = jellyfin::ReleaseGroup {
            id: "g1".into(),
            albums: ["ALB1", "alb2", "gone"]
                .iter()
                .map(|id| jellyfin::ReleaseGroupAlbum { item_id: id.to_string(), name: None, missing: *id == "gone" })
                .collect(),
        };
        let (linked, shape, more) = sync(vec![group]).await;
        assert_eq!(linked, vec![("alb1".to_string(), "g1".to_string()), ("alb2".to_string(), "g1".to_string())]);
        assert_eq!(shape.len(), 2);
        let (key, labels) = shape.iter().find(|(_, labels)| labels.len() == 2).expect("an album of two releases");
        assert_eq!(key, "srv:alb1", "the album keeps its earliest release's key");
        assert_eq!(labels, &vec![None, Some("2".to_string())]);
        assert_eq!(more[key].len(), 1, "the second release brings its own cover");
        assert_eq!(album_id("First Light").await, Some(first), "the earliest release's album keeps its row");
        assert_eq!(album_id("Erstes Licht").await, None);
        let releases: Vec<(Option<String>, Option<String>)> =
            sqlx::query_as("SELECT label, mb_release_id FROM album_release WHERE album_id = ? ORDER BY id")
                .bind(first)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(releases.len(), 2);
        assert!(releases.iter().any(|r| r.1.as_deref() == Some("rel-1")) && releases.iter().any(|r| r.1.as_deref() == Some("rel-2")));
        let (in_album,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_entry me JOIN track t ON t.id = me.id WHERE me.parent_id = ?")
            .bind(first)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(in_album, 5);
        assert_eq!(tracks().await, before, "every track keeps its row");
        assert!(hinted().await.is_empty());
        assert_eq!(album_groups(&pool, "lib1").await.unwrap()[&first].len(), 1);

        // The group ends: the server's albums stand alone again, the tracks
        // still the same rows, and the suggestion is back.
        let (linked, shape, _) = sync(Vec::new()).await;
        assert!(linked.is_empty());
        assert_eq!(shape.len(), 3);
        assert_eq!(album_id("First Light").await, Some(first));
        let deluxe_again = album_id("Erstes Licht").await.expect("the second album is back");
        assert_eq!(tracks().await, before);
        let (left,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM album_release WHERE album_id = ?").bind(first).fetch_one(&pool).await.unwrap();
        assert_eq!(left, 1);
        let mut pair = vec![first, deluxe_again];
        pair.sort_unstable();
        assert_eq!(hinted().await, vec![("editions".to_string(), "high".to_string(), pair)]);
        assert!(album_groups(&pool, "lib1").await.unwrap().is_empty());

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A set's two disc folders, which the server keeps as two albums of
    /// one title: suggested as DISCS of one set (to fix in the files), not
    /// as editions to link — from the server's folders where it gave the
    /// tracks' paths, and from the disc numbers alone where it didn't.
    #[tokio::test]
    async fn disc_folders_a_server_keeps_as_albums_are_suggested_as_discs() {
        async fn hints_of(with_paths: bool) -> Vec<(String, String, String, String)> {
            let dir = std::env::temp_dir().join(format!("wr-remote-discs-test-{}-{with_paths}", std::process::id()));
            let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
            let albums = items(serde_json::json!([
                {"Id": "cd1", "Name": "The Hallows", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Desplat"}], "ProductionYear": 2010},
                {"Id": "cd2", "Name": "The Hallows", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Desplat"}], "ProductionYear": 2010},
                {"Id": "kid", "Name": "Kid A", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Radiohead"}], "ProductionYear": 2000}
            ]));
            let mut songs = serde_json::json!([
                {"Id": "s1", "Name": "Obliviate", "AlbumId": "cd1", "Album": "The Hallows", "IndexNumber": 1, "ParentIndexNumber": 1,
                 "Artists": ["Desplat"], "Path": "/media/music/Desplat/The Hallows (2010)/Soundtrack (CD 1)/01.flac"},
                {"Id": "s2", "Name": "Sky Battle", "AlbumId": "cd1", "Album": "The Hallows", "IndexNumber": 2, "ParentIndexNumber": 1,
                 "Artists": ["Desplat"], "Path": "/media/music/Desplat/The Hallows (2010)/Soundtrack (CD 1)/02.flac"},
                {"Id": "s3", "Name": "Voldemort", "AlbumId": "cd2", "Album": "The Hallows", "IndexNumber": 1, "ParentIndexNumber": 2,
                 "Artists": ["Desplat"], "Path": "/media/music/Desplat/The Hallows (2010)/Bonus (CD 2)/01.flac"},
                {"Id": "s4", "Name": "Idioteque", "AlbumId": "kid", "Album": "Kid A", "IndexNumber": 1,
                 "Artists": ["Radiohead"], "Path": "/media/music/Radiohead/Kid A/01.flac"}
            ]);
            if !with_paths {
                for song in songs.as_array_mut().unwrap() {
                    song.as_object_mut().unwrap().remove("Path");
                }
            }
            let c = jellyfin_catalogue("lib1", &dir, &albums, &items(songs));
            let scanned: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
            let cancel = AtomicBool::new(false);
            crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, scanned, c.loose, true)
                .await
                .unwrap();
            record_remote_tracks(&pool, "lib1", &c.tracks).await.unwrap();
            crate::music_shape::refresh_hints(&pool, "lib1").await.unwrap();
            let hints: Vec<(String, String, String, String)> =
                sqlx::query_as("SELECT kind, mode, confidence, reason FROM album_shape_hint WHERE library_id = 'lib1'")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            pool.close().await;
            let _ = std::fs::remove_dir_all(&dir);
            hints
        }

        let hints = hints_of(true).await;
        assert_eq!(hints.len(), 1, "{hints:?}");
        let (kind, mode, confidence, reason) = &hints[0];
        assert_eq!((kind.as_str(), mode.as_str(), confidence.as_str()), ("discs", "merge", "high"));
        assert!(reason.contains("inside one album folder"), "{reason}");

        let hints = hints_of(false).await;
        assert_eq!(hints.len(), 1, "{hints:?}");
        let (kind, mode, confidence, reason) = &hints[0];
        assert_eq!((kind.as_str(), mode.as_str(), confidence.as_str()), ("discs", "merge", "high"));
        assert!(reason.contains("disc number of its own"), "{reason}");
    }

    /// Coming apart, whichever is built first: the release that leaves a
    /// linked album is credited to an artist built BEFORE the one whose
    /// album stays, finds the combined row through its own folder — and
    /// must leave it to the album whose row it is.
    #[tokio::test]
    async fn a_release_leaving_a_linked_album_leaves_it_its_row() {
        let dir = std::env::temp_dir().join(format!("wr-remote-groups-order-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        let albums = items(serde_json::json!([
            {"Id": "alb1", "Name": "Night", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Zed"}], "ProductionYear": 2001},
            {"Id": "alb2", "Name": "Night (Live)", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Abe"}], "ProductionYear": 2011}
        ]));
        let songs = items(serde_json::json!([
            {"Id": "s1", "Name": "Dark", "AlbumId": "alb1", "Album": "Night", "IndexNumber": 1, "Artists": ["Zed"]},
            {"Id": "s2", "Name": "Dark", "AlbumId": "alb2", "Album": "Night (Live)", "IndexNumber": 1, "Artists": ["Abe"]}
        ]));
        let cancel = AtomicBool::new(false);
        let sync = |linked: bool| {
            let (pool, dir, albums, songs, cancel) = (&pool, &dir, &albums, &songs, &cancel);
            async move {
                let mut c = jellyfin_catalogue("lib1", dir, albums, songs);
                if linked {
                    let group = jellyfin::ReleaseGroup {
                        id: "g1".into(),
                        albums: ["alb1", "alb2"]
                            .iter()
                            .map(|id| jellyfin::ReleaseGroupAlbum { item_id: id.to_string(), name: None, missing: false })
                            .collect(),
                    };
                    assert_eq!(link_releases(&mut c, &[group]).len(), 2);
                }
                let scanned: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
                crate::music::reconcile_scanned(&RescanReport::Silent, pool, "lib1", dir, cancel, None, scanned, c.loose, true)
                    .await
                    .unwrap();
                record_remote_tracks(pool, "lib1", &c.tracks).await.unwrap();
                let albums: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT al.id, al.title FROM album al
                     WHERE NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id) ORDER BY al.title",
                )
                .fetch_all(pool)
                .await
                .unwrap();
                let tracks: Vec<(i64, String)> =
                    sqlx::query_as("SELECT id, file_path FROM track ORDER BY file_path").fetch_all(pool).await.unwrap();
                (albums, tracks)
            }
        };
        let (apart, tracks) = sync(false).await;
        assert_eq!(apart.iter().map(|a| a.1.as_str()).collect::<Vec<_>>(), vec!["Night", "Night (Live)"]);
        let night = apart[0].0;

        let (together, linked_tracks) = sync(true).await;
        assert_eq!(together, vec![(night, "Night".to_string())]);
        assert_eq!(linked_tracks, tracks);

        let (again, after) = sync(false).await;
        assert_eq!(again.len(), 2);
        assert_eq!(again[0], (night, "Night".to_string()), "the album that stays keeps its row");
        assert_eq!(after, tracks, "every track keeps its row");

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A SOUNDS library reads the same server catalogue as sounds: no
    /// albums, no artists, every song in the one pool with its own genres
    /// as its categories — and, with none, the folder the server files it
    /// in. A second read keeps the rows.
    #[tokio::test]
    async fn a_sounds_library_reads_songs_as_sounds() {
        let dir = std::env::temp_dir().join(format!("wr-remote-sounds-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        sqlx::query("INSERT INTO library_setting (library_id, key, value) VALUES ('lib1', 'kind', 'sounds')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(crate::commands::library_is_sounds(&pool, "lib1").await.unwrap());
        // The album carries a genre of its own that its songs don't: an
        // album's genres are not a sound's categories.
        let albums = items(serde_json::json!([
            {"Id": "alb1", "Name": "Weather", "Type": "MusicAlbum", "AlbumArtists": [{"Name": "Field Recordist"}], "Genres": ["Album Only"]}
        ]));
        let songs = items(serde_json::json!([
            {"Id": "s1", "Name": "Heavy Rain", "AlbumId": "alb1", "Album": "Weather", "IndexNumber": 1,
             "Artists": ["Field Recordist"], "Genres": ["Rain", "Ambient"], "Path": "/media/sounds/weather/heavy.mp3"},
            {"Id": "s2", "Name": "Creek", "Artists": ["Somebody"], "Path": "/media/sounds/water/creek.mp3"},
            {"Id": "s3", "Name": "Odd One", "Path": "/media/sounds/misc/odd.mp3"},
            {"Id": "s4", "Name": "Top One", "Path": "/media/sounds/top.mp3"}
        ]));
        let own: HashMap<String, Vec<String>> = songs
            .iter()
            .map(|s| (locator("lib1", &s.id), clean_genres(s.genres.iter().map(String::as_str))))
            .collect();
        let cancel = AtomicBool::new(false);
        let mut ids: Vec<Vec<(i64, String)>> = Vec::new();
        for _ in 0..2 {
            let c = sounds_catalogue(jellyfin_catalogue("lib1", &dir, &albums, &songs), &own);
            assert!(c.albums.is_empty(), "no albums in a sounds library");
            assert_eq!(c.loose.len(), 4);
            assert!(c.loose.iter().all(|t| t.sound && t.artist.is_none() && t.credits.is_empty() && t.album.is_empty()));
            crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, Vec::new(), c.loose, true)
                .await
                .unwrap();
            record_remote_tracks(&pool, "lib1", &c.tracks).await.unwrap();
            ids.push(sqlx::query_as("SELECT id, title FROM track ORDER BY title").fetch_all(&pool).await.unwrap());
        }
        assert_eq!(
            ids[0].iter().map(|t| t.1.as_str()).collect::<Vec<_>>(),
            vec!["Creek", "Heavy Rain", "Odd One", "Top One"]
        );
        assert_eq!(ids[0], ids[1], "sounds keep their rows across reads");

        // Every one sits in a sound-marked container; nothing is an artist
        // or an album anyone would see.
        let (outside,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM track t JOIN media_entry me ON me.id = t.id
             WHERE NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = me.parent_id)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(outside, 0);
        let (artists,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM artist").fetch_one(&pool).await.unwrap();
        assert_eq!(artists, 0, "no creator is kept");
        let (shown_albums,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM album a
             WHERE NOT EXISTS (SELECT 1 FROM sound_album sa WHERE sa.album_id = a.id)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(shown_albums, 0);

        // Its own genres are its categories; the album's are not.
        let own_genres: Vec<(String, String)> = sqlx::query_as(
            "SELECT t.title, g.name FROM track_genre tg
             JOIN track t ON t.id = tg.track_id JOIN genre g ON g.id = tg.genre_id
             ORDER BY t.title, g.name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            own_genres,
            vec![
                ("Heavy Rain".to_string(), "Ambient".to_string()),
                ("Heavy Rain".to_string(), "Rain".to_string())
            ]
        );

        // With no genre: the folder it sits in, below the one they all
        // share. The top folder and anything under "misc" say nothing.
        let wanted: Vec<(i64, String)> = ids[0].iter().map(|(id, _)| (*id, String::new())).collect();
        let folders = crate::music::sound_folder_categories(&pool, "lib1", &wanted).await.unwrap();
        let by_title: HashMap<&str, &str> = ids[0]
            .iter()
            .filter_map(|(id, title)| folders.get(id).map(|f| (title.as_str(), f.as_str())))
            .collect();
        assert_eq!(by_title.get("Creek"), Some(&"water"));
        assert_eq!(by_title.get("Heavy Rain"), Some(&"weather"), "the page prefers its genres; the folder is still known");
        assert_eq!(by_title.get("Odd One"), None);
        assert_eq!(by_title.get("Top One"), None);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Removes the live test's saved sign-in however the test ends.
    struct ForgetOnDrop(&'static str);
    impl Drop for ForgetOnDrop {
        fn drop(&mut self) {
            CLIENTS.lock().unwrap_or_else(|e| e.into_inner()).remove(self.0);
            drop_secret(self.0);
        }
    }

    /// LIVE, opt-in: a real server named by the environment, through the
    /// whole path — telling what kind it is, signing in, the sign-in
    /// saved and read back from the OS store, its libraries listed, a
    /// library built from them, and something played from it.
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_FORMAT   "music" (default) or "video"
    ///   WR_LIVE_SERVER_TAKE     how many albums to build (music, default 20)
    ///
    ///   cargo test --lib remote::tests::live -- --ignored --nocapture
    ///
    /// It only reads from the server. The one thing it writes outside its
    /// temp folder is a password-store entry, which it removes again. The
    /// player part runs with no audio or video output.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER and _PASS"]
    async fn live_server_syncs_and_plays() {
        let var = |k: &str| std::env::var(k).ok();
        let (Some(url), Some(user)) = (var("WR_LIVE_SERVER_URL").filter(|v| !v.is_empty()), var("WR_LIVE_SERVER_USER").filter(|v| !v.is_empty())) else {
            eprintln!("skipped: no server named in the environment");
            return;
        };
        let pass = var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        let video = var("WR_LIVE_SERVER_FORMAT").as_deref() == Some("video");
        let format = if video { "video" } else { "music" };
        let take: usize = var("WR_LIVE_SERVER_TAKE").and_then(|n| n.parse().ok()).unwrap_or(20);
        const SRV: &str = "wr-live-test";
        const LIB: &str = "wr-live-lib";

        let dir = std::env::temp_dir().join(format!("wr-remote-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();

        // Sign-in, then the same sign-in rebuilt from what was SAVED — the
        // row and the secret in the OS store.
        let connected = connect(&url, &user, &pass, None).await.expect("sign-in");
        eprintln!("server: {} — {} (admin: {})", connected.kind, connected.product, connected.is_admin);
        let kind = connected.kind;
        let _cleanup = ForgetOnDrop(SRV);
        save_server(&pool, SRV, connected, true).await.expect("saving the server");
        CLIENTS.lock().unwrap().remove(SRV);
        let server = server_client(&pool, SRV).await.expect("the sign-in comes back from the password store");
        if let Server::Jellyfin(c) = &*server {
            c.check().await.expect("the restored sign-in works");
        }

        let views = list_views(&pool, SRV).await.expect("the server's libraries");
        for v in &views {
            eprintln!("  library: {} [{}] -> {:?} {}", v.name, v.kind, v.format, v.note.clone().unwrap_or_default());
        }
        let chosen: Vec<ServerView> = views.into_iter().filter(|v| v.format.as_deref() == Some(format)).collect();
        assert!(!chosen.is_empty(), "the server has no {format} library this account can see");
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Live', ?, ?)")
            .bind(LIB)
            .bind(format)
            .bind(kind)
            .execute(&pool)
            .await
            .unwrap();
        let ids: Vec<String> = chosen.iter().map(|v| v.id.clone()).collect();
        let checked = checked_views(&pool, SRV, format, &ids).await.expect("the chosen libraries check out");
        attach_views(&pool, LIB, SRV, &checked).await.unwrap();
        assert!(!crate::commands::library_online_metadata(&pool, LIB).await.unwrap());
        let cancel = AtomicBool::new(false);

        let path: String = if video {
            let Server::Jellyfin(client) = &*server else { panic!("video needs a Jellyfin server") };
            let selected = selected_views(&pool, LIB).await.unwrap();
            let notes = crate::remote_video::sync_with(&|_, _, _, _| {}, &pool, LIB, &dir, &cancel, client, &selected)
                .await
                .expect("the video catalogue builds");
            for n in &notes {
                eprintln!("  note: {n}");
            }
            let count = |sql: &'static str| {
                let pool = pool.clone();
                async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap() }
            };
            let (movies, shows, seasons, episodes, covers, people) = (
                count("SELECT COUNT(*) FROM movie").await,
                count("SELECT COUNT(*) FROM show").await,
                count("SELECT COUNT(*) FROM season").await,
                count("SELECT COUNT(*) FROM episode").await,
                count("SELECT COUNT(*) FROM cached_images WHERE image_type = 'cover'").await,
                count("SELECT COUNT(*) FROM person").await,
            );
            eprintln!("built {movies} movies, {shows} shows, {seasons} seasons, {episodes} episodes, {covers} posters, {people} people");
            assert!(movies + episodes > 0, "nothing playable was built");
            // A second sync changes nothing and keeps every row.
            let before: Vec<(i64,)> = sqlx::query_as("SELECT id FROM media_entry ORDER BY id").fetch_all(&pool).await.unwrap();
            crate::remote_video::sync_with(&|_, _, _, _| {}, &pool, LIB, &dir, &cancel, client, &selected)
                .await
                .expect("the second sync");
            let after: Vec<(i64,)> = sqlx::query_as("SELECT id FROM media_entry ORDER BY id").fetch_all(&pool).await.unwrap();
            assert_eq!(before, after, "entries keep their rows across syncs");
            if movies > 0 {
                let (id,): (i64,) = sqlx::query_as("SELECT id FROM movie ORDER BY id LIMIT 1").fetch_one(&pool).await.unwrap();
                crate::remote_video::movie_locator(&pool, LIB, id).await.expect("a movie's locator")
            } else {
                sqlx::query_scalar("SELECT file_path FROM episode ORDER BY id LIMIT 1").fetch_one(&pool).await.unwrap()
            }
        } else {
            // Music: read everything, build the first few albums.
            let mut catalogue = match &*server {
                Server::Subsonic(client) => {
                    let mut listed = Vec::new();
                    for id in &ids {
                        listed.extend(client.all_albums(Some(id), |_| {}).await.expect("album list"));
                    }
                    assert!(!listed.is_empty(), "the server lists no albums");
                    let mut fetched = Vec::new();
                    for a in listed.iter().take(take) {
                        fetched.push(client.album(&a.id).await.expect("an album with its songs"));
                    }
                    subsonic_catalogue(LIB, &dir, &fetched)
                }
                Server::Jellyfin(client) => {
                    let (mut albums, mut songs) = (Vec::new(), Vec::new());
                    for id in &ids {
                        albums.extend(client.all_items(id, "MusicAlbum", "ProviderIds,Genres", false, |_, _| {}).await.expect("albums"));
                        songs.extend(
                            client
                                .all_items(id, "Audio", "ProviderIds,Genres,MediaSources,Path", true, |_, _| {})
                                .await
                                .expect("songs"),
                        );
                    }
                    eprintln!("server has {} albums, {} songs", albums.len(), songs.len());
                    jellyfin_catalogue(LIB, &dir, &albums, &songs)
                }
            };
            catalogue.albums.truncate(take);
            let mut covers = 0usize;
            for (album, cover) in catalogue.albums.iter_mut() {
                let Some(cover) = cover.clone().filter(|_| covers < 3) else { continue };
                if let Some(bytes) = fetch_cover(&server, &cover).await {
                    let cover_dir = dir.join(&album.folder_rel).join("covers");
                    std::fs::create_dir_all(&cover_dir).unwrap();
                    let name = format!("{}.{}", cover.stem(), image_extension(&bytes));
                    let path = cover_dir.join(&name);
                    std::fs::write(&path, &bytes).unwrap();
                    album.cover_files = Some(vec![(name, path)]);
                    covers += 1;
                }
            }
            let want_tracks: usize =
                catalogue.albums.iter().map(|(a, _)| a.releases[0].tracks.len()).sum::<usize>() + catalogue.loose.len();
            assert!(want_tracks > 0, "none of the albums read had songs");
            let albums: Vec<ScannedAlbum> = catalogue.albums.into_iter().map(|(a, _)| a).collect();
            let want_albums = albums.len();
            crate::music::reconcile_scanned(&RescanReport::Silent, &pool, LIB, &dir, &cancel, None, albums, catalogue.loose, true)
                .await
                .expect("the catalogue builds");
            record_remote_tracks(&pool, LIB, &catalogue.tracks).await.unwrap();
            let count = |sql: &'static str| {
                let pool = pool.clone();
                async move { sqlx::query_scalar::<_, i64>(sql).fetch_one(&pool).await.unwrap() }
            };
            let (got_albums, got_tracks, got_artists, got_covers) = (
                count("SELECT COUNT(*) FROM album").await,
                count("SELECT COUNT(*) FROM track").await,
                count("SELECT COUNT(*) FROM artist").await,
                count("SELECT COUNT(*) FROM cached_images WHERE image_type = 'cover'").await,
            );
            eprintln!(
                "read {want_albums} albums / {want_tracks} songs -> built {got_albums} albums, {got_tracks} tracks, {got_artists} artists, {got_covers} covers (of {covers} fetched)"
            );
            assert_eq!(got_tracks as usize, want_tracks, "every song became a track");
            assert_eq!(got_covers as usize, covers);
            let (track_id, path): (i64, String) =
                sqlx::query_as("SELECT id, file_path FROM track ORDER BY id LIMIT 1").fetch_one(&pool).await.unwrap();
            assert_eq!(crate::music_player::fresh_track_path(&pool, track_id).await.as_deref(), Some(path.as_str()));
            path
        };

        // Playback: a locator becomes a stream address the server answers
        // with media, and the bundled player can open.
        assert!(is_locator(&path));
        let stream = playable(&pool, &path).await.expect("a stream address");
        assert_eq!(queue_path(stream.clone()), path);
        assert!(!shown_name(stream.clone()).contains("ApiKey"));
        let resp = reqwest::Client::new()
            .get(&stream)
            .header(reqwest::header::RANGE, "bytes=0-65535")
            .send()
            .await
            .expect("the stream answers");
        let content_type =
            resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        eprintln!("stream: {} {content_type}", resp.status().as_u16());
        assert!(resp.status().is_success());

        let duration = tokio::task::spawn_blocking(move || -> Result<f64, String> {
            let lib_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("lib");
            let mpv = crate::mpv::MpvHandle::new(&[lib_dir.as_path()])?;
            for (k, v) in [("vo", "null"), ("ao", "null"), ("ytdl", "no"), ("idle", "yes"), ("keep-open", "yes"), ("pause", "yes")] {
                let _ = mpv.set_option_string(k, v);
            }
            mpv.initialize()?;
            mpv.command(&["loadfile", &stream])?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(40);
            while std::time::Instant::now() < deadline {
                // mpv's real event ids (see music_player.rs): 8 = file loaded, 7 = end of file.
                match mpv.wait_event(1.0).event_id {
                    8 => return Ok(mpv.get_property_double("duration").unwrap_or(0.0)),
                    7 => return Err("the player couldn't open the stream".to_string()),
                    _ => {}
                }
            }
            Err("the player never finished opening the stream".to_string())
        })
        .await
        .unwrap()
        .expect("the player opens the stream");
        eprintln!("player: opened, duration {duration:.0}s");
        assert!(duration > 0.0);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE, opt-in: release groups end to end against a Jellyfin server
    /// that runs the waverunner plugin, signed in as an administrator — the
    /// real sync, the real link and unlink. It needs two albums whose tags
    /// name one MusicBrainz release group and a different release each, and
    /// no release groups on the server yet.
    ///
    ///   WR_LIVE_PLUGIN_URL, WR_LIVE_PLUGIN_USER, WR_LIVE_PLUGIN_PASS
    ///
    ///   cargo test --lib remote::tests::live_plugin -- --ignored --nocapture
    ///
    /// It WRITES to the server's plugin: it links those two albums, and
    /// ends the link again. For a throwaway server (jellyfin-test), never
    /// one somebody uses. Outside its temp folder it also writes a
    /// password-store entry, which it removes again.
    #[tokio::test]
    #[ignore = "needs a Jellyfin server with the plugin: set WR_LIVE_PLUGIN_URL, _USER and _PASS"]
    async fn live_plugin_links_releases() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user)) = (var("WR_LIVE_PLUGIN_URL"), var("WR_LIVE_PLUGIN_USER")) else {
            eprintln!("skipped: no server named in the environment");
            return;
        };
        let pass = var("WR_LIVE_PLUGIN_PASS").unwrap_or_default();
        const SRV: &str = "wr-live-plugin";
        const LIB: &str = "wr-live-plugin-lib";
        let dir = std::env::temp_dir().join(format!("wr-remote-plugin-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();

        let connected = connect(&url, &user, &pass, None).await.expect("sign-in");
        assert_eq!(connected.kind, SOURCE_JELLYFIN, "the plugin is a Jellyfin plugin");
        let _cleanup = ForgetOnDrop(SRV);
        save_server(&pool, SRV, connected, true).await.expect("saving the server");
        let server = server_client(&pool, SRV).await.expect("the saved sign-in");
        let Server::Jellyfin(client) = &*server else { panic!("a Jellyfin server") };
        let chosen: Vec<ServerView> =
            list_views(&pool, SRV).await.expect("the server's libraries").into_iter().filter(|v| v.format.as_deref() == Some("music")).collect();
        assert!(!chosen.is_empty(), "the server has no music library this account can see");
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Live', 'music', ?)")
            .bind(LIB)
            .bind(SOURCE_JELLYFIN)
            .execute(&pool)
            .await
            .unwrap();
        let ids: Vec<String> = chosen.iter().map(|v| v.id.clone()).collect();
        let checked = checked_views(&pool, SRV, "music", &ids).await.expect("the chosen libraries check out");
        attach_views(&pool, LIB, SRV, &checked).await.unwrap();
        let views = selected_views(&pool, LIB).await.unwrap();
        let cancel = AtomicBool::new(false);

        assert!(
            client.release_groups().await.expect("the plugin answers").is_empty(),
            "this server already has release groups — the test is for a throwaway server"
        );
        let sync = || {
            let (pool, dir, cancel, server, views) = (&pool, &dir, &cancel, &server, &views);
            async move {
                let began = Instant::now();
                let notes = sync_music(&RescanReport::Silent, pool, LIB, dir, cancel, server, views).await.expect("the sync");
                (notes, began.elapsed())
            }
        };
        let tracks = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i64, String)>("SELECT id, file_path FROM track ORDER BY file_path").fetch_all(&pool).await.unwrap()
            }
        };
        let albums = || {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i64, String, i64)>(
                    "SELECT al.id, al.title, (SELECT COUNT(*) FROM album_release ar WHERE ar.album_id = al.id)
                     FROM album al WHERE NOT EXISTS (SELECT 1 FROM loose_album la WHERE la.album_id = al.id)
                     ORDER BY al.title",
                )
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };

        // As the server has it: every album on its own, and the pair the
        // tags name as one release group suggested.
        let (notes, took) = sync().await;
        eprintln!("first sync: {took:.1?}, notes {notes:?}");
        let state = plugin_state(&pool, LIB).await;
        eprintln!("plugin: {state:?}");
        assert!(state.release_groups && state.can_edit, "the server needs the plugin and an administrator's sign-in");
        let apart = albums().await;
        eprintln!("albums: {apart:?}");
        assert!(apart.iter().all(|a| a.2 == 1));
        let before = tracks().await;
        let hints = crate::music_shape::lite_hints(&pool, LIB).await.unwrap();
        for h in &hints {
            eprintln!("  hint: {} / {} / {} — {} {:?}", h.kind, h.mode, h.confidence, h.reason, h.member_ids);
        }
        let hint = hints
            .iter()
            .find(|h| h.kind == "editions" && h.reason.contains("MusicBrainz release group"))
            .expect("two albums tagged as releases of one group are suggested")
            .clone();
        assert_eq!((hint.member_ids.len(), hint.confidence.as_str()), (2, "high"));

        // Accepting it: the link is made on the server, and the suggestion
        // goes at once.
        link_on_server(&pool, LIB, &hint.member_ids).await.expect("linking");
        let groups = client.release_groups().await.unwrap();
        eprintln!("server groups: {groups:?}");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].albums.len(), 2);
        assert!(crate::music_shape::lite_hints(&pool, LIB).await.unwrap().iter().all(|h| h.key != hint.key));
        assert_eq!(albums().await, apart, "nothing is rebuilt until the library is refreshed");

        // The refresh builds them as one album: the earlier release's row,
        // two releases, each with its own cover, every track the same row.
        let (_, took) = sync().await;
        let together = albums().await;
        eprintln!("refresh: {took:.1?}, albums: {together:?}");
        assert_eq!(together.len(), apart.len() - 1);
        let kept: Vec<&(i64, String, i64)> = together.iter().filter(|a| hint.member_ids.contains(&a.0)).collect();
        assert_eq!(kept.len(), 1, "one of the two rows stays");
        let (album_id, title, releases) = kept[0].clone();
        assert_eq!(releases, 2);
        let rows: Vec<(i64, Option<String>, String, Option<String>, i64)> = sqlx::query_as(
            "SELECT ar.id, ar.label, ar.folder_path, ar.title,
                    (SELECT COUNT(*) FROM track_release tr WHERE tr.release_id = ar.id)
             FROM album_release ar WHERE ar.album_id = ? ORDER BY ar.is_default DESC, ar.id",
        )
        .bind(album_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        eprintln!("“{title}” releases: {rows:?}");
        assert_eq!(rows[0].1, None, "the default release stores no label");
        assert_eq!(rows[1].1.as_deref(), Some("2"));
        let mut shown: Vec<String> = Vec::new();
        for row in &rows {
            let covers = crate::music::release_covers(&pool, album_id, Some(row.0)).await.unwrap();
            eprintln!("  release {} covers: {:?}", row.0, covers.covers.iter().map(|c| &c.path).collect::<Vec<_>>());
            assert_eq!(covers.covers.len(), 1, "each release shows its own cover and no other");
            shown.push(covers.covers[0].path.clone());
        }
        assert_ne!(shown[0], shown[1]);
        assert_eq!(tracks().await, before, "every track keeps its row");
        assert!(crate::music_shape::lite_hints(&pool, LIB).await.unwrap().iter().all(|h| !h.member_ids.contains(&album_id)));
        assert_eq!(album_groups(&pool, LIB).await.unwrap()[&album_id].len(), 1);

        // Unchanged, a refresh leaves it exactly so.
        let (_, took) = sync().await;
        eprintln!("refresh with nothing changed: {took:.1?}");
        assert_eq!(albums().await, together);
        assert_eq!(tracks().await, before);

        // Separated again: the link ends on the server, and the refresh
        // brings back both albums — the tracks still the same rows.
        unlink_on_server(&pool, LIB, album_id).await.expect("separating");
        assert!(client.release_groups().await.unwrap().is_empty());
        let (_, took) = sync().await;
        let again = albums().await;
        eprintln!("refresh after separating: {took:.1?}, albums: {again:?}");
        assert_eq!(again.len(), apart.len());
        assert!(again.iter().all(|a| a.2 == 1));
        assert!(again.iter().any(|a| a.0 == album_id), "the album that stayed keeps its row");
        assert_eq!(tracks().await, before);
        assert!(crate::music_shape::lite_hints(&pool, LIB)
            .await
            .unwrap()
            .iter()
            .any(|h| h.kind == "editions" && h.member_ids.contains(&album_id)));
        assert!(album_groups(&pool, LIB).await.unwrap().is_empty());

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE, opt-in: music quality end to end against a real server of
    /// either kind, with the bundled player (no sound) — a song handed over
    /// as the original, then as the reduced quality, which the player must
    /// open as Opus with the track's real length and be able to jump
    /// around in.
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_SONG   a song's id, bigger than 160 kbps
    ///
    ///   cargo test --lib remote::tests::live_server_plays_reduced -- --ignored --nocapture
    ///
    /// It only reads from the server (and asks it to convert). The one
    /// thing it writes outside its temp folder is a password-store entry,
    /// which it removes again.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER, _PASS and _SONG"]
    async fn live_server_plays_reduced_music() {
        use crate::music_quality;
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(song)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_SONG"))
        else {
            eprintln!("skipped: no server or song named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        const SRV: &str = "wr-live-musicq";
        const LIB: &str = "wr-live-musicq-lib";

        let dir = std::env::temp_dir().join(format!("wr-musicq-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();

        let connected = connect(&url, &user, &pass, None).await.expect("sign-in");
        eprintln!("server: {} — {}", connected.kind, connected.product);
        let kind = connected.kind;
        let _cleanup = ForgetOnDrop(SRV);
        save_server(&pool, SRV, connected, true).await.expect("saving the server");
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Live', 'music', ?)")
            .bind(LIB)
            .bind(kind)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library_server_view (library_id, server_id, view_id, name, kind) VALUES (?, ?, 'v', 'Music', 'music')")
            .bind(LIB)
            .bind(SRV)
            .execute(&pool)
            .await
            .unwrap();
        let path = locator(LIB, &song);
        let set = |value: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
                    .bind(music_quality::SETTING)
                    .bind(value)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };

        // Nothing chosen: the original, known as such.
        let original = music_quality::stream(&pool, &path).await.expect("the original's address");
        assert!(original.remote && original.note.is_none());
        assert!(!music_quality::handed(&original.url).expect("it is on record").reduced);
        assert_eq!(queue_path(original.url.clone()), path);

        // Auto with nothing against the connection: still the original,
        // marked as one Auto may rescue — and the rescue is the reduced one.
        set("auto").await;
        let auto = music_quality::stream(&pool, &path).await.unwrap();
        let on_record = music_quality::handed(&auto.url).unwrap();
        assert!(on_record.auto && !on_record.reduced);
        let rescue = music_quality::reduced(&pool, &path).await.expect("the rescue's address");
        assert!(rescue.note.is_none(), "the server refused: {:?}", rescue.note);
        assert!(music_quality::handed(&rescue.url).unwrap().reduced);

        // The fixed choice: a different address for the same queue path.
        set("opus128").await;
        let reduced = music_quality::stream(&pool, &path).await.expect("the reduced address");
        assert!(reduced.note.is_none(), "the server refused: {:?}", reduced.note);
        let on_record = music_quality::handed(&reduced.url).unwrap();
        assert!(on_record.reduced && !on_record.auto);
        assert_ne!(reduced.url, original.url);
        assert_eq!(queue_path(reduced.url.clone()), path);
        assert_eq!(music_quality::playing(LIB, &song).map(|(converted, _)| converted), Some(true));

        let load = reduced.url.clone();
        let (codec, duration, landed, later) = tokio::task::spawn_blocking(move || -> Result<(Option<String>, f64, f64, f64), String> {
            let lib_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("lib");
            let mpv = crate::mpv::MpvHandle::new(&[lib_dir.as_path()])?;
            for (k, v) in [("vid", "no"), ("ao", "null"), ("ytdl", "no"), ("idle", "yes"), ("keep-open", "yes")] {
                let _ = mpv.set_option_string(k, v);
            }
            mpv.initialize()?;
            mpv.command(&["loadfile", &load])?;
            // mpv's real event ids (see music_player.rs): 8 = file loaded,
            // 7 = end of file, 21 = playing again after a seek.
            let wait_for = |want: u32, what: &str| -> Result<(), String> {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while std::time::Instant::now() < deadline {
                    match mpv.wait_event(1.0).event_id {
                        id if id == want => return Ok(()),
                        7 => return Err(format!("the stream ended while {what}")),
                        _ => {}
                    }
                }
                Err(format!("the player never finished {what}"))
            };
            wait_for(8, "opening the stream")?;
            let codec = mpv.get_property_string("current-tracks/audio/codec");
            let duration = mpv.get_property_double("duration").unwrap_or(0.0);
            let target = duration / 2.0;
            mpv.command(&["seek", &format!("{target:.3}"), "absolute+exact"])?;
            wait_for(21, "jumping to the middle")?;
            let landed = mpv.get_property_double("time-pos").unwrap_or(-1.0);
            // Landing isn't enough: a stream can report the new position
            // and then never play another second. Let it run.
            let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while std::time::Instant::now() < until {
                if mpv.wait_event(0.2).event_id == 7 {
                    return Err("the stream ended right after the jump".into());
                }
            }
            Ok((codec, duration, landed, mpv.get_property_double("time-pos").unwrap_or(-1.0)))
        })
        .await
        .unwrap()
        .expect("the player plays the reduced stream");
        eprintln!(
            "player: {codec:?}, {duration:.0}s long, landed at {landed:.1}s after a jump to the middle, at {later:.1}s four seconds on"
        );
        assert_eq!(codec.as_deref(), Some("opus"), "the server didn't send Opus");
        assert!(duration > 30.0, "no real length: {duration}");
        assert!((landed - duration / 2.0).abs() < 2.0, "the jump landed at {landed}");
        assert!(later - landed > 2.0, "it stopped playing after the jump: {landed} then {later}");

        // Everything handed over is let go of (nothing is that old yet, so
        // this only proves the call is harmless mid-play).
        music_quality::release_except(&pool, &[]).await;

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE, opt-in: video quality end to end against a real Jellyfin
    /// server, with the bundled player (no picture, no sound) — a file
    /// opened under a limit, the quality changed while it plays (down, up,
    /// back to the original), the menus, and the track switches.
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_ITEM   a video's id, 1080p or larger and over 4 Mbps
    ///
    ///   cargo test --lib remote::tests::live_server_quality -- --ignored --nocapture
    ///
    /// It only reads from the server (and asks it to convert), and writes
    /// nothing outside its temp folder — the sign-in stays in memory.
    #[tokio::test]
    #[ignore = "needs a server: set WR_LIVE_SERVER_URL, _USER, _PASS and _ITEM"]
    async fn live_server_quality_changes_while_playing() {
        use crate::quality;
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(item)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_ITEM"))
        else {
            eprintln!("skipped: no server or video named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        const SRV: &str = "wr-live-quality";
        const LIB: &str = "wr-live-quality-lib";

        let dir = std::env::temp_dir().join(format!("wr-quality-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::create_app_pool(&dir.join("t.db")).await.unwrap();

        let (client, _) = jellyfin::sign_in(&url, &user, &pass, "wr-live-test").await.expect("sign-in");
        let _cleanup = ForgetOnDrop(SRV);
        CLIENTS.lock().unwrap().insert(SRV.to_string(), Arc::new(Server::Jellyfin(client)));
        sqlx::query("INSERT INTO server (id, kind, name, url, username) VALUES (?, 'jellyfin', 'Live', ?, ?)")
            .bind(SRV)
            .bind(&url)
            .bind(&user)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library (id, name, format, source) VALUES (?, 'Live', 'video', 'jellyfin')")
            .bind(LIB)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO library_server_view (library_id, server_id, view_id, name, kind) VALUES (?, ?, 'v', 'Films', 'movies')")
            .bind(LIB)
            .bind(SRV)
            .execute(&pool)
            .await
            .unwrap();
        let path = locator(LIB, &item);
        let set = |value: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT OR REPLACE INTO settings (key, value) VALUES (?, ?)")
                    .bind(quality::SETTING)
                    .bind(value)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        let saved = || {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
                    .bind(quality::SETTING)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };

        // A limit the file is already under: the original, and it says why.
        set("2160:400000").await;
        let opened = quality::open(&pool, &path).await.expect("opening under a roomy limit");
        assert!(opened.note.is_none() && opened.options.is_empty());
        assert!(!opened.url.contains("m3u8"), "under the limit plays the original");
        assert_eq!(quality::stats_line().as_deref(), Some("original file (under the 4K · 400 Mbps limit)"));
        assert!(quality::converted_tracks().is_none());

        // A limit under the file: a conversion, known by its queue path.
        set("480:1500").await;
        let opened = quality::open(&pool, &path).await.expect("opening under a tight limit");
        assert!(opened.note.is_none(), "note: {:?}", opened.note);
        assert!(opened.url.contains("MaxWidth=854"), "the 480p step asks for its width");
        assert_eq!(queue_path(opened.url.clone()), path);
        assert!(!shown_name(opened.url.clone()).contains("ApiKey"));
        assert_eq!(quality::stats_line().as_deref(), Some("converted by the server to 480p · 1.5 Mbps"));

        // The player, as `play_file` loads it: at a resume point.
        let lib_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("lib");
        let mpv = crate::mpv::MpvHandle::new(&[lib_dir.as_path()]).unwrap();
        for (k, v) in [("vo", "null"), ("ao", "null"), ("ytdl", "no"), ("idle", "yes"), ("keep-open", "yes")] {
            let _ = mpv.set_option_string(k, v);
        }
        mpv.initialize().unwrap();
        let inner = Arc::new(crate::player::PlayerInner {
            mpv,
            shutdown: Arc::new(AtomicBool::new(false)),
            watch: Mutex::new(None),
            decode: Mutex::new(Default::default()),
            switch_started: Mutex::new(None),
            last_switch_ms: Mutex::new(None),
            phase: std::sync::atomic::AtomicU8::new(crate::player::PHASE_BETWEEN),
        });
        // Wait for the next file to start, open and show its first frame;
        // gives back where it is and how wide the picture is.
        let playing = |what: &'static str| {
            let inner = inner.clone();
            async move {
                tokio::task::spawn_blocking(move || -> Result<(f64, f64), String> {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
                    let (mut started, mut opened) = (false, false);
                    while std::time::Instant::now() < deadline {
                        // mpv's real event ids: 6 start, 7 end, 8 loaded, 21 first frame.
                        match inner.mpv.wait_event(1.0).event_id {
                            6 => (started, opened) = (true, false),
                            8 if started => opened = true,
                            7 if started && !opened => return Err("the player couldn't open the stream".to_string()),
                            21 if opened => {
                                let wait = std::time::Instant::now() + std::time::Duration::from_secs(10);
                                loop {
                                    let at = inner.mpv.get_property_double("time-pos");
                                    let width = inner.mpv.get_property_double("width");
                                    if let (Some(at), Some(width)) = (at, width) {
                                        return Ok((at, width));
                                    }
                                    if std::time::Instant::now() > wait {
                                        return Err(format!("no position or size after loading: {at:?} {width:?}"));
                                    }
                                    std::thread::sleep(std::time::Duration::from_millis(100));
                                }
                            }
                            _ => {}
                        }
                    }
                    Err("the player never showed a frame".to_string())
                })
                .await
                .unwrap()
                .unwrap_or_else(|e| panic!("{what}: {e}"))
            }
        };
        let mut options = vec!["start=30.000".to_string()];
        options.extend(opened.options.clone());
        inner.mpv.command(&["loadfile", &opened.url, "replace", "-1", &options.join(",")]).unwrap();
        let (at, width) = playing("the 480p conversion").await;
        eprintln!("480p · 1.5 Mbps: at {at:.1}s, {width:.0} wide");
        assert!((at - 30.0).abs() < 1.0, "starts at the resume point, was {at}");
        assert!(width <= 854.0);

        // The menu and the track lists for what is playing.
        let menu = quality::menu(&pool).await.unwrap().expect("a menu for a Jellyfin video");
        eprintln!("menu: {} | {:?}", menu.original, menu.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>());
        assert_eq!(menu.playing, "480:1500");
        assert!(!menu.auto && menu.original.starts_with("Original · "));
        assert!(menu.options.iter().any(|o| o.key == "720:4000"), "the file must be 720p or larger and over 4 Mbps");
        let tracks = quality::converted_tracks().expect("the server's track lists while converting");
        eprintln!("tracks: {}", serde_json::Value::Array(tracks.clone()));
        assert!(tracks.iter().any(|t| t["type"] == "audio" && t["selected"] == true));

        // Tracks on a conversion: the track already playing is no reload;
        // subtitles off is the player's own doing.
        let audio_on = tracks.iter().find(|t| t["type"] == "audio" && t["selected"] == true).unwrap()["id"].as_i64().unwrap();
        quality::select_track(None, &pool, inner.clone(), "audio", audio_on).await.unwrap();
        quality::select_track(None, &pool, inner.clone(), "sub", 0).await.unwrap();

        // Up a step while it plays: a reload where it was, and the choice kept.
        let before = inner.mpv.get_property_double("time-pos").unwrap();
        let menu = quality::change(None, &pool, Some(inner.clone()), "720:4000").await.unwrap().unwrap();
        assert_eq!(menu.playing, "720:4000");
        let (at, width) = playing("the 720p conversion").await;
        eprintln!("720p · 4 Mbps: was at {before:.1}s, now at {at:.1}s, {width:.0} wide");
        assert!((at - before).abs() < 1.5, "the change keeps the position: {before} -> {at}");
        assert!(width > 854.0 && width <= 1280.0);
        assert_eq!(saved().await, "720:4000");
        assert_eq!(queue_path(inner.mpv.get_property_string("path").unwrap()), path);

        // Back to the original while it plays.
        let before = inner.mpv.get_property_double("time-pos").unwrap();
        let menu = quality::change(None, &pool, Some(inner.clone()), "original").await.unwrap().unwrap();
        assert_eq!(menu.playing, "original");
        let (at, width) = playing("the original").await;
        eprintln!("original: was at {before:.1}s, now at {at:.1}s, {width:.0} wide");
        assert!((at - before).abs() < 1.5, "the change keeps the position: {before} -> {at}");
        assert!(width > 1280.0);
        assert_eq!(saved().await, "original");
        assert_eq!(quality::stats_line().as_deref(), Some("original file"));
        assert!(quality::converted_tracks().is_none());
        assert_eq!(queue_path(inner.mpv.get_property_string("path").unwrap()), path);

        // Tracks on the original are the player's own.
        quality::select_track(None, &pool, inner.clone(), "audio", 1).await.unwrap();
        quality::select_track(None, &pool, inner.clone(), "sub", 0).await.unwrap();
        assert_eq!(inner.mpv.get_property_string("sid").as_deref(), Some("no"));

        // Auto on a connection that carries the file: still the original,
        // nothing reloads, and the choice is kept.
        let menu = quality::change(None, &pool, Some(inner.clone()), "auto").await.unwrap().unwrap();
        eprintln!("auto: playing {}", menu.playing_label);
        assert!(menu.auto);
        assert_eq!(saved().await, "auto");

        // Letting go forgets the stream.
        quality::close(&pool).await;
        assert!(quality::menu(&pool).await.unwrap().is_none());
        assert!(quality::stats_line().is_none());

        let _ = inner.mpv.command(&["stop"]);
        drop(inner);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unchanged_song_keeps_its_stamp() {
        let json = serde_json::json!({
            "id": "al1", "name": "A", "artist": "X",
            "song": [{"id": "s1", "title": "One", "track": 1, "size": 10}]
        });
        let stamp = |v: serde_json::Value| {
            let mut seen = HashSet::new();
            subsonic_album("lib", Path::new("C:/cache"), &album(v), &mut seen).unwrap().releases[0].tracks[0]
                .content_mtime
        };
        let same = stamp(json.clone());
        assert_eq!(same, stamp(json.clone()));
        let mut changed = json;
        changed["song"][0]["title"] = "One (Remastered)".into();
        assert_ne!(same, stamp(changed));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// What the server does with "put this place at this index": out of
    /// where it is, in at the index.
    fn moved(start: &[String], moves: &[(String, usize)]) -> Vec<String> {
        let mut list = start.to_vec();
        for (entry, index) in moves {
            let from = list.iter().position(|e| e == entry).unwrap();
            let place = list.remove(from);
            list.insert((*index).min(list.len()), place);
        }
        list
    }

    #[test]
    fn one_dragged_track_is_one_move() {
        let current = names(&["a", "b", "c", "d", "e"]);
        // Dragged up: d to the top.
        let up = names(&["d", "a", "b", "c", "e"]);
        assert_eq!(moves_between(&current, &up, true), vec![("d".to_string(), 0)]);
        assert_eq!(moves_between(&current, &up, false), vec![("d".to_string(), 0)]);
        // Dragged down: a to below d — one move when a downward move is
        // allowed, one per track it passed when it isn't.
        let down = names(&["b", "c", "d", "a", "e"]);
        assert_eq!(moves_between(&current, &down, true), vec![("a".to_string(), 3)]);
        assert_eq!(
            moves_between(&current, &down, false),
            vec![("b".to_string(), 0), ("c".to_string(), 1), ("d".to_string(), 2)]
        );
        // Nothing to do.
        assert!(moves_between(&current, &current, true).is_empty());
    }

    /// Every order of five places is reached from every other, either way
    /// of moving; without downward moves each move goes up the list.
    #[test]
    fn any_order_is_reached() {
        fn orders(rest: Vec<String>) -> Vec<Vec<String>> {
            if rest.len() <= 1 {
                return vec![rest];
            }
            let mut out = Vec::new();
            for i in 0..rest.len() {
                let mut others = rest.clone();
                let first = others.remove(i);
                for mut tail in orders(others) {
                    tail.insert(0, first.clone());
                    out.push(tail);
                }
            }
            out
        }
        let current = names(&["a", "b", "c", "d", "e"]);
        for wanted in orders(current.clone()) {
            for down in [true, false] {
                let moves = moves_between(&current, &wanted, down);
                assert_eq!(moved(&current, &moves), wanted, "down={down}");
                assert!(moves.len() < current.len());
            }
            let mut list = current.clone();
            for step in moves_between(&current, &wanted, false) {
                let from = list.iter().position(|e| *e == step.0).unwrap();
                assert!(step.1 < from, "an upward-only move went down");
                list = moved(&list, &[step]);
            }
        }
    }

    /// A playlist the server made from a playlist file is told by its
    /// path, and always left out; one whose path the server didn't give is
    /// never called file-made.
    #[test]
    fn file_made_playlists_are_left_out() {
        let playlist = |path: Option<&str>, kind: Option<&str>| jellyfin::Item {
            id: "p".to_string(),
            path: path.map(str::to_string),
            media_type: kind.map(str::to_string),
            ..Default::default()
        };
        for file in [
            "/music/Khruangbin/Texas Sun/00 - Texas Sun.m3u",
            r"D:\Music\Rockwell\00. Rockwell.M3U8",
            "/music/a/list.pls",
            "/music/a/list.wpl",
            "/music/a/list.zpl ",
        ] {
            assert!(made_from_file(&playlist(Some(file), Some("Audio"))), "{file}");
        }
        // Made in an app: a folder among the server's own data, whatever
        // dots its name has.
        for folder in ["/config/data/playlists/Road trip", "/config/data/playlists/Vol. 2", "/config/data/playlists/m3u"] {
            assert!(!made_from_file(&playlist(Some(folder), Some("Audio"))), "{folder}");
        }
        assert!(!made_from_file(&playlist(None, Some("Audio"))));

        let file_made = playlist(Some("/music/a/00 - a.m3u"), Some("Audio"));
        assert!(!takes_playlist(&file_made, false));
        let own = playlist(Some("/config/data/playlists/Mine"), Some("Audio"));
        assert!(takes_playlist(&own, false));
        assert!(!takes_playlist(&own, true), "a music playlist is not a video library's");
        assert!(takes_playlist(&playlist(None, None), true), "no kind, no path: taken");
        assert!(takes_playlist(&playlist(None, Some("Unknown")), false));
        assert!(!takes_playlist(&jellyfin::Item::default(), false), "nothing without an id");
    }

    /// A refresh that finds an album exactly as it was last built leaves
    /// its rows alone (and sweeps nothing of it); one that finds it changed
    /// builds it again, and so does one whose last build never finished.
    #[tokio::test]
    async fn an_unchanged_album_is_passed_over() {
        async fn refresh(pool: &SqlitePool, dir: &Path, second_song: &str) {
            let fetched = vec![
                album(serde_json::json!({"id": "al1", "name": "First", "artist": "Solo", "song": [
                    {"id": "s1", "title": "One", "track": 1, "size": 10},
                    {"id": "s2", "title": "Two", "track": 2, "size": 10}
                ]})),
                album(serde_json::json!({"id": "al2", "name": "Second", "artist": "Solo", "song": [
                    {"id": "s3", "title": second_song, "track": 1, "size": 10}
                ]})),
            ];
            let c = subsonic_catalogue("lib1", dir, &fetched);
            let albums: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
            let cancel = AtomicBool::new(false);
            crate::music::reconcile_scanned(&RescanReport::Silent, pool, "lib1", dir, &cancel, None, albums, Vec::new(), true)
                .await
                .unwrap();
            record_remote_tracks(pool, "lib1", &c.tracks).await.unwrap();
        }
        // A build rewrites these columns, so a mark left in them says
        // whether one ran.
        async fn mark(pool: &SqlitePool) {
            for table in ["album", "artist"] {
                sqlx::query(&format!("UPDATE {table} SET sort_title = 'MARK'")).execute(pool).await.unwrap();
            }
        }
        async fn marked(pool: &SqlitePool, table: &str, title: &str) -> bool {
            let (sort,): (String,) = sqlx::query_as(&format!("SELECT sort_title FROM {table} WHERE title = ?"))
                .bind(title)
                .fetch_one(pool)
                .await
                .unwrap();
            sort == "MARK"
        }
        async fn count(pool: &SqlitePool, table: &str) -> i64 {
            let (n,): (i64,) = sqlx::query_as(&format!("SELECT COUNT(*) FROM {table}")).fetch_one(pool).await.unwrap();
            n
        }

        let dir = std::env::temp_dir().join(format!("wr-remote-skip-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        refresh(&pool, &dir, "Three").await;
        assert_eq!(count(&pool, "track").await, 3);
        assert_eq!(count(&pool, "album_scan_stamp").await, 2);
        assert_eq!(count(&pool, "remote_track").await, 3);

        // The same catalogue again: nothing is rebuilt, nothing is swept.
        mark(&pool).await;
        refresh(&pool, &dir, "Three").await;
        assert!(marked(&pool, "album", "First").await);
        assert!(marked(&pool, "album", "Second").await);
        assert!(marked(&pool, "artist", "Solo").await);
        assert_eq!(count(&pool, "track").await, 3);
        assert_eq!(count(&pool, "album").await, 2);

        // One song renamed on the server: its album is built again, the
        // other is still left alone.
        refresh(&pool, &dir, "Three (Remastered)").await;
        assert!(marked(&pool, "album", "First").await);
        assert!(!marked(&pool, "album", "Second").await);
        let (title,): (String,) =
            sqlx::query_as("SELECT title FROM track WHERE file_path = 'wrsrv://lib1/s3'").fetch_one(&pool).await.unwrap();
        assert_eq!(title, "Three (Remastered)");
        assert_eq!(count(&pool, "track").await, 3);
        assert_eq!(count(&pool, "album_scan_stamp").await, 2);

        // A build that never finished left no stamp: the album is built
        // again even though nothing about it changed.
        sqlx::query("DELETE FROM album_scan_stamp WHERE album_id = (SELECT id FROM album WHERE title = 'First')")
            .execute(&pool)
            .await
            .unwrap();
        refresh(&pool, &dir, "Three (Remastered)").await;
        assert!(!marked(&pool, "album", "First").await);
        assert_eq!(count(&pool, "album_scan_stamp").await, 2);

        // A row of the album changed behind the stamp's back (here, a
        // track's place in it): not passed over either.
        mark(&pool).await;
        sqlx::query("UPDATE track SET sort_order = 5 WHERE file_path = 'wrsrv://lib1/s1'").execute(&pool).await.unwrap();
        refresh(&pool, &dir, "Three (Remastered)").await;
        assert!(!marked(&pool, "album", "First").await);
        assert!(marked(&pool, "album", "Second").await);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ids_compare_without_case_or_dashes() {
        assert_eq!(id_key("0A1B2C3D-4E5F-6071-8293-A4B5C6D7E8F9"), id_key("0a1b2c3d4e5f60718293a4b5c6d7e8f9"));
        assert_ne!(id_key("0a1b"), id_key("0a1c"));
    }

    /// A server playlist's copy here is made to match the server's places:
    /// a place already linked keeps its row, new ones get rows, gone ones
    /// go, and what isn't a track of this library isn't listed.
    #[tokio::test]
    async fn a_playlist_copy_follows_the_servers_places() {
        async fn links(pool: &SqlitePool, playlist_id: i64) -> Vec<(i64, String, String)> {
            sqlx::query_as(
                "SELECT ml.id, t.file_path, rl.remote_entry_id FROM media_link ml
                 JOIN track t ON t.id = ml.target_entry_id
                 JOIN remote_link rl ON rl.link_id = ml.id
                 WHERE ml.parent_playlist_id = ? ORDER BY ml.sort_order",
            )
            .bind(playlist_id)
            .fetch_all(pool)
            .await
            .unwrap()
        }
        // As a reading of a Jellyfin playlist makes them (`read_places`).
        fn place(entry: &str, item: &str) -> Place {
            Place { entry: entry.to_string(), item: id_key(item) }
        }
        let shown = |rows: &[(i64, String, String)]| -> Vec<(String, String)> {
            rows.iter().map(|(_, path, entry)| (path.rsplit('/').next().unwrap().to_string(), entry.clone())).collect()
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());

        let dir = std::env::temp_dir().join(format!("wr-remote-playlist-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_JELLYFIN, "music").await;
        let songs: Vec<serde_json::Value> = ["ab12", "s2", "s3"]
            .iter()
            .enumerate()
            .map(|(i, id)| serde_json::json!({"id": id, "title": format!("Song {id}"), "track": i + 1}))
            .collect();
        let fetched = vec![album(serde_json::json!({"id": "al1", "name": "First", "artist": "Solo", "song": songs}))];
        let c = subsonic_catalogue("lib1", &dir, &fetched);
        let albums: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
        let cancel = AtomicBool::new(false);
        crate::music::reconcile_scanned(&RescanReport::Silent, &pool, "lib1", &dir, &cancel, None, albums, Vec::new(), true)
            .await
            .unwrap();
        record_remote_tracks(&pool, "lib1", &c.tracks).await.unwrap();
        let tracks = targets_by_remote(&pool, "lib1").await.unwrap();
        assert_eq!(tracks.len(), 3);
        assert!(tracks.values().all(|t| matches!(t, LinkTarget::Entry(_))));

        let playlist = insert_playlist_row(&pool, "lib1", "Mix", "PL-1").await.unwrap();
        assert_eq!(playlist_home(&pool, playlist).await.unwrap(), Some(pair("lib1", "PL-1")));

        // The server writes an id with dashes and capitals; something from
        // another library sits between two of this library's tracks.
        let first = [place("e1", "AB-12"), place("e2", "s2"), place("ex", "a-film"), place("e3", "s3")];
        assert_eq!(write_places(&pool, playlist, &first, &tracks).await, Ok(true));
        let before = links(&pool, playlist).await;
        assert_eq!(shown(&before), vec![pair("ab12", "e1"), pair("s2", "e2"), pair("s3", "e3")]);
        // The same places again: nothing to change, and it says so.
        assert_eq!(write_places(&pool, playlist, &first, &tracks).await, Ok(false));

        // A link the server never gave a place has no business here.
        let (s2,): (i64,) = sqlx::query_as("SELECT id FROM track WHERE file_path = 'wrsrv://lib1/s2'").fetch_one(&pool).await.unwrap();
        sqlx::query("INSERT INTO media_link (target_entry_id, sort_order, parent_playlist_id) VALUES (?, 9, ?)")
            .bind(s2)
            .bind(playlist)
            .execute(&pool)
            .await
            .unwrap();

        // Reordered and one taken out on the server: the rows that stay
        // are the same rows.
        let second = [place("e3", "s3"), place("e1", "ab12")];
        assert_eq!(write_places(&pool, playlist, &second, &tracks).await, Ok(true));
        let after = links(&pool, playlist).await;
        assert_eq!(shown(&after), vec![pair("s3", "e3"), pair("ab12", "e1")]);
        assert_eq!(after[0].0, before[2].0);
        assert_eq!(after[1].0, before[0].0);
        let (all,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_link WHERE parent_playlist_id = ?")
            .bind(playlist)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(all, 2);

        // A server playlist has no folders; a playlist that isn't the
        // server's is none of this module's business.
        assert!(refuse_playlist_folders(&pool, playlist).await.is_err());
        sqlx::query("INSERT INTO media_playlist (library_id, title, sort_title, sort_order) VALUES ('lib1', 'Mine', 'mine', 7)")
            .execute(&pool)
            .await
            .unwrap();
        let (own,): (i64,) = sqlx::query_as("SELECT id FROM media_playlist WHERE title = 'Mine'").fetch_one(&pool).await.unwrap();
        assert_eq!(playlist_home(&pool, own).await.unwrap(), None);
        assert_eq!(refuse_playlist_folders(&pool, own).await, Ok(()));
        assert_eq!(rename_playlist(&pool, own, "Still mine").await, Ok(false));
        assert_eq!(delete_playlist(&pool, own).await, Ok(false));
        assert_eq!(remove_link(&pool, 999_999).await, Ok(false));
        assert_eq!(reorder_playlist(&pool, own, &[]).await, Ok(false));

        // Gone from the server: the copy goes, bookkeeping and all.
        drop_playlist_row(&pool, playlist).await.unwrap();
        for table in ["remote_playlist", "remote_link"] {
            let (left,): (i64,) = sqlx::query_as(&format!("SELECT COUNT(*) FROM {table}")).fetch_one(&pool).await.unwrap();
            assert_eq!(left, 0, "{table}");
        }
        let (kept,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM media_playlist").fetch_one(&pool).await.unwrap();
        assert_eq!(kept, 1);

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One album holding songs with these server ids, in the test library.
    async fn library_songs(pool: &SqlitePool, dir: &Path, ids: &[&str]) {
        let songs: Vec<serde_json::Value> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| serde_json::json!({"id": id, "title": format!("Song {}", i + 1), "track": i + 1}))
            .collect();
        let fetched = vec![album(serde_json::json!({"id": "al1", "name": "First", "artist": "Solo", "song": songs}))];
        let c = subsonic_catalogue("lib1", dir, &fetched);
        let albums: Vec<ScannedAlbum> = c.albums.into_iter().map(|(a, _)| a).collect();
        let cancel = AtomicBool::new(false);
        crate::music::reconcile_scanned(&RescanReport::Silent, pool, "lib1", dir, &cancel, None, albums, Vec::new(), true)
            .await
            .unwrap();
        record_remote_tracks(pool, "lib1", &c.tracks).await.unwrap();
    }

    /// A playlist's links as (link id, the song's server id), in order.
    async fn playlist_songs(pool: &SqlitePool, playlist_id: i64) -> Vec<(i64, String)> {
        sqlx::query_as(
            "SELECT ml.id, rt.remote_id FROM media_link ml
             JOIN remote_track rt ON rt.track_id = ml.target_entry_id
             WHERE ml.parent_playlist_id = ? ORDER BY ml.sort_order",
        )
        .bind(playlist_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[test]
    fn a_subsonic_place_is_its_song_and_which_time_it_appears() {
        let songs: Vec<subsonic::Song> = serde_json::from_value(serde_json::json!([
            {"id": "a", "title": "A"}, {"id": "b", "title": "B"}, {"id": "a", "title": "A"},
            {"title": "no id"}, {"id": "A", "title": "another song"}, {"id": "a", "title": "A"},
        ]))
        .unwrap();
        let places: Vec<(String, String)> = subsonic_places(&songs).into_iter().map(|p| (p.entry, p.item)).collect();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            places,
            vec![pair("a#1", "a"), pair("b#1", "b"), pair("a#2", "a"), pair("A#1", "A"), pair("a#3", "a")]
        );
    }

    #[test]
    fn a_playlist_navidrome_made_from_a_file_is_told_by_its_description() {
        let playlist = |comment: serde_json::Value| -> subsonic::Playlist {
            serde_json::from_value(serde_json::json!({"id": "p1", "name": "Mix", "comment": comment})).unwrap()
        };
        assert!(imported_from_file(&playlist(serde_json::json!("Auto-imported from 'Artist/Album/album.m3u'"))));
        assert!(!imported_from_file(&playlist(serde_json::json!("Songs for the road"))));
        assert!(!imported_from_file(&playlist(serde_json::json!("Auto-imported from ''"))));
        assert!(!imported_from_file(&playlist(serde_json::json!(""))));
        assert!(!imported_from_file(&playlist(serde_json::Value::Null)));
    }

    /// A Subsonic library's playlist: ids are told apart by their capitals,
    /// and the same song may sit in it more than once.
    #[tokio::test]
    async fn a_subsonic_playlist_holds_a_song_more_than_once() {
        let dir = std::env::temp_dir().join(format!("wr-remote-subsonic-playlist-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_SUBSONIC, "music").await;
        library_songs(&pool, &dir, &["aB3", "Ab3", "c"]).await;
        let targets = targets_by_remote(&pool, "lib1").await.unwrap();
        assert_eq!(targets.len(), 3, "two ids that differ only in their capitals are two songs");
        let named = remote_ids(&pool, "lib1").await.unwrap();
        assert_eq!(named.get(&targets["aB3"]).map(String::as_str), Some("aB3"));
        assert_eq!(named.get(&targets["Ab3"]).map(String::as_str), Some("Ab3"));

        let playlist = insert_playlist_row(&pool, "lib1", "Mix", "pl1").await.unwrap();
        assert_eq!(keeps_one_of_each(&pool, playlist).await, Ok(false));
        let songs = |ids: &[&str]| -> Vec<subsonic::Song> {
            ids.iter().map(|id| serde_json::from_value(serde_json::json!({"id": id, "title": "t"})).unwrap()).collect()
        };
        let read = subsonic_places(&songs(&["aB3", "c", "aB3", "Ab3", "elsewhere"]));
        assert_eq!(write_places(&pool, playlist, &read, &targets).await, Ok(true));
        let before = playlist_songs(&pool, playlist).await;
        let ids = |rows: &[(i64, String)]| rows.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&before), ["aB3", "c", "aB3", "Ab3"]);
        assert_eq!(write_places(&pool, playlist, &read, &targets).await, Ok(false));

        // The first of the two is taken out on the server: one is left, in
        // the later one's spot, and the rows of the others are the same rows.
        let read = subsonic_places(&songs(&["c", "aB3", "Ab3", "elsewhere"]));
        assert_eq!(write_places(&pool, playlist, &read, &targets).await, Ok(true));
        let after = playlist_songs(&pool, playlist).await;
        assert_eq!(ids(&after), ["c", "aB3", "Ab3"]);
        assert_eq!(after[0].0, before[1].0);
        assert_eq!(after[2].0, before[3].0);

        // A local playlist takes repeats too; a Jellyfin one doesn't.
        sqlx::query("INSERT INTO media_playlist (library_id, title, sort_title, sort_order) VALUES ('lib1', 'Mine', 'mine', 7)")
            .execute(&pool)
            .await
            .unwrap();
        let (own,): (i64,) = sqlx::query_as("SELECT id FROM media_playlist WHERE title = 'Mine'").fetch_one(&pool).await.unwrap();
        assert_eq!(keeps_one_of_each(&pool, own).await, Ok(false));
        sqlx::query("UPDATE library SET source = ? WHERE id = 'lib1'").bind(SOURCE_JELLYFIN).execute(&pool).await.unwrap();
        assert_eq!(keeps_one_of_each(&pool, playlist).await, Ok(true));
        assert_eq!(keeps_one_of_each(&pool, own).await, Ok(false));
        assert_eq!(targets_by_remote(&pool, "lib1").await.unwrap().len(), 2, "a Jellyfin id has no capitals to tell");

        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// LIVE, opt-in: a playlist's whole life on a Subsonic server, through
    /// the same calls the app makes — made, filled (with a repeat), put in
    /// a new order, items taken out, renamed, changed by "another app" and
    /// read back, deleted.
    ///
    ///   WR_LIVE_SERVER_URL, WR_LIVE_SERVER_USER, WR_LIVE_SERVER_PASS
    ///   WR_LIVE_SERVER_ITEMS   three songs' ids, comma-separated
    ///
    ///   cargo test --lib remote::tests::live_subsonic_playlist -- --ignored --nocapture
    ///
    /// It WRITES to the account: one playlist with a name of its own, which
    /// it deletes at the end whatever happened in between.
    #[tokio::test]
    #[ignore = "needs a Subsonic server: set WR_LIVE_SERVER_URL, _USER, _PASS and _ITEMS"]
    async fn live_subsonic_playlist() {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(user), Some(items)) =
            (var("WR_LIVE_SERVER_URL"), var("WR_LIVE_SERVER_USER"), var("WR_LIVE_SERVER_ITEMS"))
        else {
            eprintln!("skipped: no server or songs named in the environment");
            return;
        };
        let pass = std::env::var("WR_LIVE_SERVER_PASS").unwrap_or_default();
        let items: Vec<&str> = items.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        let [a, b, c] = items[..] else { panic!("WR_LIVE_SERVER_ITEMS must name three songs") };
        let client = subsonic::Client::new(&subsonic::normalize_base(&url).unwrap(), &user, &pass).unwrap();
        client.ping_checked().await.map_err(|e| e.message).expect("sign-in");

        let dir = std::env::temp_dir().join(format!("wr-remote-live-playlist-test-{}", std::process::id()));
        let pool = test_library(&dir, SOURCE_SUBSONIC, "music").await;
        library_songs(&pool, &dir, &[a, b, c]).await;
        let targets = targets_by_remote(&pool, "lib1").await.unwrap();
        let (ta, tb, tc) = (targets[a], targets[b], targets[c]);
        hold_client_for_test("srv1", Some(Server::Subsonic(client.clone())));

        let name = format!(
            "wr-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
        );
        let playlist = create_playlist(&pool, "lib1", &name).await.expect("making the playlist").expect("a server library");
        let (_, remote_id) = playlist_home(&pool, playlist).await.unwrap().unwrap();
        eprintln!("made {name} as {remote_id}");

        let run = async {
            let on_server = || async {
                let p = client.playlist(&remote_id).await?;
                Ok::<_, String>((p.name, p.entry.into_iter().map(|s| s.id).collect::<Vec<_>>()))
            };
            let here = || async { playlist_songs(&pool, playlist).await };
            let ids = |rows: &[(i64, String)]| rows.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
            let check = |what: &str, got: Vec<String>, want: &[&str]| {
                eprintln!("{what}: {got:?}");
                if got == want { Ok(()) } else { Err(format!("{what}: wanted {want:?}, got {got:?}")) }
            };

            // New: private to the account, empty, and already listed here.
            let listed = client.playlists().await?;
            let mine = listed.iter().find(|p| p.id == remote_id).ok_or("the new playlist isn't in the account's list")?;
            eprintln!("listed: owner {:?}, comment {:?}", mine.owner, mine.comment);
            check("new", on_server().await?.1, &[])?;

            // Three songs, then the first of them a second time.
            if add_to_playlist(&pool, playlist, &[ta, tb, tc]).await? != Some(3) {
                return Err("three songs weren't counted as three added".to_string());
            }
            if add_to_playlist(&pool, playlist, &[ta]).await? != Some(1) {
                return Err("a song already there wasn't added a second time".to_string());
            }
            check("filled, on the server", on_server().await?.1, &[a, b, c, a])?;
            let rows = here().await;
            check("filled, here", ids(&rows), &[a, b, c, a])?;

            // A new order: the second copy first, then the rest backwards.
            let order = [rows[3].0, rows[2].0, rows[1].0, rows[0].0];
            if !reorder_playlist(&pool, playlist, &order).await? {
                return Err("the playlist wasn't taken for a server's".to_string());
            }
            check("reordered, on the server", on_server().await?.1, &[a, c, b, a])?;
            let rows = here().await;
            check("reordered, here", ids(&rows), &[a, c, b, a])?;
            let (kept_name, _) = on_server().await?;
            if kept_name != name {
                return Err(format!("saving a new order changed the name to {kept_name:?}"));
            }

            // One out of the middle, then the FIRST of the two copies.
            remove_link(&pool, rows[1].0).await?;
            check("one out, on the server", on_server().await?.1, &[a, b, a])?;
            let rows = here().await;
            check("one out, here", ids(&rows), &[a, b, a])?;
            remove_link(&pool, rows[0].0).await?;
            check("a copy out, on the server", on_server().await?.1, &[b, a])?;
            check("a copy out, here", ids(&here().await), &[b, a])?;

            // Renamed; then changed behind this app's back and read again.
            let renamed = format!("{name}-renamed");
            rename_playlist(&pool, playlist, &renamed).await?;
            client.add_to_playlist(&remote_id, &[c.to_string()]).await?;
            let sync = sync_playlists_inner(&pool, "lib1", &Server::Subsonic(client.clone()), false).await?;
            eprintln!("read back: {sync:?}");
            if !sync.changed {
                return Err("a change made elsewhere wasn't noticed".to_string());
            }
            check("after another app's add, here", ids(&here().await), &[b, a, c])?;
            let title: String =
                sqlx::query_scalar("SELECT title FROM media_playlist WHERE id = ?").bind(playlist).fetch_one(&pool).await.map_err(|e| e.to_string())?;
            if title != renamed {
                return Err(format!("the new name didn't come back: {title:?}"));
            }
            let again = sync_playlists_inner(&pool, "lib1", &Server::Subsonic(client.clone()), false).await?;
            if again.changed {
                return Err("a second reading found something to change".to_string());
            }
            let copies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM media_playlist").fetch_one(&pool).await.map_err(|e| e.to_string())?;
            eprintln!("playlists here after reading the account's: {copies} (of {} listed)", client.playlists().await?.len());

            // A long list goes in the request's body: 90 songs at once.
            let long: Vec<String> = (0..90).map(|i| [a, b, c][i % 3].to_string()).collect();
            client.set_playlist_songs(&remote_id, &long).await?;
            let (_, held) = on_server().await?;
            if held != long {
                return Err(format!("a long list wasn't kept whole: {} of 90", held.len()));
            }
            eprintln!("long list: {} songs kept in order", held.len());
            Ok(())
        };
        let outcome: Result<(), String> = run.await;

        // Whatever happened, the playlist goes.
        let deleted = delete_playlist(&pool, playlist).await;
        eprintln!("deleted: {deleted:?}");
        let gone = client.delete_playlist(&remote_id).await;
        hold_client_for_test("srv1", None);
        pool.close().await;
        let _ = std::fs::remove_dir_all(&dir);
        outcome.expect("the playlist's life on the server");
        assert_eq!(deleted, Ok(true));
        assert_eq!(gone, Ok(false), "a second delete finds nothing to delete");
    }
}
