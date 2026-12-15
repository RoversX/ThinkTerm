//! What a window that reopened at a remembered size may do to itself while
//! startup is still moving it around.
//!
//! Reopening at the size a window was left at is not the end of it. The GUI
//! notices the display scale, recomputes its layout and asks for a window that
//! fits the rows and columns it had, which lands a little smaller than the one
//! it just reopened at -- and the smaller size is what gets remembered, so the
//! window shrinks a little on every launch. A maximized window has the same
//! kind of problem in the other direction: on Wayland it has to wait for the
//! compositor to place it before it can be asked for, or the rect the
//! compositor remembers for un-maximizing is the screen's origin.
//!
//! Both are decisions about a window that is still starting up, and both are
//! made in three places in the GUI, so they live here. Nothing in this module
//! touches a window backend, which is what lets it be tested on its own.

use std::time::{Duration, Instant};

/// How long startup is allowed to keep moving a restored window around. The
/// adjustments this guards against all happen in the first moments: the scale
/// the GUI notices at launch, the first frames it paints.
const SETTLE_TIME: Duration = Duration::from_secs(3);

/// Frames the compositor has to have composited before a maximized window is
/// asked for, and how long after the first of them that is worth waiting.
///
/// A Wayland window is mapped when the client commits a buffer, and the
/// compositor places it then. A maximize that arrives with or before that
/// commit is handled while the window still has no rect, so the rect it
/// remembers for un-maximizing is the screen's origin. The compositor only
/// asks for the next frame once it has composited the last one, so the second
/// frame this window presents means it has been placed.
const COMPOSITED_FRAMES: u32 = 2;
const COMPOSITED_AFTER: Duration = Duration::from_millis(100);

/// How long to wait for those frames before asking anyway. A window that is
/// throttled, unfocused or occluded paints rarely, and it should not sit
/// un-maximized for long.
const MAXIMIZE_BY: Duration = Duration::from_millis(1000);

/// The settle state of one window.
#[derive(Debug, Default)]
pub(crate) struct RestoreSettle {
    /// Whether a remembered size is being held on to at all.
    armed: bool,
    /// A remembered maximized state that has not been asked for yet.
    maximize: bool,
    deadline: Option<Instant>,
    frames: u32,
    first_frame: Option<Instant>,
}

impl RestoreSettle {
    /// A window that is not restoring anything: nothing is held back.
    pub(crate) fn idle() -> Self {
        Self::default()
    }

    /// Arm for a window that reopened at a remembered size, with `maximize`
    /// still to be asked for once the compositor has placed it.
    pub(crate) fn arm(maximize: bool, now: Instant) -> Self {
        Self {
            armed: true,
            maximize,
            deadline: Some(now + SETTLE_TIME),
            frames: 0,
            first_frame: None,
        }
    }

    /// Whether startup may still move the window around.
    pub(crate) fn is_settling(&self, now: Instant) -> bool {
        self.armed && self.deadline.map_or(false, |deadline| now < deadline)
    }

    /// Whether a layout may keep the rows and columns it had -- and with them
    /// ask for a window that fits them.
    ///
    /// The two are one decision: a terminal sized for rows and columns that
    /// were computed for a smaller window, inside a window that was never
    /// resized, comes up a notch smaller than the window it sits in.
    pub(crate) fn preserves_cells(&self, now: Instant) -> bool {
        !self.is_settling(now)
    }

    /// Whether the window may ask for a size of its own.
    ///
    /// A maximized window is sized by the compositor, and on Wayland a size
    /// request never reaches it: the backend fakes a configure and the client
    /// renders at a size nobody agreed to. Committing that against a maximized
    /// window makes the compositor take it back out of maximized to match.
    pub(crate) fn allows_size_request(&self, now: Instant, maximized: bool) -> bool {
        !self.maximize && !maximized && !self.is_settling(now)
    }

