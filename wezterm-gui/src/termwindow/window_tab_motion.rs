//! Opening and closing window and pane tabs. The mux changes immediately.
//! Only the row's presentation is transient. Keep IDs between frames and
//! at most one outgoing caption until the space it occupied has closed.

use super::chrome_motion::Pill;
use super::content_view::ContentViewId;
use crate::tabbar::{TabBarState, TabEntry};
use crate::ui::spring::{Sample, Span, Spring};
use mux::pane::PaneId;
use mux::tab::{PaneStackTab, TabId};
use std::sync::Arc;
use std::time::{Duration, Instant};

const OPEN: Duration = Duration::from_millis(240);
const CLOSE: Duration = Duration::from_millis(230);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    Tab(TabId),
    View(ContentViewId),
    Pane(PaneId),
}

pub(super) enum Caption {
    Tab(TabEntry),
    View(ContentViewId, String),
    Pane(Arc<PaneCaption>),
}

pub(super) enum PaneIcon {
    Program(crate::tab_icons::ResolvedIcon),
    Page(super::ui::icons::SvgIcon),
}

pub(super) struct PaneCaption {
    pub tab: PaneStackTab,
    pub icon: Option<PaneIcon>,
}

impl Caption {
    fn key(&self) -> Option<Key> {
        match self {
            Self::Tab(entry) => entry.tab_id.map(Key::Tab),
            Self::View(id, _) => Some(Key::View(*id)),
            Self::Pane(caption) => Some(Key::Pane(caption.tab.pane_id)),
        }
    }
}

// Titles can contain private information.
impl std::fmt::Debug for Caption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Caption")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Geometry {
    pub width: usize,
    pub step: usize,
    pub viewport: usize,
    pub mux_visible: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Pose {
    pub left: f32,
    pub width: f32,
    pub opacity: f32,
}

impl Pose {
    pub fn slot(index: usize, geometry: Geometry) -> Self {
        Self {
            left: (index * geometry.step) as f32,
            width: geometry.width as f32,
            opacity: 1.,
        }
    }

    /// A fully opaque tab can still be crossing another tab's title.
    pub fn is_moving(self, index: usize, geometry: Geometry, scrolling: bool) -> bool {
        scrolling
            || self.left != (index * geometry.step) as f32
            || self.width != geometry.width as f32
    }

    fn empty(left: f32) -> Self {
        Self {
            left,
            width: 0.,
            opacity: 0.,
        }
    }

    fn towards(self, target: Self, amount: f32) -> Self {
        Self {
            left: self.left + (target.left - self.left) * amount,
            width: (self.width + (target.width - self.width) * amount).max(0.),
            opacity: (self.opacity + (target.opacity - self.opacity) * amount).clamp(0., 1.),
        }
    }
}

#[derive(Debug)]
struct Departure {
    index: usize,
    caption: Option<Caption>,
    from: Pose,
    active: bool,
}

#[derive(Debug)]
struct Travel {
    start: Instant,
    // Only the affected suffix needs starting coordinates. Sample an
    // interrupted transition once, so successive clicks never queue.
    first: usize,
    from: Vec<Pose>,
    leaving: Option<Departure>,
    scroll_delta: f32,
}

impl Travel {
    fn amount(&self, now: Instant) -> Option<f32> {
        let elapsed = now.saturating_duration_since(self.start);
        let duration = if self.leaving.is_some() { CLOSE } else { OPEN };
        if elapsed >= duration {
            return None;
        }
        // A closing neighbour travels a whole slot with readable text.
        // Ease into that motion and keep its rebound inside the gutter.
        let (radians, damping, time) = if self.leaving.is_some() {
            let phase = elapsed.as_secs_f32() / duration.as_secs_f32();
            (7.25, 0.75, elapsed.mul_f32(0.5 + 0.5 * phase))
        } else {
            (6.6, 0.70, elapsed)
        };
        let spring = Spring {
            frequency: radians / duration.as_secs_f32(),
            damping,
        };
        let value = spring.sample(Sample::still(Span::point(0.)), Span::point(100.), time);
        let amount = value.position.left / 100.;
        // The last fraction of a pixel would request identical frames.
        // Keep the first crossing and stop only on the return stroke.
        if amount >= 1. && value.velocity.left <= 0. && amount - 1. < 0.002 {
            None
        } else {
            Some(amount)
        }
    }

