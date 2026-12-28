//! The highlight moves within each strip. The active pane, hit targets
//! and keyboard focus change as soon as a tab is selected.

use super::window_tab_motion::{Geometry, Key, WindowTabMotion};
use crate::native_settings::MotionPreferences;
use crate::quad::{HeapQuadAllocator, TripleLayerQuadAllocator};
use crate::ui::spring::{Sample, Span, Spring};
use mux::pane::PaneId;
use mux::tab::{PaneStackId, PaneStackTab};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

/// Keep the close button in its own slot. A clipped tab must leave at
/// least a button's width of safe space for activation beside the close
/// target. Use the same bounds for the icon, hover and hit test.
pub(super) fn tab_close_hit(
    tab_left: f32,
    visible_left: f32,
    visible_right: f32,
    close_x: usize,
    size: usize,
) -> Option<usize> {
    let x = tab_left + close_x as f32;
    (size > 0 && x - visible_left >= size as f32 && x + size as f32 <= visible_right)
        .then_some(x.max(0.0) as usize)
}

const TURN: Duration = Duration::from_millis(135);

pub(super) fn progress(now: Instant, start: Instant, duration: Duration) -> f32 {
    let t = (now.saturating_duration_since(start).as_secs_f32() / duration.as_secs_f32()).min(1.);
    // A cubic with an initial slope of one and a flat arrival. Keep
    // enough travel in the middle even when only a few frames are drawn.
    t + t * t * (1. - t)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pill {
    pub left: f32,
    pub width: f32,
}

impl Pill {
    fn span(self) -> Span {
        Span::new(self.left, self.left + self.width)
    }

    fn snapped(span: Span) -> Self {
        // Round both painted edges together. Retargeting keeps subpixels.
        let left = span.left.round();
        Self {
            left,
            width: span.right.round() - left,
        }
    }

    fn fits(self, extent: usize) -> bool {
        self.left >= 0. && self.left + self.width <= extent as f32
    }

    pub fn covers(self, x: f32, width: usize) -> bool {
        x < self.left + self.width && x + width as f32 > self.left
    }

    /// Only the two tabs exchanging focus change their ink. A tab the
    /// marker crosses must never grow a transient close affordance.
    pub fn emphasis(self, x: f32, width: usize) -> f32 {
        let overlap = (x + width as f32).min(self.left + self.width) - x.max(self.left);
        let t = (overlap / width.max(1) as f32).clamp(0., 1.);
        t * t * (3. - 2. * t)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stop {
    index: usize,
    count: usize,
    extent: usize,
    pill: Pill,
    // A tab wraps a fixed icon and title. Only the tool selector can
    // compress freely inside its track.
    tab_gap: Option<usize>,
}

impl Stop {
    /// Pull the front edge first, then let the trailing edge catch up.
    /// Once either edge encloses the destination, it cannot spring back
    /// through the icon or close button. Reversals inherit both velocities.
    fn sample_tab(self, from: Sample, elapsed: Duration, gap: usize) -> Sample {
        let to = self.pill.span();
        let spring = Spring::for_travel(from.position, to);
        let lead = Spring {
            frequency: spring.frequency * 1.2,
            ..spring
        }
        .sample(from, to, elapsed);
        let tail = Spring {
            frequency: spring.frequency * 0.88,
            ..spring
        }
        .sample(from, to, elapsed);

        // Work in outward-positive coordinates. A trailing edge must
        // stop at the target. A leading edge can stretch into the gap,
        // with increasing resistance as it approaches the next tab.
        let gutter = gap as f32;
        let edge = |outward: fn(Span) -> f32, boundary: f32| {
            let target = outward(to);
            if outward(from.position) >= target {
                let x = outward(tail.position);
                return if x <= target || x >= boundary {
                    (x.clamp(target, boundary), 0.)
                } else {
                    (x, outward(tail.velocity))
                };
            }

            let x = outward(lead.position);
            let speed = outward(lead.velocity);
            if x <= target {
                return (x, speed);
            }
            let room = gutter.min(boundary - target);
            // For excess d and available space r use d*r/(r+d).
            // Its derivative preserves the speed at first contact.
            let scale = room / (room + (x - target));
            (target + (x - target) * scale, speed * scale * scale)
        };
        let (left, vl) = edge(|s| -s.left, 0.);
        let (right, vr) = edge(|s| s.right, self.extent as f32);
        let mut tab = Sample {
            position: Span::new(-left, right),
            velocity: Span::new(-vl, vr),
        };
        // On a fast reversal one end can overtake the other. Keep the
        // capsule at least as wide as the tab until the two springs agree.
        if tab.position.right - tab.position.left < self.pill.width {
            if tab.position.left >= to.left && tab.position.right <= to.right {
                return Sample::still(to);
            }
            let width = self.pill.width;
            let (left, speed) = if tab.position.right < to.right {
                (tab.position.right - width, tab.velocity.right)
            } else {
                (tab.position.left, tab.velocity.left)
            };
            // Translate both ends together if retained momentum would
            // carry the restored width past either end of the viewport.
            let x = left.clamp(0., self.extent as f32 - width);
            tab.position = Span::new(x, x + width);
            tab.velocity = Span::point(if x == left { speed } else { 0. });
        }
        tab
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndicatorMotion {
    Off,
    Brief,
    Spring,
}

impl MotionPreferences {
    pub(super) fn indicator(self, enabled: bool) -> IndicatorMotion {
        if !enabled {
            IndicatorMotion::Off
        } else if self.e_ink {
            IndicatorMotion::Brief
        } else {
            IndicatorMotion::Spring
        }
    }

    pub(super) fn animate_tab_layout(self) -> bool {
        self.tabs && !self.e_ink
    }
}

const E_INK_SLIDE: Duration = Duration::from_millis(96);

/// Only short tool strips have captions. Keep their geometry in rail
/// coordinates so the panel can move without changing the animation.
pub(super) const LABELED_TOOLS: usize = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct ToolFace {
    pub icon: f32,
    pub right: f32,
    pub label_width: usize,
    pub emphasis: f32,
}

impl ToolFace {
    fn towards(self, goal: Self, t: f32) -> Self {
        if t <= 0. {
            return self;
        }
        if t >= 1. {
            return goal;
        }
        // Interpolate all boundaries and icons together. With unequal
        // columns, a faster icon can otherwise overtake its neighbour.
        let position = t * t * (3. - 2. * t);
        let ink = if goal.emphasis > 0. {
            ((t - 0.27) / 0.73).max(0.)
        } else {
            (t / 0.56).min(1.)
        };
        let lerp = |a, b| a + (b - a) * position;
        Self {
            icon: lerp(self.icon, goal.icon),
            right: lerp(self.right, goal.right),
            label_width: if goal.label_width == 0 {
                self.label_width
            } else {
                goal.label_width
            },
            emphasis: self.emphasis + (goal.emphasis - self.emphasis) * ink,
        }
    }

    pub fn label_opacity(self) -> f32 {
        // Leave the centre of the trip clear of two competing captions.
        let t = self.emphasis.clamp(0., 1.);
        t * t * (3. - 2. * t)
    }

    /// Round a shared boundary only once for the two adjacent targets.
    pub fn segment(self, edge: &mut usize) -> (usize, usize) {
        let left = *edge;
        *edge = self.right.round() as usize;
        (left, edge.saturating_sub(left))
    }
}

/// The marker owns the spring and the frame requests. Its contents
/// follow the first stroke and stay put while the glass rebounds.
#[derive(Default, Debug)]
pub(super) struct ToolFaces {
    shown: [ToolFace; LABELED_TOOLS],
    from: [ToolFace; LABELED_TOOLS],
    selected: Option<usize>,
    amount: f32,
    seen: bool,
}

impl ToolFaces {
    pub fn follow(&mut self, selection: &Selection, now: Instant, motion: IndicatorMotion) {
        self.seen = true;
        let selected = selection.target.map(|stop| stop.index);
        if selected != self.selected {
            self.selected = selected;
            self.from = self.shown;
        }
        // Use the marker's clock. A long spring crosses the centre very
        // quickly, so opacity follows elapsed time, not pixels travelled.
        self.amount = match (selection.travel, motion) {
            (Some((start, _)), IndicatorMotion::Spring) => {
                let elapsed = now.saturating_duration_since(start);
                (elapsed.as_secs_f32() / 0.15).min(1.)
            }
            _ => 1.,
        };
    }

    pub fn face(&mut self, index: usize, goal: ToolFace) -> ToolFace {
        let Some(face) = self.shown.get_mut(index) else {
            return goal;
        };
        *face = self.from[index].towards(goal, self.amount);
        *face
    }
}

#[derive(Default, Debug)]
pub(super) struct Selection {
    target: Option<Stop>,
    travel: Option<(Instant, Sample)>,
}

impl Selection {
    fn sample(&self, now: Instant, motion: IndicatorMotion) -> Option<Sample> {
        let (start, from) = self.travel?;
        let stop = self.target?;
        let to = stop.pill.span();
        if now <= start {
            return Some(from);
        }
        let elapsed = now.duration_since(start);
        if motion == IndicatorMotion::Brief {
            // A single pass with no overshoot or trailing frames. Sampling
            // the same curve on interruption keeps the next slide continuous.
            if elapsed >= E_INK_SLIDE {
                return None;
            }
            let t = elapsed.as_secs_f32() / E_INK_SLIDE.as_secs_f32();
            let position = from.position.towards(to, t * t * (3. - 2. * t));
            return Some(Sample::still(position));
        }
        let sample = match stop.tab_gap {
            Some(gap) => stop.sample_tab(from, elapsed, gap),
            None => Spring::for_travel(from.position, to).sample(from, to, elapsed),
        };
        (sample != Sample::still(to)).then_some(sample)
    }

    /// None asks the regular, stationary painter to draw the selection.
    pub fn move_to(
        &mut self,
        now: Instant,
        motion: IndicatorMotion,
        index: usize,
        count: usize,
        extent: usize,
        pill: Pill,
    ) -> Option<Pill> {
        self.advance(
            now,
            motion,
            Stop {
                index,
                count,
                extent,
                pill,
                tab_gap: None,
            },
        )
        .map(|sample| Pill::snapped(sample.thumb(Span::new(0., extent as f32))))
    }

    fn advance(&mut self, now: Instant, motion: IndicatorMotion, next: Stop) -> Option<Sample> {
        if motion == IndicatorMotion::Off {
            self.target = None;
            self.travel = None;
            return None;
        }
        let Stop {
            index,
            count,
            extent,
            pill,
            ..
        } = next;
        if !pill.fits(extent) {
            self.travel = None;
        } else if self.target != Some(next) {
            self.travel = self.target.and_then(|last| {
                let same_strip = last.count == count && last.extent == extent;
                let distance = index.abs_diff(last.index);
                if !same_strip
                    || distance == 0
                    || (motion == IndicatorMotion::Brief && distance > 1)
                    || (distance > 2 && count > 4)
                    || !last.pill.fits(extent)
                {
                    return None;
                }
                let from = self
                    .sample(now, motion)
                    .unwrap_or_else(|| Sample::still(last.pill.span()))
                    .redirected(pill.span());
                // A rapid second step can start more than a slot away even
                // when the last two clicks were on adjacent items.
                if motion == IndicatorMotion::Brief
                    && (from.position.left - pill.left).abs() > (last.pill.left - pill.left).abs()
                {
                    return None;
                }
                (from != Sample::still(pill.span())).then_some((now, from))
            });
        }
        self.target = Some(next);
        let result = self.sample(now, motion);
        if result.is_none() {
            self.travel = None;
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tabs {
    pub index: usize,
    pub count: usize,
    pub width: usize,
    pub step: usize,
    pub viewport: usize,
}

impl Tabs {
    pub fn left(self) -> f32 {
        self.index.saturating_mul(self.step) as f32
    }

    /// Make the smallest adjustment that reveals the selection. A tab
    /// wider than the viewport starts with its icon and title.
    fn reveal(self, offset: f32) -> f32 {
        let left = self.left();
        let visible = self.viewport.saturating_sub(self.width) as f32;
        offset.clamp((left - visible).max(0.), left)
    }
}

#[derive(Default, Debug)]
pub(super) struct TabStrip {
    last: Option<Tabs>,
    selection: Selection,
    pub departing: Option<usize>,
    seen: bool,
}

impl TabStrip {
    pub fn request_reveal(&mut self) {
        self.last = None;
    }

    /// Reveal once per selection or layout change. Manual scrolling may
    /// then take the selected tab out of view until it is activated again.
    pub fn reveal(&mut self, tabs: Tabs, requested: bool, offset: f32) -> f32 {
        self.seen = true;
        let last = self.last.replace(tabs);
        if last.is_some_and(|old| old.step != tabs.step || old.width != tabs.width) {
            self.selection = Selection::default();
        }
        if requested || last != Some(tabs) {
            tabs.reveal(offset)
        } else {
            offset
        }
    }

    pub fn movement(
        &mut self,
        now: Instant,
        tabs: Tabs,
        scroll: f32,
        motion: IndicatorMotion,
    ) -> Option<Pill> {
        let pill = Pill {
            left: tabs.left() - scroll,
            width: tabs.width as f32,
        };
        let next = Stop {
            index: tabs.index,
            count: tabs.count,
            extent: tabs.viewport,
            pill,
            tab_gap: Some(tabs.step.saturating_sub(tabs.width)),
        };
        if let Some(old) = self.selection.target.filter(|old| old.index != tabs.index) {
            self.departing = Some(old.index);
        }
        let moving = self
            .selection
            .advance(now, motion, next)
            .map(|sample| Pill::snapped(sample.position));
        if moving.is_none() || motion != IndicatorMotion::Spring {
            self.departing = None;
        }
        moving
    }
}

/// One brief fade for the pointer entering or leaving a file control.
/// The key is its on-screen geometry. No paths or model objects are kept.
#[derive(Clone, Copy, Debug)]
struct HoverFade {
    rect: [usize; 4],
    since: Instant,
    from: f32,
    over: bool,
    seen: bool,
}

const FILE_ENTER: Duration = Duration::from_millis(90);
const FILE_LEAVE: Duration = Duration::from_millis(70);

impl HoverFade {
    fn contains(self, point: window::Point) -> bool {
        let [x, y, w, h] = self.rect;
        (x as isize..x.saturating_add(w) as isize).contains(&point.x)
            && (y as isize..y.saturating_add(h) as isize).contains(&point.y)
    }

    fn value(self, now: Instant) -> f32 {
        let target = self.over as u8 as f32;
        if self.from == target {
            return target;
        }
        let duration = if self.over { FILE_ENTER } else { FILE_LEAVE };
        let t = progress(now, self.since, duration);
        self.from + (target - self.from) * t
    }
}

#[derive(Default, Debug)]
struct FileHover {
    fade: Option<HoverFade>,
    sweeping: bool,
}

impl FileHover {
    /// Decide before painting any rows so both sweep directions work alike.
    /// Crossing a row faster than its entry fade puts the next highlight
    /// straight under the pointer. No timer is needed to leave this mode.
    fn begin(&mut self, now: Instant, pointer: Option<window::Point>) {
        self.sweeping = false;
        let Some(fade) = self.fade.as_mut() else {
            return;
        };
        if !std::mem::take(&mut fade.seen)
            || (!fade.over && now.saturating_duration_since(fade.since) >= FILE_LEAVE)
        {
            self.fade = None;
        } else if fade.over
            && now.saturating_duration_since(fade.since) < FILE_ENTER
            && pointer.is_some_and(|point| !fade.contains(point))
        {
            self.sweeping = true;
            self.fade = None;
        }
    }

    fn sample(&mut self, rect: [usize; 4], over: bool, now: Instant) -> f32 {
        if let Some(fade) = self.fade.as_mut().filter(|fade| fade.rect == rect) {
            fade.seen = true;
            let value = fade.value(now);
            if over != fade.over {
                fade.from = value;
                fade.over = over;
                fade.since = now;
            }
            return value;
        }
        if !over {
            return 0.;
        }
        let from = self.sweeping as u8 as f32;
        self.fade = Some(HoverFade {
            rect,
            since: now,
            from,
            over,
            seen: true,
        });
        from
    }
}

#[derive(Debug, Copy, Clone)]
enum PressOrigin {
    Tab,
    WindowClose,
    PaneClose(PaneId),
    File,
}

#[derive(Default, Debug)]
struct PaneStrip {
    marker: TabStrip,
    edits: WindowTabMotion,
}

#[derive(Debug)]
pub(super) struct ChromeMotion {
    pub prefs: MotionPreferences,
    pub now: Instant,
    pub window: TabStrip,
    pub window_edits: WindowTabMotion,
    panes: HashMap<PaneStackId, PaneStrip>,
    pub activate: Option<PaneId>,
    ui_press: Option<(PressOrigin, window::Point, Instant)>,
    pub tools: Selection,
    pub tool_faces: ToolFaces,
    files: FileHover,
    folder: Option<FolderTurn>,
}

impl Default for ChromeMotion {
    fn default() -> Self {
        Self {
            prefs: MotionPreferences::default(),
            now: Instant::now(),
            window: TabStrip::default(),
            window_edits: Default::default(),
            panes: HashMap::new(),
            activate: None,
            ui_press: None,
            tools: Selection::default(),
            tool_faces: ToolFaces::default(),
            files: FileHover::default(),
            folder: None,
        }
    }
}

impl ChromeMotion {
    pub fn remember_pane_close(
        &mut self,
        stack: PaneStackId,
        id: PaneId,
        capture: impl FnOnce() -> (String, Option<super::window_tab_motion::PaneIcon>),
    ) {
        if let Some(row) = self.panes.get_mut(&stack) {
            row.edits.remember_removed_pane(id, capture);
        }
    }

    pub fn pane_edits(&self, stack: PaneStackId) -> Option<&WindowTabMotion> {
        self.panes.get(&stack).map(|row| &row.edits)
    }

    pub fn departing_pane_tab(&self, stack: PaneStackId) -> Option<usize> {
        self.panes.get(&stack)?.marker.departing
    }

    pub fn forget_ui_press(&mut self) {
        self.ui_press = None;
    }

    /// When a title scrolls or a file preview opens under the pointer,
    /// a repeat must not activate a newly exposed control.
    pub fn guard_ui_press(
        &mut self,
        item: &super::UIItemType,
        at: window::Point,
        now: Instant,
    ) -> bool {
        use super::{PaneNavAction, UIItemType};
        use crate::tabbar::TabBarItem;
        let origin = match item {
            UIItemType::TabBar(TabBarItem::Tab { .. } | TabBarItem::ContentView { .. })
            | UIItemType::PaneNav {
                action: PaneNavAction::Activate(_),
                ..
            } => Some(PressOrigin::Tab),
            UIItemType::RightSidebarFileRow(_) | UIItemType::RightSidebarRemoteFileRow(_) => {
                Some(PressOrigin::File)
            }
            _ => None,
        };
        // Terminal click streaks count cells. A one-pixel movement or a
        // newly focused mouse-reporting pane can change the cell under
        // the same title, so measure this streak in window pixels.
        const INTERVAL: Duration = Duration::from_millis(500);
        if let Some((source, first, last)) = self.ui_press {
            if now.saturating_duration_since(last) <= INTERVAL
                && first.x.abs_diff(at.x) <= 3
                && first.y.abs_diff(at.y) <= 3
            {
                let exposed = match source {
                    PressOrigin::PaneClose(closed) => match item {
                        // A cancelled close can leave the original title
                        // in place. Only guard a newly exposed neighbour.
                        UIItemType::PaneNav {
                            action: PaneNavAction::Activate(id),
                            ..
                        } => *id != closed,
                        UIItemType::WindowTabsTravelling
                        | UIItemType::PaneNav {
                            action:
                                PaneNavAction::Close(_)
                                | PaneNavAction::Background
                                | PaneNavAction::NewTab,
                            ..
                        } => true,
                        _ => false,
                    },
                    // A close can expose the next tab's close button
                    // or blank title-bar space at exactly the same point.
                    PressOrigin::WindowClose => matches!(
                        item,
                        UIItemType::CloseTab(_)
                            | UIItemType::ContentViewClose(_)
                            | UIItemType::WindowTabsTravelling
                            | UIItemType::TabBar(
                                TabBarItem::None
                                    | TabBarItem::Tab { .. }
                                    | TabBarItem::ContentView { .. }
                            )
                    ),
                    PressOrigin::Tab => {
                        origin.is_none()
                            && matches!(
                                item,
                                UIItemType::TabBar(_)
                                    | UIItemType::CloseTab(_)
                                    | UIItemType::ContentViewClose(_)
                                    | UIItemType::PaneNav { .. }
                            )
                    }
                    PressOrigin::File => matches!(
                        item,
                        UIItemType::RightSidebarFilePreviewText
                            | UIItemType::RightSidebarFilePreviewMarkdownBody
                            | UIItemType::RightSidebarFilePreviewMarkdownCodeToggle(_)
                            | UIItemType::RightSidebarFilePreviewMarkdownCodeCopy(_)
                            | UIItemType::RightSidebarFilePreviewMarkdownToggle
                            | UIItemType::RightSidebarFilePreviewResize
                            | UIItemType::RightSidebarFileBack
                            | UIItemType::RightSidebarRemoteFileBack
                            | UIItemType::RightSidebarFileOpen { .. }
                            | UIItemType::RightSidebarFileOpenMenu
                            | UIItemType::RightSidebarFileReveal
                            | UIItemType::RightSidebarFileCopyText
                            | UIItemType::RightSidebarRemoteFileCopyText
                    ),
                };
                if exposed {
                    self.ui_press = Some((source, first, now));
                    return true;
                }
            }
        }
        self.ui_press = match item {
            UIItemType::PaneNav {
                action: PaneNavAction::Close(id),
                ..
            } => Some((PressOrigin::PaneClose(*id), at, now)),
            UIItemType::CloseTab(_) | UIItemType::ContentViewClose(_) => {
                Some((PressOrigin::WindowClose, at, now))
            }
            _ => origin.map(|source| (source, at, now)),
        };
        false
    }

    pub fn configure(&mut self, mut prefs: MotionPreferences, focused: bool) {
        // Background windows suppress animation frames. Finish transient
        // highlights in one paint, keeping sidebar dwell and grace intact.
        if !focused {
            prefs = MotionPreferences {
                sidebars: prefs.sidebars,
                ..MotionPreferences::OFF
            };
        }
        if self.prefs == prefs {
            return;
        }
        if !prefs.file_hover {
            self.files = FileHover::default();
        }
        if !prefs.folders {
            self.folder = None;
        }
        let mode_changed = self.prefs.e_ink != prefs.e_ink;
        if mode_changed || self.prefs.tabs != prefs.tabs {
            self.window_edits = Default::default();
            self.window.selection = Selection::default();
            for strip in self.panes.values_mut() {
                strip.marker.selection = Selection::default();
                strip.edits = WindowTabMotion::default();
            }
        }
        if mode_changed || self.prefs.tools != prefs.tools {
            self.tools = Selection::default();
            self.tool_faces = ToolFaces::default();
        }
        self.prefs = prefs;
    }

    pub fn begin(&mut self, now: Instant, pointer: Option<window::Point>) {
        self.now = now;
        self.files.begin(now, pointer);
        if !std::mem::take(&mut self.tool_faces.seen) && self.tools.target.is_some() {
            self.tools = Selection::default();
            self.tool_faces = ToolFaces::default();
        }
        if self
            .folder
            .is_some_and(|turn| now.saturating_duration_since(turn.start) >= TURN)
        {
            self.folder = None;
        }
        self.panes
            .retain(|_, row| std::mem::take(&mut row.marker.seen));
        if !std::mem::take(&mut self.window.seen) {
            self.window = TabStrip::default();
            self.window_edits = Default::default();
        }
    }
}

/// Only the disclosure the user operated turns. A directory scan or a
/// restored tree should not start motion. Keep no names or paths here.
#[derive(Debug, Clone, Copy)]
struct FolderTurn {
    key: u64,
    start: Instant,
    from: f32,
    to: f32,
}

impl FolderTurn {
    fn key(path: &impl Hash) -> u64 {
        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        hasher.finish()
    }

    fn at(self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * progress(now, self.start, TURN)
    }
}

impl ChromeMotion {
    pub fn turn_folder(&mut self, path: &impl Hash, was_open: bool) {
        let key = FolderTurn::key(path);
        let start = Instant::now();
        let from = self
            .folder
            .filter(|turn| turn.key == key)
            .map_or(was_open as u8 as f32, |turn| turn.at(start));
        self.folder = Some(FolderTurn {
            key,
            start,
            from,
            to: (!was_open) as u8 as f32,
        });
    }

    pub fn folder_angle(&self, path: &impl Hash, open: bool) -> Option<f32> {
        let turn = self.folder?;
        (turn.to == open as u8 as f32 && turn.key == FolderTurn::key(path))
            .then(|| turn.at(self.now))
    }
}

impl crate::TermWindow {
    pub(super) fn chrome_motion_enabled(&self) -> bool {
        self.config.animation_fps != 0 && self.config.max_fps > 1
    }

    pub(super) fn file_hover_amount(&mut self, rect: [usize; 4], over: bool) -> f32 {
        let target = over as u8 as f32;
        if !self.chrome_motion.prefs.file_hover {
            return target;
        }
        let now = self.chrome_motion.now;
        let amount = self.chrome_motion.files.sample(rect, over, now);
        if amount != target {
            self.update_next_frame_time(Some(now));
        }
        amount
    }

    /// The normal and collapsed pane headers use different geometry but
    /// share their stack's scroll offset, reveal policy and active marker.
    pub(super) fn pane_tab_layout(
        &mut self,
        stack: PaneStackId,
        tabs: &[PaneStackTab],
        layout: Geometry,
        max_scroll: f32,
    ) -> (f32, Option<Pill>, bool) {
        let Geometry {
            width,
            step,
            viewport,
            ..
        } = layout;
        let stored = self
            .pane_nav_tab_scroll_offsets
            .get(&stack)
            .copied()
            .unwrap_or(0.);
        let scroll = stored.clamp(0., max_scroll);
        if viewport == 0 || tabs.is_empty() {
            self.chrome_motion.panes.remove(&stack);
            return (scroll, None, false);
        }
        let Some(index) = tabs.iter().position(|tab| tab.is_active) else {
            self.chrome_motion.panes.remove(&stack);
            return (scroll, None, false);
        };
        let geometry = Tabs {
            index,
            count: tabs.len(),
            width,
            step,
            viewport,
        };
        let requested = self.chrome_motion.activate == Some(tabs[index].pane_id);
        if requested {
            self.chrome_motion.activate = None;
        }
        let target = self
            .pane_nav_tab_scroll_targets
            .get(&stack)
            .copied()
            .unwrap_or(scroll);
        let prefs = self.chrome_motion.prefs;
        let enabled = prefs.tabs;
        if max_scroll == 0. && (!enabled || (prefs.e_ink && tabs.len() == 1)) {
            self.chrome_motion.panes.remove(&stack);
            self.pane_nav_tab_scroll_offsets.remove(&stack);
            self.pane_nav_tab_scroll_targets.remove(&stack);
            return (0., None, false);
        }
        let stable = self.nav_morph.is_none()
            && !self.pane_tab_drag.as_ref().is_some_and(|drag| drag.active)
            && self.pane_tab_landing.is_none()
            && self.inline_tab_rename.is_none()
            && !self.sidebar_slides.is_running();
        let animate_edits = stable
            && prefs.animate_tab_layout()
            && self.occluded.is_none()
            && !self.library_presented()
            && self.closed_pane_nav.is_none();
        let row = self.chrome_motion.panes.entry(stack).or_default();
        let to = row
            .marker
            .reveal(geometry, requested, target.clamp(0., max_scroll));
        let mut offset = if stable && prefs.animate_tab_layout() {
            scroll
        } else {
            to
        };
        let mut marker = row.marker.movement(
            self.chrome_motion.now,
            geometry,
            offset,
            prefs.indicator(enabled && stable && to == scroll),
        );
        // The stack survives activation, including the first 1 -> 2 and
        // last 2 -> 1 transitions. A wheel gesture takes over immediately.
        let editing = row.edits.update(
            self.chrome_motion.now,
            animate_edits,
            layout,
            Some(index),
            offset,
            tabs.iter().map(|tab| Key::Pane(tab.pane_id)),
        );
        let mut drawn = offset;
        if editing {
            if to != offset {
                row.edits.reveal_during_edit(to);
                offset = to;
            }
            drawn = row.edits.drawn_scroll();
            marker = row.edits.closing_marker();
        }
        if to != target || offset != stored {
            if offset == to {
                self.pane_nav_tab_scroll_targets.remove(&stack);
            } else {
                self.pane_nav_tab_scroll_targets.insert(stack, to);
            }
            if offset == 0. {
                self.pane_nav_tab_scroll_offsets.remove(&stack);
            } else {
                self.pane_nav_tab_scroll_offsets.insert(stack, offset);
            }
        }
        if editing || marker.is_some() {
            self.update_next_frame_time(Some(self.chrome_motion.now));
        } else if to != offset && to != target {
            self.update_next_frame_time(Some(self.chrome_motion.now + Duration::from_millis(16)));
        }
        (drawn, marker, editing)
    }

    /// Record the glass only once, behind all icons and labels. The row's
    /// existing viewport clip and edge fades still apply to this recording.
    pub(super) fn paint_moving_tab(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        pill: Pill,
        y: usize,
        height: usize,
        radius: f32,
    ) -> anyhow::Result<()> {
        let mut glass = HeapQuadAllocator::default();
        let chrome = self.chrome();
        self.paint_tab_capsule(
            &mut TripleLayerQuadAllocator::Heap(&mut glass),
            1,
            y,
            pill.width as usize,
            height,
            radius,
            chrome.active_tab_surface(),
            chrome.control_border,
            true,
        )?;
        glass.apply_to_at(layers, pill.left, 0.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_captions_follow_the_glass_and_reverse_from_the_last_frame() {
        let start = Instant::now();
        let mut selection = Selection::default();
        let mut faces = ToolFaces::default();
        let mut frame = |ms, selected, motion| {
            let now = start + Duration::from_millis(ms);
            selection.move_to(
                now,
                motion,
                selected,
                4,
                400,
                Pill {
                    left: selected as f32 * 100.,
                    width: 100.,
                },
            );
            faces.follow(&selection, now, motion);
            std::array::from_fn::<_, 4, _>(|i| {
                let active = i == selected;
                faces.face(
                    i,
                    ToolFace {
                        icon: i as f32 * 100. + if active { 17. } else { 42. },
                        right: (i + 1) as f32 * 100.,
                        label_width: if active { 45 } else { 0 },
                        emphasis: active as u8 as f32,
                    },
                )
            })
        };
        let spring = IndicatorMotion::Spring;
        let old = frame(0, 0, spring);
        assert_eq!(frame(10, 3, spring), old);
        let leaving = frame(46, 3, spring);
        assert!(leaving[0].label_opacity() > 0. && leaving[0].label_opacity() < 1.);
        assert_eq!(leaving[3].label_opacity(), 0.);
        assert!(leaving[0].icon > old[0].icon);
        assert!(leaving[3].icon < old[3].icon);
        let mid = frame(80, 3, spring);
        assert_eq!(mid[1].label_opacity(), 0.);
        assert_eq!(mid[2].label_opacity(), 0.);
        let reversed = frame(80, 0, spring);
        for (a, b) in mid.iter().zip(reversed.iter()) {
            assert!((a.icon - b.icon).abs() < 0.1);
            assert!((a.label_opacity() - b.label_opacity()).abs() < 0.01);
        }
        assert_eq!(frame(600, 0, spring), old);
        for (mode, index) in [(IndicatorMotion::Brief, 1), (IndicatorMotion::Off, 2)] {
            let instant = frame(700 + index as u64, index, mode);
            assert_eq!(instant[index].label_opacity(), 1.);
            assert_eq!(instant[index - 1].label_opacity(), 0.);
        }
    }

    #[test]
    fn resizing_or_hiding_the_tool_strip_discards_the_label_transition() {
        let mut state = ChromeMotion::default();
        for i in 0..2 {
            state.tools.move_to(
                state.now,
                IndicatorMotion::Spring,
                i,
                2,
                180,
                Pill {
                    left: i as f32 * 90.,
                    width: 90.,
                },
            );
            state
                .tool_faces
                .follow(&state.tools, state.now, IndicatorMotion::Spring);
        }
        assert!(state.tools.travel.is_some());
        state.tools.move_to(
            state.now,
            IndicatorMotion::Spring,
            0,
            2,
            140,
            Pill {
                left: 0.,
                width: 70.,
            },
        );
        state
            .tool_faces
            .follow(&state.tools, state.now, IndicatorMotion::Spring);
        assert_eq!(state.tool_faces.amount, 1.);
        state.begin(state.now, None);
        state.begin(state.now, None);
        assert!(state.tools.target.is_none());
        assert!(state.tool_faces.selected.is_none());
    }

    #[test]
    fn tab_ink_follows_actual_coverage_at_both_edges() {
        let marker = Pill {
            left: 90.,
            width: 180.,
        };
        assert_eq!(marker.emphasis(0., 180), 0.5);
        assert_eq!(marker.emphasis(180., 180), 0.5);
        assert_eq!(marker.emphasis(90., 180), 1.);
        assert_eq!(marker.emphasis(270., 180), 0.);
        assert_eq!(marker.emphasis(90., 0), 0.);
    }

    #[test]
    fn only_the_origin_and_target_exchange_tab_emphasis() {
        let now = Instant::now();
        let mut strip = TabStrip::default();
        let style = IndicatorMotion::Spring;
        strip.movement(now, tab_strip(0), 0., style);
        strip.movement(now, tab_strip(2), 0., style);
        assert_eq!(strip.departing, Some(0));
        strip.movement(now + Duration::from_millis(40), tab_strip(1), 0., style);
        assert_eq!(strip.departing, Some(2));
        strip.movement(now + Duration::from_secs(1), tab_strip(1), 0., style);
        assert!(strip.departing.is_none());
        strip.movement(
            now + Duration::from_secs(2),
            tab_strip(2),
            0.,
            IndicatorMotion::Brief,
        );
        assert!(strip.departing.is_none());
    }

    #[test]
    fn a_clipped_tab_keeps_its_title_safe_to_click() {
        // Second pane tab in a 1000 px window with two columns.
        assert_eq!(tab_close_hit(819., 819., 866., 150, 30), None);
        assert_eq!(tab_close_hit(819., 819., 999., 150, 30), Some(969));
        assert_eq!(tab_close_hit(819.25, 819.25, 999., 150, 30), None);
        // When clipped from the left, never leave just an X as the target.
        assert_eq!(tab_close_hit(-150., 0., 30., 150, 30), None);
        assert_eq!(tab_close_hit(-120., 0., 60., 150, 30), Some(30));
    }

    #[test]
    fn a_revealed_close_target_does_not_claim_a_double_click() {
        use crate::termwindow::{PaneNavAction, UIItemType};
        let mut motion = ChromeMotion::default();
        let at = window::Point::new(853, 58);
        let tab = |action| UIItemType::PaneNav {
            pane_id: 7,
            pane_index: 1,
            action,
        };
        let title = tab(PaneNavAction::Activate(7));
        let close = tab(PaneNavAction::Close(7));
        let start = Instant::now();
        let next = start + Duration::from_millis(360);
        assert!(!motion.guard_ui_press(&title, at, start));
        // The two points can fall in different terminal cells.
        let nearby = window::Point::new(854, 59);
        assert!(motion.guard_ui_press(&close, nearby, next));
        assert!(motion.guard_ui_press(&close, at, next + Duration::from_millis(300)));
        assert!(!motion.guard_ui_press(&close, at, next + Duration::from_millis(801)));
        assert!(!motion.guard_ui_press(&title, at, start));
        assert!(!motion.guard_ui_press(&close, window::Point::new(867, 58), next));
        assert!(!motion.guard_ui_press(&title, at, start));
        motion.forget_ui_press();
        assert!(!motion.guard_ui_press(&close, at, next));
    }

    #[test]
    fn a_pane_close_cannot_repeat_on_a_sliding_neighbour_or_inline_plus() {
        use crate::termwindow::{PaneNavAction, UIItemType};
        let mut motion = ChromeMotion::default();
        let now = Instant::now();
        let at = window::Point::new(600, 58);
        let tab = |action| UIItemType::PaneNav {
            pane_id: 2,
            pane_index: 0,
            action,
        };
        assert!(!motion.guard_ui_press(&tab(PaneNavAction::Close(2)), at, now));
        let next = now + Duration::from_millis(100);
        assert!(motion.guard_ui_press(&tab(PaneNavAction::Activate(3)), at, next));
        assert!(motion.guard_ui_press(&tab(PaneNavAction::Close(3)), at, next));
        assert!(motion.guard_ui_press(&tab(PaneNavAction::NewTab), at, next));
        assert!(!motion.guard_ui_press(
            &tab(PaneNavAction::NewTab),
            at,
            next + Duration::from_secs(1)
        ));
        let later = next + Duration::from_secs(2);
        assert!(!motion.guard_ui_press(&tab(PaneNavAction::Close(2)), at, later));
        assert!(!motion.guard_ui_press(&tab(PaneNavAction::Activate(2)), at, later));
    }

    #[test]
    fn a_repeated_window_close_cannot_hit_a_neighbour_but_plus_remains_live() {
        use crate::tabbar::TabBarItem;
        use crate::termwindow::UIItemType;
        let now = Instant::now();
        let mut motion = ChromeMotion::default();
        let at = window::Point::new(622, 20);
        assert!(!motion.guard_ui_press(&UIItemType::CloseTab(1), at, now));
        assert!(motion.guard_ui_press(
            &UIItemType::WindowTabsTravelling,
            at,
            now + Duration::from_millis(80)
        ));
        assert!(motion.guard_ui_press(
            &UIItemType::CloseTab(1),
            at,
            now + Duration::from_millis(220)
        ));
        assert!(motion.guard_ui_press(
            &UIItemType::ContentViewClose(8),
            at,
            now + Duration::from_millis(320)
        ));
        assert!(!motion.guard_ui_press(
            &UIItemType::CloseTab(1),
            at,
            now + Duration::from_millis(900)
        ));
        let plus = UIItemType::TabBar(TabBarItem::NewTabButton);
        assert!(!motion.guard_ui_press(&plus, at, now + Duration::from_millis(930)));
        assert!(!motion.guard_ui_press(&plus, at, now + Duration::from_millis(960)));
    }

    #[test]
    fn opening_a_file_cannot_turn_a_double_click_into_a_copy() {
        use crate::termwindow::UIItemType;
        let mut motion = ChromeMotion::default();
        let at = window::Point::new(857, 260);
        let file = UIItemType::RightSidebarFileRow("example.md".into());
        let copy = UIItemType::RightSidebarFilePreviewMarkdownCodeCopy(0);
        let now = Instant::now();
        assert!(!motion.guard_ui_press(&file, at, now));
        assert!(motion.guard_ui_press(&copy, at, now + Duration::from_millis(205)));
        assert!(!motion.guard_ui_press(&copy, at, now + Duration::from_secs(1)));
    }

    #[test]
    fn restoring_a_stack_does_not_turn_a_title_click_into_a_new_tab() {
        use crate::termwindow::{PaneNavAction, UIItemType};
        let mut motion = ChromeMotion::default();
        let at = window::Point::new(457, 58);
        let tab = |action| UIItemType::PaneNav {
            pane_id: 9,
            pane_index: 0,
            action,
        };
        let blank = tab(PaneNavAction::Background);
        let now = Instant::now();
        assert!(!motion.guard_ui_press(&tab(PaneNavAction::Activate(9)), at, now));
        assert!(motion.guard_ui_press(&blank, at, now));
        assert!(motion.guard_ui_press(&tab(PaneNavAction::NewTab), at, now));
        assert!(motion.guard_ui_press(&tab(PaneNavAction::SplitDown), at, now));
        // An intentional double click on the blank still belongs to it.
        let later = now + Duration::from_secs(1);
        assert!(!motion.guard_ui_press(&blank, at, later));
        assert!(!motion.guard_ui_press(&blank, at, later));
    }

    fn tabs(index: usize) -> Tabs {
        Tabs {
            index,
            count: 3,
            width: 180,
            step: 186,
            viewport: 240,
        }
    }

    #[test]
    fn reveal_a_sliver_and_respect_later_wheel_scrolls() {
        let mut row = TabStrip::default();
        assert_eq!(row.reveal(tabs(0), false, 0.), 0.);
        assert_eq!(row.reveal(tabs(1), false, 0.), 126.);
        assert_eq!(row.reveal(tabs(1), false, 0.), 0.);
        assert_eq!(row.reveal(tabs(1), true, 0.), 126.);
        let narrow = Tabs {
            viewport: 64,
            ..tabs(1)
        };
        assert_eq!(row.reveal(narrow, false, 126.), 186.);
        assert_eq!(row.reveal(tabs(0), false, 186.), 0.);
    }

    #[test]
    fn disabling_tabs_clears_both_markers_but_keeps_scroll_state_and_other_effects() {
        let mut motion = ChromeMotion::default();
        let now = motion.now;
        let pane = &mut motion.panes.entry(42).or_default().marker;
        for strip in [&mut motion.window, pane] {
            for index in [0, 1] {
                let layout = Tabs {
                    viewport: 480,
                    ..tabs(index)
                };
                strip.reveal(layout, false, 0.);
                strip.movement(now, layout, 0., IndicatorMotion::Spring);
            }
            assert!(strip.selection.travel.is_some());
        }
        for index in 0..2 {
            motion.tools.move_to(
                now,
                IndicatorMotion::Spring,
                index,
                2,
                80,
                Pill {
                    left: index as f32 * 40.,
                    width: 40.,
                },
            );
        }
        motion.files.sample([0, 0, 100, 30], true, now);
        motion.turn_folder(&"src", false);
        motion.configure(
            MotionPreferences {
                tabs: false,
                ..Default::default()
            },
            true,
        );
        for strip in [&motion.window, &motion.panes[&42].marker] {
            assert!(strip.selection.travel.is_none());
            assert!(strip.selection.target.is_none());
            assert_eq!(strip.last.unwrap().index, 1);
        }
        assert!(motion.tools.travel.is_some());
        assert!(motion.folder.is_some());
        assert!(motion.files.fade.is_some());
        motion.configure(MotionPreferences::OFF, true);
        assert!(motion.tools.travel.is_none());
        assert!(motion.folder.is_none());
        assert!(motion.files.fade.is_none());
    }

    #[test]
    fn blur_lands_transient_effects_without_changing_user_choices() {
        let mut motion = ChromeMotion::default();
        let prefs = MotionPreferences {
            tools: false,
            ..Default::default()
        };
        motion.configure(prefs, true);
        motion.files.sample([0, 0, 100, 30], true, motion.now);
        motion.turn_folder(&"src", false);
        motion.configure(prefs, false);
        assert!(motion.files.fade.is_none());
        assert!(motion.folder.is_none());
        assert_eq!(
            motion.prefs,
            MotionPreferences {
                sidebars: true,
                ..MotionPreferences::OFF
            }
        );
        motion.configure(prefs, true);
        assert_eq!(motion.prefs, prefs);
        assert!(motion.files.fade.is_none());
    }

    #[test]
    fn rerouting_is_continuous_and_never_leaves_the_strip() {
        let now = Instant::now();
        let mut marker = Selection::default();
        let mut at = |ms, index, enabled| {
            marker.move_to(
                now + Duration::from_millis(ms),
                MotionPreferences::default().indicator(enabled),
                index,
                3,
                360,
                Pill {
                    left: 120. * index as f32,
                    width: 120.,
                },
            )
        };
        assert!(at(0, 0, true).is_none());
        assert_eq!(at(0, 1, true).unwrap().left, 0.);
        let mid = at(54, 1, true).unwrap();
        assert!(mid.left > 0. && mid.left < 120.);
        assert_eq!(at(54, 0, true), Some(mid));
        // The marker brakes before it changes direction.
        assert!(at(64, 0, true).unwrap().left > mid.left);
        assert!(at(160, 0, true).unwrap().left < mid.left);
        assert!(at(440, 0, true).is_none());
        assert!(at(450, 1, false).is_none());
        assert!(at(451, 1, true).is_none());
    }

    fn tab_strip(index: usize) -> Tabs {
        Tabs {
            index,
            count: 4,
            width: 180,
            step: 189,
            viewport: 747,
        }
    }

    #[test]
    fn e_ink_moves_only_adjacent_indicators_without_overshoot() {
        let prefs = MotionPreferences {
            e_ink: true,
            ..Default::default()
        };
        assert!(!prefs.animate_tab_layout());
        assert_eq!(prefs.indicator(false), IndicatorMotion::Off);
        let style = prefs.indicator(true);
        let start = Instant::now();
        let mut row = TabStrip::default();
        assert!(row.movement(start, tab_strip(0), 0., style).is_none());
        let mut last = 0.;
        for ms in 0..96 {
            let now = start + Duration::from_millis(ms);
            let pill = row.movement(now, tab_strip(1), 0., style).unwrap();
            assert!((last..=189.).contains(&pill.left));
            assert_eq!(pill.width, 180.);
            if ms == 48 {
                assert!((94.0..=95.0).contains(&pill.left));
            }
            last = pill.left;
        }
        let end = start + E_INK_SLIDE;
        assert!(row.movement(end, tab_strip(1), 0., style).is_none());
        assert!(row.movement(end, tab_strip(3), 0., style).is_none());
        assert!(row.movement(end, tab_strip(2), 0., style).is_some());
        assert!(row
            .movement(end + E_INK_SLIDE / 3, tab_strip(1), 0., style)
            .is_none());
        assert!(row.selection.travel.is_none());
    }

    #[test]
    fn changing_e_ink_mode_stops_existing_springs_and_short_slides() {
        let mut motion = ChromeMotion::default();
        let start = motion.now;
        for e_ink in [true, false] {
            let style = motion.prefs.indicator(true);
            for index in [0, 1] {
                motion.window.movement(start, tab_strip(index), 0., style);
                motion.tools.move_to(
                    start,
                    style,
                    index,
                    2,
                    80,
                    Pill {
                        left: index as f32 * 40.,
                        width: 40.,
                    },
                );
            }
            assert!(motion.window.selection.travel.is_some());
            assert!(motion.tools.travel.is_some());
            if !e_ink {
                let mid = start + E_INK_SLIDE / 2;
                let target = Pill {
                    left: 40.,
                    width: 40.,
                };
                let pill = motion.tools.move_to(mid, style, 1, 2, 80, target).unwrap();
                assert_eq!(pill.left, 20.);
                assert_eq!(pill.width, 40.);
                let reverse = Pill {
                    left: 0.,
                    width: 40.,
                };
                assert_eq!(
                    motion.tools.move_to(mid, style, 0, 2, 80, reverse),
                    Some(pill)
                );
            }
            motion.configure(
                MotionPreferences {
                    e_ink,
                    ..motion.prefs
                },
                true,
            );
            assert!(motion.window.selection.travel.is_none());
            assert!(motion.tools.travel.is_none());
        }
    }

    #[test]
    fn a_tab_stretches_without_recoiling_through_the_icon_or_close_slot() {
        let start = Instant::now();
        for (a, b) in [(0, 1), (1, 0), (2, 3), (3, 2), (0, 2), (2, 0)] {
            let mut row = TabStrip::default();
            let tabs = tab_strip(b);
            let left = tabs.left();
            let right = left + tabs.width as f32;
            let mut stretched = false;
            let mut arrived = false;
            assert!(row
                .movement(start, tab_strip(a), 0., IndicatorMotion::Spring)
                .is_none());
            for ms in 0..400 {
                let now = start + Duration::from_millis(ms);
                let Some(pill) = row.movement(now, tabs, 0., IndicatorMotion::Spring) else {
                    assert!(ms < 350);
                    break;
                };
                let span = pill.span();
                assert!(pill.fits(tabs.viewport));
                assert!(pill.width >= tabs.width as f32);
                stretched |= pill.width > tabs.width as f32 * 1.10;
                if a < b {
                    assert!(span.left <= left && span.right <= right + 9.);
                } else {
                    assert!(span.right >= right && span.left >= left - 9.);
                }
                let encloses = span.left <= left && span.right >= right;
                assert!(!arrived || encloses);
                arrived |= encloses;
            }
            assert!(stretched);
            assert!(row.selection.travel.is_none());
        }
    }

    #[test]
    fn interrupted_tabs_keep_the_painted_span_and_stay_in_the_viewport() {
        let start = Instant::now();
        for ms in [12, 32, 39, 48, 68, 94, 120, 141, 169, 194, 202] {
            let mut row = TabStrip::default();
            let mut now = start;
            let mut prev = tab_strip(0);
            row.movement(now, prev, 0., IndicatorMotion::Spring);
            for index in [3, 2, 0, 3, 1, 0, 2, 3, 2, 3, 0, 3, 1, 2, 0] {
                let next = tab_strip(index);
                let before = row.movement(now, prev, 0., IndicatorMotion::Spring);
                let after = row.movement(now, next, 0., IndicatorMotion::Spring);
                if let Some(before) = before {
                    assert_eq!(after, Some(before));
                }
                for dt in 1..=ms {
                    let at = now + Duration::from_millis(dt);
                    if let Some(pill) = row.movement(at, next, 0., IndicatorMotion::Spring) {
                        assert!(pill.fits(next.viewport), "at {:?} {:?}", at, pill);
                        assert!(
                            pill.width >= next.width as f32,
                            "interval {}, dt {}, index {}, {:?}",
                            ms,
                            dt,
                            index,
                            pill
                        );
                    }
                }
                prev = next;
                now += Duration::from_millis(ms);
            }
            assert!(row
                .movement(
                    now + Duration::from_millis(500),
                    prev,
                    0.,
                    IndicatorMotion::Spring
                )
                .is_none());
        }
    }

    #[test]
    fn the_tool_marker_overshoots_once_and_compresses_at_the_end_of_the_track() {
        let start = Instant::now();
        let mut marker = Selection::default();
        let mut sample = |ms, index| {
            marker.move_to(
                start + Duration::from_millis(ms),
                IndicatorMotion::Spring,
                index,
                3,
                300,
                Pill {
                    left: 100. * index as f32,
                    width: 100.,
                },
            )
        };
        assert!(sample(0, 0).is_none());
        assert!(sample(1, 1).is_some());
        let mut past = false;
        for ms in 2..400 {
            if let Some(pill) = sample(ms, 1) {
                assert!(pill.fits(300));
                assert_eq!(pill.left.fract(), 0.);
                assert_eq!(pill.width.fract(), 0.);
                past |= pill.left > 101.;
                if past {
                    assert!(pill.left >= 100.);
                }
            }
        }
        assert!(past);
        assert!(sample(400, 1).is_none());
        assert!(sample(401, 2).is_some());
        let landed = sample(598, 2).unwrap();
        assert!(landed.width < 100. && landed.width >= 88.);
        assert!(landed.fits(300));
        assert!(sample(801, 2).is_none());
    }

    #[test]
    fn a_hover_reversal_fades_from_its_current_strength_and_forgets_removed_rows() {
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let row = [10, 100, 200, 30];
        let mut hover = FileHover::default();
        assert_eq!(hover.sample(row, false, start), 0.);
        assert!(hover.fade.is_none());
        assert_eq!(hover.sample(row, true, start), 0.);
        let mid = hover.sample(row, true, t(47));
        assert!(mid > 0. && mid < 1.);
        assert_eq!(hover.sample(row, false, t(47)), mid);
        let returning = hover.sample(row, false, t(80));
        assert!(returning > 0. && returning < mid);
        assert_eq!(hover.sample(row, true, t(80)), returning);
        assert_eq!(hover.sample(row, true, t(180)), 1.);
        hover.begin(t(200), None);
        hover.begin(t(220), None);
        assert!(hover.fade.is_none());
    }

    #[test]
    fn a_fast_file_sweep_has_no_departing_row_or_follow_up_fade() {
        let mut hover = FileHover::default();
        let now = Instant::now();
        let row = |y| [0, y, 200, 30];
        let mut last = 0;
        assert_eq!(hover.sample(row(last), true, now), 0.);
        for (i, y) in [30, 60, 90, 30, 0, 120].iter().copied().enumerate() {
            let at = now + Duration::from_millis(16 * (i + 1) as u64);
            hover.begin(at, Some(window::Point::new(60, y as isize + 5)));
            if last < y {
                assert_eq!(hover.sample(row(last), false, at), 0.);
            }
            assert_eq!(hover.sample(row(y), true, at), 1.);
            assert_eq!(hover.sample(row(last), false, at), 0.);
            last = y;
        }
        let end = now + Duration::from_secs(1);
        hover.begin(end, Some(window::Point::new(60, 5)));
        assert_eq!(hover.sample(row(0), true, end), 0.);
        assert!(hover.sample(row(0), true, end + FILE_ENTER / 2) > 0.);
    }

    #[test]
    fn only_the_requested_folder_moves_and_its_turn_expires() {
        let mut motion = ChromeMotion::default();
        motion.turn_folder(&"docs", false);
        let start = motion.folder.unwrap().start;
        motion.begin(start, None);
        assert_eq!(motion.folder_angle(&"docs", true), Some(0.));
        assert_eq!(motion.folder_angle(&"src", true), None);
        assert_eq!(motion.folder_angle(&"docs", false), None);
        motion.begin(start + TURN / 2, None);
        let angle = motion.folder_angle(&"docs", true).unwrap();
        assert!(angle > 0. && angle < 1.);
        motion.begin(start + TURN, None);
        assert_eq!(motion.folder_angle(&"docs", true), None);
    }

    #[test]
    fn an_active_tab_can_be_revealed_again_without_losing_wheel_control() {
        let mut row = TabStrip::default();
        assert_eq!(row.reveal(tabs(1), false, 0.), 126.);
        assert_eq!(row.reveal(tabs(1), false, 10.), 10.);
        row.request_reveal();
        assert_eq!(row.reveal(tabs(1), false, 10.), 126.);
        assert_eq!(row.reveal(tabs(1), false, 20.), 20.);
    }

    #[test]
    fn reflow_and_scroll_do_not_animate_an_old_position() {
        let now = Instant::now();
        let mut strip = TabStrip::default();
        assert_eq!(
            strip.movement(now, tabs(0), 0., IndicatorMotion::Spring),
            None
        );
        assert_eq!(
            strip.movement(now, tabs(1), 0., IndicatorMotion::Spring),
            None
        );
        assert_eq!(
            strip.movement(now, tabs(1), 126., IndicatorMotion::Spring),
            None
        );
        let wide = Tabs {
            viewport: 720,
            ..tabs(2)
        };
        assert_eq!(strip.movement(now, wide, 0., IndicatorMotion::Spring), None);
        let extra = Tabs {
            index: 3,
            count: 4,
            viewport: 720,
            ..tabs(0)
        };
        assert_eq!(
            strip.movement(now, extra, 0., IndicatorMotion::Spring),
            None
        );
    }
}
