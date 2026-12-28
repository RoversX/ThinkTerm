//! Presentation state for the settings window. The saved values and hit
//! targets always change immediately. Only their visual indicators move.

use super::{Appearance, Duration, Instant, SettingsAction, SettingsSection};
use crate::ui::color::mix;
pub(super) use crate::ui::spring::Span;
#[cfg(test)]
use crate::ui::spring::MAX_SETTLE;
use crate::ui::spring::{Sample, Spring, SLIDE};
use crate::ui::UiPalette;

// Short switches need a little more rebound to be visible over their
// much shorter travel. Both springs are underdamped.
const SWITCH: Spring = Spring {
    frequency: 26.0,
    damping: 0.60,
};
const EMPHASIS: Duration = Duration::from_millis(165);
const HOVER: Duration = Duration::from_millis(105);
const DISCLOSURE: Duration = Duration::from_millis(195);
const MENU_OPEN: Duration = Duration::from_millis(135);
const MENU_CLOSE: Duration = Duration::from_millis(95);
const MENU_ROW: Duration = Duration::from_millis(88);
const HELP: Duration = Duration::from_millis(95);
const PAGE: Duration = Duration::from_millis(145);
pub(super) const THEME: Duration = Duration::from_millis(205);

fn eased(now: Instant, start: Instant, duration: Duration) -> f32 {
    let t = (now.saturating_duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.0);
    // A short ease-out responds on the next frame without overshooting.
    (1.0 - (1.0 - t).powi(3) * (1.0 + 2.0 * t)).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Toggle(SettingsAction),
    Track(SettingsAction),
    Navigation { searching: bool },
    Highlight(SettingsAction),
    Hover(SettingsAction),
    Disclosure(SettingsAction),
    Menu(SettingsAction),
}

#[derive(Debug, Clone)]
struct Transition {
    key: Key,
    selected: usize,
    from: Sample,
    to: Span,
    started: Instant,
}

impl Transition {
    fn sample(&self, now: Instant) -> Sample {
        if self.from == Sample::still(self.to) || now <= self.started {
            return self.from;
        }
        let elapsed = now.duration_since(self.started);
        match self.key {
            Key::Toggle(_) => SWITCH.sample(self.from, self.to, elapsed),
            Key::Track(_) => SLIDE.sample(self.from, self.to, elapsed),
            Key::Navigation { .. } => {
                Spring::for_travel(self.from.position, self.to).sample(self.from, self.to, elapsed)
            }
            key => {
                let duration = match key {
                    Key::Hover(_) => HOVER,
                    Key::Disclosure(_) => DISCLOSURE,
                    Key::Menu(_) if self.selected == 0 => MENU_CLOSE,
                    Key::Menu(_) => MENU_OPEN,
                    _ => EMPHASIS,
                };
                Sample::still(
                    self.from
                        .position
                        .towards(self.to, eased(now, self.started, duration)),
                )
            }
        }
    }

    fn redirect_navigation(&self, last_frame: Instant, target: Span) -> Sample {
        self.sample(last_frame).redirected(target)
    }

    fn update(
        &mut self,
        now: Instant,
        last_frame: Instant,
        selected: usize,
        target: Span,
    ) -> Sample {
        if self.selected != selected {
            self.from = match self.key {
                Key::Navigation { .. } => self.redirect_navigation(last_frame, target),
                _ => self.sample(now),
            };
            self.to = target;
            self.selected = selected;
            self.started = now;
        } else if self.to != target
            && matches!(self.key, Key::Toggle(_))
            && self.from != Sample::still(self.to)
            && (self.to.left == target.left || self.to.right == target.right)
        {
            // Pressing or cancelling during a rebound changes one edge.
            // Retarget from the running spring, including its velocity.
            self.from = self.sample(now);
            self.to = target;
            self.started = now;
        } else if self.to != target {
            // A different font, locale or window size is a layout change.
            self.from = Sample::still(target);
            self.to = target;
        }
        let value = self.sample(now);
        if value == Sample::still(target) {
            self.from = value;
        }
        value
    }
}

/// Only palette tokens survive a frame. Files, controls, and the previous
/// window contents never enter an animation cache.
#[derive(Debug, Clone)]
struct ThemeFade {
    from: UiPalette,
    target: UiPalette,
    visible: UiPalette,
    // Icon colours keep fading even when the text switches contrast.
    from_dark: f32,
    dark: f32,
    last: Instant,
    elapsed: Duration,
}

impl ThemeFade {
    fn settled(palette: UiPalette, now: Instant) -> Self {
        Self {
            from: palette,
            target: palette,
            visible: palette,
            from_dark: palette.is_dark() as u8 as f32,
            dark: palette.is_dark() as u8 as f32,
            last: now,
            elapsed: THEME,
        }
    }

    fn advance(&mut self, palette: UiPalette, now: Instant, animate: bool) {
        if !animate
            || matches!(
                palette.appearance,
                Appearance::DarkHighContrast | Appearance::LightHighContrast
            )
        {
            *self = Self::settled(palette, now);
            return;
        }
        if self.target.window_bg != palette.window_bg {
            self.from = self.visible;
            self.from_dark = self.dark;
            // Show a change on the very first frame after a settled
            // theme. A reversal starts at the last visible colour.
            self.last = if self.elapsed >= THEME {
                now.checked_sub(Duration::from_millis(16)).unwrap_or(now)
            } else {
                now
            };
            self.elapsed = Duration::ZERO;
        } else if self.elapsed >= THEME {
            self.visible = palette;
            self.dark = palette.is_dark() as u8 as f32;
        }
        // The active terminal scheme may follow the new mode a frame
        // later. A header-only update must not cancel an ongoing fade.
        self.target = palette;
        if self.elapsed >= THEME {
            return;
        }
        let delta = now.saturating_duration_since(self.last);
        self.last = now;
        // Updating the terminal scheme can occupy the event loop for an
        // entire transition. Keep a few visible frames after a short stall.
        // Long gaps (e.g. a hidden window) should never replay an old mode.
        self.elapsed += if delta > THEME * 2 {
            THEME
        } else {
            delta.min(Duration::from_millis(48))
        };
        if self.elapsed >= THEME {
            self.visible = palette;
            self.dark = palette.is_dark() as u8 as f32;
            return;
        }
        let t = self.elapsed.as_secs_f32() / THEME.as_secs_f32();
        let fraction = t * t * (3.0 - 2.0 * t);
        self.visible = self.blend(fraction);
        self.dark = self.from_dark + (palette.is_dark() as u8 as f32 - self.from_dark) * fraction;
    }