    fn can_rebound(&self, geometry: Geometry, selected: Option<usize>, scroll: f32) -> bool {
        if !self.from.is_empty() {
            return true;
        }
        // Removing the last tab leaves only the marker to animate. Stop
        // at first contact if scrolling or the viewport absorbs its travel.
        let (Some(tab), Some(index)) = (&self.leaving, selected) else {
            return false;
        };
        let target = Pose::slot(index, geometry);
        tab.active && target.left > scroll && tab.from.left - self.scroll_delta > target.left
    }

    fn pose(&self, index: usize, geometry: Geometry, amount: f32) -> Pose {
        let target = Pose::slot(index, geometry);
        let Some(from) = index.checked_sub(self.first).and_then(|i| self.from.get(i)) else {
            return target;
        };
        let mut pose = from.towards(target, amount);
        // An inward rebound must fit between neighbours. An opening
        // capsule may stretch over the gap only if its neighbour moves too.
        let margin = geometry.step.saturating_sub(geometry.width + 1) as f32;
        if amount > 1. {
            pose.left = pose.left.max((target.left - margin).max(0.));
            pose.width = pose.width.min(target.width + margin);
        }
        pose
    }
}

#[derive(Default, Debug)]
pub(super) struct WindowTabMotion {
    order: Vec<Key>,
    dirty: bool,
    layout: Option<Geometry>,
    selected: Option<usize>,
    scroll: f32,
    pending: Option<Box<Caption>>,
    travel: Option<Box<Travel>>,
    amount: f32,
}

impl WindowTabMotion {
    pub fn bar_changed(&mut self, before: TabBarState, after: &TabBarState) {
        self.dirty = true;
        if self.layout.is_some() {
            if let Some(tab) = before.into_removed_tab(after) {
                self.pending = Some(Box::new(Caption::Tab(tab)));
            }
        }
    }

    pub fn shows_view(&self, id: ContentViewId) -> bool {
        self.order.contains(&Key::View(id))
    }

    pub fn remember_removed_view(&mut self, id: ContentViewId, title: String) {
        self.pending = Some(Box::new(Caption::View(id, title)));
    }

    pub fn remember_removed_pane(
        &mut self,
        id: PaneId,
        capture: impl FnOnce() -> (String, Option<PaneIcon>),
    ) {
        if self.order.len() > 1 && self.order.contains(&Key::Pane(id)) {
            let (title, icon) = capture();
            let tab = PaneStackTab {
                pane_id: id,
                title,
                is_active: self
                    .selected
                    .is_some_and(|i| self.order.get(i) == Some(&Key::Pane(id))),
            };
            self.pending = Some(Box::new(Caption::Pane(Arc::new(PaneCaption { tab, icon }))));
        }
    }

    /// A terminal-only row is changed by the title updater. On ordinary
    /// terminal paints with no edit, do not walk the list a second time.
    pub fn needs_update(
        &self,
        enabled: bool,
        geometry: Geometry,
        selected: Option<usize>,
        scroll: f32,
    ) -> bool {
        if !enabled {
            return self.layout.is_some();
        }
        self.dirty
            || self.travel.is_some()
            || self.pending.is_some()
            || self.layout != Some(geometry)
            || self.selected != selected
            || self.scroll != scroll
            || matches!(self.order.last(), Some(Key::View(_)))
    }

    pub fn update(
        &mut self,
        now: Instant,
        enabled: bool,
        geometry: Geometry,
        selected: Option<usize>,
        scroll: f32,
        keys: impl Iterator<Item = Key> + Clone,
    ) -> bool {
        if !enabled {
            if self.layout.is_some() {
                *self = Self::default();
            }
            return false;
        }
        let pending = self.pending.take();
        self.dirty = false;
        let mut next = keys.clone();
        let first = self.order.iter().position(|&old| next.next() != Some(old));
        let changed = first.is_some() || next.next().is_some();
        if self.layout != Some(geometry) {
            self.travel = None;
        } else if changed {
            let index = first.unwrap_or(self.order.len());
            // A background tab can exit outside the viewport. If the
            // selection and scroll stay put, skip the invisible suffix.
            let offscreen = self.travel.is_none()
                && self.selected == selected
                && selected.is_some_and(|active| active < index)
                && self.scroll == scroll
                && index < self.order.len()
                && (index * geometry.step) as f32 >= scroll + geometry.viewport as f32;
            self.travel = if offscreen {
                None
            } else {
                self.transition(now, geometry, index, keys.clone(), pending, scroll)
            };
        } else if self.selected != selected || self.scroll != scroll {
            // Explicit selection and wheel gestures take precedence.
            self.travel = None;
        }
        if changed {
            self.order.clear();
            self.order.extend(keys);
            if self.order.capacity() > self.order.len().max(32) * 4 {
                self.order.shrink_to_fit();
            }
        }
        self.layout = Some(geometry);
        self.selected = selected;
        self.scroll = scroll;
        if let Some(travel) = &self.travel {
            if let Some(amount) = travel.amount(now) {
                if amount < 1. || travel.can_rebound(geometry, selected, scroll) {
                    self.amount = amount;
                    return true;
                }
            }
            self.travel = None;
        }
        false
    }

