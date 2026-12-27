mod acoustid;
mod content_hash;
mod commands;
mod db;
mod decode;
mod discord_presence;
mod img_protocol;
pub mod interactive;
mod interactive_session;
mod jellyfin;
mod jobs;
mod membership;
mod watch;
mod watch_sync;
mod play_sync;
mod mp3_frames;
mod mpv;
mod music;
mod music_art;
mod music_boxmatch;
mod music_covers;
mod music_edit;
mod music_mb;
mod music_player;
mod music_quality;
mod music_shape;
mod music_tagwrite;
mod notes;
mod pass_gate;
mod player;
mod quality;
mod remote;
mod remote_video;
mod rt;
mod subsonic;
mod tag_file;
mod tag_fields;
mod tmdb;
mod waveform;
#[cfg(windows)]
mod win_maximize_fix;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use sqlx::SqlitePool;
use tauri::Manager;

pub struct AppState {
    pub app_data_dir: PathBuf,
    pub app_db: SqlitePool,
    /// One stop flag PER LIBRARY scan. A single app-wide flag stopped every
    /// running scan at once and a newly started scan un-stopped the others
    /// (two libraries importing side by side, 2026-10-25).
    pub scan_cancels: Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>,
    pub player: Mutex<Option<Arc<player::PlayerInner>>>,
    pub thumbnailer: Mutex<Option<player::Thumbnailer>>,
    /// Live interactive-title session (branch-graph driver), if one is playing.
    pub interactive: Mutex<Option<Arc<interactive_session::Session>>>,
    /// Audio-only mpv behind the now-playing bar (created on first play).
    pub music_player: Mutex<Option<Arc<music_player::MusicInner>>>,
}

impl AppState {
    /// The stop flag for one library's scan, created on first use. A scan
    /// clears it as it starts (a stale stop from an earlier run of the same
    /// library must not abort the new one at its first check).
    pub fn scan_cancel(&self, library_id: &str) -> Arc<AtomicBool> {
        let mut map = self.scan_cancels.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(library_id.to_string())
            .or_insert_with(|| Arc::new(AtomicBool::new(false)))
            .clone()
    }