    fn blend(&self, fraction: f32) -> UiPalette {
        let a = self.from;
        let b = self.target;
        let bg = mix(a.window_bg, b.window_bg, fraction);
        // Crossing from light to dark, blending the text too would turn it
        // the same grey as the surface. Use the more legible of the two inks.
        let mut out = if bg.contrast_ratio(&a.text) > bg.contrast_ratio(&b.text) {
            a
        } else {
            b
        };
        out.window_bg = bg;
        out.workspace_sidebar_bg = mix(a.workspace_sidebar_bg, b.workspace_sidebar_bg, fraction);
        out.card_bg = mix(a.card_bg, b.card_bg, fraction);
        out.group_bg = mix(a.group_bg, b.group_bg, fraction);
        out.control_bg = mix(a.control_bg, b.control_bg, fraction);
        out.control_border = mix(a.control_border, b.control_border, fraction);
        out.control_hover_bg = mix(a.control_hover_bg, b.control_hover_bg, fraction);
        out.control_pressed_bg = mix(a.control_pressed_bg, b.control_pressed_bg, fraction);
        out.separator = mix(a.separator, b.separator, fraction);
        out.sidebar_row_active_bg = mix(a.sidebar_row_active_bg, b.sidebar_row_active_bg, fraction);
        out.sidebar_row_active_border = mix(
            a.sidebar_row_active_border,
            b.sidebar_row_active_border,
            fraction,
        );
        out.track_off = mix(a.track_off, b.track_off, fraction);
        if bg.contrast_ratio(&out.secondary_text) < 3.0 {
            out.secondary_text = out.text;
        }
        if bg.contrast_ratio(&out.muted_text) < 2.5 {
            out.muted_text = out.secondary_text;
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowMove {
    Snap,
    Follow,
    Return,
}

// The open menu has a single moving highlight. Keep its last painted
// position so that reversing never advances towards a stale destination.
#[derive(Debug, Clone)]
struct MenuRow {
    trigger: SettingsAction,
    index: usize,
    shown: f32,
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
}

impl MenuRow {
    fn position(&self, now: Instant) -> f32 {
        let t = eased(now, self.start, self.duration);
        self.from + (self.to - self.from) * t
    }
}

#[derive(Debug, Clone)]
pub(super) struct Motion {
    now: Instant,
    last_frame: Instant,
    enabled: bool,
    tracks: Vec<Transition>,
    theme: Option<ThemeFade>,
    cursor: usize,
    page: Option<SettingsSection>,
    page_started: Option<Instant>,
    active: bool,
    menu_row: Option<MenuRow>,
    menu_row_active: bool,
}

impl Default for Motion {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            now,
            last_frame: now,
            enabled: true,
            tracks: Vec::new(),
            theme: None,
            cursor: 0,
            page: None,
            page_started: None,
            active: false,
            menu_row: None,
            menu_row_active: false,
        }
    }
}

impl Motion {
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn begin(&mut self, now: Instant, enabled: bool, page: Option<SettingsSection>) {
        self.last_frame = self.now;
        self.now = now;
        self.enabled = enabled;
        if !enabled {
            self.tracks.clear();
            self.page_started = None;
        }
        if page != self.page {
            self.page_started = (enabled && page.is_some() && self.page.is_some()).then_some(now);
            self.page = page;
        }
        self.begin_pass();
    }

    /// The atlas can grow and cause a second pass at the same instant.
    pub(super) fn begin_pass(&mut self) {
        self.cursor = 0;
        self.active = false;
        self.menu_row_active = false;
    }

    pub(super) fn finish(&mut self) -> bool {
        self.tracks.truncate(self.cursor);
        self.active || self.menu_row_active || self.palette().is_some()
    }

    /// Only pace frames requested solely by the menu highlight. A slow
    /// paint should leave time for input to supply the next frame. Keep
    /// the native cadence on fast renderers and never wait past 33 ms.
    pub(super) fn menu_frame_deadline(&self, presented: Instant) -> Option<Instant> {
        if !self.menu_row_active || self.active || self.palette().is_some() {
            return None;
        }
        let cost = presented.saturating_duration_since(self.now);
        if cost < Duration::from_millis(8) {
            return None;
        }
        // Leave two paint times for input and other windows, bounded by
        // one 30 Hz interval including the paint we just finished.
        let spacing = (cost * 3).min(Duration::from_millis(33));
        (cost < spacing).then_some(self.now + spacing)
    }

    /// A page's first paint may build glyphs for most of a transition.
    /// Start the visible trip when that frame is ready. A disclosure can
    /// incur the same cost one frame later, when the body first has height.
    pub(super) fn presented(&mut self, at: Instant) {
        if self.page_started == Some(self.now) {
            self.page_started = Some(at);
        }
        let blocked = at
            .saturating_duration_since(self.now)
            .saturating_sub(Duration::from_millis(16));
        for track in &mut self.tracks {
            if track.from == Sample::still(track.to) {
                continue;
            }
            match track.key {
                Key::Navigation { .. } if track.started == self.now => track.started = at,
                Key::Menu(_) | Key::Disclosure(_) => track.started += blocked,
                _ => {}
            }
        }
    }

    pub(super) fn prepare_palette(&mut self, target: UiPalette) {
        let now = self.now;
        self.theme
            .get_or_insert_with(|| ThemeFade::settled(target, now))
            .advance(target, now, self.enabled);
    }

