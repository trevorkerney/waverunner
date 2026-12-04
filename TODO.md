# TODO

## test on prod



## bugs / needs fixing

remove fast scan mode and go back to making what we have work. stop focusing on scanning and tagging as much.

FIX THE SCROLL JUMPING. HOWEVER. REDESIGN EVERYTHING IF NECESSARY. the only thing that will stop me at this point is seeing that the issue doesnt happen on prod and its just a dev thing, but idk about that.

tracks page needs scroll gutter thing so page isnt moved by appearing/disappearing scrollbar

on tracks page, i should be able to type in song name (or part of it) and then album and/or artist name (OR PART OF THEM) to further narrow the search ALSO i should be able to search without punctuation, like if I type 'wont' it should show results with "won't"

very long members lists on artists page look pretty funny. look at earth, wind & fire for example

titles of albums on artist page in grid view arent breaking to new lines. they arte being cut off with ellipsis. they should show the title like other grid pages.

make step text in matching banner in metadata page not be cut off with ellipis

cover picker doesnt seem to be updating based on release picker on artist page in detail view

on matching banner, add artist name at the beginning plus a long dash, and remove 'edits wait until the pass finishes'
  - might as well make the banner stay visible and have 7 steps instead of 6 for when artist images are being fetched. right now it disappears and the progress display goes to the sidebar, but all the other stages are already in the sidebar AND displayed in the banner. Might as well just keep the banner up there for images, although editing needs to be enabled by then and maybe given this we should keep the edits message in the banner, or atleast just alter it instead of deleting.

make 'scanning' in sidebar have n/m like building does

look into toasts - some are unnecessary, needs better design overall

deal with photo cropping, both manually and automatic, and how covers display alongside each other when differently sized

add select (from grid) to video library and allow adding to playlists through it

add ability to move backdrop positioning (on movies/shows) up and down

add manual library sorting in sidebar

movie/tv/album/whatever renames should cause re-sort immediately

on albums page, put a little record-icon (same one used for albums in sidebar) + release-count on albums with multiple releases. start by trying it on the same line as the title (at the end if multiple lines) separated a bit from the end of the title. The last word ideally always wraps with it.

the new metadata page acts weird when matching things. one time I match an album release group and then the page I'm on acts like its empty. another time i match an album release group and it takes me to the library map tab for some reason.

NEED a way to tell waverunner that two tracks are the same so their likes, plays, etc can be mirrored. For instance I have 'Arsonist's Lullaby' on both Hozier's self titled album as well as From Eden. There are tons of examples in my library.

does the building portion of rescanning truly have an indeterminate ETA? I get why reading the tags would (sorta) but building?

tracks search needs improving. ALL MUSIC SEARCH NEEDS IMRPOVING

consider volume equalization methods like how Apple/Spotify match all tracks -14DBFS volume. Consider making this equalization optional in settings and maybe allow user to choose level of equalization

new breadcrumbs functionality. it should just follow the user always. even when creating duplicates in history. the only thing that should reset it is clicking an option in the sidebar. overflow should not create scroll but follow the most recent - when going back by breadcrumbs, and if the breadcrumbs are overflowing, only show the next forward history to the clicked breadcrumb. for instance, if the user has really been digging and there are 30 things in the breadcrumbs: for one, it would definitely be overflowing. the user should also see the most recent fitting ones, and the cut off on the left side of the breadcrumbs section would ideally begin with an ellipsis (still a button tho). Say the user clicks the breadcrumb 4 options back from the most recent. there were 3 in front, say the breadcrumbs were numbered like so: 5 - 4 - 3 - 2 - 1, and the user clicked 4. since the breadcrumbs are overflowing, only 3 should show in front of 4, and greyed out (STILL A BUTTON). I want to always focus on showing previous history over forward history, so when the breadcrumbs are overflowing and the user has forward breadcrumbs, always only show the 1 closes to where the user clicked. The user can nav all the way forward by continually clicking the 1 forward history button until there is no more. im somewhat spitballing here just to have something to record my idea before I forget. what do you think about this one?

make play button on movies/shows (as well as episode specific play buttons) show a loader if it takes longer than .2 seconds to bring up the player. sometimes the drive has to spin up

i renamed a folder from my source library and went and tried to play the song in waverunner and it definitely isnt ready for that, although i thought it'd be worse. the song appears to start playing at first but its stuck at 0:00 and shows the pause button like its playing and wont switch to play by clicking - its just stuck there.

make rows on home page for libraries being scanned show 'scanning...' or 'matching...' with a loader, under the header, instead of the usual content