    /// A frame of this window reached the screen. Returns true when a
    /// remembered maximized state should be asked for now.
    pub(crate) fn on_frame_presented(&mut self, now: Instant) -> bool {
        self.frames = self.frames.saturating_add(1);
        let first = *self.first_frame.get_or_insert(now);
        if !self.maximize {
            return false;
        }
        let since_first = now.saturating_duration_since(first);
        let composited = self.frames >= COMPOSITED_FRAMES && since_first >= COMPOSITED_AFTER;
        let waited_long_enough = since_first >= MAXIMIZE_BY;
        if !(composited || waited_long_enough) {
            return false;
        }
        self.maximize = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn a_window_that_restores_nothing_is_not_held_back() {
        let now = Instant::now();
        let settle = RestoreSettle::idle();
        assert!(settle.preserves_cells(now));
        assert!(settle.allows_size_request(now, false));
        assert!(!settle.is_settling(now));
    }

    #[test]
    fn a_settling_window_keeps_the_size_it_reopened_at() {
        let base = Instant::now();
        let settle = RestoreSettle::arm(false, base);

        // Startup may not resize the window, and may not lay the terminal out
        // for a window it is not going to ask for either.
        assert!(!settle.preserves_cells(at(base, 0)));
        assert!(!settle.allows_size_request(at(base, 0), false));
        assert!(!settle.preserves_cells(at(base, 2_999)));
        assert!(!settle.allows_size_request(at(base, 2_999), false));

        // Once startup has settled the window is the GUI's to resize again.
        assert!(settle.preserves_cells(at(base, 3_000)));
        assert!(settle.allows_size_request(at(base, 3_000), false));
    }

    #[test]
    fn maximize_waits_for_the_compositor_to_composite() {
        let base = Instant::now();
        let mut settle = RestoreSettle::arm(true, base);

        // The first frame is committed, not composited.
        assert!(!settle.on_frame_presented(at(base, 0)));
        // Two frames, but the second came too soon to mean the compositor
        // placed the window.
        assert!(!settle.on_frame_presented(at(base, 16)));
        assert!(!settle.on_frame_presented(at(base, 60)));
        // Two frames, long enough after the first.
        assert!(settle.on_frame_presented(at(base, 120)));
    }

    #[test]
    fn maximize_is_asked_for_once() {
        let base = Instant::now();
        let mut settle = RestoreSettle::arm(true, base);
        assert!(!settle.on_frame_presented(at(base, 0)));
        assert!(settle.on_frame_presented(at(base, 120)));
        // A later frame must not ask again: the window is maximized by then.
        assert!(!settle.on_frame_presented(at(base, 200)));
        assert!(!settle.on_frame_presented(at(base, 5_000)));
    }

    #[test]
    fn maximize_does_not_wait_forever_for_frames() {
        let base = Instant::now();
        let mut settle = RestoreSettle::arm(true, base);
        // A window that paints once and then sits throttled still gets there.
        assert!(!settle.on_frame_presented(at(base, 0)));
        assert!(settle.on_frame_presented(at(base, 1_000)));
    }

    #[test]
    fn a_window_without_a_maximized_state_never_asks() {
        let base = Instant::now();
        let mut settle = RestoreSettle::arm(false, base);
        assert!(!settle.on_frame_presented(at(base, 0)));
        assert!(!settle.on_frame_presented(at(base, 120)));
        assert!(!settle.on_frame_presented(at(base, 5_000)));
    }

    #[test]
    fn a_maximized_window_is_not_resized_by_itself() {
        let base = Instant::now();
        let mut settle = RestoreSettle::arm(true, base);

        // Before the maximize has been asked for, and after it.
        assert!(!settle.allows_size_request(at(base, 0), false));
        assert!(!settle.on_frame_presented(at(base, 0)));
        assert!(settle.on_frame_presented(at(base, 120)));
        assert!(!settle.allows_size_request(at(base, 200), true));

        // And a window that is settled but maximized is still the
        // compositor's to size.
        let settled = RestoreSettle::arm(false, base);
        assert!(!settled.allows_size_request(at(base, 10_000), true));
        assert!(settled.allows_size_request(at(base, 10_000), false));
    }
}