    pub(super) fn tile_darkness(&self) -> f32 {
        self.theme.as_ref().map_or(0.0, |t| t.dark)
    }

    pub(super) fn palette(&self) -> Option<&UiPalette> {
        self.theme
            .as_ref()
            .filter(|t| t.elapsed < THEME)
            .map(|t| &t.visible)
    }

    fn sample(&mut self, key: Key, selected: usize, target: Span) -> Sample {
        if !self.enabled {
            return Sample::still(target);
        }
        // Normally the next control is already at cursor. Matching by its
        // action also works when a preceding row is filtered out or inserted.
        let at = self.cursor;
        self.cursor += 1;
        if let Some(index) = self.tracks[at..].iter().position(|entry| entry.key == key) {
            if index != 0 {
                self.tracks.swap(at, at + index);
            }
        } else {
            self.tracks.push(Transition {
                key,
                selected,
                from: Sample::still(target),
                to: target,
                started: self.now,
            });
            let last = self.tracks.len() - 1;
            self.tracks.swap(at, last);
        }
        let value = self.tracks[at].update(self.now, self.last_frame, selected, target);
        self.active |= value != Sample::still(target);
        value
    }

    pub(super) fn toggle(
        &mut self,
        action: SettingsAction,
        on: bool,
        pressed: bool,
        travel: f32,
        diameter: f32,
    ) -> (f32, Span) {
        // Keep the pressed shape in the same track. On a successful
        // release the spring starts at the visible edges. A cancelled
        // press simply restores the knob without moving the switch.
        let extra = if pressed {
            (diameter * 0.16).min(travel)
        } else {
            0.
        };
        let target = if on {
            Span::new(travel - extra, travel + diameter)
        } else {
            Span::new(0., diameter + extra)
        };
        let sample = self.sample(Key::Toggle(action), on as usize, target);
        // Normalise within the room left by the current knob width. A
        // second press or release must not jump the colour to an endpoint.
        let width = sample.position.right - sample.position.left;
        let room = (travel + diameter - width).max(1.0);
        let amount = (sample.position.left / room).clamp(0.0, 1.0);
        (amount, sample.thumb(Span::new(0.0, travel + diameter)))
    }

    pub(super) fn highlight(&mut self, action: SettingsAction, selected: bool) -> f32 {
        self.sample(
            Key::Highlight(action),
            selected as usize,
            Span::point(selected as u8 as f32),
        )
        .position
        .left
    }

    pub(super) fn hover(&mut self, action: SettingsAction, over: bool) -> f32 {
        self.sample(
            Key::Hover(action),
            over as usize,
            Span::point(over as u8 as f32),
        )
        .position
        .left
    }

    pub(super) fn menu(&mut self, action: SettingsAction, open: bool) -> f32 {
        self.sample(
            Key::Menu(action),
            open as usize,
            Span::point(open as u8 as f32),
        )
        .position
        .left
    }

    /// Work in viewport coordinates. When the user scrolls through a long
    /// list, the indicator stays under the pointer as new items pass it.
    pub(super) fn menu_row(
        &mut self,
        trigger: SettingsAction,
        index: usize,
        bounds: Span,
        movement: RowMove,
    ) -> f32 {
        let to = bounds.left;
        let row = self.menu_row.get_or_insert(MenuRow {
            trigger,
            index,
            shown: to,
            from: to,
            to,
            start: self.now,
            duration: MENU_ROW,
        });
        if !self.enabled
            || movement == RowMove::Snap
            || trigger != row.trigger
            || (index == row.index && row.to != to)
        {
            row.from = to;
        } else if index != row.index {
            // Catch up during a sweep in the same direction. On reversal,
            // turn at the last visible position, not the next sampled one.
            row.from = row
                .position(self.now)
                .clamp(row.shown.min(to), row.shown.max(to));
            let lead = self
                .now
                .saturating_duration_since(self.last_frame)
                .min(Duration::from_millis(10));
            row.start = self.now - lead;
            // Track the pointer promptly, but give the trip back to the
            // checked choice enough time to cross several visible rows.
            row.duration = MENU_ROW;
            if movement == RowMove::Return {
                let rows = (to - row.from).abs() / (bounds.right - to).max(1.);
                row.duration += Duration::from_millis(((rows - 1.).clamp(0., 3.) * 12.) as u64);
            }
        }
        row.trigger = trigger;
        row.index = index;
        row.to = to;
        row.shown = row.position(self.now);
        // Land on the exact target in this frame rather than repainting
        // the entire window for the last pixel of a monotone ease-out.
        self.menu_row_active = (row.shown.round() - to.round()).abs() > 1.;
        if !self.menu_row_active {
            row.from = to;
            row.shown = to;
        }
        row.shown
    }

    pub(super) fn disclosure(&mut self, action: SettingsAction, open: bool) -> f32 {
        let key = Key::Disclosure(action);
        // A label and its contents share one transition, even when one is
        // laid out by a generic preferences row and the other by its caller.
        if let Some(entry) = self.tracks[..self.cursor]
            .iter()
            .find(|entry| entry.key == key)
        {
            return entry.sample(self.now).position.left;
        }
        self.sample(key, open as usize, Span::point(open as u8 as f32))
            .position
            .left
    }

    pub(super) fn selection(
        &mut self,
        first: SettingsAction,
        index: usize,
        target: Span,
        track: Span,
    ) -> Span {
        self.sample(Key::Track(first), index, target).thumb(track)
    }

    /// One vertical track for the whole list. Use content coordinates so
    /// scrolling translates the selection without starting another slide.
    pub(super) fn navigation(
        &mut self,
        section: Option<SettingsSection>,
        top: f32,
        height: f32,
        extent: f32,
    ) -> (f32, f32) {
        // Search has its own list, including the "All" row. Reflowing
        // the existing choice is a layout change, not a different tab.
        let key = Key::Navigation {
            searching: self.page.is_none(),
        };
        let index = section.map_or(0, |section| section as usize + 1);
        let target = Span::new(top, top + height);
        let marker = self
            .sample(key, index, target)
            .thumb(Span::new(0.0, extent));
        (marker.left, marker.right - marker.left)
    }

