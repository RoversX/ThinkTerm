use crate::native_settings::NativePaneTabButtonPosition;
use crate::tab_icons::RgbExt as _;
use crate::quad::{
    HeapQuadAllocator, QuadClipRect, QuadTrait, TripleLayerQuadAllocator,
    TripleLayerQuadAllocatorTrait,
};
use crate::selection::SelectionRange;
use crate::termwindow::box_model::*;
use crate::termwindow::chrome_motion::tab_close_hit;
use crate::termwindow::render::{
    same_hyperlink, CursorProperties, LineQuadCacheKey, LineQuadCacheValue, LineToEleShapeCacheKey,
    RenderScreenLineParams,
};
use crate::termwindow::render::edge_light::LightArea;
use crate::termwindow::render::selection_shape::{drawn_neighbours, selected_span};
use crate::agent_status::{AgentEvidence, AgentState, ProgramReportState};
use crate::termwindow::ui::agent_panel::{AGENT_BLOCKED_COLOR, AGENT_DONE_COLOR};
use crate::termwindow::ui::icons::SvgIcon;
use crate::termwindow::ui::status_icon::{split_leading_legacy_progress_marker, UiStatusKind};
use crate::termwindow::ui::tokens::{
    CAPSULE_BORDER_WIDTH, ICON_BUTTON_BORDER_WIDTH, PANE_NAV_ACTION_BUTTON_RADIUS,
    PANE_NAV_ACTION_ICON_SIZE, PANE_NAV_BUTTON_GAP, PANE_NAV_ICON_GAP, PANE_NAV_INSET,
    PANE_NAV_TAB_GAP, PANE_NAV_TAB_RADIUS, TAB_CLOSE_HOVER_INSET, TAB_CLOSE_HOVER_RADIUS,
    TAB_CONTENT_INSET, TAB_ICON_CIRCLE_INSET, TAB_ICON_GLYPH_RATIO, TAB_ICON_SIZE,
    TAB_VERTICAL_PADDING,
};
use crate::termwindow::{PaneNavAction, ScrollHit, ScrollTrack, UIItem, UIItemType};
use crate::ui::draw::DrawContext;
use crate::utilsprites::RenderMetrics;
use ::window::bitmaps::TextureRect;
use ::window::{DeadKeyStatus, RectF};
use anyhow::Context;
use config::VisualBellTarget;
use mux::pane::{PaneId, WithPaneLines};
use mux::renderable::{RenderableDimensions, StableCursorPosition};
use crate::termwindow::render::split_slide::TabPlace;
use crate::termwindow::window_tab_reveal::{PaneBarWindowChrome, ToggleSlot};
use mux::tab::{CollapsedPaneLayout, PaneStackTab, PositionedPane, SplitDirection};
use mux::Mux;
use ordered_float::NotNan;
use std::rc::Rc;
use std::time::Instant;
use wezterm_dynamic::Value;
use wezterm_font::{FontConfiguration, LoadedFont};
use wezterm_term::color::{ColorAttribute, ColorPalette};
use wezterm_term::{Line, StableRowIndex};
use window::color::LinearRgba;
use window::MouseEventKind as WMEK;

/// For a hidden window tab row, the top pane carries its controls.
/// Replay just that group above the sidebar, with its own hit targets.
pub(in crate::termwindow) struct DockingActions {
    pub(super) quads: HeapQuadAllocator,
    pub(super) offset: f32,
    pub(super) clip: QuadClipRect,
    pub(super) shield: UIItem,
    pub(super) toggle: Option<UIItem>,
}

/// Inside a viewer pane's pill, either side of its icon and words.
const SHARE_PILL_PAD: usize = 12;
/// The dot on a share button while someone asks to type.
const SHARE_ASKING_DOT: usize = 12;

/// Both positions reserve the same space, so switching keeps the scroll
/// range. On a split too narrow for tabs, + keeps its first place from
/// the right, ahead of the buttons that may no longer fit.
#[derive(Clone, Copy)]
struct PaneTabStrip {
    start: usize,
    width: usize,
    after_tabs: bool,
}

impl PaneTabStrip {
    fn new(start: usize, limit: usize, position: NativePaneTabButtonPosition) -> Self {
        let width = limit.saturating_sub(start);
        Self {
            start,
            width,
            after_tabs: width > 0 && position == NativePaneTabButtonPosition::AfterLastTab,
        }
    }

    /// Once the strip scrolls, + stays just outside the visible tabs.
    fn plus_x(self, tabs_width: usize, inset: usize) -> usize {
        self.start + tabs_width.min(self.width) + inset
    }

    /// During a move the old stack's tabs can still be fading out past
    /// the new ones. Clear their visible ends as well.
    fn moving_tabs_width(self, pane_x: f32, places: &[TabPlace], tab_width: usize) -> usize {
        places
            .iter()
            .filter(|place| place.opacity > 0.)
            .map(|place| (pane_x + place.x + tab_width as f32).ceil() as usize)
            .max()
            .unwrap_or(0)
            .saturating_sub(self.start)
    }
}

fn clamp_pane_horizontal_span(
    pane_left: f32,
    candidate_right: f32,
    viewport_right: f32,
) -> (f32, f32) {
    let viewport_right = viewport_right.max(0.0);
    if viewport_right <= 0.0 {
        return (0.0, 0.0);
    }

    // Leave a one-pixel span even for corrupt/stale geometry whose left edge
    // is already beyond the viewport. Normal pane layouts never need this,
    // but it keeps every caller's rectangle valid without allowing it to
    // cross into the sidebar.
    let pane_left = pane_left.max(0.0).min((viewport_right - 1.0).max(0.0));
    let pane_right = candidate_right.max(pane_left + 1.0).min(viewport_right);
    (pane_left, (pane_right - pane_left).max(0.0))
}

fn visible_render_columns(
    requested_cols: usize,
    content_left: f32,
    clip_right: f32,
    cell_width: f32,
) -> usize {
    if requested_cols == 0 || cell_width <= 0.0 {
        return 0;
    }
    let visible_width = (clip_right - content_left).max(0.0);
    requested_cols.min((visible_width / cell_width).floor().max(0.0) as usize)
}

#[cfg(test)]
mod pane_geometry_tests {
    use super::{clamp_pane_horizontal_span, visible_render_columns, PaneTabStrip, TabPlace};
    use crate::native_settings::NativePaneTabButtonPosition::{AfterLastTab, RightEdge};

    #[test]
    fn pane_tab_button_follows_the_last_tab_until_the_strip_scrolls() {
        // A split starting partway across the window, with room for two tabs.
        let fixed = PaneTabStrip::new(410, 1210, RightEdge);
        let beside = PaneTabStrip::new(410, 1210, AfterLastTab);
        assert!(!fixed.after_tabs);
        assert!(beside.after_tabs);
        assert_eq!(fixed.width, beside.width);
        assert_eq!(beside.plus_x(360, 10), 780);
        assert_eq!(beside.plus_x(360 * 2 + 18, 10), 1158);
        assert_eq!(beside.plus_x(800, 10), 1220);
        assert_eq!(beside.plus_x(360 * 3 + 36, 10), 1220);
    }

    #[test]
    fn pane_tab_button_keeps_its_slot_on_narrow_splits() {
        for limit in [0, 76, 80] {
            let strip = PaneTabStrip::new(80, limit, AfterLastTab);
            assert!(!strip.after_tabs);
            assert_eq!(strip.width, 0);
        }
        let strip = PaneTabStrip::new(80, 81, AfterLastTab);
        assert_eq!(strip.plus_x(360, 10), 91);
    }

    #[test]
    fn pane_tab_button_clears_the_tabs_of_a_stack_in_motion() {
        let strip = PaneTabStrip::new(210, 900, AfterLastTab);
        let place = |x, opacity| TabPlace {
            pane_id: 1,
            x,
            opacity,
            kept: false,
        };
        let places = [place(-30., 1.), place(228.5, 0.5), place(480., 0.)];
        let extent = strip.moving_tabs_width(200., &places, 240);
        assert_eq!(strip.plus_x(extent, 10), 679);
    }

    #[test]
    fn stale_pane_geometry_stops_at_the_sidebar_edge() {
        let (left, width) = clamp_pane_horizontal_span(354.0, 1_210.0, 802.0);
        assert_eq!(left, 354.0);
        assert_eq!(left + width, 802.0);
    }

    #[test]
    fn valid_split_spans_still_meet_without_a_gap() {
        let (left_x, left_width) = clamp_pane_horizontal_span(0.0, 354.0, 802.0);
        let (right_x, right_width) = clamp_pane_horizontal_span(354.0, 802.0, 802.0);
        assert_eq!(left_x + left_width, right_x);
        assert_eq!(right_x + right_width, 802.0);
    }

    #[test]
    fn a_pane_starting_beyond_the_viewport_cannot_escape_it() {
        let (left, width) = clamp_pane_horizontal_span(900.0, 1_210.0, 802.0);
        assert!(left >= 0.0);
        assert_eq!(left + width, 802.0);
    }

    #[test]
    fn terminal_columns_are_clipped_to_the_current_pane_while_geometry_is_repaired() {
        assert_eq!(visible_render_columns(100, 354.0, 802.0, 10.0), 44);
        assert_eq!(visible_render_columns(30, 354.0, 802.0, 10.0), 30);
        assert_eq!(visible_render_columns(100, 900.0, 802.0, 10.0), 0);
    }
}

/// Milliseconds since the mux server last responded, when the pane's
/// connection looks unhealthy (a reconnect is pending or in progress).
/// None for local panes and for healthy client panes.
pub(crate) fn client_pane_lag_ms(pane: &dyn mux::pane::Pane) -> Option<u64> {
    let Value::Object(map) = pane.get_metadata() else {
        return None;
    };
    match map.get(&Value::String("is_tardy".to_string())) {
        Some(Value::Bool(true)) => {}
        _ => return None,
    }
    match map.get(&Value::String("since_last_response_ms".to_string())) {
        Some(Value::U64(ms)) => Some(*ms),
        _ => Some(0),
    }
}

/// Inset from the collapsed strip's own edges to its content.
const COLLAPSED_EDGE_PADDING: usize = 8;
/// Gap the collapsed strip leaves between its tabs and its action button.
const COLLAPSED_SECTION_GAP: usize = 10;

/// Most the line quad scratch recorder may keep between lines. A line of
/// ordinary width needs a few tens of KiB across its three layers; one
/// exceptionally wide line grows the buffers past this and they are
/// released rather than pinned for the window's life.
const LINE_QUAD_SCRATCH_MAX_BYTES: usize = 512 * 1024;

/// Leaves the line quad scratch recorder empty, and within its size cap,
/// on every way out of `LineRender::render_line` -- the cache insert, the
/// uncached image line and both `?` error returns alike.
struct LineQuadScratchExit<'a>(&'a mut HeapQuadAllocator);

impl Drop for LineQuadScratchExit<'_> {
    fn drop(&mut self) {
        self.0.recycle();
        // The scratch keeps its buffers between lines on purpose, but one
        // unusually wide line must not pin them for the life of the window
        // (only macOS and Windows report the occlusion that otherwise
        // releases it).
        if self.0.resident_bytes() > LINE_QUAD_SCRATCH_MAX_BYTES {
            *self.0 = HeapQuadAllocator::default();
        }
    }
}

impl crate::TermWindow {
    /// Height of the nav bar for this pane: the metric height, clamped so
    /// that at least one terminal row of the pane's cell remains visible.
    pub(crate) fn pane_nav_bar_height_for_pane(&self, pos: &PositionedPane) -> usize {
        self.pane_nav_bar_height().min(
            pos.pixel_height
                .saturating_sub(self.render_metrics.cell_size.height.max(1) as usize),
        )
    }

    /// Icon, action-icon and button sizes for a nav bar of `nav_height`.
    /// The painter and the scroll clamp both size their geometry from these, so
    /// they are derived once.
    pub(crate) fn pane_nav_button_metrics(&self, nav_height: usize) -> (usize, usize, usize) {
        // Fixed chrome sizes, clamped only so a nav bar squeezed by a short
        // pane cannot overflow its own row. The tab icon deliberately matches
        // the window tab row's; it used to be capped at 24 here and computed
        // from the font up there, which left the two rows visibly out of step.
        let icon_size = self.ui_px(TAB_ICON_SIZE).min(nav_height);
        let action_icon_size = self.ui_px(PANE_NAV_ACTION_ICON_SIZE).min(nav_height);
        // Floored by both icons, as the window tab row is: a pane short enough
        // to squeeze the row would otherwise leave the pill shorter than the
        // icon inside it, which then top-aligns and gets its base clipped away.
        let button_size = nav_height
            .saturating_sub(self.ui_px(TAB_VERTICAL_PADDING) * 2)
            .max(action_icon_size)
            .max(icon_size);
        (icon_size, action_icon_size, button_size)
    }

    /// Room kept clear of tabs, including + wherever it is drawn.
    fn pane_nav_action_reserved_width(&self, pos: &PositionedPane, nav_height: usize) -> usize {
        let (_, _, button_size) = self.pane_nav_button_metrics(nav_height);
        self.pane_nav_actions_width(pos, button_size)
            .saturating_add(self.pane_bar_window_chrome_room(pos, button_size))
    }

    /// The pane's own controls, including + in either position.
    fn pane_nav_actions_width(&self, pos: &PositionedPane, button_size: usize) -> usize {
        let action_count = 3
            + usize::from(self.pane_bar_shows_zoom(pos))
            + usize::from(self.can_collapse_pane_stack(pos))
            + usize::from(
                self.pane_can_share(&pos.pane)
                    || self.pane_is_watching_share(pos.pane.pane_id()),
            );
        // A viewer's pill stands where the share button would.
        let pill = self
            .pane_share_pill_width(pos, button_size)
            .map_or(0, |width| width.saturating_sub(button_size));
        action_count
            .saturating_mul(button_size + self.ui_px(PANE_NAV_BUTTON_GAP))
            .saturating_add(self.ui_px(PANE_NAV_INSET))
            .saturating_add(pill)
    }

    /// How wide the pill of a pane watching another account's share is:
    /// its icon and its words.
    fn pane_share_pill_width(&self, pos: &PositionedPane, button_size: usize) -> Option<usize> {
        let pill = self.share_pill(pos.pane.pane_id())?;
        let font = self
            .fonts
            .title_font_with_size(crate::native_settings::pane_header_font_size(
                &crate::native_settings::load_shared(),
            ))
            .ok()?;
        let text = self.sidebar_text_width(&font, &pill.label).ok()?.ceil() as usize;
        let icon = self.ui_px(PANE_NAV_ACTION_ICON_SIZE).min(button_size);
        Some(
            self.ui_px(SHARE_PILL_PAD) * 2
                + icon
                + self.ui_px(PANE_NAV_ICON_GAP)
                + text,
        )
    }

    /// The pill of a pane watching another account's share: where the
    /// watch stands, pressed to ask to type or to give it back.
    #[allow(clippy::too_many_arguments)]
    fn paint_pane_share_pill(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pill: &crate::termwindow::share::SharePill,
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        icon_size: usize,
        pos: &PositionedPane,
        foreground: LinearRgba,
    ) -> anyhow::Result<()> {
        if pill.live {
            self.ui_items.push(UIItem {
                x,
                y,
                width,
                height,
                item_type: UIItemType::PaneNav {
                    pane_id: pos.pane.pane_id(),
                    pane_index: pos.index,
                    action: PaneNavAction::SharePill,
                },
            });
        }
        let hovered = pill.live && self.is_pointer_over_ui_rect(x, y, width, height);
        let pressed = hovered && self.is_pointer_pressing_ui_rect(x, y, width, height);
        let chrome = self.chrome();
        let (fill, border, ink) = if pill.lit {
            let fill = if hovered {
                chrome.accent_hover
            } else {
                chrome.accent
            };
            (fill, fill, chrome.on_accent)
        } else {
            let fill = if pressed {
                chrome.control_pressed_bg
            } else if hovered {
                chrome.control_hover_bg
            } else {
                chrome.control_bg
            };
            (fill, chrome.control_border, foreground)
        };
        self.fill_rounded_rectangle_with_border(
            layers,
            1,
            euclid::rect(x as f32, y as f32, width as f32, height as f32),
            fill,
            border,
            PANE_NAV_ACTION_BUTTON_RADIUS,
            ICON_BUTTON_BORDER_WIDTH,
        )
        .context("pane share pill")?;
        let pad = self.ui_px(SHARE_PILL_PAD);
        self.paint_pane_nav_icon(
            layers,
            pill.icon,
            x + pad,
            y + height.saturating_sub(icon_size) / 2,
            icon_size,
            ink,
        )?;
        let font = self
            .fonts
            .title_font_with_size(crate::native_settings::pane_header_font_size(
                &crate::native_settings::load_shared(),
            ))
            .context("pane share pill font")?;
        let metrics = RenderMetrics::with_font_metrics(&font.metrics());
        let text_x = x + pad + icon_size + self.ui_px(PANE_NAV_ICON_GAP);
        let text_y = y + height.saturating_sub(metrics.cell_size.height as usize) / 2;
        // Its width measured the words: rounding is all that may cut them.
        let text_width = (x + width).saturating_sub(text_x + pad) + 2;
        self.paint_pane_nav_text(
            layers,
            &font,
            metrics,
            &pill.label,
            text_x,
            text_y,
            text_width,
            ink,
        )
    }