    fn transition(
        &self,
        now: Instant,
        geometry: Geometry,
        index: usize,
        keys: impl Iterator<Item = Key> + Clone,
        pending: Option<Box<Caption>>,
        scroll: f32,
    ) -> Option<Box<Travel>> {
        let len = keys.clone().count();
        // Restores, reorders, space changes and bulk removals are atomic.
        if len == 0 || self.order.is_empty() || len.abs_diff(self.order.len()) != 1 {
            return None;
        }
        let closing = len < self.order.len();
        let old_tail = self
            .order
            .iter()
            .copied()
            .skip(index + usize::from(closing));
        if !old_tail.eq(keys.skip(index + usize::from(!closing))) {
            return None;
        }
        let interrupted = self.travel.as_ref().and_then(|t| Some((t, t.amount(now)?)));
        let previous = |i| match interrupted {
            Some((t, amount)) => t.pose(i, geometry, amount),
            None => Pose::slot(i, geometry),
        };
        let first = interrupted.map_or(index, |(t, _)| t.first.min(index));
        let leaving = if closing {
            // A shell can exit without a close request. Keep the gap for
            // reflow, but don't invent a title or icon for a vanished pane.
            let caption = match (self.order[index], pending) {
                (Key::Pane(_), None) => None,
                (key, Some(caption)) if caption.key() == Some(key) => Some(*caption),
                _ => return None,
            };
            Some(Departure {
                index,
                caption,
                from: previous(index),
                active: self.selected == Some(index),
            })
        } else {
            None
        };
        let from = (first..len)
            .map(|i| {
                if i < index {
                    previous(i)
                } else if closing {
                    previous(i + 1)
                } else if i == index {
                    // An append can interrupt the last neighbour sliding
                    // left. Start at its painted edge, not its final slot.
                    let left = if i == self.order.len() {
                        let last = previous(i - 1);
                        last.left + last.width + geometry.step.saturating_sub(geometry.width) as f32
                    } else {
                        previous(i).left
                    };
                    Pose::empty(left)
                } else {
                    previous(i - 1)
                }
            })
            .collect();
        // Closing a scrolled row can immediately lower the scroll limit.
        // Preserve its drawn origin while the last slots slide back in.
        let scroll_delta = self.scroll - scroll
            + interrupted.map_or(0., |(t, amount)| t.scroll_delta * (1. - amount.min(1.)));
        Some(Box::new(Travel {
            start: now,
            first,
            from,
            leaving,
            scroll_delta,
        }))
    }

    /// A new tab outside the viewport needs the row to move too. Use
    /// the edit's clock for both so no scroll tail runs after landing.
    pub fn reveal_during_edit(&mut self, target: f32) {
        if let Some(t) = self.travel.as_mut() {
            t.scroll_delta += self.scroll - target;
            self.scroll = target;
        }
    }

    pub fn drawn_scroll(&self) -> f32 {
        self.scroll
            + self
                .travel
                .as_ref()
                .map_or(0., |t| t.scroll_delta * (1. - self.amount.min(1.)))
    }

    pub fn scroll_in_motion(&self) -> bool {
        self.drawn_scroll() != self.scroll
    }

