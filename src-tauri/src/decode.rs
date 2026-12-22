//! Which decoder the video player uses: the processor (software) or the
//! graphics card (hardware).
//!
//! The setting is Automatic / Always / Never (player settings cog; key
//! `hardware_decoding`). Decoding is exact either way — a decoded frame is the
//! same bits from both — so this is about power and keeping up, never picture
//! quality. Automatic stays on the processor, mpv's own conservative default,
//! and goes to the card only when something calls for it:
//!
//!   - the machine runs on battery (the card does it for a fraction of the power),
//!   - the file is one a processor commonly cannot keep up with (`is_heavy`),
//!   - playback has been falling behind (`DropWatch`); that lasts the viewing
//!     session, since the next episodes are likely the same kind of file.
//!
//! This module is the DECISION only. player.rs owns the timing: a file's
//! choice is made before its first frame, a change that can wait (power
//! plugged in or pulled) waits for a pause or a seek, and only a stutter
//! switches at once. Changing mpv's `hwdec` mid-file restarts its decoder
//! with a seek to the current frame — 0.2 to 0.7 s, position kept.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};

/// The `settings` key holding the mode.
pub const SETTING: &str = "hardware_decoding";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Auto,
    Always,
    Never,
}

impl Mode {
    /// Anything but the two explicit values is Automatic — including a
    /// setting that was never written.
    pub fn parse(value: Option<&str>) -> Mode {
        match value {
            Some("always") => Mode::Always,
            Some("never") => Mode::Never,
            _ => Mode::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Always => "always",
            Mode::Never => "never",
        }
    }
}

/// The saved mode, loaded once at startup (lib.rs) and kept in step by
/// `set_setting`, so opening a player never waits on the database.
static MODE: AtomicU8 = AtomicU8::new(0);

pub fn mode() -> Mode {
    match MODE.load(Ordering::SeqCst) {
        1 => Mode::Always,
        2 => Mode::Never,
        _ => Mode::Auto,
    }
}

pub fn set_mode(mode: Mode) {
    let raw = match mode {
        Mode::Auto => 0,
        Mode::Always => 1,
        Mode::Never => 2,
    };
    MODE.store(raw, Ordering::SeqCst);
}

/// Why the decoder is what it is — shown in Stats for nerds and carried by
/// the switch toast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Why {
    Always,
    Never,
    Stutter,
    Heavy,
    Battery,
    /// Automatic with nothing calling for the card.
    #[default]
    Ordinary,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::Always => "always",
            Why::Never => "never",
            Why::Stutter => "stutter",
            Why::Heavy => "heavy",
            Why::Battery => "battery",
            Why::Ordinary => "ordinary",
        }
    }
}

/// What the choice is made from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub on_battery: bool,
    pub heavy: bool,
    pub stuttered: bool,
}

/// The decoder a file should be on: `true` = the graphics card. The reasons
/// are ordered so the one reported is the one that would keep the card
/// longest (a stutter outlives the file, a heavy file outlives the battery).
pub fn choose(mode: Mode, facts: Facts) -> (bool, Why) {
    match mode {
        Mode::Always => (true, Why::Always),
        Mode::Never => (false, Why::Never),
        Mode::Auto if facts.stuttered => (true, Why::Stutter),
        Mode::Auto if facts.heavy => (true, Why::Heavy),
        Mode::Auto if facts.on_battery => (true, Why::Battery),
        Mode::Auto => (false, Why::Ordinary),
    }
}

/// One player's decoder state. `card` mirrors what mpv's `hwdec` is set to;
/// whether the card is really decoding is mpv's `hwdec-current`, since a
/// format the card cannot take plays on the processor whatever was asked.
#[derive(Debug, Default)]
pub struct Decoding {
    /// Playback fell behind on the processor during this viewing session.
    pub stuttered: bool,
    /// The file now playing is a heavy one.
    pub heavy: bool,
    /// The last power reading.
    pub on_battery: bool,
    /// What mpv was last told: the card (true) or the processor.
    pub card: bool,
    /// Why it was told that.
    pub why: Why,
    /// The card has decoded frames of this file.
    pub card_live: bool,
    /// The card gave up partway through this file and mpv carried on with
    /// the processor.
    pub fell_back: bool,
}

impl Decoding {
    pub fn wanted(&self) -> (bool, Why) {
        choose(
            mode(),
            Facts { on_battery: self.on_battery, heavy: self.heavy, stuttered: self.stuttered },
        )
    }
}