    /// Fade a pointer hint in after its delay. Dismissal and keyboard
    /// access are immediate, with no invisible bubble left in the way.
    pub(super) fn help_opacity(&mut self, deadline: Instant) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        let progress = eased(self.now, deadline, HELP);
        self.active |= progress < 1.0;
        0.6 + progress * 0.4
    }

    /// A new page enters gently. Never retain a picture of the previous
    /// page, which could contain a private path, a key or a live QR code.
    pub(super) fn page_progress(&mut self) -> f32 {
        let Some(start) = self.page_started else {
            return 1.0;
        };
        let amount = eased(self.now, start, PAGE);
        if amount < 1.0 {
            self.active = true;
        } else {
            self.page_started = None;
        }
        amount
    }
}

#[cfg(test)]
mod tests {
    use super::Appearance as SystemAppearance;
    use super::*;
    use SettingsAction::{ToggleCopyOnSelect as COPY, ToggleMainWindowFrameRestore as FRAME};
    use SettingsSection::{Appearance, General};

    #[test]
    fn opacity_curves_have_monotonic_progress_and_exact_endpoints() {
        for duration in [
            EMPHASIS, PAGE, HELP, HOVER, DISCLOSURE, MENU_OPEN, MENU_CLOSE, MENU_ROW,
        ] {
            let start = Instant::now();
            let mut previous = 0.0;
            assert_eq!(eased(start, start, duration), 0.0);
            for i in 1..=1000 {
                let now = start + duration * i / 1000;
                let value = eased(now, start, duration);
                assert!(value >= previous && value <= 1.0);
                previous = value;
            }
            assert_eq!(previous, 1.0);
        }
    }

