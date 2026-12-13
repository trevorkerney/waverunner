# TODO

## test on prod



## bugs / needs fixing



## changes / small new features

track playlists vs album playlists

allow movies and tv episodes to have multiple versions the user can pick from. when clicking play on anything with multiple versions, pull up modal for user to pick from. when automatically going to an episode after the previous one, bring up that modal with versions to pick from. maybe add default versions and delays for the episode picker modal after automatically going to an episode after the previous one, so that the default automatically plays after no input after a few seconds. etc

LISTENBRAINZ

exclusive audio mode setting

error boundaries: right now any render error unmounts the whole React tree and the window goes black with no message (happened when a hook landed after an early return in the now-playing bar). Add regional boundaries (main content, sidebar, now-playing bar, video player, each dialog) with a root one underneath as the last resort. Region fallback = small waverunner-styled panel: what broke, error + component stack in a scrollable box, Retry (re-mounts the region), Copy details. Root fallback adds Reload. Boundary should also log the error through a backend command so prod builds (no console) leave a trace. mpv is native so music survives a reload; F5 rehydration picks the session back up.

little comments at timestamps on tracks (like soundcloud comments except all from the 1 user)

settings checkbox for volume percentage display during playback

music and sound video player: handle music videos as well as sounds that come with videos (asmr in my case). we'll get into discussion about this when time comes but some tracks have optional videos that should be watchable if desired. For tracks that have video, maybe just add another play button to watch the video alongside the audio. double clicking and any existing form of playing tracks should just play the audio normally. The existing video player can basically be used exactly as it functions in video libraries - there are a couple exceptions like I dont think it needs autoplay toggle or subtitle selection or audio track selection but other than that...

ADHD mode: toggle in settings to allow video and music to be played at the same time

export media covers zip

personal movie/show ratings

switch to skeleton loaders

button somewhere to open source folders, maybe some as well per media

display images (png, jpg, webp, gif, etc) in extras, alongside the video extras (featurettes, webisodes, deleted scenes, etc). Right now the extras scanner only picks up VIDEO files in the reserved extra dirs (collect_extra_files filters is_media_file(VIDEO_EXTENSIONS)); extend it to also collect image files (IMAGE_EXTENSIONS) and store them as extras with a type/kind that distinguishes image vs video. The extras dialog then renders image extras in an image viewer / gallery (lightbox) instead of launching the player, while video extras keep playing as they do now. Use case: promotional stills, behind-the-scenes photos, concept art, posters. (Covers/backgrounds folders are already handled separately as artwork — this is images that live in the extra-content folders, or a dedicated images/stills folder.)


## new features

allow users to create edited variants of tracks (diff speed, cropped, etc, nothing additive)

EQUALIZER

multi track player - play multiple audio tracks (and a video track if desired) at the same time. multi track player should have entire UI for controlling multiple playing tracks at once

save cover sets. users should be able to save a set of media covers so that they can easily switch all media covers in a library to the saved set. 

add warnings about tv episodes without episode numbers (they will likely play out of order)

need to consider some sort of ability to queue up things for the player. TV show autoplay should probably take this system into heavy consideration. Users should be able to queue playlists. Users should be able to queue up individual movies in context menus at their whim. On the player and maybe not on the player, the user should be able to view the queue and manipulate it in a dialog or sidebar or something

consider how streamed media should be dealt with as opposed to local media (like from a plex server)

library and usage statistics (prompt user to enable/disable usage stats on first startup)

NEED a way to tell waverunner that two tracks are the same so their likes, plays, etc can be mirrored. For instance I have 'Arsonist's Lullaby' on both Hozier's self titled album as well as From Eden. There are tons of examples in my library.

consider volume equalization methods like how Apple/Spotify match all tracks -14DBFS volume. Consider making this equalization optional in settings and maybe allow user to choose level of equalization

consider per-album display-title choice: release group name vs default release's name (e.g. DAMN. vs DAMN. COLLECTORS EDITION.). needs MB release titles stored on album_release; choice as field_override; materialize on toggle and recompute on release apply / default-release switch / unmatch. manual rename is the stopgap.

consider how to deal with separating release-group and release release-dates on album pages.

account for intentionally incomplete albums

consider who loved tracks apply to. it should (and I believe is) apply to all album artists the track comes from. this is the part that i think will take a change: I also want artists credited on the loved track to be credited with loves even if they are not an artist on the album, just a feature. Pretty sure loves dont yet apply to track features. this should line things up with how loose track loves work.

add manual library sorting in sidebar

add select (from grid) to video library and allow adding to playlists through it

add ability to move backdrop positioning (on movies/shows) up and down

deal with photo cropping, both manually and automatic, and how covers display alongside each other when differently sized

maybe have a thing at the end of scan/matching passes (aside from the very first one) that lists what the last pass did.

on tracks page, i should be able to type in song name (or part of it) and then album and/or artist name (OR PART OF THEM) to further narrow the search ALSO i should be able to search without punctuation, like if I type 'wont' it should show results with "won't"

tracks search needs improving. ALL MUSIC SEARCH NEEDS IMRPOVING

continue watching needs to remember if subtitles are on and which are being used


## minor/later

button or ability to import media not currently on media drive

on the first time someone sets sort mode to custom OR creates a collection, show a very quick tutorial about how to drag media

go through everything ensuring compatibility with MacOS and Linux

settings: sorting language selection (determines which articles like "The", "A", "An" are ignored for alphabetical sort — currently hardcoded to English)


## Embedded Player

CI/build script to auto-download libmpv-2.dll before `tauri build` so release builds always bundle it

Git LFS for libmpv-2.dll as an alternative to the CI approach — keeps the DLL in the repo without bloating git history