    /// Ask every running scan to stop (the app closing).
    pub fn cancel_all_scans(&self) {
        let map = self.scan_cancels.lock().unwrap_or_else(|e| e.into_inner());
        for flag in map.values() {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The dev build's window gets a browser profile of its own. By default
    // the profile goes by the app's identifier, which the installed release
    // shares: one browser process would draw both, and a crash in one could
    // take the other down. WebView2 reads this variable when it starts.
    if cfg!(debug_assertions) {
        if let Some(dir) = dirs::data_local_dir() {
            std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", dir.join("waverunner_dev").join("webview"));
        }
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .register_asynchronous_uri_scheme_protocol(img_protocol::SCHEME, img_protocol::handle)
        .setup(|app| {
            let folder = if cfg!(debug_assertions) { "waverunner_dev" } else { "waverunner" };
            let app_data_dir = dirs::data_local_dir()
                .expect("failed to get local app data dir")
                .join(folder);
            std::fs::create_dir_all(&app_data_dir)
                .expect("failed to create app data dir");

            let db_path = app_data_dir.join("waverunner.db");
            let app_db = tauri::async_runtime::block_on(db::create_app_pool(&db_path))
                .expect("failed to create app database");

            // Clean up any incomplete libraries from a previous force-close
            tauri::async_runtime::block_on(
                commands::cleanup_incomplete_libraries(&app_data_dir, &app_db)
            ).unwrap_or_else(|e| eprintln!("cleanup failed: {e}"));

            app.manage(AppState {
                app_data_dir,
                app_db,
                scan_cancels: Mutex::new(Default::default()),
                player: Mutex::new(None),
                thumbnailer: Mutex::new(None),
                interactive: Mutex::new(None),
                music_player: Mutex::new(None),
            });

            // MusicBrainz "busy" beacon target (mb-busy events from retries).
            music_mb::set_mb_app(app.handle().clone());
            // A queued pass whose last step was done as the app closed.
            pass_gate::check_queued();

            // Discord Rich Presence worker (transmits only while the Settings
            // toggle is on; set_setting flips it live).
            {
                let pool = &app.state::<AppState>().app_db;
                let enabled: Option<String> = tauri::async_runtime::block_on(
                    sqlx::query_scalar("SELECT value FROM settings WHERE key = 'discord_presence'")
                        .fetch_optional(pool),
                )
                .unwrap_or(None);
                discord_presence::init(enabled.as_deref() == Some("true"));
            }

            // The video player's Hardware decoding setting (Automatic when
            // never set); set_setting keeps it in step afterwards.
            {
                let pool = &app.state::<AppState>().app_db;
                let saved: Option<String> = tauri::async_runtime::block_on(
                    sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
                        .bind(decode::SETTING)
                        .fetch_optional(pool),
                )
                .unwrap_or(None);
                decode::set_mode(decode::Mode::parse(saved.as_deref()));
            }

            if cfg!(debug_assertions) {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_title("waverunner_dev");
                }
            }

            // WebView2's form autofill ("Saved info" dropdown under text
            // inputs, password save prompts) is a browser feature with no
            // place in a desktop app's dialogs — off at the engine level,
            // since autocomplete="off" on inputs is only a hint to it.
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.with_webview(|webview| unsafe {
                    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings4;
                    use windows_core::Interface;
                    let controller = webview.controller();
                    if let Ok(core) = controller.CoreWebView2() {
                        if let Ok(settings) = core.Settings() {
                            if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                                let _ = s4.SetIsGeneralAutofillEnabled(false);
                                let _ = s4.SetIsPasswordAutosaveEnabled(false);
                            }
                        }
                    }
                });
            }

            #[cfg(windows)]
            win_maximize_fix::install(app);

            // Windows: a maximize/restore cycle can wipe the DWM frame extension
            // that gives this undecorated window its border, shadow, and rounded
            // corners. Re-assert it (set_shadow → DwmExtendFrameIntoClientArea)
            // whenever the window returns to the normal state.
            #[cfg(windows)]
            if let Some(window) = app.get_webview_window("main") {
                use std::sync::atomic::Ordering;
                let win = window.clone();
                let was_normal = AtomicBool::new(true);
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::Resized(_) = event {
                        let normal = !win.is_maximized().unwrap_or(false)
                            && !win.is_fullscreen().unwrap_or(false)
                            && !win.is_minimized().unwrap_or(false);
                        let prev = was_normal.swap(normal, Ordering::Relaxed);
                        if normal && !prev {
                            let _ = win.set_shadow(true);
                        }
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::set_setting,
            commands::get_library_settings,
            commands::set_library_setting,
            notes::get_note,
            notes::set_note,
            music_mb::get_fetch_failures,
            music_mb::mb_set_ignored,
            commands::get_app_version,
            commands::get_file_size,
            commands::add_cover,
            commands::delete_cover,
            commands::get_entry_covers,
            commands::add_cover_from_url,
            music::get_release_covers,
            music_art::caa_release_images,
            music_art::caa_release_scans,
            music_art::caa_image_size,
            music_mb::mb_group_release_art,
            commands::check_for_update,
            commands::download_and_install_update,
            commands::create_library,
            remote::server_list,
            remote::server_add,
            remote::server_sign_in,
            remote::server_remove,
            remote::server_views,
            remote::library_server_views,
            remote::set_library_server_views,
            remote::refresh_server_playlists,
            remote::server_plugin_ask,
            remote::server_plugin_state,
            remote::server_plugin_check,
            remote::server_link_releases,
            remote::server_unlink_releases,
            commands::cancel_library_creation,
            commands::get_running_scans,
            commands::delete_library,
            commands::rename_library,
            commands::get_libraries,
            commands::get_entries,
            commands::get_movie_detail,
            commands::update_movie_detail,
            commands::set_sort_mode,
            commands::update_sort_order,
            commands::rename_entry,
            commands::move_entry,
            commands::create_collection,
            commands::set_cover,
            commands::rescan_library,
            commands::add_library_paths,
            commands::get_library_folders,
            commands::remove_library_path,
            commands::get_show_seasons,
            commands::get_season_episodes,
            commands::delete_entry,
            commands::search_tmdb_movie,
            commands::get_tmdb_movie_detail,
            commands::apply_tmdb_metadata,
            commands::download_tmdb_images,
            commands::get_show_detail,
            commands::get_season_detail_local,
            commands::get_episode_detail_local,
            commands::search_tmdb_show,
            commands::get_tmdb_show_detail,
            commands::get_tmdb_season_detail,
            commands::get_tmdb_episode_detail,
            commands::get_tmdb_bulk_targets,
            commands::record_tmdb_match_attempt,
            commands::set_tmdb_ignored,
            commands::get_video_match_report,
            commands::get_ratings,
            commands::fetch_ratings,
            commands::set_manual_ratings,
            commands::set_rater_ids,
            commands::get_backdrops,
            commands::set_selected_backdrop,
            commands::get_entry_backdrops,
            commands::add_backdrop,
            commands::delete_backdrop,
            commands::set_person_favorite,
            commands::search_people_by_character,
            commands::search_persons,
            commands::update_person_cast_role,
            commands::count_person_role_variants,
            commands::get_person_cast_role,
            commands::get_person_detail,
            commands::search_tmdb_person,
            commands::apply_tmdb_person_match,
            commands::refresh_tmdb_person,
            commands::clear_tmdb_person_match,
            commands::get_extras,
            commands::get_extra_file_path,
            commands::populate_extras_metadata,
            commands::apply_tmdb_show_metadata,
            commands::apply_tmdb_season_metadata,
            commands::apply_tmdb_episode_metadata,
            commands::apply_tmdb_season_episodes,
            commands::get_movie_file_path,
            commands::get_episode_file_path,
            commands::get_show_episodes,
            commands::get_library_episodes,
            commands::get_cast_characters,
            commands::get_people_in_library,
            commands::get_library_counts,
            commands::get_genres_in_library,
            commands::get_entries_for_genre,
            commands::get_entries_for_person,
            commands::get_playlists,
            commands::reorder_playlists,
            commands::create_playlist,
            commands::delete_playlist,
            commands::rename_playlist,
            commands::rename_playlist_collection,
            commands::delete_playlist_collection,
            commands::create_playlist_collection,
            commands::add_playlist_items,
            commands::remove_media_link,
            commands::set_link_cover,
            commands::playlist_count_present,
            commands::move_media_link,
            commands::move_playlist_collection,
            commands::set_playlist_sort_mode,
            commands::set_playlist_collection_sort_mode,
            commands::update_playlist_sort_order,
            commands::save_sort_preset,
            commands::get_sort_presets,
            commands::delete_sort_preset,
            commands::set_selected_preset,
            commands::add_playlist_cover,
            commands::add_playlist_collection_cover,
            commands::delete_playlist_cover,
            commands::delete_playlist_collection_cover,
            commands::set_playlist_cover,
            commands::set_playlist_collection_cover,
            commands::get_playlist_contents,
            watch::set_watch_target,
            watch::get_watch_state,
            watch::get_show_watch,
            watch::get_show_continue,
            watch::mark_watched,
            watch::mark_show_watched,
            watch::get_watch_flags,
            watch::get_continue_watching,
            watch::get_recently_watched,
            watch::dismiss_recently_watched,
            watch_sync::sync_watch_marks,
            play_sync::sync_music_plays,
            music::dismiss_recent_listen,
            interactive_session::interactive_start,
            interactive_session::interactive_choose,
            interactive_session::interactive_status,
            interactive_session::interactive_stop,
            interactive_session::interactive_history,
            interactive_session::interactive_rewind,
            interactive_session::interactive_skip,
            interactive_session::interactive_debug,
            interactive_session::reset_interactive_story,
            music::get_artist_detail,
            music::get_album_detail,
            music::get_music_scan_issues,
            music_edit::get_tier_matrix,
            music_tagwrite::get_tag_write_plan,
            music_tagwrite::apply_tag_write,
            music_tagwrite::get_unwritten_fields,
            music_tagwrite::get_listed_write_plan,
            music_tagwrite::start_tag_write,
            music::get_music_counts,
            music::get_recent_music_plays,
            music::get_music_tracks,
            music::get_music_tag_fallbacks,
            music::set_track_loved,
            music::get_artist_loved_counts,
            music::get_artist_aliases,
            music::get_liked_scope,
            music::get_track_loved,
            music::get_track_queue_items,
            music_edit::get_tag_fields,
            music_edit::get_track_edit,
            music_edit::prematch_warning,
            music_mb::mb_dismiss_credit_identity,
            music_edit::search_track_artist_options,
            music_edit::search_album_options,
            music_edit::split_artist,
            music_edit::apply_track_edits,
            music_edit::reset_track_fields,
            music_edit::get_album_edit,
            music_edit::set_album_fields,
            music_edit::reset_album_fields,
            music_edit::get_artist_edit,
            music_edit::set_artist_fields,
            music_edit::reset_artist_fields,
            music_edit::combine_albums_multi,
            music_edit::enqueue_combine_job,
            music_edit::get_combine_info,
            music_mb::plan_release_match,
            music_edit::split_album_release,
            music_edit::separate_merged_folders,
            music_edit::merge_album_release,
            music_edit::get_duplicate_albums,
            music_edit::dismiss_duplicate_albums,
            music_shape::get_album_shape_hints,
            music_shape::dismiss_album_shape_hint,
            music_shape::restore_album_shape_hints,
            music_shape::refresh_album_shape_hints,
            music_art::music_fetch_artist_image,
            commands::set_library_setup_stage,
            commands::complete_library_setup,
            commands::get_entry_library,
            pass_gate::music_pass_steps,
            pass_gate::music_queue_pass,
            music_mb::music_match_begin,
            music_mb::music_match_skip,
            music_mb::music_match_state,
            music_mb::mb_get_review,
            music_mb::mb_recent_changes,
            music_mb::mb_search_releases,
            music_mb::mb_group_releases,
            music_mb::mb_look_up_file_release,
            music_mb::mb_artist_groups_cached,
            music_mb::mb_artist_release_groups_page,
            music_mb::mb_group_releases_cached,
            music_mb::mb_prefetch_estimate,
            music_mb::mb_prefetch_groups_start,
            music_mb::mb_prefetch_releases_start,
            music_mb::mb_credit_check,
            music_mb::mb_release_group_of,
            music_mb::mb_apply_album_match,
            music_mb::mb_undo_batch,
            music_mb::mb_recheck_album,
            music_mb::mb_release_resolve,
            music_mb::mb_release_judge,
            music_mb::mb_dismiss_gaps,
            music_mb::mb_accept_track,
            music_mb::mb_accept_tracks,
            music_edit::search_artist_choices,
            music_edit::resolve_artist_choices,
            music_edit::search_credit_link_choices,
            music_edit::link_credit_name,
            music_mb::get_pending_pass,
            music_mb::get_artist_personas,
            music_mb::set_artist_persona,
            music_mb::unset_artist_persona,
            music_mb::mb_status,
            music_mb::mb_artist_unmatched_albums,
            music_mb::mb_search_entity,
            music_mb::mb_apply_entity_match,
            music_mb::mb_unmatch_entity,
            music_mb::mb_unmatch_release,
            music_mb::mb_resolve_suggestion,
            music_mb::mb_identity_clusters,
            music_mb::mb_resolve_cluster,
            music_mb::mb_keep_separate,
            music_mb::mb_set_partial,
            music_edit::set_release_label,
            music_edit::set_release_pre_emphasis,
            music_edit::set_default_release,
            music_edit::set_release_cover,
            music_edit::set_disc_title,
            music_mb::mb_set_release_no_mb,
            music_edit::reveal_track_file,
            music_edit::open_release_folder,
            music_edit::open_library_folder,
            music_mb::mb_undo_change,
            music_player::music_play_track,
            music_player::music_command,
            music_player::music_set_property,
            music_player::music_get_status,
            music_player::music_stop,
            music_player::music_prefetch_next,
            music_player::music_track_started,
            waveform::get_track_waveform,
            waveform::waveform_preload_start,
            acoustid::acoustid_start,
            acoustid::acoustid_storage,
            acoustid::acoustid_forget_unused,
            music_art::artist_images_start,
            jobs::background_jobs,
            jobs::background_job_cancel,
            player::init_player,
            player::get_player_stats,
            player::set_player_region,
            player::get_player_status,
            player::destroy_player,
            player::play_file,
            player::player_command,
            player::set_player_property,
            player::get_player_tracks,
            quality::get_video_quality,
            quality::set_video_quality,
            quality::player_select_track,
            player::thumbnailer_start,
            player::thumbnail_at,
            player::thumbnailer_stop,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