    /// `pos`'s bar, `width` wide, has room for the window's `parts` beside
    /// all of its own: the sidebar's toggle when it holds that too, half a
    /// tab at the least -- its icon, the start of its title and its close
    /// button -- and its action buttons.
    pub(crate) fn pane_bar_fits_window_chrome(
        &self,
        pos: &PositionedPane,
        parts: PaneBarWindowChrome,
        width: f32,
    ) -> bool {
        let (_, _, button_size) =
            self.pane_nav_button_metrics(self.pane_nav_bar_height_for_pane(pos));
        let tab_start = if self.pane_bar_sidebar_toggle_share(pos) > 0.0 {
            self.pane_bar_sidebar_toggle_clear(pos)
        } else {
            self.pane_nav_tab_left_inset(pos) as f32
        };
        let buttons = self.pane_nav_actions_width(pos, button_size)
            + self.pane_bar_window_chrome_width(parts, button_size);
        // Half a tab as wide as this window's pane tabs are.
        let half_tab = crate::native_settings::pane_tab_width(&self.config) as f32 / 2.0;
        tab_start + self.ui_f32(half_tab) + buttons as f32 <= width
    }

    /// The room `pos`'s bar keeps at its end for the window's buttons
    /// (see `pane_bar_window_chrome`), shrinking as the row comes down.
    fn pane_bar_window_chrome_room(&self, pos: &PositionedPane, button_size: usize) -> usize {
        let parts = self.pane_bar_window_chrome(pos);
        if !parts.any() {
            return 0;
        }
        let width = self.pane_bar_window_chrome_width(parts, button_size);
        (width as f32 * self.pane_bars_stand_in_share()).round() as usize
    }