/// A file a processor commonly cannot decode in real time: 8K, or 4K that is
/// either above 30 frames a second or AV1. Deliberately narrow — ordinary 4K
/// films (24 fps HEVC) stay on the processor, and anything this misses is
/// caught by `DropWatch` once it actually falls behind.
pub fn is_heavy(width: f64, height: f64, fps: Option<f64>, codec: Option<&str>) -> bool {
    let pixels = width * height;
    // Between 4K (8.3M pixels) and 8K (33M): anything from 5K-wide up.
    if pixels >= 14_000_000.0 {
        return true;
    }
    // 4K class, with room for cropped scope pictures (3840 x 1600 = 6.1M).
    if pixels < 6_000_000.0 {
        return false;
    }
    fps.is_some_and(|f| f > 30.5) || codec.is_some_and(|c| c.eq_ignore_ascii_case("av1"))
}

/// Notices playback falling behind, from mpv's count of frames it had to drop
/// because they arrived too late to show. Fed once a second while a file is
/// actually playing; `reset` whenever it is not (paused, seeking, buffering,
/// a new file, a decoder switch), so a full window always describes steady
/// playback — which also gives every such moment a grace period.
#[derive(Debug, Default)]
pub struct DropWatch {
    last_total: Option<f64>,
    recent: VecDeque<f64>,
}

impl DropWatch {
    /// Seconds of steady playback looked at.
    const WINDOW: usize = 5;
    /// Seconds of that window that must each have lost frames — one burst
    /// (a window being dragged, a display mode change) is not falling behind.
    const BAD_SECONDS: usize = 3;
    /// Share of the window's frames that must have been lost.
    const SHARE: f64 = 0.10;
    /// …and never fewer than this many, however low the frame rate.
    const FLOOR: f64 = 10.0;

    pub fn reset(&mut self) {
        self.last_total = None;
        self.recent.clear();
    }

    /// `total` is mpv's running drop count, `fps` the file's frame rate.
    /// True when the last window shows sustained loss.
    pub fn feed(&mut self, total: f64, fps: f64) -> bool {
        let Some(previous) = self.last_total.replace(total) else {
            return false; // the first reading only sets the baseline
        };
        // The count restarts with the decoder; a drop in it is a restart.
        let lost = if total >= previous { total - previous } else { 0.0 };
        self.recent.push_back(lost);
        while self.recent.len() > Self::WINDOW {
            self.recent.pop_front();
        }
        if self.recent.len() < Self::WINDOW {
            return false;
        }
        let bad_seconds = self.recent.iter().filter(|lost| **lost > 0.0).count();
        let lost_in_window: f64 = self.recent.iter().sum();
        let fps = if fps.is_finite() && fps > 0.0 { fps } else { 24.0 };
        let needed = (fps * Self::WINDOW as f64 * Self::SHARE).max(Self::FLOOR);
        bad_seconds >= Self::BAD_SECONDS && lost_in_window >= needed
    }
}

/// Whether the machine is running on battery right now. A desktop, or a
/// reading Windows cannot give, is "not on battery".
#[cfg(windows)]
pub fn on_battery() -> bool {
    #[repr(C)]
    struct SystemPowerStatus {
        ac_line_status: u8,
        battery_flag: u8,
        battery_life_percent: u8,
        system_status_flag: u8,
        battery_life_time: u32,
        battery_full_life_time: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> i32;
    }
    let mut status = SystemPowerStatus {
        ac_line_status: 255,
        battery_flag: 0,
        battery_life_percent: 0,
        system_status_flag: 0,
        battery_life_time: 0,
        battery_full_life_time: 0,
    };
    // 0 = offline (on battery), 1 = online, 255 = unknown.
    let ok = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    ok && status.ac_line_status == 0
}