    pub fn pose(&self, index: usize, geometry: Geometry) -> Pose {
        let Some(travel) = &self.travel else {
            return Pose::slot(index, geometry);
        };
        let mut pose = travel.pose(index, geometry, self.amount);
        // A new last tab can be flush with the action strip. Roll the
        // rebound back into the preceding gap so the cap and close icon
        // stay inside the clip while the viewport catches up.
        if travel.leaving.is_none()
            && self.selected == Some(index)
            && index + 1 == self.order.len()
            && geometry.viewport >= geometry.width
        {
            let end = self.drawn_scroll() + geometry.viewport as f32;
            if pose.left + pose.width > end {
                let spill = pose.left + pose.width - end;
                let stretch = (pose.width - geometry.width as f32).max(0.);
                pose.left -= spill.min(stretch);
                pose.width = (end - pose.left).max(0.);
            }
        }
        pose
    }

    pub fn outgoing(&self) -> Option<(&Caption, Pose, bool)> {
        let leaving = self.travel.as_ref()?.leaving.as_ref()?;
        let caption = leaving.caption.as_ref()?;
        let mut pose = leaving
            .from
            .towards(Pose::empty(leaving.from.left), self.amount);
        // Fade the title before the narrowing slot cuts through its glyphs.
        let remaining = (1. - self.amount / 0.68).max(0.);
        pose.opacity = leaving.from.opacity * remaining * remaining * (3. - 2. * remaining);
        (pose.width > 1. && pose.opacity > 0.01).then_some((caption, pose, leaving.active))
    }

    /// The inline plus tracks the occupied space, including a departing
    /// last tab after its title is no longer visible.
    pub fn occupied_width(&self) -> Option<usize> {
        let travel = self.travel.as_ref()?;
        let slot = self.pose(self.order.len().checked_sub(1)?, self.layout?);
        let mut end = slot.left + slot.width;
        if let Some(tab) = &travel.leaving {
            if tab.index == self.order.len() {
                let before = tab.from.left + tab.from.width;
                end += (before - end).max(0.) * (1. - self.amount).max(0.);
            }
        }
        let mut visible = end - self.drawn_scroll();
        if let Some(marker) = self.closing_marker() {
            visible = visible.max(marker.left + marker.width);
        }
        Some(visible.ceil().max(0.) as usize)
    }

    /// A successor sliding in from the right brings its own selection
    /// surface. A stationary marker would bisect the moving title.
    pub fn arriving_surface(&self) -> Option<f32> {
        let leaving = self.travel.as_ref()?.leaving.as_ref()?;
        if !leaving.active || self.selected? < leaving.index {
            return None;
        }
        let t = (self.amount / 0.86).clamp(0., 1.);
        Some(t * t * (3. - 2. * t))
    }