    #[test]
    fn a_fold_shares_its_height_with_the_arrow_and_handles_a_cold_first_layout() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let action = SettingsAction::ToggleTypographySizes;
        motion.begin(start, true, Some(Appearance));
        assert_eq!(motion.disclosure(action, false), 0.);
        assert!(!motion.finish());
        motion.begin(start, true, Some(Appearance));
        assert_eq!(motion.disclosure(action, true), 0.);
        assert!(motion.finish());
        let at = start + Duration::from_millis(18);
        motion.begin(at, true, Some(Appearance));
        let first = motion.disclosure(action, true);
        assert_eq!(first, motion.disclosure(action, true));
        assert_eq!(motion.tracks.len(), 1);
        assert!(motion.finish());
        let presented = at + Duration::from_millis(160);
        motion.presented(presented);
        motion.begin(presented, true, Some(Appearance));
        let next = motion.disclosure(action, true);
        assert!(first > 0. && next > first && next < 0.5);
        motion.finish();
        motion.begin(presented, true, Some(Appearance));
        assert_eq!(motion.disclosure(action, false), next);
        assert!(motion.finish());
        motion.begin(presented + DISCLOSURE, true, Some(Appearance));
        assert_eq!(motion.disclosure(action, false), 0.);
        assert!(!motion.finish());
    }

    #[test]
    fn rapid_menu_reversal_and_disabled_motion_do_not_leave_a_popup() {
        let start = Instant::now();
        let action = SettingsAction::ToggleLanguageMenu;
        let mut motion = Motion::default();
        motion.begin(start, true, Some(General));
        assert_eq!(motion.menu(action, false), 0.);
        assert!(!motion.finish());
        motion.begin(start, true, Some(General));
        motion.menu(action, true);
        motion.finish();
        let at = start + MENU_OPEN / 2;
        motion.begin(at, true, Some(General));
        let open = motion.menu(action, true);
        assert!(open > 0. && open < 1.);
        motion.finish();
        motion.begin(at, true, Some(General));
        assert_eq!(motion.menu(action, false), open);
        motion.finish();
        motion.begin(at + MENU_CLOSE / 2, true, Some(General));
        let closing = motion.menu(action, true);
        assert!(closing > 0. && closing < open);
        motion.finish();
        motion.begin(at + MENU_CLOSE, false, Some(General));
        assert_eq!(motion.menu(action, false), 0.);
        assert_eq!(motion.disclosure(action, true), 1.);
        assert_eq!(motion.hover(action, true), 1.);
        assert!(!motion.finish());
    }

    #[test]
    fn menu_highlight_slides_once_and_respects_reduced_motion() {
        let start = Instant::now();
        let action = SettingsAction::ToggleLanguageMenu;
        let mut motion = Motion::default();
        let mut sample = |at, index, y, enabled| {
            motion.begin(at, enabled, Some(General));
            let top = motion.menu_row(action, index, Span::new(y, y + 32.), RowMove::Follow);
            (top, motion.finish())
        };
        assert_eq!(sample(start, 2, 64., true), (64., false));
        assert_eq!(sample(start, 1, 32., true), (64., true));
        let mid = start + MENU_ROW / 2;
        let position = sample(mid, 1, 32., true).0;
        assert!(position > 32. && position < 64.);
        assert_eq!(sample(mid, 2, 64., true), (position, true));
        let end = mid + MENU_ROW;
        assert_eq!(sample(end, 2, 64., true), (64., false));
        assert_eq!(sample(end, 5, 96., false), (96., false));
    }

    #[test]
    fn only_a_busy_menu_row_can_defer_its_next_paint() {
        let start = Instant::now();
        let action = SettingsAction::ToggleLanguageMenu;
        let mut motion = Motion::default();
        let at = |ms| start + Duration::from_millis(ms);
        motion.begin(start, true, Some(General));
        motion.menu_row(action, 0, Span::new(0., 32.), RowMove::Follow);
        motion.hover(COPY, false);
        assert!(!motion.finish());
        assert_eq!(motion.menu_frame_deadline(at(12)), None);

        motion.begin(at(100), true, Some(General));
        motion.menu_row(action, 3, Span::new(96., 128.), RowMove::Return);
        motion.hover(COPY, false);
        assert!(motion.finish());
        assert_eq!(motion.menu_frame_deadline(at(102)), None);
        assert_eq!(motion.menu_frame_deadline(at(116)), Some(at(133)));
        assert_eq!(motion.menu_frame_deadline(at(140)), None);

        // An atlas retry at the same timestamp can add a second animation.
        motion.begin_pass();
        motion.menu_row(action, 3, Span::new(96., 128.), RowMove::Return);
        motion.hover(COPY, true);
        assert!(motion.finish());
        assert_eq!(motion.menu_frame_deadline(at(116)), None);
        motion.begin(at(123), false, Some(General));
        motion.menu_row(action, 0, Span::new(0., 32.), RowMove::Follow);
        assert!(!motion.finish());
        assert_eq!(motion.menu_frame_deadline(at(137)), None);
    }

    #[test]
    fn paced_menu_reverses_from_the_last_visible_frame() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let mut paint = |ms, row| {
            let now = start + Duration::from_millis(ms);
            motion.begin(now, true, None);
            let y = 32. * row as f32;
            let top = motion.menu_row(
                SettingsAction::ToggleLanguageMenu,
                row,
                Span::new(y, y + 32.),
                RowMove::Follow,
            );
            motion.finish();
            (
                top,
                motion.menu_frame_deadline(now + Duration::from_millis(14)),
            )
        };
        assert_eq!(paint(0, 5), (160., None));
        let (first, due) = paint(200, 1);
        assert!(first < 160. && first > 32. && due.is_some());
        let (mid, _) = paint(233, 1);
        assert!(mid < first && mid > 32.);
        // Input arrives between paints, before the next deadline. The
        // previous destination would have been much closer by now.
        let turned = paint(250, 5).0;
        assert!(turned > mid && turned < 160.);
        assert!(paint(283, 5).0 > turned);
        assert_eq!(paint(365, 5), (160., None));
    }

    #[test]
    fn menu_stops_requesting_frames_at_the_last_visible_pixel() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let mut frame = |ms, row| {
            motion.begin(start + Duration::from_millis(ms), true, Some(General));
            let y = 32. * row as f32;
            let top = motion.menu_row(
                SettingsAction::ToggleLanguageMenu,
                row,
                Span::new(y, y + 32.),
                RowMove::Follow,
            );
            (top, motion.finish())
        };
        assert_eq!(frame(0, 0), (0., false));
        let (first, moving) = frame(500, 1);
        assert!(moving && first > 0. && first < 16.);
        assert_eq!(frame(570, 1), (32., false));
        assert_eq!(frame(600, 1), (32., false));
        let (first, moving) = frame(800, 4);
        assert!(moving && first > 32. && first < 128.);
        // 76 ms into this slide the remaining travel rounds to one pixel.
        assert_eq!(frame(866, 4), (128., false));
    }

    #[test]
    fn a_pointer_tip_only_requests_frames_for_its_short_fade() {
        let start = Instant::now();
        let mut motion = Motion::default();
        motion.begin(start, true, None);
        let first = motion.help_opacity(start);
        assert!(first > 0.0 && first < 1.0);
        assert!(motion.finish());
        motion.begin(start + HELP, true, None);
        assert_eq!(motion.help_opacity(start), 1.0);
        assert!(!motion.finish());
        motion.begin(start + HELP, false, None);
        assert_eq!(motion.help_opacity(start + HELP), 1.0);
        assert!(!motion.finish());
    }

    #[test]
    fn a_slow_first_paint_does_not_skip_the_sidebar_slide() {
        let mut motion = Motion::default();
        let now = Instant::now();
        motion.begin(now, true, Some(General));
        assert_eq!(motion.navigation(Some(General), 0., 36., 340.), (0., 36.));
        assert!(!motion.finish());

        let page = Some(SettingsSection::Terminal);
        let target = |motion: &mut Motion| motion.navigation(page, 166., 47., 340.);
        motion.begin(now, true, page);
        assert_eq!(target(&mut motion), (0., 36.));
        assert_eq!(motion.page_progress(), 0.0);
        assert!(motion.finish());
        let ready = now + Duration::from_millis(200);
        motion.presented(ready);
        let mut peak = 0.0_f32;
        for ms in 1..=450 {
            let at = ready + Duration::from_millis(ms);
            motion.begin(at, true, page);
            let (top, height) = target(&mut motion);
            if ms == 16 {
                assert!(top > 0. && top < 20.);
                assert!(motion.page_progress() < 0.3);
            }
            assert!(top >= 0. && height > 0. && top + height <= 340.);
            peak = peak.max(top);
            if ms == 450 {
                assert_eq!((top, height), (166., 47.));
                assert!(!motion.finish());
            } else if motion.finish() {
                motion.presented(at);
            }
        }
        assert!(peak > 166. && peak < 172.);
    }

    #[test]
    fn fast_sidebar_clicks_turn_at_the_last_visible_position() {
        let start = Instant::now();
        let mut motion = Motion::default();
        let first = Some(General);
        let far = Some(SettingsSection::CommandPalette);
        let near = Some(SettingsSection::Terminal);
        motion.begin(start, true, first);
        motion.navigation(first, 0., 36., 750.);
        motion.finish();
        motion.begin(start, true, far);
        motion.navigation(far, 446., 36., 750.);
        motion.finish();
        motion.begin(start + Duration::from_millis(60), true, far);
        let visible = motion.navigation(far, 446., 36., 750.);
        motion.finish();

        // Input arrives while the window is busy. Do not jump ahead
        // through the rows that never reached the screen.
        let turn = start + Duration::from_millis(130);
        motion.begin(turn, true, near);
        assert_eq!(motion.navigation(near, 166., 36., 750.), visible);
        motion.finish();
        for ms in 1..=450 {
            motion.begin(turn + Duration::from_millis(ms), true, near);
            let (top, _) = motion.navigation(near, 166., 36., 750.);
            assert!(top <= visible.0.max(166.) + 12.);
            assert!(top >= visible.0.min(166.) - 12.);
            motion.finish();
        }
        motion.begin(turn + MAX_SETTLE, true, near);
        assert_eq!(motion.navigation(near, 166., 36., 750.), (166., 36.));
        assert!(!motion.finish());
    }

    #[test]
    fn sidebar_retargets_both_edges_but_never_slides_into_another_list() {
        let mut motion = Motion::default();
        let now = Instant::now();
        motion.begin(now, true, Some(General));
        motion.navigation(Some(General), 0., 36., 400.);
        motion.finish();
        motion.begin(now, true, Some(Appearance));
        motion.navigation(Some(Appearance), 38., 46., 400.);
        motion.finish();
        let mid = now + Duration::from_millis(62);
        motion.begin(mid, true, Some(Appearance));
        let marker = motion.navigation(Some(Appearance), 38., 46., 400.);
        assert!(marker.0 > 0. && marker.0 < 38.);
        motion.finish();
        motion.begin(mid, true, Some(General));
        assert_eq!(motion.navigation(Some(General), 0., 36., 400.), marker);
        motion.begin_pass();
        assert_eq!(motion.navigation(Some(General), 0., 36., 400.), marker);
        assert!(motion.finish());

        motion.begin(mid, true, None);
        assert_eq!(motion.navigation(None, 0., 36., 200.), (0., 36.));
        assert!(!motion.finish());
        motion.begin(mid, true, None);
        assert_eq!(motion.navigation(Some(General), 38., 36., 200.), (0., 36.));
        assert!(motion.finish());
        // A wrapped label changes the destination geometry, not the choice.
        motion.begin(mid, true, None);
        assert_eq!(motion.navigation(Some(General), 54., 48., 200.), (54., 48.));
        assert!(!motion.finish());
        // Let the selection scroll away, then reveal a different row.
        motion.begin(mid, true, None);
        assert!(!motion.finish());
        motion.begin(mid, true, None);
        assert_eq!(
            motion.navigation(Some(Appearance), 96., 36., 200.),
            (96., 36.)
        );
        assert!(!motion.finish());
        motion.begin(mid, false, None);
        assert_eq!(motion.navigation(None, 0., 36., 200.), (0., 36.));
        assert!(!motion.finish());
    }

    #[test]
    fn interrupted_slides_resume_from_both_visible_edges_and_then_idle() {
        let now = Instant::now();
        let mut motion = Motion::default();
        let a = Span::new(2.0, 48.0);
        let b = Span::new(107.0, 216.0);
        motion.begin(now, true, Some(General));
        assert_eq!(motion.selection(COPY, 0, a, Span::new(2., 216.)), a);
        assert!(!motion.finish());
        motion.begin(now, true, Some(General));
        assert_eq!(motion.selection(COPY, 1, b, Span::new(2., 216.)), a);
        assert!(motion.finish());

        let reverse = now + Duration::from_millis(60);
        motion.begin(reverse, true, Some(General));
        let between = motion.selection(COPY, 1, b, Span::new(2., 216.));
        assert!(a.left < between.left && between.left < b.left);
        assert!(a.right < between.right && between.right < b.right);
        assert!(motion.finish());
        motion.begin(reverse, true, Some(General));
        assert_eq!(motion.selection(COPY, 0, a, Span::new(2., 216.)), between);
        motion.begin_pass();
        assert_eq!(motion.selection(COPY, 0, a, Span::new(2., 216.)), between);
        assert!(motion.finish());
        motion.begin(reverse + MAX_SETTLE, true, Some(General));
        assert_eq!(motion.selection(COPY, 0, a, Span::new(2., 216.)), a);
        assert!(!motion.finish());
    }

    #[test]
    fn a_fast_reversal_brakes_from_the_previous_velocity() {
        let start = Instant::now();
        let a = Span::new(2., 50.);
        let b = Span::new(98., 146.);
        let mut slide = Transition {
            key: Key::Track(COPY),
            selected: 0,
            from: Sample::still(a),
            to: a,
            started: start,
        };
        slide.update(start, start, 1, b);
        let reverse = start + Duration::from_millis(48);
        let moving = slide.sample(reverse);
        assert!(moving.velocity.left > 0.0);
        assert_eq!(slide.update(reverse, start, 0, a), moving);
        let braking = slide.sample(reverse + Duration::from_millis(4));
        assert!(braking.position.left > moving.position.left);
        assert!(braking.velocity.left < moving.velocity.left);
        assert!(
            slide
                .sample(reverse + Duration::from_millis(50))
                .velocity
                .left
                < 0.0
        );
        assert_eq!(slide.sample(reverse + MAX_SETTLE), Sample::still(a));
    }

    #[test]
    fn sliders_rebound_in_the_middle_and_compress_at_the_ends() {
        let track = Span::new(2., 146.);
        let a = Span::new(2., 50.);
        let b = Span::new(50., 98.);
        let c = Span::new(98., 146.);
        let mut peak: f32 = 0.0;
        let mut compressed = false;
        let mut stretched = false;
        for ms in 0..=MAX_SETTLE.as_millis() as u64 {
            let at = Duration::from_millis(ms);
            let middle = SLIDE.sample(Sample::still(a), b, at).thumb(track);
            peak = peak.max((middle.left + middle.right - b.left - b.right) / 2.0);
            for (from, to) in [(a, c), (c, a)] {
                let thumb = SLIDE.sample(Sample::still(from), to, at).thumb(track);
                assert!(thumb.left >= track.left && thumb.right <= track.right);
                let width = thumb.right - thumb.left;
                assert!((42.0..55.0).contains(&width));
                compressed |= width < 47.0;
                stretched |= width > 49.0;
                if at == MAX_SETTLE {
                    assert_eq!(thumb, to);
                }
            }
        }
        assert!((2.0..5.0).contains(&peak));
        assert!(stretched && compressed);
    }

    #[test]
    fn different_paint_cadences_agree_during_travel_and_reversal() {
        let start = Instant::now();
        let spans = [
            Span::new(2., 126.),
            Span::new(126., 170.),
            Span::new(170., 254.),
        ];
        let bounds = Span::new(2., 254.);
        let paint = |motion: &mut Motion, ms, index| {
            motion.begin(start + Duration::from_millis(ms), true, None);
            let thumb = motion.selection(COPY, index, spans[index], bounds);
            assert!(
                bounds.left <= thumb.left
                    && thumb.left < thumb.right
                    && thumb.right <= bounds.right
            );
            (thumb, motion.finish())
        };
        let mut sparse = Motion::default();
        let mut dense = Motion::default();
        let mut previous = 0;
        for (ms, index) in [
            (0, 0),
            (1, 2),
            (60, 0),
            (107, 1),
            (170, 1),
            (240, 2),
            (300, 2),
            (490, 2),
        ] {
            for t in previous + 1..ms {
                let selected = dense.tracks[0].selected;
                paint(&mut dense, t, selected);
            }
            assert_eq!(paint(&mut sparse, ms, index), paint(&mut dense, ms, index));
            previous = ms;
        }
        assert_eq!(paint(&mut sparse, 900, 2), (spans[2], false));
    }

    #[test]
    fn landing_has_one_rebound_and_keeps_its_velocity() {
        for spring in [SWITCH, SLIDE] {
            let start = Sample::still(Span::new(0., 42.));
            let target = Span::new(100., 142.);
            let sample = |at| spring.sample(start, target, at);
            let mut peak = false;
            let mut returning = false;
            for ms in 1..=MAX_SETTLE.as_millis() as u64 {
                let at = Duration::from_millis(ms);
                let point = sample(at);
                peak |= point.position.left > target.left + 1.0;
                if peak {
                    assert!(point.position.left >= target.left);
                }
                if point.velocity.left < -10.0 {
                    returning = true;
                    let dt = Duration::from_micros(100);
                    let dx = sample(at + dt).position.left - sample(at - dt).position.left;
                    let speed = dx / (2.0 * dt.as_secs_f32());
                    assert!((speed - point.velocity.left).abs() < 0.2);
                }
            }
            assert!(peak && returning);
        }
    }

    #[test]
    fn a_switch_starts_from_the_pressed_edges_and_cancels_without_toggling() {
        for on in [false, true] {
            let start = Instant::now();
            let mut motion = Motion::default();
            let mut frame = |ms, value, down| {
                motion.begin(start + Duration::from_millis(ms), true, None);
                let result = motion.toggle(COPY, value, down, 16., 18.);
                motion.finish();
                result
            };
            let rest = frame(0, on, false);
            let held = frame(12, on, true);
            assert_eq!(held.0, rest.0);
            assert!(held.1.right - held.1.left > 18.);
            assert_eq!(frame(50, on, false), rest);
            assert_eq!(frame(75, on, true), held);
            assert_eq!(frame(110, !on, false), held);
            assert_ne!(frame(150, !on, false), held);
        }
    }

    #[test]
    fn a_second_press_preserves_switch_position_colour_and_velocity() {
        for initial in [false, true] {
            for cancel in [false, true] {
                let start = Instant::now();
                let mut motion = Motion::default();
                let mut frame = |ms, value, pressed| {
                    let now = start + Duration::from_millis(ms);
                    motion.begin(now, true, None);
                    let (colour, thumb) = motion.toggle(COPY, value, pressed, 16., 18.);
                    let velocity = motion.tracks[0].sample(now).velocity;
                    (colour, thumb, velocity, motion.finish())
                };
                frame(0, initial, true);
                frame(10, !initial, false);
                let moving = frame(58, !initial, false);
                assert!((0.2..0.8).contains(&moving.0) && moving.3);
                assert_eq!(frame(58, !initial, true), moving);
                let held = frame(68, !initial, true);
                let saved = if cancel { !initial } else { initial };
                assert_eq!(frame(68, saved, false), held);
                let settled = frame(600, saved, false);
                assert_eq!(settled.0, saved as u8 as f32);
                assert!(!settled.3);
            }
        }
    }

    #[test]
    fn switch_colour_is_bounded_and_reduced_motion_settles_in_one_paint() {
        let start = Instant::now();
        let mut motion = Motion::default();
        motion.begin(start, true, None);
        motion.toggle(COPY, false, false, 16., 18.);
        motion.finish();
        let mut bounced = false;
        for ms in 0..180 {
            motion.begin(start + Duration::from_millis(ms), true, None);
            let (mix, knob) = motion.toggle(COPY, true, false, 16., 18.);
            assert!((0.0..=1.0).contains(&mix));
            assert!(knob.left >= 0.0 && knob.right <= 34.);
            bounced |= knob.left > 17.0;
            assert!(motion.finish());
        }
        assert!(bounced);
        motion.begin(start + Duration::from_millis(180), false, None);
        assert_eq!(
            motion.toggle(COPY, true, false, 16., 18.),
            (1.0, Span::new(16., 34.))
        );
        assert!(!motion.finish());
        assert!(motion.tracks.is_empty());
    }

    #[test]
    fn resizing_is_immediate_and_a_returning_choice_never_animates_from_an_old_page() {
        let mut motion = Motion::default();
        let now = Instant::now();
        motion.begin(now, true, None);
        motion.selection(COPY, 1, Span::new(70.0, 179.0), Span::new(2., 216.));
        assert!(!motion.finish());
        motion.begin(now, true, None);
        let resized = Span::new(55.0, 98.0);
        assert_eq!(
            motion.selection(COPY, 1, resized, Span::new(2., 216.)),
            resized
        );
        assert!(!motion.finish());
        motion.begin(now, true, Some(Appearance));
        assert_eq!(motion.page_progress(), 1.0);
        assert!(!motion.finish());
        assert!(motion.tracks.is_empty());
        motion.begin(now, true, None);
        let other = Span::new(2.0, 55.0);
        assert_eq!(motion.selection(COPY, 0, other, Span::new(2., 216.)), other);
        assert!(!motion.finish());
    }

    #[test]
    fn toggles_follow_actions_across_reordering_and_a_rollback_reverses_direction() {
        let mut motion = Motion::default();
        let now = Instant::now();
        motion.begin(now, true, None);
        assert_eq!(motion.toggle(COPY, false, false, 16.0, 18.0).0, 0.0);
        assert_eq!(motion.toggle(FRAME, true, false, 16.0, 18.0).0, 1.0);
        assert!(!motion.finish());
        motion.begin(now, true, None);
        assert_eq!(motion.toggle(FRAME, true, false, 16.0, 18.0).0, 1.0);
        assert_eq!(motion.toggle(COPY, true, false, 16.0, 18.0).0, 0.0);
        assert!(motion.finish());
        motion.begin(now + Duration::from_millis(55), true, None);
        let t = motion.toggle(COPY, false, false, 16.0, 18.0).0;
        assert!(t > 0.0 && t < 1.0);
        assert!(motion.finish());
        motion.begin(now + Duration::from_millis(120), true, None);
        let returning = motion.toggle(COPY, false, false, 16.0, 18.0).0;
        assert!(returning > 0.0 && returning < t);
        assert!(motion.finish());
        motion.begin(now + MAX_SETTLE * 2, true, None);
        assert_eq!(motion.toggle(COPY, false, false, 16.0, 18.0).0, 0.0);
        assert!(!motion.finish());
    }

    #[test]
    fn highlights_start_at_zero_and_disabling_animation_clears_work_in_progress() {
        let mut motion = Motion::default();
        let now = Instant::now();
        motion.begin(now, true, Some(General));
        assert_eq!(motion.page_progress(), 1.0);
        assert_eq!(motion.highlight(FRAME, false), 0.0);
        assert!(!motion.finish());
        motion.begin(now, true, Some(Appearance));
        assert_eq!(motion.page_progress(), 0.0);
        assert_eq!(motion.highlight(FRAME, true), 0.0);
        assert!(motion.finish());
        motion.begin(now + PAGE / 2, true, Some(Appearance));
        let page = motion.page_progress();
        assert!(page > 0.0 && page < 1.0);
        assert!(motion.finish());
        motion.begin(now + PAGE / 2, false, Some(Appearance));
        assert_eq!(motion.page_progress(), 1.0);
        assert_eq!(motion.highlight(FRAME, true), 1.0);
        assert_eq!(motion.toggle(FRAME, false, false, 16.0, 18.0).0, 0.0);
        assert!(!motion.finish());
        assert!(motion.tracks.is_empty());
    }
    #[test]
    fn terminal_scheme_refresh_and_slow_frames_preserve_both_fade_directions() {
        let light = UiPalette::for_appearance(SystemAppearance::Light);
        let dark = UiPalette::for_appearance(SystemAppearance::Dark);
        for (a, mut b) in [(light, dark), (dark, light)] {
            let start = Instant::now();
            let mut fade = ThemeFade::settled(a, start);
            fade.advance(b, start, true);
            assert_ne!(fade.visible.window_bg, a.window_bg);
            assert_ne!(fade.visible.window_bg, b.window_bg);
            b.header_bg = a.window_bg;
            let mut at = start + THEME;
            let mut last = a.window_bg.relative_luminance();
            let mut samples = 0;
            while fade.elapsed < THEME {
                fade.advance(b, at, true);
                let bg = fade.visible.window_bg;
                let luminance = bg.relative_luminance();
                assert!(bg.contrast_ratio(&fade.visible.text) > 3.0);
                assert!(if a.is_dark() {
                    luminance >= last
                } else {
                    luminance <= last
                });
                last = luminance;
                at += Duration::from_millis(16);
                samples += 1;
                assert!(samples < 30);
            }
            assert!(samples >= 8);
            assert_eq!(fade.visible, b);
        }
    }

    #[test]
    fn reversing_a_theme_fade_preserves_the_visible_icon_tint() {
        let day = UiPalette::for_appearance(SystemAppearance::Light);
        let night = UiPalette::for_appearance(SystemAppearance::Dark);
        let start = Instant::now();
        let mut fade = ThemeFade::settled(day, start);
        fade.advance(night, start, true);
        for ms in [36, 72, 108] {
            fade.advance(night, start + Duration::from_millis(ms), true);
        }
        let shade = fade.dark;
        assert!(shade > 0.0 && shade < 1.0);
        fade.advance(day, start + Duration::from_millis(108), true);
        assert_eq!(fade.dark, shade);
        fade.advance(day, start + Duration::from_millis(144), true);
        assert!(fade.dark < shade);
        fade.advance(day, start + Duration::from_secs(2), true);
        assert_eq!(fade.dark, 0.0);
        fade.advance(night, start + Duration::from_secs(2), false);
        assert_eq!(fade.dark, 1.0);
    }

    #[test]
    fn high_contrast_reduced_motion_and_hidden_windows_never_replay_a_theme() {
        let a = UiPalette::for_appearance(SystemAppearance::Light);
        let b = UiPalette::for_appearance(SystemAppearance::Dark);
        let mut strong = b;
        strong.appearance = SystemAppearance::DarkHighContrast;
        let start = Instant::now();
        let mut fade = ThemeFade::settled(a, start);
        fade.advance(strong, start, true);
        assert_eq!(fade.visible, strong);
        fade.advance(a, start, false);
        assert_eq!(fade.visible, a);
        fade.advance(b, start, true);
        fade.advance(b, start + Duration::from_secs(3), true);
        assert_eq!(fade.visible, b);
    }
}