noticed something when matching the release of THat Part by schoolboy Q. At first it said the album was by schoolboy Q and Kanye and the track was just Q. When I matched the release it flipped them. actually look into versions where Kanye is not on the song because he isnt on my track.

deal with some artists getting weird white background person icon placeholder image

maybe have a thing at the end of scan/matching passes (aside from the very first one) that lists what the last pass did.

show "+ N more releases" on artist page in detail view on albums with more than 1 release

consider how to deal with separating release-group and release release-dates on album pages.

scanning libraries in sidebar should be limited to three lines and cut off with ellipsis if necessary. then let entry slot expand to 3 lines worth of space even when not needed so that sidebar isn't jumping up and down during rescan due to length changes in progress indicator as scanner progresses

consider per-album display-title choice: release group name vs default release's name (e.g. DAMN. vs DAMN. COLLECTORS EDITION.). needs MB release titles stored on album_release; choice as field_override; materialize on toggle and recompute on release apply / default-release switch / unmatch. manual rename is the stopgap.

find good hover tooltip styling and apply it everywhere

less rounded previous, next, play/pause buttons on video player

account for intentionally incomplete albums

make movies/tv covers on home page same width as music covers

add gradients to screens and modals at the top and bottom where scrollable areas touch the edge of their window

I was watching stranger things on prod and I noticed it wouldnt go into 'continue watching' when I closed it. i think it has something to do with me having marked it as watched previously - idk. either way, if something is played after being marked as or considered 'watched' it should become unwatched again until the user either watches it fully or remarks it as watched.

any  way we could do a rough estimated total time on library creation/rescan (especially creation)

dont allow user to click create button on create library menu until they have scrolled all the way down at least once

ensure navigation (forward and back in browser) is disabled with modals open

consider who loved tracks apply to. it should (and I believe is) apply to all album artists the track comes from. this is the part that i think will take a change: I also want artists credited on the loved track to be credited with loves even if they are not an artist on the album, just a feature. Pretty sure loves dont yet apply to track features. this should line things up with how loose track loves work.

during playback, cursor doesnt disappear when left hovered over prev, next, and play/pause icons

throughout waverunner (music only), replace usage of word 'appearance/appearances' with 'feature/features'

dead code removal run

exiting create library scanner then restarting it in sidebar removes ability to stop again. Also the scanning library in the sidebar can't exit it either because the context menu options for a scanning library are basically nothing, just 'create library'. also sometimes clicking stop and exit takes a while. if theres background processing to be done I get that but hide it from the user and delete the library from the UI quickly upon request

i deleted a library then went to create it again and it pulled up the metadata center and an error saying something along the lines of 'continue import first'. I went to recreate the library quickly after deleting and I think I caught it mid processing, which caused that undefined behavior. plz fix

allow ctrl+click and shift+click tracks for multiselect (for multi-queue, multi-add-to-playlist, etc)

breadcrumbs seem to be messed up. starting from Albums page, when I go to an album, then click on the artist of the album, the breadcrumbs that show there is "library - Albums > artistname". It should be something like "library - Albums > album_name > artist_name" or "library - Artist > artist_name" whichever tracks more with our current system and how video libraries work. I think this would mean the former option.

continue watching needs to remember if subtitles are on and which are being used

sometimes adding covers (for sure at least from the albums grid page) doesnt stick. I add it, I can see it at first, but if I go away and come back, the cover will be gone, sometimes only gone on the grid page and visible on the album page, sometimes gone from both. even a refresh doesnt fix it sometimes. actually it seems a cover I added is only showing on the individual album page, not the albums grid page. it seems to show everywhere except albums grid page.

editing loose tracks to give them an artist doesn't seem to update the artist page with the new track. I can even click on the artist under the track to get to the page but it isn't there.

i noticed an album rename didnt update its location until refresh OR go away and come back. it should visibly (animatedly) move to its new location immediately after rename. ACTUALLY, now I'm noticing that renaming albums through the context menu from right clicking albums on the albums page isnt working. it seems to work at first but eventually you come back and its back to the old name


## changes / small new features

add something, on import, to combine and merge albums that are in the same album folder. albums that are not high but not low confident matches could be shown to the user in a post scan modal where new content is added. consider.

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


## minor/later

button or ability to import media not currently on media drive

on the first time someone sets sort mode to custom OR creates a collection, show a very quick tutorial about how to drag media

go through everything ensuring compatibility with MacOS and Linux

settings: sorting language selection (determines which articles like "The", "A", "An" are ignored for alphabetical sort — currently hardcoded to English)


## Embedded Player

CI/build script to auto-download libmpv-2.dll before `tauri build` so release builds always bundle it

Git LFS for libmpv-2.dll as an alternative to the CI approach — keeps the DLL in the repo without bloating git history