    pub fn closing_marker(&self) -> Option<Pill> {
        let geometry = self.layout?;
        let travel = self.travel.as_ref()?;
        let leaving = travel.leaving.as_ref()?;
        let selected = self.selected?;
        if !leaving.active || selected >= leaving.index {
            return None;
        }
        let target = self.pose(selected, geometry);
        let scroll = self.drawn_scroll();
        // The left edge leads, the right edge follows. Once the marker
        // reaches the icon, keep both the icon and the close button inside
        // it through the rebound. Never bounce off a hard viewport edge.
        let p = self.amount.min(1.);
        let mut marker = leaving.from.towards(target, p);
        let distance = leaving.from.left - target.left;
        let stretch = distance.clamp(0., target.width) * p * (1. - p);
        // Ease the trailing edge in screen coordinates. If a whole slot
        // scrolls back into view, the right edge stays anchored throughout.
        let travel_px = (distance - travel.scroll_delta).clamp(0., target.width);
        let tail = travel_px * p * (1. - p) * (1. - 2. * p);
        let gap = geometry.step.saturating_sub(geometry.width + 1) as f32;
        let room = gap.min((target.left - scroll).max(0.));
        let rebound = ((self.amount - 1.).max(0.) * travel_px).min(room);
        marker.left -= stretch + rebound;
        marker.width += stretch + rebound + tail;
        let end = scroll + geometry.viewport as f32;
        if target.left >= scroll && target.left + target.width <= end {
            let right = (marker.left + marker.width).min(end);
            marker.left = marker.left.max(scroll);
            marker.width = right - marker.left;
        }
        // Rounding the width separately can make the trailing edge
        // reverse by a pixel even when both edges move monotonically.
        let left = (marker.left - scroll).round();
        Some(Pill {
            left,
            width: (marker.left + marker.width - scroll).round() - left,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: Geometry = Geometry {
        width: 180,
        step: 189,
        viewport: 850,
        mux_visible: true,
    };

    #[test]
    fn the_first_pane_addition_and_last_removal_animate_without_retaining_titles() {
        let start = Instant::now();
        let mut row = WindowTabMotion::default();
        let frame = |row: &mut WindowTabMotion, at, count: usize| {
            row.update(
                at,
                true,
                ROW,
                Some(count - 1),
                0.,
                (0..count).map(Key::Pane),
            )
        };
        assert!(!frame(&mut row, start, 1));
        row.remember_removed_pane(0, || panic!("a single pane does not need a caption"));
        assert!(frame(&mut row, start, 2));
        assert_eq!(row.pose(1, ROW).width, 0.);
        assert!(frame(&mut row, start + OPEN / 3, 2));
        assert!((1.0..180.).contains(&row.pose(1, ROW).width));
        let close = start + OPEN;
        assert!(!frame(&mut row, close, 2));
        row.remember_removed_pane(1, || ("Sample title".into(), None));
        assert!(frame(&mut row, close, 1));
        assert!(!format!("{row:?}").contains("Sample title"));
        let Some((Caption::Pane(caption), _, true)) = row.outgoing() else {
            panic!("missing active caption");
        };
        let weak = Arc::downgrade(caption);
        for ms in 1..=230 {
            if frame(&mut row, close + Duration::from_millis(ms), 1) {
                let marker = row.closing_marker().unwrap();
                assert!(row.occupied_width().unwrap() as f32 >= marker.left + marker.width);
            }
        }
        assert!(weak.upgrade().is_none());
        assert!(row.travel.is_none());
    }

    #[test]
    fn pane_exit_reflows_and_disabling_motion_drops_the_edit() {
        let now = Instant::now();
        let mut row = WindowTabMotion::default();
        let frame = |row: &mut WindowTabMotion, at, enabled, ids: &[PaneId]| {
            row.update(
                at,
                enabled,
                ROW,
                Some(0),
                0.,
                ids.iter().copied().map(Key::Pane),
            )
        };
        assert!(!frame(&mut row, now, true, &[1, 2, 3]));
        assert!(frame(&mut row, now, true, &[1, 3]));
        assert!(row.outgoing().is_none());
        assert_eq!(row.pose(1, ROW).left, 378.);
        assert!(frame(&mut row, now + CLOSE / 2, true, &[1, 3]));
        assert!((189.0..378.).contains(&row.pose(1, ROW).left));
        assert!(!frame(&mut row, now + CLOSE / 2, false, &[1, 3]));
        assert!(row.outgoing().is_none() && row.order.is_empty());
        assert_eq!(row.pose(1, ROW).left, 189.);
    }

    #[test]
    fn a_close_target_waits_for_its_slot_and_scroll_to_settle() {
        let start = Instant::now();
        let mut row = WindowTabMotion::default();
        let mut frame = |ms, ids: &[PaneId], scroll| {
            row.update(
                start + Duration::from_millis(ms),
                true,
                ROW,
                Some(ids.len() - 1),
                scroll,
                ids.iter().copied().map(Key::Pane),
            );
            let moving = |i| row.pose(i, ROW).is_moving(i, ROW, row.scroll_in_motion());
            (moving(0), moving(1))
        };
        assert_eq!(frame(0, &[1, 2, 3], 0.), (false, false));
        assert_eq!(frame(10, &[1, 3], 0.), (false, true));
        assert_eq!(frame(90, &[1, 3], 0.), (false, true));
        assert_eq!(frame(250, &[1, 3], 0.), (false, false));
        assert_eq!(frame(300, &[1, 3, 4], 60.), (true, true));
        assert_eq!(frame(550, &[1, 3, 4], 60.), (false, false));
        assert_eq!(frame(560, &[1, 4], 60.), (false, true));
    }

    fn draw(
        state: &mut WindowTabMotion,
        now: Instant,
        ids: &[u64],
        active: usize,
        scroll: f32,
    ) -> bool {
        state.update(
            now,
            true,
            ROW,
            Some(active),
            scroll,
            ids.iter().copied().map(Key::View),
        )
    }

    #[test]
    fn opening_and_closing_each_rebound_once_at_their_own_pace() {
        let start = Instant::now();
        let mut state = WindowTabMotion::default();
        draw(&mut state, start, &[1, 2], 0, 0.);
        assert!(draw(&mut state, start, &[1, 2, 3], 0, 0.));
        let opening = state.travel.as_ref().unwrap();
        let at = |fraction| opening.amount(start + OPEN.mul_f32(fraction)).unwrap();
        assert!((0.55..0.65).contains(&at(0.25)));
        assert!((0.99..1.01).contains(&at(0.50)));
        assert!((1.04..1.05).contains(&at(2. / 3.)));
        assert!(at(0.9) < at(2. / 3.));
        assert!(opening.amount(start + OPEN).is_none());

        state.remember_removed_view(3, "Terminal".into());
        let now = start + OPEN;
        assert!(draw(&mut state, now, &[1, 2], 0, 0.));
        let closing = state.travel.as_ref().unwrap();
        let at = |fraction| closing.amount(now + CLOSE.mul_f32(fraction)).unwrap();
        assert!((0.30..0.40).contains(&at(0.25)));
        assert!((0.85..0.92).contains(&at(0.50)));
        assert!((0.99..1.01).contains(&at(0.625)));
        assert!((1.02..1.03).contains(&at(0.75)));
        assert!(at(0.9) < at(0.75));
        assert!(closing.amount(now + CLOSE).is_none());
    }

    #[test]
    fn opening_rebounds_once_and_keeps_the_next_tab_clear() {
        let now = Instant::now();
        let mut state = WindowTabMotion::default();
        assert!(!draw(&mut state, now, &[7, 8], 0, 0.));
        let mut peak = 0f32;
        let mut returning = false;
        for ms in 0..=OPEN.as_millis() as u64 {
            draw(
                &mut state,
                now + Duration::from_millis(ms),
                &[7, 9, 8],
                1,
                0.,
            );
            let opening = state.pose(1, ROW);
            let next = state.pose(2, ROW);
            assert_eq!(state.pose(0, ROW).left, 0.);
            assert_eq!(opening.left, 189.);
            if ms == 0 {
                assert_eq!(next.left, 189.);
            } else if ms == 60 {
                assert!((270.0..330.0).contains(&next.left));
            }
            assert!(opening.left + opening.width <= next.left);
            assert!((0.0..=1.0).contains(&opening.opacity));
            if opening.width < peak {
                returning = true;
            }
            if returning {
                assert!(opening.width >= 180.);
            }
            peak = peak.max(opening.width);
        }
        assert!(peak > 185. && peak < 189.);
        assert_eq!(state.pose(1, ROW).width, 180.);
        assert!(state.travel.is_none());
    }

    #[test]
    fn appending_during_a_close_tracks_the_last_moving_edge() {
        for delay in [0, 32, 80, 145, 190] {
            let now = Instant::now();
            let mut state = WindowTabMotion::default();
            draw(&mut state, now, &[1, 2, 3], 0, 0.);
            state.remember_removed_view(2, "Terminal".into());
            assert!(draw(&mut state, now, &[1, 3], 0, 0.));
            let at = now + Duration::from_millis(delay);
            draw(&mut state, at, &[1, 3], 0, 0.);
            let before = state.pose(1, ROW);
            for ms in 0..=OPEN.as_millis() as u64 {
                draw(
                    &mut state,
                    at + Duration::from_millis(ms),
                    &[1, 3, 4],
                    2,
                    0.,
                );
                let last = state.pose(1, ROW);
                let added = state.pose(2, ROW);
                if ms == 0 {
                    assert_eq!(last.left, before.left);
                }
                assert!(last.left + last.width < added.left);
            }
        }
    }

    #[test]
    fn an_invisible_departure_releases_the_caption_without_requesting_frames() {
        let now = Instant::now();
        let mut state = WindowTabMotion::default();
        draw(&mut state, now, &[1, 2, 3, 4, 5, 6, 7], 0, 0.);
        state.remember_removed_view(6, "Terminal".into());
        assert!(!draw(&mut state, now, &[1, 2, 3, 4, 5, 7], 0, 0.));
        assert!(state.pending.is_none() && state.travel.is_none());
        state.remember_removed_view(5, "Terminal".into());
        assert!(draw(&mut state, now, &[1, 2, 3, 4, 7], 0, 0.));
    }

    #[test]
    fn removing_middle_tab_never_overlaps_the_surviving_close_button() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[5, 2, 9], 2, 0.);
        state.remember_removed_view(2, "Terminal".into());
        for ms in 0..=CLOSE.as_millis() as u64 {
            draw(&mut state, now + Duration::from_millis(ms), &[5, 9], 1, 0.);
            let next = state.pose(1, ROW);
            assert!(next.left > 180.);
            if let Some((caption, leaving, active)) = state.outgoing() {
                assert_eq!(caption.key(), Some(Key::View(2)));
                assert!(!active);
                assert!(leaving.left + leaving.width <= next.left + 0.001);
            }
        }
        assert_eq!(state.pose(1, ROW).left, 189.);
        assert!(state.pending.is_none() && state.travel.is_none());
    }

    #[test]
    fn right_successor_owns_its_highlight_through_landing() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[1, 2, 3], 1, 0.);
        state.remember_removed_view(2, "Terminal".into());
        let mut opacity = 0.;
        let mut min_left = ROW.step as f32;
        for ms in 0..=CLOSE.as_millis() as u64 {
            let editing = draw(&mut state, now + Duration::from_millis(ms), &[1, 3], 1, 0.);
            let next = state.pose(1, ROW);
            assert!(state.closing_marker().is_none());
            let surface = state.arriving_surface();
            assert_eq!(surface.is_some(), editing);
            if let Some(value) = surface {
                assert!((opacity..=1.).contains(&value));
                if ms == 0 {
                    assert_eq!(value, 0.);
                }
                opacity = value;
            }
            if let Some((_, old, _)) = state.outgoing() {
                assert!(old.left + old.width <= next.left);
            }
            min_left = next.left.min(min_left);
        }
        assert_eq!(opacity, 1.);
        assert!((182.0..186.0).contains(&min_left));
        assert_eq!(state.pose(1, ROW).left, ROW.step as f32);
    }

    #[test]
    fn closing_at_the_left_boundary_lands_once_without_expanding_again() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[1, 2], 1, 0.);
        state.remember_removed_view(2, "Terminal".into());
        let mut left = ROW.step as f32;
        let mut right = left + ROW.width as f32;
        for ms in 0..=160 {
            draw(&mut state, now + Duration::from_millis(ms), &[1], 0, 0.);
            assert!(state.arriving_surface().is_none());
            if let Some(marker) = state.closing_marker() {
                assert!((0.0..=left).contains(&marker.left));
                assert!(marker.width >= ROW.width as f32);
                let end = marker.left + marker.width;
                assert!(end <= right);
                left = marker.left;
                right = end;
            }
        }
        assert_eq!(left, 0.);
        assert_eq!(right, ROW.width as f32);
        assert!(state.travel.is_none());
    }

    #[test]
    fn left_rebound_stays_in_the_gap_and_keeps_the_close_button_covered() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[1, 2, 3], 2, 0.);
        state.remember_removed_view(3, "Terminal".into());
        let mut rebound = false;
        for ms in 0..=CLOSE.as_millis() as u64 {
            draw(&mut state, now + Duration::from_millis(ms), &[1, 2], 1, 0.);
            if let Some(marker) = state.closing_marker() {
                let target = state.pose(1, ROW);
                assert!(marker.left > ROW.width as f32);
                assert!(marker.left + marker.width >= target.left + target.width);
                rebound |= marker.left < target.left;
            }
        }
        assert!(rebound);
        assert!(state.travel.is_none());
    }

    #[test]
    fn closing_the_active_tab_moves_the_selection_and_recovers_scroll() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[1, 2, 3, 4, 5, 6], 5, 275.);
        state.remember_removed_view(6, "Terminal".into());
        let mut previous = 275.;
        for ms in 0..=CLOSE.as_millis() as u64 {
            draw(
                &mut state,
                now + Duration::from_millis(ms),
                &[1, 2, 3, 4, 5],
                4,
                86.,
            );
            assert!((86.0..=previous).contains(&state.drawn_scroll()));
            previous = state.drawn_scroll();
            if ms >= 160 {
                assert!(state.travel.is_none());
            }
            if let Some(marker) = state.closing_marker() {
                assert!(marker.left >= 0.);
                assert_eq!(marker.left + marker.width, ROW.viewport as f32);
            }
        }
        assert_eq!(previous, 86.);
        assert!(state.outgoing().is_none());
    }

    #[test]
    fn overflow_scroll_and_opening_share_a_clock_and_yield_to_the_wheel() {
        let mut state = WindowTabMotion::default();
        let now = Instant::now();
        draw(&mut state, now, &[1, 2, 3, 4], 3, 0.);
        draw(&mut state, now, &[1, 2, 3, 4, 5], 4, 0.);
        state.reveal_during_edit(86.);
        assert_eq!(state.drawn_scroll(), 0.);
        assert!(draw(
            &mut state,
            now + Duration::from_millis(30),
            &[1, 2, 3, 4, 5],
            4,
            86.
        ));
        assert!((0.01..86.).contains(&state.drawn_scroll()));
        assert!(draw(
            &mut state,
            now + Duration::from_millis(130),
            &[1, 2, 3, 4, 5],
            4,
            86.
        ));
        assert_eq!(state.drawn_scroll(), 86.);
        assert!(!draw(
            &mut state,
            now + Duration::from_millis(140),
            &[1, 2, 3, 4, 5],
            4,
            50.
        ));
        assert_eq!(state.drawn_scroll(), 50.);
    }

    #[test]
    fn a_new_last_tab_bounces_inward_at_the_right_edge() {
        let start = Instant::now();
        let mut state = WindowTabMotion::default();
        draw(&mut state, start, &[1, 2, 3, 4, 5], 4, 86.);
        let mut peak = 0f32;
        for ms in 0..=OPEN.as_millis() as u64 {
            draw(
                &mut state,
                start + Duration::from_millis(ms),
                &[1, 2, 3, 4, 5, 6],
                5,
                if ms == 0 { 86. } else { 275. },
            );
            if ms == 0 {
                state.reveal_during_edit(275.);
            }
            let last = state.pose(5, ROW);
            let previous = state.pose(4, ROW);
            assert!(previous.left + previous.width < last.left);
            if last.width >= 30. {
                assert!(
                    last.left + last.width - state.drawn_scroll() <= ROW.viewport as f32 + 0.001
                );
            }
            peak = peak.max(last.width);
        }
        assert!(peak > 185.);
        assert_eq!(state.pose(5, ROW).width, 180.);
    }

    #[test]
    fn interrupted_open_closes_from_its_current_width_without_a_queue() {
        let mut state = WindowTabMotion::default();
        let start = Instant::now();
        draw(&mut state, start, &[1], 0, 0.);
        draw(&mut state, start, &[1, 2], 1, 0.);
        let now = start + Duration::from_millis(42);
        draw(&mut state, now, &[1, 2], 1, 0.);
        let width = state.pose(1, ROW).width;
        assert!(width > 10. && width < 180.);
        state.remember_removed_view(2, "Terminal".into());
        assert!(draw(&mut state, now, &[1], 0, 0.));
        assert_eq!(state.outgoing().unwrap().1.width, width);
        assert!(draw(&mut state, now, &[1, 3], 1, 0.));
        assert!(state.outgoing().is_none());
        assert!(!draw(&mut state, now + OPEN, &[1, 3], 1, 0.));
    }

    #[test]
    fn snapshots_remain_small_and_only_single_edits_animate() {
        let now = Instant::now();
        let mut state = WindowTabMotion::default();
        let many: Vec<_> = (1..500).collect();
        assert!(!draw(&mut state, now, &many, 0, 0.));
        assert!(!draw(&mut state, now, &[1, 2], 0, 0.));
        assert!(state.order.capacity() <= 128);
        assert!(!draw(&mut state, now, &[2, 1], 0, 0.));
        assert!(!draw(&mut state, now, &[1, 2, 3], 0, 0.));
        assert!(draw(&mut state, now, &[1, 2, 3, 4], 3, 0.));
        let ids = (1..=4).map(Key::View);
        assert!(!state.update(
            now,
            true,
            Geometry {
                viewport: 750,
                ..ROW
            },
            Some(3),
            0.,
            ids.clone()
        ));
        assert!(!state.update(now, false, ROW, Some(3), 0., ids));
        assert!(state.order.is_empty() && state.travel.is_none());
    }

    #[test]
    fn idle_terminal_paints_do_not_rescan_or_retain_an_animation() {
        let now = Instant::now();
        let mut state = WindowTabMotion::default();
        state.update(now, true, ROW, Some(0), 0., std::iter::once(Key::Tab(5)));
        assert!(!state.needs_update(true, ROW, Some(0), 0.));
        assert!(state.needs_update(true, ROW, Some(1), 0.));
        assert!(state.needs_update(false, ROW, Some(0), 0.));
        assert!(state.travel.is_none());
    }
}