    /// The band `pos`'s nav bar runs along, and where along it the buttons
    /// at its end start; `None` without one, or for a stack collapsed to a
    /// strip, which is all nav bar.
    pub(crate) fn pane_nav_band(
        &self,
        pos: &PositionedPane,
    ) -> anyhow::Result<Option<(RectF, f32)>> {
        let nav_height = self.pane_nav_bar_height_for_pane(pos);
        if nav_height == 0
            || pos.width == 0
            || self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id)
        {
            return Ok(None);
        }
        let (_, pane_y) = self.pane_content_origin(pos)?;
        let (pane_x, pane_width) = self.pane_chrome_span(pos)?;
        let mut buttons =
            pane_x + pane_width - self.pane_nav_action_reserved_width(pos, nav_height) as f32;
        let strip = self.pane_tab_strip(pos, pane_x, buttons as usize);
        if strip.after_tabs {
            // While a split or sidebar moves, replay + with the tabs.
            // Cut the recording in the gap before the fixed controls.
            let (_, _, size) = self.pane_nav_button_metrics(nav_height);
            buttons = (strip.plus_x(strip.width, self.ui_px(PANE_NAV_INSET)) + size) as f32;
        }
        Ok(Some((
            euclid::rect(
                pane_x,
                pane_y - self.pane_nav_lift(pos),
                pane_width,
                nav_height as f32,
            ),
            buttons.max(pane_x),
        )))
    }

    /// Horizontal room the *collapsed* strip leaves for its tabs.
    ///
    /// The expanded bar's `pane_nav_tab_viewport_width` does not describe this
    /// one: the collapsed strip insets by its own padding and reserves a single
    /// Expand button where the expanded bar reserves four or five. Clamping the
    /// wheel against the expanded figure left roughly a button-row of dead
    /// scroll the strip never moved through.
    pub(crate) fn collapsed_pane_nav_tab_viewport_width(&self, pos: &PositionedPane) -> f32 {
        let Some(layout) = self.collapsed_pane_layouts.get(&pos.pane_stack_id).copied() else {
            return 0.0;
        };
        if layout.split_direction == SplitDirection::Horizontal {
            // A vertical strip stacks its chips; there is nothing to scroll.
            return 0.0;
        }
        let Ok(pane_rect) = self.pane_frame_rect(pos) else {
            return 0.0;
        };
        let strip_left = pane_rect.origin.x.max(0.0) as usize;
        let strip_right = pane_rect.max_x().max(0.0) as usize;
        let strip_height = pane_rect.size.height.max(1.0) as usize;
        let chrome_height = self.pane_nav_bar_height().min(strip_height);
        let (_, _, button_size) = self.pane_nav_button_metrics(chrome_height);
        let tab_start = strip_left + COLLAPSED_EDGE_PADDING;
        let max_tab_right = strip_right
            .saturating_sub(COLLAPSED_EDGE_PADDING + button_size + COLLAPSED_SECTION_GAP);
        max_tab_right.saturating_sub(tab_start) as f32
    }

    fn pane_tab_strip(&self, pos: &PositionedPane, pane_x: f32, limit: usize) -> PaneTabStrip {
        PaneTabStrip::new(
            pane_x as usize + self.pane_nav_tab_left_inset(pos),
            limit,
            crate::native_settings::load_shared()
                .appearance
                .pane_tab_button_position,
        )
    }

    /// Horizontal room the nav bar leaves for its tab strip. Tab width is
    /// derived from this, so the painter and the wheel-scroll clamp have to read
    /// it from the same place or the last tab drifts out of reach.
    pub(crate) fn pane_nav_tab_viewport_width(&self, pos: &PositionedPane) -> f32 {
        let nav_height = self.pane_nav_bar_height_for_pane(pos);
        if nav_height == 0 {
            return 0.0;
        }
        let Ok((pane_x, pane_width)) = self.pane_chrome_span(pos) else {
            return 0.0;
        };
        let max_tab_right = ((pane_x + pane_width).max(0.0) as usize)
            .saturating_sub(self.pane_nav_action_reserved_width(pos, nav_height));
        self.pane_tab_strip(pos, pane_x, max_tab_right).width as f32
    }

    pub(crate) fn terminal_viewport_right(&self) -> f32 {
        let border = self.get_os_border();
        // Past the window's edge, by as much as the Library pushes it.
        (self
            .dimensions
            .pixel_width
            .saturating_sub(border.right.get() as usize)
            .saturating_sub(self.right_sidebar_width())
            + self.library_push()) as f32
    }

    pub(crate) fn pane_content_origin(&self, pos: &PositionedPane) -> anyhow::Result<(f32, f32)> {
        let (top_bar_height, _) = self.pane_area_insets();
        let border = self.get_os_border();
        let (padding_left, _) = self.padding_left_top();
        Ok((
            padding_left
                + border.left.get() as f32
                + (pos.left as f32 * self.render_metrics.cell_size.width as f32),
            top_bar_height
                + border.top.get() as f32
                + (pos.top as f32 * self.render_metrics.cell_size.height as f32),
        ))
    }

    /// Horizontal span (x, width) of a pane's chrome: the cell-aligned
    /// content only covers `cols * cell_width`, so extend outward to the
    /// window/sidebar edges (absorbing padding and the column remainder)
    /// and half-way across split dividers, so that adjacent pane nav bars
    /// tile the full window width without background-colored gaps.
    pub(crate) fn pane_chrome_span(&self, pos: &PositionedPane) -> anyhow::Result<(f32, f32)> {
        let (content_pane_x, _) = self.pane_content_origin(pos)?;
        let cell_w = self.render_metrics.cell_size.width as f32;
        let content_pane_right = content_pane_x + pos.width as f32 * cell_w;
        let pane_x = if pos.left == 0 {
            self.tab_bar_left_edge() as f32
        } else {
            content_pane_x - cell_w / 2.0
        };
        let is_rightmost = pos.left + pos.width >= self.terminal_size.cols;
        let candidate_right = if is_rightmost {
            self.terminal_viewport_right()
        } else {
            content_pane_right + cell_w / 2.0
        };
        Ok(clamp_pane_horizontal_span(
            pane_x,
            candidate_right,
            self.terminal_viewport_right(),
        ))
    }

    pub(crate) fn pane_frame_rect(&self, pos: &PositionedPane) -> anyhow::Result<RectF> {
        let (_, pane_y) = self.pane_content_origin(pos)?;
        let (pane_x, pane_width) = self.pane_chrome_span(pos)?;
        let mut height = (pos.height as f32 * self.render_metrics.cell_size.height as f32).max(1.0);
        if self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id) {
            if pos.top > 0 {
                height = height.max(self.pane_nav_bar_height() as f32);
            }
        } else {
            // Along the tree's bottom edge, the room under it its rows go on
            // into.
            height += self.pane_bottom_slack(pos, self.terminal_size.rows) as f32;
        }
        // The frame starts at the nav bar, lifted for panes along the top.
        let lift = self.pane_nav_lift(pos);

        Ok(euclid::rect(
            pane_x,
            pane_y - lift,
            pane_width,
            height + lift,
        ))
    }

    /// The pane's own background: out to half way across the splits beside
    /// it, and to the edges of the terminal area along them.
    pub(crate) fn pane_background_rect(&self, pos: &PositionedPane) -> RectF {
        let (padding_left, padding_top) = self.padding_left_top();
        let (top_bar_height, _) = self.pane_area_insets();
        let border = self.get_os_border();
        let top_pixel_y = top_bar_height + padding_top + border.top.get() as f32;
        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        // We want to fill out to the edges of the splits
        let (x, width_delta) = if pos.left == 0 {
            // See-through, the sidebar shows its own ground only: this
            // one under it as well would darken it below the tab bar.
            let left = if self.chrome_see_through() {
                self.tab_bar_left_edge() as f32
            } else {
                0.
            };
            (
                left,
                padding_left + border.left.get() as f32 + (cell_width / 2.0) - left,
            )
        } else {
            (
                padding_left + border.left.get() as f32 - (cell_width / 2.0)
                    + (pos.left as f32 * cell_width),
                cell_width,
            )
        };

        let (y, height_delta) = if pos.top == 0 {
            (
                (top_pixel_y - padding_top),
                padding_top + (cell_height / 2.0),
            )
        } else {
            (
                top_pixel_y + (pos.top as f32 * cell_height) - (cell_height / 2.0),
                cell_height,
            )
        };
        let candidate_right = if pos.left + pos.width >= self.terminal_size.cols as usize {
            self.terminal_viewport_right()
        } else {
            x + (pos.width as f32 * cell_width) + width_delta
        };
        let (x, width) =
            clamp_pane_horizontal_span(x, candidate_right, self.terminal_viewport_right());
        euclid::rect(
            x,
            y,
            width,
            // Go all the way to the bottom if we're bottom-most
            if pos.top + pos.height >= self.terminal_size.rows as usize {
                self.pane_area_bottom() - y
            } else {
                (pos.height as f32 * cell_height) + height_delta as f32
            },
        )
    }

    /// Where the pane's own background goes: all of `pane_background_rect`,
    /// but, see-through, not the band its nav bar takes -- collapsed, its
    /// whole frame. Chrome there is painted over nothing, as see-through as
    /// the tab strip beside it; over the pane's ground it would come out
    /// tinted by it.
    fn pane_ground_rects(&self, pos: &PositionedPane) -> anyhow::Result<Vec<RectF>> {
        let ground = self.pane_background_rect(pos);
        if !self.chrome_see_through() {
            return Ok(vec![ground]);
        }
        let chrome = if self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id) {
            self.pane_frame_rect(pos)?
        } else {
            let nav_height = self.pane_nav_bar_height_for_pane(pos) as f32;
            if nav_height <= 0.0 {
                return Ok(vec![ground]);
            }
            let (_, pane_y) = self.pane_content_origin(pos)?;
            euclid::rect(
                ground.min_x(),
                pane_y - self.pane_nav_lift(pos),
                ground.width(),
                nav_height,
            )
        };
        let mut rects = Vec::with_capacity(2);
        let above = chrome.min_y().min(ground.max_y());
        if above > ground.min_y() {
            rects.push(euclid::rect(
                ground.min_x(),
                ground.min_y(),
                ground.width(),
                above - ground.min_y(),
            ));
        }
        let below = chrome.max_y().max(ground.min_y());
        if ground.max_y() > below {
            rects.push(euclid::rect(
                ground.min_x(),
                below,
                ground.width(),
                ground.max_y() - below,
            ));
        }
        Ok(rects)
    }

    /// Fill `rect` the way `pos` fills its own ground, dimmed with it when
    /// it is not the active pane, so the area reads as part of that pane.
    /// With a background image the panes leave their ground unfilled, and
    /// so does this.
    pub(crate) fn paint_ground_of(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        rect: RectF,
    ) -> anyhow::Result<()> {
        if !self.window_background.is_empty() || rect.is_empty() {
            return Ok(());
        }
        let palette = pos.pane.palette();
        let mut quad = self.filled_rectangle(
            layers,
            0,
            rect,
            self.dark_terminal_ground()
                .unwrap_or_else(|| palette.background.to_linear())
                .mul_alpha(self.terminal_ground_opacity(self.config.window_background_opacity)),
        )?;
        quad.set_hsv(if pos.is_active {
            None
        } else {
            Some(self.config.inactive_pane_hsb_for_background(palette.background))
        });
        Ok(())
    }

    /// Fill `rect` as `pos` fills its own room: in its nav bar's colour
    /// across the rows that takes, drawn `nav_shift` further down than it
    /// stands, and with its ground above and below.
    pub(crate) fn paint_room_of(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        rect: RectF,
        nav_shift: f32,
    ) -> anyhow::Result<()> {
        let nav_height = self.pane_nav_bar_height_for_pane(pos) as f32;
        let band = if nav_height > 0.0
            && !self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id)
        {
            let (_, pane_y) = self.pane_content_origin(pos)?;
            let top = pane_y - self.pane_nav_lift(pos) + nav_shift;
            euclid::rect(rect.min_x(), top, rect.width(), nav_height).intersection(&rect)
        } else {
            None
        };
        let Some(band) = band else {
            return self.paint_ground_of(layers, pos, rect);
        };
        let above = euclid::rect(
            rect.min_x(),
            rect.min_y(),
            rect.width(),
            band.min_y() - rect.min_y(),
        );
        let below = euclid::rect(
            rect.min_x(),
            band.max_y(),
            rect.width(),
            rect.max_y() - band.max_y(),
        );
        self.paint_ground_of(layers, pos, above)?;
        self.paint_ground_of(layers, pos, below)?;
        self.filled_rectangle(layers, 0, band, self.tab_bar_surface(self.chrome().header_bg))
            .context("pane nav band")?;
        Ok(())
    }

    /// Fill `rect`, room no pane covers while panes are rearranged, in the
    /// ground the sidebar has, darker than a pane's: the panes are seen to
    /// cross it. With a background image the panes leave their ground
    /// unfilled, and the picture shows here too.
    pub(crate) fn paint_slide_backdrop(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        rect: RectF,
    ) -> anyhow::Result<()> {
        if !self.window_background.is_empty() || rect.is_empty() {
            return Ok(());
        }
        self.filled_rectangle(
            layers,
            0,
            rect,
            self.chrome_surface(self.chrome().workspace_sidebar_bg),
        )?;
        Ok(())
    }

    /// The pane's rectangle without that lift. Recording masks are kept as
    /// fractions of it, so it has to move with the pane's rows when a
    /// terminal bar comes or goes, as the whole frame did before the lift.
    pub(crate) fn pane_mask_frame(&self, pos: &PositionedPane) -> anyhow::Result<RectF> {
        let frame = self.pane_frame_rect(pos)?;
        let lift = self.pane_nav_lift(pos);
        Ok(euclid::rect(
            frame.origin.x,
            frame.origin.y + lift,
            frame.size.width,
            frame.size.height - lift,
        ))
    }

    fn paint_collapsed_pane_nav_bar(
        &mut self,
        pos: &PositionedPane,
        layers: &mut TripleLayerQuadAllocator,
        layout: CollapsedPaneLayout,
    ) -> anyhow::Result<usize> {
        let pane_rect = self.pane_frame_rect(pos)?;
        let chrome = self.chrome();
        let foreground = chrome.text;
        let muted_fg = chrome.secondary_text;

        self.filled_rectangle(layers, 0, pane_rect, self.collapsed_bar_surface())
            .context("collapsed pane background")?;

        self.ui_items.push(UIItem {
            x: pane_rect.origin.x.max(0.0) as usize,
            y: pane_rect.origin.y.max(0.0) as usize,
            width: pane_rect.size.width.max(0.0) as usize,
            height: pane_rect.size.height.max(0.0) as usize,
            item_type: UIItemType::PaneNav {
                pane_id: pos.pane.pane_id(),
                pane_index: pos.index,
                action: PaneNavAction::Background,
            },
        });

        const COLLAPSED_BUTTON_GAP: usize = 6;

        let tabs = self.pane_nav_tabs(pos);
        let active_tab = tabs.iter().find(|tab| tab.is_active);

        let is_vertical_strip = layout.split_direction == SplitDirection::Horizontal;
        if is_vertical_strip {
            let strip_left = pane_rect.origin.x.max(0.0) as usize;
            let strip_top = pane_rect.origin.y.max(0.0) as usize;
            let strip_width = pane_rect.size.width.max(0.0) as usize;
            let strip_bottom = pane_rect.max_y().max(0.0) as usize;
            let button_size = (pane_rect.size.width as usize)
                .saturating_sub(COLLAPSED_EDGE_PADDING * 2)
                .clamp(24, 30);
            let icon_size = button_size.saturating_sub(8).clamp(16, 22);
            let x = strip_left + (strip_width.saturating_sub(button_size) / 2);
            // A terminal bar across the top runs through a strip lifted to the
            // top edge (see `pane_nav_lift`): its chips start below the bar.
            let chips_top = match self.terminal_bar_rect() {
                Some(bar) if self.pane_nav_lift(pos) > 0. => {
                    (bar.max_y().max(0.0) as usize).max(strip_top)
                }
                _ => strip_top,
            };
            let mut y = chips_top + COLLAPSED_EDGE_PADDING;

            if let Some(tab) = &active_tab {
                if y.saturating_add(button_size) <= strip_bottom {
                    self.fill_rounded_rectangle_with_border(
                        layers,
                        1,
                        euclid::rect(x as f32, y as f32, button_size as f32, button_size as f32),
                        chrome.control_bg,
                        chrome.control_border,
                        self.ui_f32(PANE_NAV_TAB_RADIUS),
                        CAPSULE_BORDER_WIDTH,
                    )
                    .context("collapsed vertical pane tab chip")?;
                    self.ui_items.push(UIItem {
                        x,
                        y,
                        width: button_size,
                        height: button_size,
                        item_type: UIItemType::PaneNav {
                            pane_id: pos.pane.pane_id(),
                            pane_index: pos.index,
                            action: PaneNavAction::Activate(tab.pane_id),
                        },
                    });
                    self.paint_pane_nav_icon(
                        layers,
                        SvgIcon::SquareTerminal,
                        x + ((button_size.saturating_sub(icon_size)) / 2),
                        y + ((button_size.saturating_sub(icon_size)) / 2),
                        icon_size,
                        foreground,
                    )?;
                    y = y.saturating_add(button_size + COLLAPSED_SECTION_GAP);
                }
            }

            for (icon, action) in [(SvgIcon::Expand, PaneNavAction::ToggleCollapse)] {
                if y.saturating_add(button_size) > strip_bottom {
                    break;
                }
                self.paint_pane_nav_icon_button(
                    layers,
                    icon,
                    x,
                    y,
                    button_size,
                    icon_size,
                    muted_fg,
                    foreground,
                    pos,
                    action,
                )?;
                y = y.saturating_add(button_size + COLLAPSED_BUTTON_GAP);
            }
            return Ok(pane_rect.size.height.max(0.0) as usize);
        }

        let strip_left = pane_rect.origin.x.max(0.0) as usize;
        let strip_right = pane_rect.max_x().max(0.0) as usize;
        let strip_height = pane_rect.size.height.max(1.0) as usize;
        // Draw height is always the metric height: for remote mux panes the
        // bar overlays the content (it steals no viewport rows), for local
        // panes the viewport was already shrunk to make room.
        let chrome_height = self.pane_nav_bar_height().min(strip_height);
        let (icon_size, action_icon_size, button_size) =
            self.pane_nav_button_metrics(chrome_height);
        let button_y =
            pane_rect.origin.y.max(0.0) as usize + (chrome_height.saturating_sub(button_size) / 2);
        let mut button_x = strip_right.saturating_sub(COLLAPSED_EDGE_PADDING);
        let actions = [(SvgIcon::Expand, PaneNavAction::ToggleCollapse)];
        let action_count = actions.len();
        for (idx, (icon, action)) in actions.iter().copied().enumerate() {
            button_x = button_x.saturating_sub(button_size);
            self.paint_pane_nav_icon_button(
                layers,
                icon,
                button_x,
                button_y,
                button_size,
                action_icon_size,
                muted_fg,
                foreground,
                pos,
                action,
            )?;
            if idx + 1 < action_count {
                button_x = button_x.saturating_sub(COLLAPSED_BUTTON_GAP);
            }
        }

        let tab_start = strip_left + COLLAPSED_EDGE_PADDING;
        let tab_width = self.collapsed_pane_tab_width_pixels().ceil() as usize;
        let tab_step = tab_width + self.ui_px(PANE_NAV_TAB_GAP);
        let total_tab_width = tabs.len().saturating_mul(tab_width).saturating_add(
            tabs.len()
                .saturating_sub(1)
                .saturating_mul(self.ui_px(PANE_NAV_TAB_GAP)),
        );
        let max_tab_right = button_x.saturating_sub(COLLAPSED_SECTION_GAP);
        let viewport_width = max_tab_right.saturating_sub(tab_start);
        let max_scroll = total_tab_width.saturating_sub(viewport_width) as f32;
        let (scroll_offset, marker) = self.pane_tab_layout(
            pos.pane_stack_id,
            &tabs,
            tab_width,
            tab_step,
            viewport_width,
            max_scroll,
        );
        let suppress_hover = self
            .current_mouse_event
            .as_ref()
            .is_some_and(|event| matches!(event.kind, WMEK::VertWheel(_) | WMEK::HorzWheel(_)))
            || self.tab_wheel_scroll_active();
        let tab_height = button_size;
        let tab_y = button_y;
        let tab_fg = if pos.is_active { foreground } else { muted_fg };
        // The tabs are recorded, so that where the strip runs on past its
        // viewport it can fade out in their own alpha: over a see-through
        // bar a fade of its ground would show as a band.
        let into = &mut *layers;
        let mut row = std::mem::take(&mut self.tab_row_scratch);
        row.recycle();
        let row_start = row.mark();
        let layers = &mut TripleLayerQuadAllocator::Heap(&mut row);
        let marker = marker.map(|mut marker| {
            marker.left += tab_start as f32;
            marker
        });
        if let Some(marker) = marker {
            self.paint_moving_tab(
                layers,
                marker,
                tab_y,
                tab_height,
                self.ui_f32(PANE_NAV_TAB_RADIUS),
            )?;
        }
        for (idx, tab) in tabs.into_iter().enumerate() {
            if tab_width <= icon_size + self.ui_px(PANE_NAV_ICON_GAP) + button_size
                || viewport_width == 0
            {
                break;
            }

            let virtual_x = idx.saturating_mul(tab_step) as f32;
            let tab_left = tab_start as f32 + virtual_x - scroll_offset;
            let tab_right = tab_left + tab_width as f32;
            if tab_right <= tab_start as f32 || tab_left >= max_tab_right as f32 {
                continue;
            }

            let visible_left = tab_left.max(tab_start as f32);
            let visible_right = tab_right.min(max_tab_right as f32);
            let visible_width = (visible_right - visible_left).max(0.0);
            if visible_width <= 1.0 {
                continue;
            }

            let selected_tab = tab.is_active;
            let is_renaming_tab = self.is_renaming_pane_nav_tab(tab.pane_id);
            let this_tab_fg = if selected_tab { tab_fg } else { muted_fg };
            let hover_x = visible_left.max(0.0) as usize;
            let hover_width = visible_width.max(0.0) as usize;
            let is_hovered = !suppress_hover
                && self.is_pointer_over_ui_rect(hover_x, tab_y, hover_width, tab_height);
            let tab_surface_color = if selected_tab {
                chrome.active_tab_surface()
            } else if is_hovered && !is_renaming_tab {
                chrome.hover_fill(chrome.control_hover_bg)
            } else {
                foreground.mul_alpha(0.025)
            };
            let tab_border_color = if selected_tab {
                chrome.control_border
            } else {
                LinearRgba::TRANSPARENT
            };
            self.ui_items.push(UIItem {
                x: visible_left.max(0.0) as usize,
                y: tab_y,
                width: visible_width.max(0.0) as usize,
                height: tab_height,
                item_type: UIItemType::PaneNav {
                    pane_id: pos.pane.pane_id(),
                    pane_index: pos.index,
                    action: PaneNavAction::Activate(tab.pane_id),
                },
            });

            // Reborrow: the surrounding loop cannot move the caller's `&mut`.
            let out_layers = &mut *layers;
            // Content rides in a heap and is replayed clipped to the strip's
            // viewport, recorded in the tab's own space -- left edge at 0 --
            // and shifted onto the strip on replay. See `paint_window_tab`.
            let mut content = HeapQuadAllocator::default();
            let mut content_layers = TripleLayerQuadAllocator::Heap(&mut content);
            let layers = &mut content_layers;

            if !marker.is_some_and(|m| selected_tab || m.covers(tab_left, tab_width)) {
                self.paint_tab_capsule(
                    layers,
                    1,
                    tab_y,
                    tab_width,
                    tab_height,
                    self.ui_f32(PANE_NAV_TAB_RADIUS),
                    tab_surface_color,
                    tab_border_color,
                    selected_tab,
                )
                .context("pane nav tab surface")?;
            }

            let raw_title = self.pane_nav_tab_title(tab.pane_id, &tab.title);
            let (title, status) =
                if let Some(title) = split_leading_legacy_progress_marker(&raw_title) {
                    (
                        if title.is_empty() { "Terminal" } else { title },
                        Some(UiStatusKind::Running),
                    )
                } else {
                    (raw_title.as_str(), None)
                };
            let icon_right = self.paint_pane_tab_icon(
                layers,
                tab.pane_id,
                tab_y,
                tab_height,
                icon_size,
                status.is_some(),
                this_tab_fg,
                tab_surface_color,
                selected_tab && self.focused.is_some(),
            )?;

            let close_slot_reserved = !is_renaming_tab;
            let close_x = self.tab_close_button_x(tab_width, button_size, icon_size);
            if close_slot_reserved && (selected_tab || is_hovered) {
                if let Some(hit_x) =
                    tab_close_hit(tab_left, visible_left, visible_right, close_x, button_size)
                {
                    self.paint_pane_close(
                        layers,
                        pos,
                        tab.pane_id,
                        close_x,
                        hit_x,
                        tab_y,
                        button_size,
                        icon_size,
                    )?;
                }
            }

            let ui_font = self
                .fonts
                .title_font_with_size(crate::native_settings::pane_header_font_size(
                    &crate::native_settings::load_shared(),
                ))
                .context("collapsed pane nav title font")?;
            let ui_metrics = RenderMetrics::with_font_metrics(&ui_font.metrics());
            let text_x = icon_right + self.ui_px(PANE_NAV_ICON_GAP);
            let text_right = if close_slot_reserved {
                close_x
            } else {
                tab_width.saturating_sub(self.ui_px(TAB_CONTENT_INSET))
            };
            let text_width = text_right.saturating_sub(text_x + self.ui_px(PANE_NAV_ICON_GAP));
            let text_y =
                tab_y + ((tab_height.saturating_sub(ui_metrics.cell_size.height as usize)) / 2);
            if text_width > 0 {
                let text_fg = if is_renaming_tab {
                    self.fill_rounded_rectangle(
                        layers,
                        1,
                        euclid::rect(
                            text_x.saturating_sub(3) as f32,
                            text_y as f32,
                            text_width.saturating_add(6) as f32,
                            ui_metrics.cell_size.height as f32,
                        ),
                        chrome.selected_bg,
                        4.0,
                    )
                    .context("collapsed pane nav rename selection")?;
                    chrome.selected_text
                } else {
                    this_tab_fg
                };
                self.paint_pane_nav_text(
                    layers, &ui_font, ui_metrics, title, text_x, text_y, text_width, text_fg,
                )?;
            }
            // A title the tab cut shows whole in the tab's hover card.
            if !is_renaming_tab
                && self.pane_nav_title_is_cut(&ui_font, &ui_metrics, title, text_width)?
            {
                self.pane_tab_cut_titles.push((
                    UIItemType::PaneNav {
                        pane_id: pos.pane.pane_id(),
                        pane_index: pos.index,
                        action: PaneNavAction::Activate(tab.pane_id),
                    },
                    title.to_string(),
                ));
            }

            drop(content_layers);
            content
                .apply_to_clipped_at(
                    out_layers,
                    tab_left,
                    0.0,
                    QuadClipRect::from_top_left_pixels(
                        tab_start as f32,
                        tab_y as f32,
                        max_tab_right as f32,
                        (tab_y + tab_height) as f32,
                        &self.dimensions,
                    ),
                    1.0,
                )
                .context("collapsed pane nav tab content")?;
        }

        // Dissolve the strip into the bar wherever it runs on past its
        // viewport, so a clipped tab reads as continuing rather than as one
        // sliced in half.
        self.apply_tab_row(
            row,
            &row_start,
            into,
            tab_start,
            max_tab_right,
            scroll_offset > 0.5,
            scroll_offset < max_scroll - 0.5,
        )?;

        Ok(strip_height)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_pane_close(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        target: PaneId,
        local_x: usize,
        hit_x: usize,
        top: usize,
        size: usize,
        icon_size: usize,
    ) -> anyhow::Result<()> {
        let chrome = self.chrome();
        let hovered = self.is_pointer_over_ui_rect(hit_x, top, size, size);
        if hovered {
            let pressed = self.is_pointer_pressing_ui_rect(hit_x, top, size, size);
            let inset = self.ui_px(TAB_CLOSE_HOVER_INSET).min(size / 2);
            let width = size.saturating_sub(inset * 2) as f32;
            self.fill_rounded_rectangle(
                layers,
                1,
                euclid::rect((local_x + inset) as f32, (top + inset) as f32, width, width),
                chrome.text.mul_alpha(if pressed { 0.20 } else { 0.12 }),
                TAB_CLOSE_HOVER_RADIUS,
            )?;
        }
        self.ui_items.push(UIItem {
            x: hit_x,
            y: top,
            width: size,
            height: size,
            item_type: UIItemType::PaneNav {
                pane_id: pos.pane.pane_id(),
                pane_index: pos.index,
                action: PaneNavAction::Close(target),
            },
        });
        let pad = size.saturating_sub(icon_size) / 2;
        self.paint_pane_nav_icon(
            layers,
            SvgIcon::X,
            local_x + pad,
            top + pad,
            icon_size,
            if hovered {
                chrome.text
            } else {
                chrome.secondary_text
            },
        )
    }

    /// The tabs `pos`'s nav bar shows: those of its stack, or, for a closed
    /// pane on its way out, what it showed. One that shows none is noted for
    /// a frame, in case it closes (see `render::split_slide`).
    fn pane_nav_tabs(&mut self, pos: &PositionedPane) -> Vec<PaneStackTab> {
        let closed = self
            .closed_pane_nav
            .as_ref()
            .filter(|nav| nav.pane(pos.pane.pane_id()).is_some());
        let tabs = match closed {
            // Out of its stack by now: it showed itself alone, if anything.
            Some(nav) if nav.tab => vec![PaneStackTab {
                pane_id: nav.pane.pane_id(),
                title: nav.pane.title_without_waiting(),
                is_active: true,
            }],
            Some(_) => vec![],
            None => Mux::get().pane_stack_tabs(pos.pane.pane_id()),
        };
        if tabs.is_empty() {
            self.split_slides.bare_nav(pos.pane.pane_id());
        }
        tabs
    }

    /// Whether `pos`'s bar has the zoom button: zoomed, to come back out, or
    /// beside another pane. One alone in its tab fills it already, and the
    /// button did nothing there. A closed pane on its way out had another.
    fn pane_bar_shows_zoom(&self, pos: &PositionedPane) -> bool {
        let pane_id = pos.pane.pane_id();
        if pos.is_zoomed
            || self
                .closed_pane_nav
                .as_ref()
                .is_some_and(|nav| nav.pane(pane_id).is_some())
        {
            return true;
        }
        Mux::get()
            .get_active_tab_for_window(self.mux_window_id)
            .is_some_and(|tab| tab.pane_split_direction_by_index(pos.index).is_some())
    }

    pub(crate) fn can_collapse_pane_stack(&self, pos: &PositionedPane) -> bool {
        if let Some(nav) = self
            .closed_pane_nav
            .as_ref()
            .filter(|nav| nav.pane(pos.pane.pane_id()).is_some())
        {
            return nav.collapsible;
        }
        let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) else {
            return false;
        };

        if tab.pane_split_direction_by_index(pos.index) != Some(SplitDirection::Vertical) {
            return false;
        }

        let panes = tab.iter_panes_ignoring_zoom();
        if panes.iter().any(|pane| {
            self.collapsed_pane_layouts
                .contains_key(&pane.pane_stack_id)
        }) {
            return false;
        }

        panes
            .into_iter()
            .any(|pane| pane.pane_stack_id != pos.pane_stack_id)
    }

    fn paint_pane_nav_bar(
        &mut self,
        pos: &PositionedPane,
        layers: &mut TripleLayerQuadAllocator,
        _palette: &ColorPalette,
    ) -> anyhow::Result<usize> {
        if let Some(layout) = self.collapsed_pane_layouts.get(&pos.pane_stack_id).copied() {
            return self.paint_collapsed_pane_nav_bar(pos, layers, layout);
        }

        let nav_height = self.pane_nav_bar_height_for_pane(pos);
        if nav_height == 0 {
            return Ok(0);
        }

        let (_, pane_y) = self.pane_content_origin(pos)?;
        let pane_y = pane_y - self.pane_nav_lift(pos);
        if pos.width == 0 {
            return Ok(0);
        }
        let (pane_x, pane_width) = self.pane_chrome_span(pos)?;

        let chrome = self.chrome();
        // Between the tab strip and the terminal, so it belongs to the
        // terminal's header rather than to the sidebar -- same reasoning as
        // the tab strip itself. `header_bg` is the chrome's own colour in a
        // dark interface, so nothing moves there.
        // Over nothing see-through: the pane's ground stops below it.
        let background = self.tab_bar_surface(chrome.header_bg);
        let foreground = chrome.text;
        let muted_fg = chrome.secondary_text;
        let tab_fg = if pos.is_active { foreground } else { muted_fg };

        self.filled_rectangle(
            layers,
            0,
            euclid::rect(pane_x, pane_y, pane_width, nav_height as f32),
            background,
        )
        .context("pane nav background")?;

        self.ui_items.push(UIItem {
            x: pane_x.max(0.0) as usize,
            y: pane_y.max(0.0) as usize,
            width: pane_width.max(0.0) as usize,
            height: nav_height,
            item_type: UIItemType::PaneNav {
                pane_id: pos.pane.pane_id(),
                pane_index: pos.index,
                action: PaneNavAction::Background,
            },
        });

        let (icon_size, action_icon_size, button_size) = self.pane_nav_button_metrics(nav_height);
        // Centred, like the collapsed strip and the window tab row above. It
        // used to carry a 4px downward nudge, which left 12px of air over the
        // capsule and 4 under it — the row read as sagging.
        let button_y = pane_y as usize + nav_height.saturating_sub(button_size) / 2;
        let mut button_x = (pane_x + pane_width) as usize;
        // Standing in for a window tab row that is away, the bars along the
        // top take what it held: the window's buttons end the top-right one,
        // the sidebar's toggle starts the top-left one. They slide in from
        // the bar's ends and fade up as the row goes, and back out as it
        // comes, which carries its own; only all the way in do they work.
        // The right sidebar's toggle on its own goes up into the row instead
        // (see `pane_bar_toggle_travels`).
        let mut window_items = Vec::new();
        let window_chrome = self.pane_bar_window_chrome(pos);
        let room = self.pane_bar_window_chrome_room(pos, button_size);
        // Clip only the end actions as they emerge. The pane, its text
        // and the left end of its tab strip keep their normal origin.
        let pane_right = pane_x + pane_width;
        let mut bar_right = pane_right;
        let mut dock_offset = 0;
        let mut over_panel = None;
        if let Some(dock) = self
            .right_dock()
            .filter(|_| pane_right >= self.terminal_viewport_right() - 1.)
        {
            let width = self.right_sidebar_docked_width();
            let laid_out = !self.right_sidebar_collapsed;
            let actions = self.pane_nav_actions_width(pos, button_size) + room;
            let title_bar =
                !cfg!(target_os = "macos") && window_chrome.any() && self.pane_bars_stand_in();
            if title_bar {
                // This bar is the title bar. Its actions start over the
                // full reveal, just before the fixed window buttons.
                dock_offset = self.right_dock_tab_offset(button_size);
                if laid_out {
                    bar_right += width as f32;
                }
            } else {
                dock_offset = dock.action_offset(width, laid_out, actions);
                bar_right += dock.action_offset(width, laid_out, 0) as f32;
            }
            // A double click on a gap between moving buttons must not
            // reach the header's new-tab or window-zoom action.
            if dock_offset != 0 {
                let start =
                    (pane_right.min(pane_right + dock_offset as f32) - actions as f32).max(pane_x);
                let end = (pane_right + dock_offset as f32).min(bar_right);
                let shield = UIItem {
                    x: start as usize,
                    y: pane_y as usize,
                    width: (end - start).max(0.) as usize,
                    height: nav_height,
                    item_type: UIItemType::WindowTabsTravelling,
                };
                if title_bar {
                    over_panel = Some(shield);
                } else {
                    self.ui_items.push(shield);
                }
            }
        }
        let bar_clip = QuadClipRect::from_top_left_pixels(
            pane_x,
            pane_y,
            bar_right.max(pane_x),
            pane_y + nav_height as f32,
            &self.dimensions,
        );
        let mut deferred = None;
        if window_chrome.any() {
            let mut held = HeapQuadAllocator::default();
            let mut held_layers = TripleLayerQuadAllocator::Heap(&mut held);
            let (left, toggle_x) = self.paint_pane_bar_window_chrome(
                &mut held_layers,
                &mut window_items,
                window_chrome,
                button_x,
                pane_y as usize,
                nav_height,
                button_size,
                icon_size,
            )?;
            drop(held_layers);
            if self.pane_bar_toggle_travels(window_chrome) {
                self.window_tab_reveal.note_toggle_in_bar(ToggleSlot {
                    x: toggle_x as f32 + dock_offset as f32,
                    y: (pane_y as usize + nav_height.saturating_sub(button_size) / 2) as f32,
                    size: button_size as f32,
                    icon: icon_size as f32,
                });
            }
            let out = button_x.saturating_sub(left).saturating_sub(room) as f32;
            let drawn = super::split_slide::Drawn {
                shift: (out + dock_offset as f32, 0.),
                clip: euclid::rect(
                    pane_x,
                    pane_y,
                    (bar_right - pane_x).max(0.),
                    nav_height as f32,
                ),
            };
            if let Some(shield) = over_panel {
                let toggle = window_items
                    .drain(..)
                    .find_map(|item| super::paint::sliding_toggle_hit(&item, drawn));
                deferred = Some(Box::new(DockingActions {
                    quads: held,
                    offset: drawn.shift.0,
                    clip: bar_clip,
                    shield,
                    toggle,
                }));
            } else {
                // On macOS the toggle can return to the pane before a
                // reversed dock finishes. Its hit area follows the paint.
                if dock_offset != 0 {
                    window_items.retain_mut(|item| {
                        if !matches!(item.item_type, UIItemType::RightSidebarToggle) {
                            return true;
                        }
                        if let Some(hit) = super::paint::sliding_toggle_hit(item, drawn) {
                            *item = hit;
                            true
                        } else {
                            false
                        }
                    });
                }
                held.apply_to_clipped_at(
                    layers,
                    drawn.shift.0,
                    0.0,
                    bar_clip,
                    self.pane_bars_stand_in_share(),
                )
                .context("pane bar window buttons")?;
            }
            if self.pane_bars_stand_in() {
                self.window_tab_reveal.note_window_chrome(
                    left.saturating_add_signed(dock_offset),
                    pane_y as usize + nav_height,
                );
            }
        }
        button_x = button_x.saturating_sub(room);
        let toggle_share = self.pane_bar_sidebar_toggle_share(pos);
        if toggle_share > 0.0 {
            let toggle_x =
                pane_x as usize + self.window_tab_leading_action_start_pixels().ceil() as usize;
            let mut held = HeapQuadAllocator::default();
            let mut held_layers = TripleLayerQuadAllocator::Heap(&mut held);
            self.paint_window_sidebar_toggle_button(
                &mut held_layers,
                &mut window_items,
                toggle_x,
                button_y,
                button_size,
                self.window_tab_sidebar_toggle_icon_size(),
                foreground,
                muted_fg,
            )?;
            drop(held_layers);
            // Out past the bar's start, just clear of its tabs on their way.
            let out = ((toggle_x + button_size) as f32 - pane_x) * (1.0 - toggle_share);
            held.apply_to_clipped_at(layers, -out, 0.0, bar_clip, toggle_share)
                .context("pane bar sidebar toggle")?;
            if toggle_share >= 1.0 {
                self.window_tab_reveal
                    .note_sidebar_toggle(toggle_x + button_size, pane_y as usize + nav_height);
            }
        }
        if self.pane_bars_stand_in() {
            self.ui_items.extend(window_items);
        }
        let limit = button_x
            .saturating_sub(self.pane_nav_actions_width(pos, button_size))
            .saturating_add_signed(dock_offset.min(0));
        let strip = self.pane_tab_strip(pos, pane_x, limit);
        let paint_actions = |this: &mut Self, layers: &mut TripleLayerQuadAllocator| {
            this.paint_pane_nav_actions(
                layers,
                pos,
                pane_x,
                button_x,
                button_y,
                button_size,
                action_icon_size,
                strip.after_tabs,
            )
        };
        if dock_offset == 0 {
            paint_actions(self, layers)?;
        } else {
            let mut moving = HeapQuadAllocator::default();
            let quads = deferred
                .as_mut()
                .map_or(&mut moving, |group| &mut group.quads);
            let first_action = self.ui_items.len();
            paint_actions(self, &mut TripleLayerQuadAllocator::Heap(quads))?;
            self.ui_items.truncate(first_action);
            if deferred.is_some() {
                self.docking_actions = deferred;
            } else {
                moving.apply_to_clipped_at(layers, dock_offset as f32, 0., bar_clip, 1.)?;
            }
        }

        let tabs = self.pane_nav_tabs(pos);
        let tab_start = strip.start;
        let tab_gap = self.ui_px(PANE_NAV_TAB_GAP);
        let viewport_width = strip.width;
        let max_tab_right = tab_start.saturating_add(viewport_width);
        let tab_width = self
            .adaptive_tab_width(tabs.len(), viewport_width as f32, tab_gap as f32)
            .ceil() as usize;
        let tab_step = tab_width + tab_gap;
        let total_tab_width = tabs
            .len()
            .saturating_mul(tab_width)
            .saturating_add(tabs.len().saturating_sub(1).saturating_mul(tab_gap));
        let max_scroll = total_tab_width.saturating_sub(viewport_width) as f32;
        let (scroll_offset, marker) = self.pane_tab_layout(
            pos.pane_stack_id,
            &tabs,
            tab_width,
            tab_step,
            viewport_width,
            max_scroll,
        );
        let suppress_hover = self
            .current_mouse_event
            .as_ref()
            .is_some_and(|event| matches!(event.kind, WMEK::VertWheel(_) | WMEK::HorzWheel(_)))
            || self.tab_wheel_scroll_active();
        let tab_height = button_size;
        let tab_y = button_y;
        // Where along the bar the first tab stands, scrolled: a pane carried
        // into another stack goes on from where its tabs stood here.
        let lead = tab_start as f32 - scroll_offset - pane_x;
        self.split_slides
            .nav(pos.pane.pane_id(), lead, tabs.iter().map(|tab| tab.pane_id));
        // One carried goes from the tabs it showed to its new stack's on its
        // way there (see `render::split_slide`).
        let morph = self
            .nav_morph
            .as_ref()
            .filter(|morph| morph.pane_id == pos.pane.pane_id());
        let places = match morph {
            Some(morph) => {
                let from_width = self
                    .adaptive_tab_width(morph.from.len(), viewport_width as f32, tab_gap as f32)
                    .ceil() as usize;
                let to: Vec<PaneId> = tabs.iter().map(|tab| tab.pane_id).collect();
                morph.places(&to, (from_width + tab_gap) as f32, tab_step as f32, lead)
            }
            None => tabs
                .iter()
                .enumerate()
                .map(|(idx, tab)| TabPlace {
                    pane_id: tab.pane_id,
                    x: lead + idx.saturating_mul(tab_step) as f32,
                    opacity: 1.0,
                    kept: true,
                })
                .collect(),
        };
        // Where the tabs drawn whole stand while one is carried: one fading
        // in or out is cut short of them, its title in the layer over their
        // capsules.
        let whole: Vec<f32> = match morph {
            Some(_) => places
                .iter()
                .filter(|place| place.kept && place.opacity >= 1.0)
                .map(|place| pane_x + place.x)
                .collect(),
            None => vec![],
        };
        if strip.after_tabs {
            let extent = if morph.is_some() {
                strip.moving_tabs_width(pane_x, &places, tab_width)
            } else {
                total_tab_width
            };
            self.paint_pane_nav_icon_button(
                layers,
                SvgIcon::Plus,
                strip.plus_x(extent, self.ui_px(PANE_NAV_INSET)),
                button_y,
                button_size,
                action_icon_size,
                muted_fg,
                foreground,
                pos,
                PaneNavAction::NewTab,
            )?;
        }
        // The tabs are recorded, so that where the strip runs on past its
        // viewport it can fade out in their own alpha: over a see-through
        // bar a fade of its ground would show as a band.
        let into = &mut *layers;
        let mut row = std::mem::take(&mut self.tab_row_scratch);
        row.recycle();
        let row_start = row.mark();
        let layers = &mut TripleLayerQuadAllocator::Heap(&mut row);
        let marker = marker.map(|mut marker| {
            marker.left += tab_start as f32;
            marker
        });
        if let Some(marker) = marker {
            self.paint_moving_tab(
                layers,
                marker,
                tab_y,
                tab_height,
                self.ui_f32(PANE_NAV_TAB_RADIUS),
            )?;
        }
        for place in places {
            if tab_width <= icon_size + self.ui_px(PANE_NAV_ICON_GAP) + button_size
                || viewport_width == 0
            {
                break;
            }
            // One left behind is no longer in the stack, and fades out.
            let left_behind;
            let tab = match tabs.iter().find(|tab| tab.pane_id == place.pane_id) {
                Some(tab) => tab,
                None => match Mux::get().get_pane(place.pane_id) {
                    Some(pane) => {
                        left_behind = PaneStackTab {
                            pane_id: place.pane_id,
                            title: pane.title_without_waiting(),
                            is_active: false,
                        };
                        &left_behind
                    }
                    None => continue,
                },
            };

            let tab_left = pane_x + place.x;
            let tab_right = tab_left + tab_width as f32;
            // A tab pressed half out of the strip was hit where the strip
            // stops; what the drag carries is all of it.
            let carried = match self
                .pane_tab_drag
                .as_mut()
                .filter(|drag| drag.pane_id == tab.pane_id)
            {
                Some(drag) => {
                    drag.grip.width = tab_width;
                    drag.active
                }
                None => false,
            } || self
                .pane_tab_landing
                .as_ref()
                .is_some_and(|landing| landing.what == tab.pane_id);
            if tab_right <= tab_start as f32 || tab_left >= max_tab_right as f32 {
                continue;
            }

            let visible_left = tab_left.max(tab_start as f32);
            let visible_right = tab_right.min(max_tab_right as f32);
            let visible_width = (visible_right - visible_left).max(0.0);
            if visible_width <= 1.0 {
                continue;
            }
            // Drawn within the strip, a shadow and all; one fading, only
            // where the tabs drawn whole leave it.
            let (mut shown_left, mut shown_right) = (tab_start as f32, max_tab_right as f32);
            if place.opacity < 1.0 || !place.kept {
                (shown_left, shown_right) = (visible_left, visible_right);
                for other in &whole {
                    let other_right = other + tab_width as f32;
                    if other_right <= shown_left || *other >= shown_right {
                        continue;
                    }
                    if other - shown_left >= shown_right - other_right {
                        shown_right = shown_right.min(*other);
                    } else {
                        shown_left = shown_left.max(other_right);
                    }
                }
                if shown_right - shown_left <= 1.0 {
                    continue;
                }
            }

            let selected_tab = tab.is_active;
            let is_renaming_tab = self.is_renaming_pane_nav_tab(tab.pane_id);
            let this_tab_fg = if selected_tab { tab_fg } else { muted_fg };
            let hover_x = visible_left.max(0.0) as usize;
            let hover_width = visible_width.max(0.0) as usize;
            let is_hovered = place.kept
                && !suppress_hover
                && self.is_pointer_over_ui_rect(hover_x, tab_y, hover_width, tab_height);
            let tab_surface_color = if selected_tab {
                chrome.active_tab_surface()
            } else if is_hovered && !is_renaming_tab {
                chrome.hover_fill(chrome.control_hover_bg)
            } else {
                foreground.mul_alpha(0.025)
            };
            let tab_border_color = if selected_tab {
                chrome.control_border
            } else {
                LinearRgba::TRANSPARENT
            };
            if place.kept {
                self.ui_items.push(UIItem {
                    x: visible_left.max(0.0) as usize,
                    y: tab_y,
                    width: visible_width.max(0.0) as usize,
                    height: tab_height,
                    item_type: UIItemType::PaneNav {
                        pane_id: pos.pane.pane_id(),
                        pane_index: pos.index,
                        action: PaneNavAction::Activate(tab.pane_id),
                    },
                });
            }
            // A tab a drag has is painted where the pointer is, then on its
            // way into place, so it is not left here as well. Its place in
            // the strip stays.
            if carried {
                continue;
            }

            // Reborrow: the surrounding loop cannot move the caller's `&mut`.
            let out_layers = &mut *layers;
            // Content rides in a heap and is replayed clipped to the strip's
            // viewport, recorded in the tab's own space -- left edge at 0 --
            // and shifted onto the strip on replay. See `paint_window_tab`.
            let mut content = HeapQuadAllocator::default();
            let mut content_layers = TripleLayerQuadAllocator::Heap(&mut content);
            let layers = &mut content_layers;

            if !marker.is_some_and(|m| selected_tab || m.covers(tab_left, tab_width)) {
                self.paint_tab_capsule(
                    layers,
                    1,
                    tab_y,
                    tab_width,
                    tab_height,
                    self.ui_f32(PANE_NAV_TAB_RADIUS),
                    tab_surface_color,
                    tab_border_color,
                    selected_tab,
                )
                .context("pane nav tab surface")?;
            }

            let raw_title = self.pane_nav_tab_title(tab.pane_id, &tab.title);
            let (title, status) =
                if let Some(title) = split_leading_legacy_progress_marker(&raw_title) {
                    (
                        if title.is_empty() { "Terminal" } else { title },
                        Some(UiStatusKind::Running),
                    )
                } else {
                    (raw_title.as_str(), None)
                };
            let icon_right = self.paint_pane_tab_icon(
                layers,
                tab.pane_id,
                tab_y,
                tab_height,
                icon_size,
                status.is_some(),
                this_tab_fg,
                tab_surface_color,
                selected_tab && self.focused.is_some(),
            )?;

            let close_slot_reserved = !is_renaming_tab;
            let close_x = self.tab_close_button_x(tab_width, button_size, icon_size);
            if place.kept && close_slot_reserved && (selected_tab || is_hovered) {
                if let Some(hit_x) =
                    tab_close_hit(tab_left, visible_left, visible_right, close_x, button_size)
                {
                    self.paint_pane_close(
                        layers,
                        pos,
                        tab.pane_id,
                        close_x,
                        hit_x,
                        tab_y,
                        button_size,
                        icon_size,
                    )?;
                }
            }

            let ui_font = self
                .fonts
                .title_font_with_size(crate::native_settings::pane_header_font_size(
                    &crate::native_settings::load_shared(),
                ))
                .context("pane nav title font")?;
            let ui_metrics = RenderMetrics::with_font_metrics(&ui_font.metrics());
            let text_x = icon_right + self.ui_px(PANE_NAV_ICON_GAP);
            let text_right = if close_slot_reserved {
                close_x
            } else {
                tab_width.saturating_sub(self.ui_px(TAB_CONTENT_INSET))
            };
            let text_width = text_right.saturating_sub(text_x + self.ui_px(PANE_NAV_ICON_GAP));
            let text_y =
                tab_y + ((tab_height.saturating_sub(ui_metrics.cell_size.height as usize)) / 2);
            if text_width > 0 {
                let text_fg = if is_renaming_tab {
                    self.fill_rounded_rectangle(
                        layers,
                        1,
                        euclid::rect(
                            text_x.saturating_sub(3) as f32,
                            text_y as f32,
                            text_width.saturating_add(6) as f32,
                            ui_metrics.cell_size.height as f32,
                        ),
                        chrome.selected_bg,
                        4.0,
                    )
                    .context("pane nav rename selection")?;
                    chrome.selected_text
                } else {
                    this_tab_fg
                };
                self.paint_pane_nav_text(
                    layers, &ui_font, ui_metrics, title, text_x, text_y, text_width, text_fg,
                )?;
            }
            // A title the tab cut shows whole in the tab's hover card.
            if !is_renaming_tab
                && self.pane_nav_title_is_cut(&ui_font, &ui_metrics, title, text_width)?
            {
                self.pane_tab_cut_titles.push((
                    UIItemType::PaneNav {
                        pane_id: pos.pane.pane_id(),
                        pane_index: pos.index,
                        action: PaneNavAction::Activate(tab.pane_id),
                    },
                    title.to_string(),
                ));
            }

            drop(content_layers);
            content
                .apply_to_clipped_at(
                    out_layers,
                    tab_left,
                    0.0,
                    QuadClipRect::from_top_left_pixels(
                        shown_left,
                        tab_y as f32,
                        shown_right,
                        (tab_y + tab_height) as f32,
                        &self.dimensions,
                    ),
                    place.opacity,
                )
                .context("pane nav tab content")?;
        }

        // Dissolve the strip into the bar wherever it runs on past its
        // viewport, so a clipped tab reads as continuing rather than as one
        // sliced in half.
        self.apply_tab_row(
            row,
            &row_start,
            into,
            tab_start,
            max_tab_right,
            scroll_offset > 0.5,
            scroll_offset < max_scroll - 0.5,
        )?;

        Ok(nav_height)
    }

    fn paint_pane_nav_actions(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        pane_x: f32,
        mut button_x: usize,
        button_y: usize,
        button_size: usize,
        action_icon_size: usize,
        plus_after_tabs: bool,
    ) -> anyhow::Result<()> {
        let chrome = self.chrome();
        let foreground = chrome.text;
        let muted_fg = chrome.secondary_text;
        let mut actions = vec![
            (SvgIcon::Plus, PaneNavAction::NewTab),
            (SvgIcon::SplitVertical, PaneNavAction::SplitDown),
            (SvgIcon::SplitHorizontal, PaneNavAction::SplitRight),
        ];
        if self.can_collapse_pane_stack(pos) {
            actions.push((SvgIcon::Shrink, PaneNavAction::ToggleCollapse));
        }
        if self.pane_bar_shows_zoom(pos) {
            actions.push((
                if pos.is_zoomed {
                    SvgIcon::Minimize2
                } else {
                    SvgIcon::Maximize2
                },
                PaneNavAction::ToggleZoom,
            ));
        }
        // A shared pane's button wears the accent while the share lasts,
        // and a dot while someone asks to type; a pane watching another
        // account's share has its pill in the button's place.
        let share_state = self.pane_share_state(&pos.pane);
        let watch_pill = self.share_pill(pos.pane.pane_id());
        if self.pane_can_share(&pos.pane) || watch_pill.is_some() {
            actions.push((SvgIcon::Share, PaneNavAction::Share));
        }
        let accent = chrome.accent;
        for (icon, action) in actions {
            if plus_after_tabs && action == PaneNavAction::NewTab {
                continue;
            }
            if action == PaneNavAction::Share {
                if let Some(pill) = &watch_pill {
                    let width = self
                        .pane_share_pill_width(pos, button_size)
                        .unwrap_or(button_size);
                    button_x = button_x.saturating_sub(width + self.ui_px(PANE_NAV_BUTTON_GAP));
                    if (button_x as f32) < pane_x {
                        break;
                    }
                    self.paint_pane_share_pill(
                        layers,
                        pill,
                        button_x,
                        button_y,
                        width,
                        button_size,
                        action_icon_size,
                        pos,
                        foreground,
                    )?;
                    continue;
                }
            }
            let (color, hover_color) = if share_state.is_some() && action == PaneNavAction::Share {
                (accent, accent)
            } else {
                (muted_fg, foreground)
            };
            button_x = button_x.saturating_sub(button_size + self.ui_px(PANE_NAV_BUTTON_GAP));
            // Stop once a button would spill past the pane's left edge (happens
            // when the pane is too narrow to hold all the action buttons).
            if (button_x as f32) < pane_x {
                break;
            }
            self.paint_pane_nav_icon_button(
                layers,
                icon,
                button_x,
                button_y,
                button_size,
                action_icon_size,
                color,
                hover_color,
                pos,
                action,
            )?;
            if share_state == Some(true) && action == PaneNavAction::Share {
                let dot = self.ui_px(SHARE_ASKING_DOT);
                self.fill_rounded_rectangle(
                    layers,
                    2,
                    euclid::rect(
                        (button_x + button_size).saturating_sub(dot + self.ui_px(4)) as f32,
                        (button_y + self.ui_px(4)) as f32,
                        dot as f32,
                        dot as f32,
                    ),
                    AGENT_BLOCKED_COLOR,
                    dot as f32 / 2.0,
                )
                .context("pane share asking dot")?;
            }
        }
        Ok(())
    }

    fn paint_pane_nav_icon_button(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        icon: SvgIcon,
        x: usize,
        y: usize,
        button_size: usize,
        icon_size: usize,
        color: LinearRgba,
        hover_color: LinearRgba,
        pos: &PositionedPane,
        action: PaneNavAction,
    ) -> anyhow::Result<()> {
        self.ui_items.push(UIItem {
            x,
            y,
            width: button_size,
            height: button_size,
            item_type: UIItemType::PaneNav {
                pane_id: pos.pane.pane_id(),
                pane_index: pos.index,
                action,
            },
        });

        let hovered = self.is_pointer_over_ui_rect(x, y, button_size, button_size);
        let pressed = hovered && self.is_pointer_pressing_ui_rect(x, y, button_size, button_size);
        let press_inset = if pressed { 1 } else { 0 };
        let visual_size = button_size.saturating_sub(press_inset * 2);
        if hovered {
            let chrome = self.chrome();
            let fill = if pressed {
                chrome.control_pressed_bg
            } else {
                chrome.control_hover_bg
            };
            let border_alpha = if pressed { 0.52 } else { 0.38 };
            self.fill_rounded_rectangle_with_border(
                layers,
                1,
                euclid::rect(
                    (x + press_inset) as f32,
                    (y + press_inset) as f32,
                    visual_size as f32,
                    visual_size as f32,
                ),
                fill,
                color.mul_alpha(border_alpha),
                PANE_NAV_ACTION_BUTTON_RADIUS,
                ICON_BUTTON_BORDER_WIDTH,
            )
            .context("pane nav button hover")?;
        }

        let icon_size = if pressed {
            icon_size.saturating_sub(1).max(1)
        } else {
            icon_size
        };
        self.paint_pane_nav_icon(
            layers,
            icon,
            x + press_inset + ((visual_size.saturating_sub(icon_size)) / 2),
            y + press_inset + ((visual_size.saturating_sub(icon_size)) / 2),
            icon_size,
            if hovered { hover_color } else { color },
        )
    }

    /// The tab a drag carries, laid out as the strip lays it out and
    /// selected, as pressing it left it. Its close button stays behind:
    /// nothing on it can be pressed while it is carried. Let go of, it goes
    /// on to its place, taking on the width it finds there.
    pub(crate) fn paint_pane_tab_ghost(&mut self, now: Instant) -> anyhow::Result<()> {
        let window = (self.dimensions.pixel_width, self.dimensions.pixel_height);
        let drag = self.pane_tab_drag.as_ref().filter(|drag| drag.active);
        let (pane_id, raw_title, origin, grip) = if let Some(state) = drag {
            let origin = state.grip.origin(state.current, window);
            (state.pane_id, state.title.clone(), origin, state.grip)
        } else if let Some(landing) = self.pane_tab_landing.clone() {
            let rest = self.ui_items.iter().find(|item| {
                matches!(
                    &item.item_type,
                    UIItemType::PaneNav { action: PaneNavAction::Activate(id), .. }
                        if *id == landing.what
                )
            });
            let Some(rest) = rest else {
                self.pane_tab_landing = None;
                return Ok(());
            };
            let origin = landing.place((rest.x as f32, rest.y as f32), now);
            let landed = landing.progress(now);
            let from = landing.grip.width as f32;
            let width = (from + (rest.width as f32 - from) * landed).round() as usize;
            // Its last frame here is the tab's first frame back, or there
            // would be one with neither.
            if landed >= 1.0 {
                self.pane_tab_landing = None;
            }
            self.update_next_frame_time(Some(now + std::time::Duration::from_millis(16)));
            let grip = crate::termwindow::DragGrip {
                width,
                ..landing.grip
            };
            (landing.what, landing.title, origin, grip)
        } else {
            return Ok(());
        };
        let (width, height) = (grip.width, grip.height);
        let (title, running) = match split_leading_legacy_progress_marker(&raw_title) {
            Some("") => ("Terminal", true),
            Some(title) => (title, true),
            None => (raw_title.as_str(), false),
        };
        let chrome = self.chrome();
        // Filled as the active tab's glass is; `over` mixes in linear light.
        let ground = self.tab_bar_surface(chrome.header_bg);
        let surface = crate::termwindow::render::paint::drag_ghost_surface(
            if self.main_window_glass {
                crate::termwindow::ui::glass::GlassEdge::over(chrome.header_bg).fill(
                    chrome.active_tab_surface(),
                    ground,
                    true,
                )
            } else {
                chrome.active_tab_surface()
            },
            ground,
        );
        let ui_font = self
            .fonts
            .title_font_with_size(crate::native_settings::pane_header_font_size(
                &crate::native_settings::load_shared(),
            ))
            .context("pane tab ghost font")?;
        let ui_metrics = RenderMetrics::with_font_metrics(&ui_font.metrics());

        let mut content = HeapQuadAllocator::default();
        let mut layers = TripleLayerQuadAllocator::Heap(&mut content);
        let icon_size = self.ui_px(TAB_ICON_SIZE).min(height);
        let icon_right = self.paint_pane_tab_icon(
            &mut layers,
            pane_id,
            0,
            height,
            icon_size,
            running,
            chrome.text,
            surface,
            self.focused.is_some(),
        )?;
        let text_x = icon_right + self.ui_px(PANE_NAV_ICON_GAP);
        let text_right = self.tab_close_button_x(width, height, icon_size);
        self.paint_pane_nav_text(
            &mut layers,
            &ui_font,
            ui_metrics,
            title,
            text_x,
            height.saturating_sub(ui_metrics.cell_size.height as usize) / 2,
            text_right.saturating_sub(text_x + self.ui_px(PANE_NAV_ICON_GAP)),
            chrome.text,
        )?;
        drop(layers);

        self.paint_drag_ghost(
            &content,
            origin,
            grip,
            surface,
            chrome.control_border,
            1.0,
            self.ui_f32(PANE_NAV_TAB_RADIUS),
        )
    }

    fn paint_pane_nav_text(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        font: &Rc<LoadedFont>,
        metrics: RenderMetrics,
        text: &str,
        x: usize,
        y: usize,
        width: usize,
        foreground: LinearRgba,
    ) -> anyhow::Result<()> {
        if width == 0 {
            return Ok(());
        }

        let cell_width = (metrics.cell_size.width as usize).max(1);
        if width < cell_width {
            return Ok(());
        }

        self.paint_fading_title(layers, font, &metrics, text, x, y, width, foreground)
    }

    /// Whether `title` runs past `width`, the room `paint_pane_nav_text` is
    /// given for it, as that draws it: nothing in less than a cell, and a
    /// fade where the text runs over. Then the tab's hover card shows it.
    fn pane_nav_title_is_cut(
        &self,
        font: &Rc<LoadedFont>,
        metrics: &RenderMetrics,
        title: &str,
        width: usize,
    ) -> anyhow::Result<bool> {
        if title.trim().is_empty() {
            return Ok(false);
        }
        Ok(width < (metrics.cell_size.width as usize).max(1)
            || self.cached_ui_text_advance(font, metrics, title)? > width as f32)
    }

    /// The icon heading a pane tab: the card dressing what the pane runs,
    /// a circle concentric with the pill's rounded left end whose glyph gives
    /// way to the spinner while the pane works. With tab icons turned off
    /// (or no pane to ask) the plain terminal mark, or the spinner, as ever.
    /// Returns where the icon ends, for the title to follow.
    #[allow(clippy::too_many_arguments)]
    fn paint_pane_tab_icon(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        pane_id: PaneId,
        tab_y: usize,
        tab_height: usize,
        icon_size: usize,
        running: bool,
        color: LinearRgba,
        surface: LinearRgba,
        watched: bool,
    ) -> anyhow::Result<usize> {
        let pane = Mux::get().get_pane(pane_id).or_else(|| {
            self.closed_pane_nav
                .as_ref()
                .and_then(|nav| nav.pane(pane_id).cloned())
        });
        // What an agent in the pane is up to: a working one spins the icon,
        // and one waiting on you, stopped on an error, or done with a result
        // nobody has seen yet gets a dot on the icon's shoulder.
        // The summary, not the status: this runs for every tab every frame,
        // and the status carries the report's text.
        let agent = pane
            .as_ref()
            .and_then(|pane| pane.agent_status_summary())
            .filter(|status| !status.ended && status.evidence != AgentEvidence::Fallback);
        let running = running
            || agent
                .as_ref()
                .is_some_and(|status| status.state == AgentState::Working);
        let badge = agent
            .as_ref()
            .and_then(|status| match status.state {
                AgentState::Blocked => Some(AGENT_BLOCKED_COLOR),
                AgentState::Error => Some(self.chrome().danger),
                // A result is unseen only while nobody is looking at it.
                AgentState::Idle
                    if !watched && status.report_state == Some(ProgramReportState::Done) =>
                {
                    Some(AGENT_DONE_COLOR)
                }
                _ => None,
            })
            .map(|dot| (dot, surface));
        // A plugin's page: its own icon, in the circle a terminal's has.
        if let Some(page) = pane.as_ref().and_then(|pane| pane.page()) {
            return self.paint_tab_page_icon(
                layers,
                SvgIcon::for_panel(&page.icon),
                tab_y,
                tab_height,
            );
        }
        let icon = pane
            .as_ref()
            .map(|pane| crate::tab_icons::resolve(pane.as_ref()));
        let Some(icon) = icon else {
            let x = self.ui_px(TAB_CONTENT_INSET);
            let y = tab_y + (tab_height.saturating_sub(icon_size)) / 2;
            if running {
                self.paint_status_icon(layers, 2, UiStatusKind::Running, x, y, icon_size, color)?;
            } else {
                self.paint_pane_nav_icon(layers, SvgIcon::SquareTerminal, x, y, icon_size, color)?;
            }
            if let Some(badge) = badge {
                self.paint_tab_icon_badge(layers, x, y, icon_size, badge)?;
            }
            return Ok(x + icon_size);
        };
        self.paint_tab_circle_icon(layers, &icon, tab_y, tab_height, running, badge)
    }

    /// The dot on a tab icon's top-right shoulder, in `badge.0`, set off
    /// from the icon by a ring of the tab's own surface, `badge.1`.
    fn paint_tab_icon_badge(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        icon_x: usize,
        icon_y: usize,
        icon_size: usize,
        badge: (LinearRgba, LinearRgba),
    ) -> anyhow::Result<()> {
        let dot = (icon_size as f32 * 0.38).round().max(4.0);
        let ring = (dot * 0.25).round().max(1.0);
        let x = icon_x as f32 + icon_size as f32 - dot * 0.8;
        let y = icon_y as f32 - dot * 0.2;
        self.fill_rounded_rectangle(
            layers,
            2,
            euclid::rect(x - ring, y - ring, dot + ring * 2.0, dot + ring * 2.0),
            badge.1,
            dot / 2.0 + ring,
        )
        .context("tab icon badge ring")?;
        self.fill_rounded_rectangle(
            layers,
            2,
            euclid::rect(x, y, dot, dot),
            badge.0,
            dot / 2.0,
        )
        .context("tab icon badge")
    }

    /// A tab icon's circle, concentric with the rounded left end of the pill
    /// at `tab_y` that is `tab_height` tall (drawn from x = 0), and the icon's
    /// glyph inside it -- or the spinner, while `running`. Returns where the
    /// circle ends. Shared by the pane tabs and the window tabs.
    pub(crate) fn paint_tab_circle_icon(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        icon: &crate::tab_icons::ResolvedIcon,
        tab_y: usize,
        tab_height: usize,
        running: bool,
        badge: Option<(LinearRgba, LinearRgba)>,
    ) -> anyhow::Result<usize> {
        let inset = self.ui_px(TAB_ICON_CIRCLE_INSET).min(tab_height / 4);
        let diameter = tab_height.saturating_sub(inset * 2).max(1);
        let x = inset;
        let y = tab_y + inset;
        let dark = self.chrome().is_dark();
        let gl_state = self.render_state.as_ref().unwrap();
        let ctx = DrawContext::new(gl_state, self.dimensions, &self.render_metrics);
        crate::tab_icons::draw_plate(
            &ctx,
            layers,
            1,
            x as f32,
            y as f32,
            diameter as f32,
            icon.circle,
            dark,
        )
        .context("tab icon circle")?;

        let glyph = ((diameter as f32 * TAB_ICON_GLYPH_RATIO).round() as usize).max(1);
        let glyph_x = x + (diameter - glyph.min(diameter)) / 2;
        let glyph_y = y + (diameter - glyph.min(diameter)) / 2;
        if running {
            self.paint_status_icon(
                layers,
                2,
                UiStatusKind::Running,
                glyph_x,
                glyph_y,
                glyph,
                icon.glyph_color.linear(),
            )?;
        } else {
            crate::tab_icons::draw_glyph(
                &ctx,
                layers,
                2,
                &icon.glyph,
                glyph_x as f32,
                glyph_y as f32,
                glyph as f32,
                icon.glyph_color.linear(),
            )?;
        }
        if let Some(badge) = badge {
            self.paint_tab_icon_badge(layers, x, y, diameter, badge)?;
        }
        Ok(x + diameter)
    }

    /// The icon heading the tab of a plugin's page: the one its plugin
    /// named, in the circle the terminal's card has, so that it sits among
    /// the terminals' as one of them. Returns where it ends.
    pub(crate) fn paint_tab_page_icon(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        icon: SvgIcon,
        tab_y: usize,
        tab_height: usize,
    ) -> anyhow::Result<usize> {
        let card = crate::tab_icons::resolve_window_tab();
        let inset = self.ui_px(TAB_ICON_CIRCLE_INSET).min(tab_height / 4);
        let diameter = tab_height.saturating_sub(inset * 2).max(1);
        let x = inset;
        let y = tab_y + inset;
        let gl_state = self.render_state.as_ref().unwrap();
        let ctx = DrawContext::new(gl_state, self.dimensions, &self.render_metrics);
        crate::tab_icons::draw_plate(
            &ctx,
            layers,
            1,
            x as f32,
            y as f32,
            diameter as f32,
            card.circle,
            self.chrome().is_dark(),
        )
        .context("page tab icon circle")?;
        let glyph = ((diameter as f32 * TAB_ICON_GLYPH_RATIO).round() as usize).max(1);
        let glyph_x = x + (diameter - glyph.min(diameter)) / 2;
        let glyph_y = y + (diameter - glyph.min(diameter)) / 2;
        self.paint_pane_nav_icon(
            layers,
            icon,
            glyph_x,
            glyph_y,
            glyph,
            card.glyph_color.linear(),
        )?;
        Ok(x + diameter)
    }

    fn paint_pane_nav_icon(
        &self,
        layers: &mut TripleLayerQuadAllocator,
        icon: SvgIcon,
        x: usize,
        y: usize,
        size: usize,
        color: LinearRgba,
    ) -> anyhow::Result<()> {
        let left_offset = self.dimensions.pixel_width as f32 / 2.0;
        let top_offset = self.dimensions.pixel_height as f32 / 2.0;
        let gl_state = self.render_state.as_ref().unwrap();
        let sprite = gl_state
            .glyph_cache
            .borrow_mut()
            .cached_svg_icon(icon, size)?
            .texture_coords();

        let mut quad = layers.allocate(2)?;
        quad.set_position(
            x as f32 - left_offset,
            y as f32 - top_offset,
            x as f32 + size as f32 - left_offset,
            y as f32 + size as f32 - top_offset,
        );
        quad.set_texture(sprite);
        quad.set_fg_color(color);
        quad.set_alt_color_and_mix_value(color, 0.0);
        quad.set_hsv(None);
        quad.set_grayscale();

        Ok(())
    }

    /// The thin, auto-hiding scrollbar over the right edge of a pane's
    /// content: a rounded thumb the height of the visible share of the
    /// scrollback, positioned by the pixel, shown while the view moves and
    /// fading out afterwards. Nothing is reserved for it in the layout.
    /// The hit area is wider than the thumb so a 5px line can be grabbed,
    /// and the pointer coming onto the wider strip along the pane's edge
    /// brings back a bar that has faded out.
    fn paint_overlay_scrollbar(
        &mut self,
        layers: &mut TripleLayerQuadAllocator,
        pos: &PositionedPane,
        current_viewport: Option<StableRowIndex>,
        viewport_frac: f32,
        content_left: f32,
        content_right: f32,
        content_top: f32,
        content_bottom: f32,
    ) -> anyhow::Result<()> {
        let pane_id = pos.pane.pane_id();
        let dims = pos.pane.get_dimensions();
        let tokens = crate::ui::UiTokens::for_dpi(self.dimensions.dpi);
        let track_top = content_top + tokens.scrollbar_margin_y;
        let track_height =
            (content_bottom - content_top - 2.0 * tokens.scrollbar_margin_y).max(0.0);
        // The strip is kept whether or not the bar is up, so the pointer
        // coming onto it can bring the bar back. Nothing to indicate while
        // the whole history fits on screen.
        // A pane narrower than the strip keeps it to its own width.
        let strip_x = (content_right
            - (crate::termwindow::OVERLAY_SCROLLBAR_STRIP
                * crate::ui::ui_scale_for_dpi(self.dimensions.dpi))
            .max(14.0))
        .max(content_left)
        .max(0.0);
        let strip = (dims.scrollback_rows > dims.viewport_rows
            && track_height >= tokens.scrollbar_min_thumb)
            .then(|| crate::termwindow::OverlayScrollStrip {
                x: strip_x,
                width: content_right - strip_x,
                top: track_top,
                height: track_height,
            });
        self.pane_state(pane_id).scrollbar_strip = strip;
        if strip.is_none() {
            return Ok(());
        }
        let now = Instant::now();
        let (opacity, next_frame) = self.overlay_scrollbar_opacity(pane_id, now);
        if let Some(due) = next_frame {
            self.update_next_frame_time(Some(due));
        }
        if opacity <= 0.0 {
            return Ok(());
        }

        let ui_palette = self.chrome();
        let thumb = ScrollHit::thumb_px(
            &*pos.pane,
            current_viewport,
            viewport_frac,
            track_height as usize,
            tokens.scrollbar_min_thumb as usize,
        );
        // Under the pointer the thumb grows leftwards from its resting
        // line, like the macOS overlay scroller, so it is easier to grab.
        let hovered = self.overlay_scrollbar_hovered(pane_id);
        let (expand, next_frame) = self.overlay_scrollbar_expand(pane_id, hovered, now);
        if let Some(due) = next_frame {
            self.update_next_frame_time(Some(due));
        }
        let expand = crate::ui::anim::Easing::Smooth.apply(expand);
        let thumb_width = tokens.scrollbar_width
            * (1.0 + crate::termwindow::OVERLAY_SCROLLBAR_HOVER_GROWTH * expand);
        let thumb_x = content_right - tokens.scrollbar_inset - thumb_width;
        let thumb_top = track_top + thumb.top as f32;

        // Hit areas: three thumbs wide, so the pointer need not land on the
        // line itself, but no wider: the columns under the rest of the strip
        // stay the terminal's. Pushed after the pane's own items, so they
        // win the reverse walk in resolve_ui_item. The track beside the
        // thumb pages the view, and takes no clicks at all while only the
        // pointer holds the bar up.
        let hit_right = content_right - tokens.scrollbar_inset;
        let hit_x = (hit_right - (tokens.scrollbar_width * 3.0).max(12.0))
            .max(content_left)
            .max(0.0);
        let hit_width = (hit_right - hit_x).max(0.0);
        let hit_x = hit_x as usize;
        let track = ScrollTrack {
            pane_id,
            track_top: track_top as usize,
            track_height: track_height as usize,
        };
        self.ui_items.push(UIItem {
            x: hit_x,
            width: hit_width as usize,
            y: thumb_top as usize,
            height: thumb.height,
            item_type: UIItemType::ScrollThumb(track),
        });
        if self.overlay_scrollbar_track_clickable(pane_id) {
            self.ui_items.push(UIItem {
                x: hit_x,
                width: hit_width as usize,
                y: track_top as usize,
                height: thumb.top,
                item_type: UIItemType::AboveScrollThumb(track),
            });
            self.ui_items.push(UIItem {
                x: hit_x,
                width: hit_width as usize,
                y: thumb_top as usize + thumb.height,
                height: (track_height as usize).saturating_sub(thumb.top + thumb.height),
                item_type: UIItemType::BelowScrollThumb(track),
            });
        }

        let gl_state = self.render_state.as_ref().unwrap();
        let ctx = crate::ui::DrawContext::new(gl_state, self.dimensions, &self.render_metrics);
        ctx.draw_rounded_rect(
            layers,
            2,
            thumb_x,
            thumb_top,
            thumb_width,
            thumb.height as f32,
            // A little more solid under the pointer, too.
            ui_palette
                .scrollbar_thumb
                .mul_alpha(opacity * (1.0 + 0.5 * expand)),
            thumb_width / 2.0,
        )
        .context("overlay scrollbar thumb")
    }

    fn paint_pane_box_model(&mut self, pos: &PositionedPane) -> anyhow::Result<()> {
        let pane_id = pos.pane.pane_id();
        let output_generation = self
            .track_pane_output_generations_for_frame
            .then(|| mux::Mux::get().pane_output_generation(pane_id));
        let computed = self.build_pane(pos)?;
        let mut ui_items = computed.ui_items();
        self.ui_items.append(&mut ui_items);
        let gl_state = self.render_state.as_ref().unwrap();
        self.render_element(&computed, gl_state, None)?;
        if let Some(generation) = output_generation {
            self.frame_pane_output_generations
                .insert(pane_id, generation);
        }
        Ok(())
    }

    pub fn paint_pane(
        &mut self,
        pos: &PositionedPane,
        layers: &mut TripleLayerQuadAllocator,
    ) -> anyhow::Result<()> {
        if self.config.use_box_model_render {
            return self.paint_pane_box_model(pos);
        }
        // A plugin's page in the pane's place has the pane's ground and its
        // bar, as a terminal has, and under the bar none of a terminal:
        // no rows are asked after for it.
        let page = pos.pane.page();
        if page.is_none() {
            self.check_for_dirty_lines_and_invalidate_selection(&pos.pane);
        }
        /*
        let zone = {
            let dims = pos.pane.get_dimensions();
            let position = self
                .get_viewport(pos.pane.pane_id())
                .unwrap_or(dims.physical_top);

            let zones = self.get_semantic_zones(&pos.pane);
            let idx = match zones.binary_search_by(|zone| zone.start_y.cmp(&position)) {
                Ok(idx) | Err(idx) => idx,
            };
            let idx = ((idx as isize) - 1).max(0) as usize;
            zones.get(idx).cloned()
        };
        */

        // The cursor colours this window's configuration gives its panes.
        // Settings applies its scheme -- light mode's included -- as a window
        // override, so the global palette is not the one to compare with.
        let resolved = &self.config.resolved_palette;
        let (configured_cursor_fg, configured_cursor_bg) =
            match (resolved.cursor_fg, resolved.cursor_bg) {
                (Some(fg), Some(bg)) => (fg.into(), bg.into()),
                (fg, bg) => {
                    let fallback = ColorPalette::default();
                    (
                        fg.map_or(fallback.cursor_fg, Into::into),
                        bg.map_or(fallback.cursor_bg, Into::into),
                    )
                }
            };
        let config = self.config.clone();
        let palette = pos.pane.palette();

        let (padding_left, padding_top) = self.padding_left_top();

        let (top_bar_height, bottom_bar_height) = self.pane_area_insets();

        let border = self.get_os_border();
        let top_pixel_y = top_bar_height + padding_top + border.top.get() as f32;

        let cursor = pos.pane.get_cursor_position();
        if pos.is_active {
            self.prev_cursor.update(&cursor);
        }

        let pane_id = pos.pane.pane_id();
        // A wheel notch in smooth mode is paid out over frames; this frame's
        // slice moves the viewport before it is read below.
        self.advance_scroll_glide(&pos.pane);
        let current_viewport = self.get_viewport(pane_id);
        let dims = pos.pane.get_dimensions();
        let global_render_metrics = self.render_metrics;
        let pane_font_scale = self.pane_font_scale(pane_id);
        let (pane_font_config, pane_render_metrics) =
            if pane_font_scale.to_bits() == self.fonts.get_font_scale().to_bits() {
                (None, global_render_metrics)
            } else {
                let (fonts, metrics) = self.pane_font_resources(pane_font_scale)?;
                (Some(fonts), metrics)
            };
        let content_left = padding_left
            + border.left.get() as f32
            + pos.left as f32 * global_render_metrics.cell_size.width as f32;
        let pane_target_size = self.terminal_size_for_positioned_pane(pos, pane_render_metrics);
        let pane_content_right =
            (content_left + pos.pixel_width as f32).min(self.terminal_viewport_right());
        let visible_cols = visible_render_columns(
            dims.cols,
            content_left,
            pane_content_right,
            pane_render_metrics.cell_size.width.max(1) as f32,
        );
        let mut render_dims = dims;
        render_dims.cols = visible_cols.min(pane_target_size.cols);
        render_dims.viewport_rows = render_dims.viewport_rows.min(pane_target_size.rows);
        render_dims.pixel_width = render_dims
            .cols
            .saturating_mul(pane_render_metrics.cell_size.width.max(1) as usize);
        render_dims.pixel_height = render_dims
            .viewport_rows
            .saturating_mul(pane_render_metrics.cell_size.height.max(1) as usize);

        // A saved viewport can still be overtaken (scrollback trimming
        // passed it, the app erased its scrollback, or a resize renumbered
        // rows faster than the rewrap anchoring compensates).
        // stable_range's fallback would then silently draw physical row 0 —
        // the notorious "terminal jumped to the top". Degrade by one small
        // step instead, routed through set_viewport so the correction gets
        // the same normalization as a user scroll (in particular the
        // conversion to follow-bottom when no scrollback remains) and the
        // copy/quickselect overlays hear about it.
        let current_viewport =
            match Self::normalize_stale_viewport(current_viewport, &dims) {
                Some(fixed) => {
                    self.set_viewport(pane_id, fixed, dims);
                    fixed
                }
                None => current_viewport,
            };

        let gl_state = self.render_state.as_ref().unwrap();

        let cursor_border_color = palette.cursor_border.to_linear();
        let foreground = palette.foreground.to_linear();
        let white_space = gl_state.util_sprites.white_space.texture_coords();
        let filled_box = gl_state.util_sprites.filled_box.texture_coords();

        let window_is_transparent =
            !self.window_background.is_empty() || config.window_background_opacity != 1.0;

        let dark_chrome_background = self.dark_terminal_ground();
        let default_bg = dark_chrome_background
            .unwrap_or_else(|| palette.resolve_bg(ColorAttribute::Default).to_linear())
            .mul_alpha(if window_is_transparent {
                0.
            } else {
                config.text_background_opacity
            });

        let ground_rects = self.pane_ground_rects(pos)?;

        if self.window_background.is_empty() {
            // Per-pane, palette-specified background
            for background_rect in &ground_rects {
                let mut quad = self
                    .filled_rectangle(
                        layers,
                        0,
                        *background_rect,
                        dark_chrome_background
                            .unwrap_or_else(|| palette.background.to_linear())
                            .mul_alpha(self.terminal_ground_opacity(config.window_background_opacity)),
                    )
                    .context("filled_rectangle")?;
                quad.set_hsv(if pos.is_active {
                    None
                } else {
                    Some(config.inactive_pane_hsb_for_background(palette.background))
                });
            }
        }

        {
            // If the bell is ringing, we draw another background layer over the
            // top of this in the configured bell color
            if let Some(intensity) = self.get_intensity_if_bell_target_ringing(
                &pos.pane,
                &config,
                VisualBellTarget::BackgroundColor,
            ) {
                // target background color
                let LinearRgba(r, g, b, _) = config
                    .resolved_palette
                    .visual_bell
                    .as_deref()
                    .unwrap_or(&palette.foreground)
                    .to_linear();

                let background = if window_is_transparent {
                    // for transparent windows, we fade in the target color
                    // by adjusting its alpha
                    LinearRgba::with_components(r, g, b, intensity)
                } else {
                    // otherwise We'll interpolate between the background color
                    // and the the target color
                    let (r1, g1, b1, a) = palette
                        .background
                        .to_linear()
                        .mul_alpha(config.window_background_opacity)
                        .tuple();
                    LinearRgba::with_components(
                        r1 + (r - r1) * intensity,
                        g1 + (g - g1) * intensity,
                        b1 + (b - b1) * intensity,
                        a,
                    )
                };
                log::trace!("bell color is {:?}", background);

                for background_rect in &ground_rects {
                    let mut quad = self
                        .filled_rectangle(layers, 0, *background_rect, background)
                        .context("filled_rectangle")?;

                    quad.set_hsv(if pos.is_active {
                        None
                    } else {
                        Some(config.inactive_pane_hsb_for_background(palette.background))
                    });
                }
            }
        }

        let pane_nav_height = self
            .paint_pane_nav_bar(pos, layers, &palette)
            .context("paint_pane_nav_bar")?;
        if self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id) {
            return Ok(());
        }
        if let Some(page) = &page {
            return self.paint_plugin_page(pos, page, layers, pane_nav_height as f32);
        }

        // The Lua `enable_scroll_bar` gutter: one window-wide bar for the
        // active pane, kept as it was. The per-pane overlay scrollbar is
        // drawn after the lines, at the end of this function.
        if pos.is_active && self.show_scroll_bar {
            let thumb_y_offset = top_bar_height as usize + border.top.get();

            let min_height = self.min_scroll_bar_height();

            let track_height = self.dimensions.pixel_height.saturating_sub(
                thumb_y_offset + border.bottom.get() + bottom_bar_height as usize,
            );
            let info = ScrollHit::thumb(
                &*pos.pane,
                current_viewport,
                track_height,
                min_height as usize,
            );
            let abs_thumb_top = thumb_y_offset + info.top;
            let thumb_size = info.height;
            let color = palette.scrollbar_thumb.to_linear();
            let track = ScrollTrack {
                pane_id: pos.pane.pane_id(),
                track_top: thumb_y_offset,
                track_height,
            };

            // Adjust the scrollbar thumb position
            let config = &self.config;
            let padding = self.effective_right_padding(&config) as f32;

            let thumb_x = self.dimensions.pixel_width - padding as usize - border.right.get();

            // Register the scroll bar location
            self.ui_items.push(UIItem {
                x: thumb_x,
                width: padding as usize,
                y: thumb_y_offset,
                height: info.top,
                item_type: UIItemType::AboveScrollThumb(track),
            });
            self.ui_items.push(UIItem {
                x: thumb_x,
                width: padding as usize,
                y: abs_thumb_top,
                height: thumb_size,
                item_type: UIItemType::ScrollThumb(track),
            });
            self.ui_items.push(UIItem {
                x: thumb_x,
                width: padding as usize,
                y: abs_thumb_top + thumb_size,
                height: self
                    .dimensions
                    .pixel_height
                    .saturating_sub(abs_thumb_top + thumb_size),
                item_type: UIItemType::BelowScrollThumb(track),
            });

            self.filled_rectangle(
                layers,
                2,
                euclid::rect(
                    thumb_x as f32,
                    abs_thumb_top as f32,
                    padding,
                    thumb_size as f32,
                ),
                color,
            )
            .context("filled_rectangle")?;
        }

        let (selrange, rectangular) = {
            let sel = self.selection(pos.pane.pane_id());
            (sel.range.clone(), sel.rectangular)
        };

        let start = Instant::now();
        let selection_fg = palette.selection_fg.to_linear();
        let selection_bg = palette.selection_bg.to_linear();
        let cursor_fg = palette.cursor_fg.to_linear();
        let cursor_bg = palette.cursor_bg.to_linear();
        // The cursor is the scheme's own unless the program set a palette
        // (OSC 12 and friends) and that palette moved the cursor itself: one
        // that only recolours text leaves the scheme's cursor alone.
        let cursor_is_default_color = (palette.cursor_fg == configured_cursor_fg
            && palette.cursor_bg == configured_cursor_bg)
            || pos.pane.palette_override().is_none();

        {
            // A smooth scroll cuts the top row off by `scroll_px`, which
            // uncovers that much of one more row at the bottom; it is drawn
            // too, and the two edge rows are cropped to the pane. The clamp
            // in set_viewport_px keeps the extra row inside the terminal.
            let scroll_px = match current_viewport {
                Some(_) => self.drawn_viewport_px(&pos.pane),
                None => 0.0,
            };
            let extra_row = if scroll_px > 0.0 { 1 } else { 0 };
            let stable_range = match current_viewport {
                Some(top) => top..top + (render_dims.viewport_rows + extra_row) as StableRowIndex,
                None => {
                    dims.physical_top
                        ..dims.physical_top + render_dims.viewport_rows as StableRowIndex
                }
            };
            let row_count = (stable_range.end - stable_range.start).max(0) as usize;

            pos.pane
                .apply_hyperlinks(stable_range.clone(), &self.config.hyperlink_rules);

            /// Copy one line's recorded quads into the frame, shifted up by
            /// the smooth-scroll remainder. Only the rows at the pane's top
            /// and bottom can poke out of it, so only those pay for
            /// cropping; the rest are moved as they are. With no remainder
            /// this is the plain replay it always was. The first `cut_rows`
            /// reach under a terminal bar and are cropped at its edge.
            fn replay_line(
                layers: &mut dyn TripleLayerQuadAllocatorTrait,
                heap: &HeapQuadAllocator,
                scroll_px: f32,
                pane_clip: QuadClipRect,
                line_idx: usize,
                row_count: usize,
                cut_rows: usize,
            ) -> anyhow::Result<()> {
                if line_idx < cut_rows {
                    return heap.apply_to_clipped_at(layers, 0.0, -scroll_px, pane_clip, 1.0);
                }
                if scroll_px == 0.0 {
                    return heap.apply_to(layers);
                }
                let edge = line_idx == 0 || line_idx + 1 >= row_count;
                if edge {
                    heap.apply_to_clipped_at(layers, 0.0, -scroll_px, pane_clip, 1.0)
                } else {
                    heap.apply_to_at(layers, 0.0, -scroll_px)
                }
            }

            struct LineRender<'a, 'b> {
                scroll_px: f32,
                pane_clip: QuadClipRect,
                row_count: usize,
                cut_rows: usize,
                term_window: &'a mut crate::TermWindow,
                selrange: Option<SelectionRange>,
                rectangular: bool,
                dims: RenderableDimensions,
                top_pixel_y: f32,
                left_pixel_x: f32,
                render_metrics: RenderMetrics,
                font_config: Option<Rc<FontConfiguration>>,
                font_identity: u64,
                pos: &'a PositionedPane,
                pane_id: PaneId,
                cursor: &'a StableCursorPosition,
                palette: &'a ColorPalette,
                default_bg: LinearRgba,
                cursor_border_color: LinearRgba,
                selection_fg: LinearRgba,
                selection_bg: LinearRgba,
                cursor_fg: LinearRgba,
                cursor_bg: LinearRgba,
                foreground: LinearRgba,
                cursor_is_default_color: bool,
                white_space: TextureRect,
                filled_box: TextureRect,
                window_is_transparent: bool,
                layers: &'a mut TripleLayerQuadAllocator<'b>,
                /// The drawn rows of double width, noted for the lights while
                /// any are running.
                double_width_rows: Vec<StableRowIndex>,
                /// The selection's corners are rounded (the setting).
                selection_rounded: bool,
                /// The images the drawn rows' Unicode image placeholders
                /// name, repeats and all.
                placeholder_images: Vec<u32>,
                error: Option<anyhow::Error>,
            }

            let left_pixel_x = content_left;
            let pane_top_pixel_y = top_pixel_y
                + (pos.top as f32 * global_render_metrics.cell_size.height as f32)
                + pane_nav_height as f32;

            if let Ok(frame) = self.pane_mask_frame(pos) {
                self.update_recording_mask_grid(
                    pane_id,
                    frame,
                    euclid::rect(
                        left_pixel_x,
                        pane_top_pixel_y,
                        // Preview snapshots contain the full logical grid,
                        // including columns/rows clipped by this window.
                        dims.cols as f32 * pane_render_metrics.cell_size.width as f32,
                        dims.viewport_rows as f32 * pane_render_metrics.cell_size.height as f32,
                    ),
                );
            }

            if pos.is_active {
                self.update_text_cursor(
                    &cursor,
                    stable_range.start,
                    &render_dims,
                    left_pixel_x,
                    // The rows are drawn shifted up by the smooth-scroll
                    // remainder; the IME popup follows the drawn cursor.
                    pane_top_pixel_y - scroll_px,
                    pane_render_metrics.cell_size,
                );
            }

            // A top pane too short for its whole nav bar starts its rows
            // inside the terminal bar's band (see `pane_nav_lift`). The bar
            // covers them there and takes their clicks, so they are cut at
            // its lower edge rather than drawn through it.
            let content_top = if self.pane_nav_lift(pos) > 0. {
                self.terminal_bar_rect()
                    .map_or(pane_top_pixel_y, |bar| pane_top_pixel_y.max(bar.max_y()))
            } else {
                pane_top_pixel_y
            };
            let cut_rows = if content_top > pane_top_pixel_y {
                ((content_top - pane_top_pixel_y + scroll_px)
                    / pane_render_metrics.cell_size.height.max(1) as f32)
                    .ceil() as usize
            } else {
                0
            };
            // Cut at the pane area's bottom too: a window tab row brought down
            // pushes the rows lower, and the last of them go under a terminal
            // bar at the bottom rather than through it.
            let pane_clip = QuadClipRect::from_top_left_pixels(
                left_pixel_x,
                content_top,
                left_pixel_x
                    + render_dims.cols as f32 * pane_render_metrics.cell_size.width as f32,
                (pane_top_pixel_y
                    + render_dims.viewport_rows as f32
                        * pane_render_metrics.cell_size.height as f32)
                    .min(self.pane_area_bottom()),
                &self.dimensions,
            );
            // Before the rows are read: that holds a local pane's terminal,
            // which the placements are read from too.
            self.refresh_kitty_placeholders(&pos.pane);
            let mut render = LineRender {
                scroll_px,
                pane_clip,
                row_count,
                cut_rows,
                term_window: self,
                selrange,
                rectangular,
                dims: render_dims,
                top_pixel_y: pane_top_pixel_y,
                left_pixel_x,
                render_metrics: pane_render_metrics,
                font_config: pane_font_config,
                font_identity: pane_font_scale.to_bits(),
                pos,
                pane_id,
                cursor: &cursor,
                palette: &palette,
                cursor_border_color,
                selection_fg,
                selection_bg,
                cursor_fg,
                default_bg,
                cursor_bg,
                foreground,
                cursor_is_default_color,
                white_space,
                filled_box,
                window_is_transparent,
                layers,
                double_width_rows: vec![],
                selection_rounded: crate::native_settings::selection_rounded(),
                placeholder_images: vec![],
                error: None,
            };

            /// What of the selection one drawn row shows.
            struct RowSelection {
                span: std::ops::Range<usize>,
                /// The spans of the rows above and below, as far as they
                /// shape this row's part.
                neighbours: (std::ops::Range<usize>, std::ops::Range<usize>),
                /// Only the text takes the selection's colours: the block
                /// under it is a light's, fading out.
                text_only: bool,
            }

            impl<'a, 'b> LineRender<'a, 'b> {
                /// The selection on each drawn row, with the rows just
                /// beyond the first and the last at either end: one more
                /// entry before the first line and one after the last.
                /// Empty (and not allocated) with no selection.
                fn selection_spans(
                    &self,
                    stable_top: StableRowIndex,
                    lines: &[&mut Line],
                ) -> Vec<std::ops::Range<usize>> {
                    let Some(sel) = self.selrange.filter(|_| !lines.is_empty()) else {
                        return vec![];
                    };
                    let selected = |stable_row: StableRowIndex| {
                        selected_span(&sel, stable_row, self.rectangular, self.dims.cols)
                    };
                    let mut spans = Vec::with_capacity(lines.len() + 2);
                    spans.push(0..0);
                    spans.extend(
                        (0..lines.len()).map(|line_idx| selected(stable_top + line_idx as StableRowIndex)),
                    );
                    // Past the drawn rows the selection only runs straight on:
                    // the edge cut there is not a corner.
                    if !selected(stable_top - 1).is_empty() {
                        spans[0] = spans[1].clone();
                    }
                    let after = stable_top + lines.len() as StableRowIndex;
                    spans.push(if selected(after).is_empty() {
                        0..0
                    } else {
                        spans[lines.len()].clone()
                    });
                    spans
                }

                fn render_line(
                    &mut self,
                    stable_top: StableRowIndex,
                    line_idx: usize,
                    line: &&mut Line,
                    selection: RowSelection,
                ) -> anyhow::Result<()> {
                    let stable_row = stable_top + line_idx as StableRowIndex;
                    let RowSelection {
                        span: selrange,
                        neighbours: selection_neighbors,
                        text_only: selection_text_only,
                    } = selection;

                    let (cursor, composing, password_input) = if self.cursor.y == stable_row {
                        (
                            Some(CursorProperties {
                                position: StableCursorPosition {
                                    y: 0,
                                    ..*self.cursor
                                },
                                dead_key_or_leader: *self.term_window.terminal_dead_key_status()
                                    != DeadKeyStatus::None
                                    || self.term_window.leader_is_active(),
                                cursor_fg: self.cursor_fg,
                                cursor_bg: self.cursor_bg,
                                cursor_border_color: self.cursor_border_color,
                                cursor_is_default_color: self.cursor_is_default_color,
                            }),
                            match (
                                self.pos.is_active,
                                self.term_window.terminal_dead_key_status(),
                            ) {
                                (true, DeadKeyStatus::Composing(composing)) => {
                                    Some(composing.to_string())
                                }
                                _ => None,
                            },
                            if self.term_window.config.detect_password_input {
                                match self.pos.pane.get_metadata() {
                                    Value::Object(obj) => {
                                        match obj.get(&Value::String("password_input".to_string()))
                                        {
                                            Some(Value::Bool(b)) => *b,
                                            _ => false,
                                        }
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            },
                        )
                    } else {
                        (None, None, false)
                    };

                    let (shape_hash, placeholder_images) = self.term_window.line_shape_state(line);
                    let placeholder_generation = match &placeholder_images {
                        Some(images) => {
                            self.placeholder_images.extend_from_slice(images);
                            self.term_window.kitty_placeholder_generation(self.pane_id)
                        }
                        None => 0,
                    };

                    let quad_key = LineQuadCacheKey {
                        pane_id: self.pane_id,
                        password_input,
                        pane_is_active: self.pos.is_active,
                        config_generation: self.term_window.config.generation(),
                        shape_generation: self.term_window.shape_generation,
                        quad_generation: self.term_window.quad_generation,
                        font_identity: self.font_identity,
                        composing: composing.clone(),
                        selection: selrange.clone(),
                        selection_neighbors: selection_neighbors.clone(),
                        selection_text_only,
                        selection_rounded: self.selection_rounded && !selrange.is_empty(),
                        cursor,
                        shape_hash,
                        top_pixel_y: NotNan::new(self.top_pixel_y).unwrap()
                            + line_idx as f32 * self.render_metrics.cell_size.height as f32,
                        left_pixel_x: NotNan::new(self.left_pixel_x).unwrap(),
                        render_cols: self.dims.cols,
                        render_pixel_width: self.dims.pixel_width,
                        phys_line_idx: line_idx,
                        reverse_video: self.dims.reverse_video,
                        placeholder_generation,
                    };

                    if let Some(cached_quad) =
                        self.term_window.line_quad_cache.borrow_mut().get(&quad_key)
                    {
                        let expired = cached_quad
                            .expires
                            .map(|i| Instant::now() >= i)
                            .unwrap_or(false);
                        let hover_changed = if cached_quad.invalidate_on_hover_change {
                            !same_hyperlink(
                                cached_quad.current_highlight.as_ref(),
                                self.term_window.current_highlight.as_ref(),
                            )
                        } else {
                            false
                        };
                        if !expired && !hover_changed {
                            replay_line(
                                self.layers,
                                &cached_quad.layers,
                                self.scroll_px,
                                self.pane_clip,
                                line_idx,
                                self.row_count,
                                self.cut_rows,
                            )
                            .context("cached_quad.layers.apply_to")?;
                            self.term_window.update_next_frame_time(cached_quad.expires);
                            return Ok(());
                        }
                    }

                    // Recorded into the window's one scratch recorder and
                    // moved out at exact size below, rather than growing a
                    // fresh allocator from zero on every miss. The exit
                    // guard empties it on every return, `?` included, so
                    // nothing is left stale for the next line.
                    // No painter re-enters this while a line is being
                    // recorded (the only other borrowers run outside a
                    // paint); should one ever do so, that line falls back to
                    // a private allocator rather than panicking mid-paint,
                    // which costs the old doubling churn for that line only.
                    let mut scratch_guard = self.term_window.line_quad_scratch.try_borrow_mut();
                    let mut fallback = HeapQuadAllocator::default();
                    let scratch_exit = LineQuadScratchExit(match scratch_guard.as_mut() {
                        Ok(scratch) => {
                            scratch.recycle();
                            &mut **scratch
                        }
                        Err(_) => &mut fallback,
                    });
                    let buf: &mut HeapQuadAllocator = &mut *scratch_exit.0;
                    let next_due = self.term_window.has_animation.borrow_mut().take();

                    // A row with placeholders is drawn from a copy holding
                    // its pictures instead, shaped under the copy's hash.
                    let cell = super::line_cell_size(line, self.render_metrics.cell_size);
                    let drawn = placeholder_images.is_some().then(|| {
                        self.term_window
                            .kitty_placeholder_line(self.pane_id, line, cell)
                    });
                    let line: &Line = match &drawn {
                        Some(drawn) => drawn,
                        None => line,
                    };

                    let shape_key = LineToEleShapeCacheKey {
                        shape_hash: match &drawn {
                            Some(_) => crate::termwindow::kitty_placeholders::drawn_shape_hash(
                                shape_hash,
                                placeholder_generation,
                                cell,
                            ),
                            None => shape_hash,
                        },
                        shape_generation: quad_key.shape_generation,
                        font_identity: self.font_identity,
                        composing: if self.cursor.y == stable_row && self.pos.is_active {
                            if let DeadKeyStatus::Composing(composing) =
                                self.term_window.terminal_dead_key_status()
                            {
                                Some((self.cursor.x, composing.to_string()))
                            } else {
                                None
                            }
                        } else {
                            None
                        },
                    };

                    self.term_window.dedicated_image_in_line.set(false);
                    let render_result = self
                        .term_window
                        .render_screen_line(
                            RenderScreenLineParams {
                                top_pixel_y: *quad_key.top_pixel_y,
                                left_pixel_x: self.left_pixel_x,
                                pixel_width: self.dims.cols as f32
                                    * self.render_metrics.cell_size.width as f32,
                                stable_line_idx: Some(stable_row),
                                line: &line,
                                selection: selrange.clone(),
                                selection_neighbors: selection_neighbors.clone(),
                                selection_text_only,
                                selection_rounded: self.selection_rounded,
                                cursor: &self.cursor,
                                palette: &self.palette,
                                dims: &self.dims,
                                config: &self.term_window.config,
                                cursor_border_color: self.cursor_border_color,
                                foreground: self.foreground,
                                is_active: self.pos.is_active,
                                pane: Some(&self.pos.pane),
                                selection_fg: self.selection_fg,
                                selection_bg: self.selection_bg,
                                cursor_fg: self.cursor_fg,
                                cursor_bg: self.cursor_bg,
                                cursor_is_default_color: self.cursor_is_default_color,
                                white_space: self.white_space,
                                filled_box: self.filled_box,
                                window_is_transparent: self.window_is_transparent,
                                default_bg: self.default_bg,
                                font: None,
                                style: None,
                                use_pixel_positioning: self
                                    .term_window
                                    .config
                                    .experimental_pixel_positioning,
                                render_metrics: self.render_metrics,
                                font_config: self.font_config.clone(),
                                font_identity: self.font_identity,
                                shape_key: Some(shape_key),
                                password_input,
                                allow_images: true,
                                simple_shaping: false,
                            },
                            &mut TripleLayerQuadAllocator::Heap(buf),
                        )
                        .context("render_screen_line")?;

                    let expires = self.term_window.has_animation.borrow().as_ref().cloned();
                    self.term_window.update_next_frame_time(next_due);

                    replay_line(
                        self.layers,
                        buf,
                        self.scroll_px,
                        self.pane_clip,
                        line_idx,
                        self.row_count,
                        self.cut_rows,
                    )
                    .context("HeapQuadAllocator::apply_to")?;

                    // A line that drew a picture from a dedicated texture
                    // emitted composites as a side effect; replaying its
                    // cached heap would repaint the line without the picture.
                    if !self.term_window.dedicated_image_in_line.replace(false) {
                        // Moved out at exactly its length, so the weight
                        // computed from `resident_bytes()` (which counts
                        // capacity) is what the entry really holds, and the
                        // scratch keeps its buffers for the next line.
                        let quad_value = LineQuadCacheValue {
                            layers: buf.take_exact(),
                            expires,
                            invalidate_on_hover_change: render_result.invalidate_on_hover_change,
                            current_highlight: if render_result.invalidate_on_hover_change {
                                self.term_window.current_highlight.clone()
                            } else {
                                None
                            },
                        };
                        let weight = crate::termwindow::render::estimate_line_quad_entry_bytes(
                            &quad_key,
                            &quad_value,
                        );
                        self.term_window
                            .line_quad_cache
                            .borrow_mut()
                            .put_weighted(quad_key, quad_value, weight);
                    }
                    // Not cached (or cached and already moved out): the exit
                    // guard empties the scratch and applies the size cap.

                    Ok(())
                }
            }

            impl<'a, 'b> WithPaneLines for LineRender<'a, 'b> {
                fn with_lines_mut(&mut self, stable_top: StableRowIndex, lines: &mut [&mut Line]) {
                    self.term_window
                        .find_pending_paste(self.pane_id, stable_top, lines, self.dims.cols);
                    let spans = self.selection_spans(stable_top, lines);
                    let span = |index: usize| spans.get(index).cloned().unwrap_or(0..0);
                    let double = |line_idx: usize| {
                        lines.get(line_idx).is_some_and(|line| !line.is_single_width())
                    };
                    let rows = stable_top..stable_top + lines.len() as StableRowIndex;
                    let blocks = if self.term_window.edge_lights.is_empty() {
                        vec![]
                    } else {
                        // The light's outline counts their cells twice.
                        self.double_width_rows = (0..lines.len())
                            .filter(|line_idx| double(*line_idx))
                            .map(|line_idx| stable_top + line_idx as StableRowIndex)
                            .collect();
                        self.term_window
                            .light_block_spans(self.pane_id, rows, self.dims.cols)
                    };
                    for (line_idx, line) in lines.iter().enumerate() {
                        let own = span(line_idx + 1);
                        let selection = if own.is_empty() {
                            let block = blocks.get(line_idx).cloned().unwrap_or(0..0);
                            RowSelection {
                                text_only: !block.is_empty(),
                                span: block,
                                neighbours: (0..0, 0..0),
                            }
                        } else if !self.selection_rounded {
                            // Square, a row's block is its own alone.
                            RowSelection {
                                span: own,
                                neighbours: (0..0, 0..0),
                                text_only: false,
                            }
                        } else {
                            let above = span(line_idx);
                            let below = span(line_idx + 2);
                            RowSelection {
                                neighbours: drawn_neighbours(
                                    &own,
                                    (&above, line_idx > 0 && double(line_idx - 1)),
                                    (&below, double(line_idx + 1)),
                                    double(line_idx),
                                ),
                                span: own,
                                text_only: false,
                            }
                        };
                        if let Err(err) = self.render_line(stable_top, line_idx, line, selection) {
                            self.error.replace(err);
                            return;
                        }
                    }
                }
            }

            let output_generation = render
                .term_window
                .track_pane_output_generations_for_frame
                .then(|| mux::Mux::get().pane_output_generation(pane_id));
            // Painters that bypass the line layers (dedicated image
            // composites) read the same shift from here for the duration.
            render.term_window.line_render_y_offset.set(-scroll_px);
            pos.pane.with_lines_mut(stable_range.clone(), &mut render);
            render.term_window.line_render_y_offset.set(0.0);
            let placeholder_images = std::mem::take(&mut render.placeholder_images);
            render
                .term_window
                .kitty_placeholders_drawn(&pos.pane, placeholder_images);
            if let Some(error) = render.error.take() {
                return Err(error).context("error while calling with_lines_mut");
            }

            // The light round copied or pasted text, over the rows, cut to
            // the pane like they are; where it would run past the pane's
            // edge it runs just inside it.
            if !render.term_window.edge_lights.is_empty() {
                let mut lights = HeapQuadAllocator::default();
                let area = LightArea {
                    rows: stable_range.clone(),
                    origin: (left_pixel_x, pane_top_pixel_y - scroll_px),
                    cell: (
                        pane_render_metrics.cell_size.width as f32,
                        pane_render_metrics.cell_size.height as f32,
                    ),
                    cols: render_dims.cols,
                    bounds: (
                        left_pixel_x,
                        content_top,
                        left_pixel_x
                            + render_dims.cols as f32 * pane_render_metrics.cell_size.width as f32,
                        pane_top_pixel_y
                            + render_dims.viewport_rows as f32
                                * pane_render_metrics.cell_size.height as f32,
                    ),
                    double_width: std::mem::take(&mut render.double_width_rows),
                    rounded: render.selection_rounded,
                };
                render.term_window.paint_edge_lights(
                    &mut TripleLayerQuadAllocator::Heap(&mut lights),
                    pane_id,
                    &area,
                    selection_bg,
                    default_bg,
                )?;
                lights.apply_to_clipped_at(render.layers, 0.0, 0.0, render.pane_clip, 1.0)?;
            }

            // The overlay scrollbar goes on after the text it sits over.
            if !render.term_window.show_scroll_bar && crate::native_settings::overlay_scrollbar() {
                let content_bottom = pane_top_pixel_y
                    + render_dims.viewport_rows as f32
                        * pane_render_metrics.cell_size.height as f32;
                render.term_window.paint_overlay_scrollbar(
                    render.layers,
                    pos,
                    current_viewport,
                    scroll_px / pane_render_metrics.cell_size.height.max(1) as f32,
                    left_pixel_x,
                    pane_content_right,
                    content_top,
                    content_bottom,
                )?;
            }
            if let Some(generation) = output_generation {
                render
                    .term_window
                    .frame_pane_output_generations
                    .insert(pane_id, generation);
            }
        }

        /*
        if let Some(zone) = zone {
            // TODO: render a thingy to jump to prior prompt
        }
        */
        metrics::histogram!("paint_pane.lines").record(start.elapsed());
        log::trace!("lines elapsed {:?}", start.elapsed());

        Ok(())
    }

    pub fn build_pane(&mut self, pos: &PositionedPane) -> anyhow::Result<ComputedElement> {
        // First compute the bounds for the pane background

        let cell_width = self.render_metrics.cell_size.width as f32;
        let cell_height = self.render_metrics.cell_size.height as f32;
        let (padding_left, padding_top) = self.padding_left_top();
        let (top_bar_height, _bottom_bar_height) = self.pane_area_insets();

        let border = self.get_os_border();
        let top_pixel_y = top_bar_height + padding_top + border.top.get() as f32;

        // We want to fill out to the edges of the splits
        let (x, width_delta) = if pos.left == 0 {
            (
                0.,
                padding_left + border.left.get() as f32 + (cell_width / 2.0),
            )
        } else {
            (
                padding_left + border.left.get() as f32 - (cell_width / 2.0)
                    + (pos.left as f32 * cell_width),
                cell_width,
            )
        };

        let (y, height_delta) = if pos.top == 0 {
            (
                (top_pixel_y - padding_top),
                padding_top + (cell_height / 2.0),
            )
        } else {
            (
                top_pixel_y + (pos.top as f32 * cell_height) - (cell_height / 2.0),
                cell_height,
            )
        };

        let candidate_background_right = if pos.left + pos.width >= self.terminal_size.cols as usize
        {
            self.terminal_viewport_right()
        } else {
            x + (pos.width as f32 * cell_width) + width_delta
        };
        let (background_x, background_width) = clamp_pane_horizontal_span(
            x,
            candidate_background_right,
            self.terminal_viewport_right(),
        );
        let background_rect = euclid::rect(
            background_x,
            y,
            background_width,
            // Go all the way to the bottom if we're bottom-most
            if pos.top + pos.height >= self.terminal_size.rows as usize {
                self.pane_area_bottom() - y
            } else {
                (pos.height as f32 * cell_height) + height_delta as f32
            },
        );

        // Bounds for the terminal cells
        let content_x = padding_left + border.left.get() as f32 - (cell_width / 2.0)
            + (pos.left as f32 * cell_width);
        let (content_x, content_width) = clamp_pane_horizontal_span(
            content_x,
            content_x + pos.width as f32 * cell_width,
            self.terminal_viewport_right(),
        );
        let content_rect = euclid::rect(
            content_x,
            top_pixel_y + (pos.top as f32 * cell_height) - (cell_height / 2.0),
            content_width,
            pos.height as f32 * cell_height,
        );

        let palette = pos.pane.palette();

        // TODO: visual bell background layer
        // TODO: scrollbar

        Ok(ComputedElement {
            item_type: None,
            zindex: 0,
            bounds: background_rect,
            border: PixelDimension::default(),
            border_rect: background_rect,
            border_corners: None,
            colors: ElementColors {
                border: BorderColor::default(),
                bg: if self.window_background.is_empty() {
                    palette
                        .background
                        .to_linear()
                        .mul_alpha(self.config.window_background_opacity)
                        .into()
                } else {
                    InheritableColor::Inherited
                },
                text: InheritableColor::Inherited,
            },
            hover_colors: None,
            padding: background_rect,
            content_rect,
            baseline: 1.0,
            content: ComputedElementContent::Children(vec![]),
        })
    }
}