/// Not read on other systems yet — Automatic there goes by heavy files and
/// stutter alone.
#[cfg(not(windows))]
pub fn on_battery() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(on_battery: bool, heavy: bool, stuttered: bool) -> Facts {
        Facts { on_battery, heavy, stuttered }
    }

    #[test]
    fn automatic_stays_on_the_processor_until_something_calls_for_the_card() {
        assert_eq!(choose(Mode::Auto, facts(false, false, false)), (false, Why::Ordinary));
        assert_eq!(choose(Mode::Auto, facts(true, false, false)), (true, Why::Battery));
        assert_eq!(choose(Mode::Auto, facts(false, true, false)), (true, Why::Heavy));
        assert_eq!(choose(Mode::Auto, facts(false, false, true)), (true, Why::Stutter));
        // The longest-lived reason is the one reported.
        assert_eq!(choose(Mode::Auto, facts(true, true, true)), (true, Why::Stutter));
        assert_eq!(choose(Mode::Auto, facts(true, true, false)), (true, Why::Heavy));
    }

    #[test]
    fn always_and_never_ignore_the_facts() {
        for f in [facts(false, false, false), facts(true, true, true)] {
            assert_eq!(choose(Mode::Always, f), (true, Why::Always));
            assert_eq!(choose(Mode::Never, f), (false, Why::Never));
        }
    }

    #[test]
    fn an_unwritten_or_odd_setting_is_automatic() {
        assert_eq!(Mode::parse(None), Mode::Auto);
        assert_eq!(Mode::parse(Some("")), Mode::Auto);
        assert_eq!(Mode::parse(Some("auto")), Mode::Auto);
        assert_eq!(Mode::parse(Some("always")), Mode::Always);
        assert_eq!(Mode::parse(Some("never")), Mode::Never);
        for mode in [Mode::Auto, Mode::Always, Mode::Never] {
            assert_eq!(Mode::parse(Some(mode.as_str())), mode);
        }
    }

    #[test]
    fn only_the_files_a_processor_struggles_with_are_heavy() {
        // An ordinary 4K film, HEVC at 24 fps: not heavy.
        assert!(!is_heavy(3840.0, 2160.0, Some(23.976), Some("hevc")));
        // Cropped scope 4K, same.
        assert!(!is_heavy(3840.0, 1600.0, Some(24.0), Some("hevc")));
        // 4K at 60 fps, and 4K AV1 at any rate.
        assert!(is_heavy(3840.0, 2160.0, Some(59.94), Some("hevc")));
        assert!(is_heavy(3840.0, 2160.0, Some(24.0), Some("av1")));
        assert!(is_heavy(3840.0, 1600.0, Some(60.0), Some("h264")));
        // 8K whatever else it is; 1080p never, even at 60 fps AV1.
        assert!(is_heavy(7680.0, 4320.0, Some(24.0), Some("hevc")));
        assert!(!is_heavy(1920.0, 1080.0, Some(60.0), Some("av1")));
        // A frame rate or codec mpv could not give doesn't make a file heavy.
        assert!(!is_heavy(3840.0, 2160.0, None, None));
    }

    #[test]
    fn sustained_loss_is_falling_behind_and_a_burst_is_not() {
        // 24 fps: 12 frames lost over the window, spread across it.
        let mut watch = DropWatch::default();
        let mut total = 0.0;
        assert!(!watch.feed(total, 24.0)); // baseline
        let mut fired = false;
        for _ in 0..5 {
            total += 3.0;
            fired = watch.feed(total, 24.0);
        }
        assert!(fired);

        // The same loss in a single second: a burst.
        let mut watch = DropWatch::default();
        assert!(!watch.feed(0.0, 24.0));
        assert!(!watch.feed(40.0, 24.0));
        for _ in 0..6 {
            assert!(!watch.feed(40.0, 24.0));
        }

        // A trickle — a frame a second — is not enough either.
        let mut watch = DropWatch::default();
        let mut total = 0.0;
        assert!(!watch.feed(total, 24.0));
        for _ in 0..20 {
            total += 1.0;
            assert!(!watch.feed(total, 24.0));
        }
    }

    #[test]
    fn a_reset_or_a_restarted_count_starts_the_window_over() {
        let mut watch = DropWatch::default();
        let mut total = 0.0;
        watch.feed(total, 24.0);
        for _ in 0..4 {
            total += 5.0;
            assert!(!watch.feed(total, 24.0)); // window not full yet
        }
        watch.reset();
        // After a reset it takes a baseline and a full window again.
        assert!(!watch.feed(total, 24.0));
        for _ in 0..4 {
            total += 5.0;
            assert!(!watch.feed(total, 24.0));
        }
        total += 5.0;
        assert!(watch.feed(total, 24.0));

        // mpv's count going back to zero (a decoder restart) is no loss.
        let mut watch = DropWatch::default();
        watch.feed(100.0, 24.0);
        for _ in 0..8 {
            assert!(!watch.feed(0.0, 24.0));
        }
    }
}
