//! Contextual help belongs to the Settings window. The anchors carry UI labels
//! and tooltip keys, never settings values or input.

use super::*;
use window::RectF;

const HOVER_DELAY: Duration = Duration::from_millis(360);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hint {
    Tip(&'static str),
    Details(Setting),
}

#[derive(Debug, Clone)]
struct Anchor {
    action: SettingsAction,
    icon: RectF,
    clipped_title: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Help {
    anchors: Vec<Anchor>,
    // Opening details hides the tooltip but keeps keyboard focus on the
    // chevron, so the next Tab advances to the following row.
    focus: Option<SettingsAction>,
    tooltip: Option<(Hint, Instant)>,
    bubble: Option<RectF>,
    pub(super) expanded: Option<Setting>,
    // Stop following the disclosure once it has reached its final height
    // or the user has chosen a new scroll position.
    just_opened: Option<SettingsAction>,
}

impl Help {
    pub(super) fn begin_frame(&mut self) {
        self.anchors.clear();
        self.bubble = None;
    }

    pub(super) fn mark(&self) -> usize {
        self.anchors.len()
    }

    pub(super) fn clip_since(&mut self, start: usize, visible: RectF) {
        // Anchors are recorded from top to bottom within a fold.
        if let Some(i) = self.anchors[start..]
            .iter()
            .position(|a| a.icon.max_y() > visible.max_y())
        {
            self.anchors.truncate(start + i);
        }
    }

    pub(super) fn record(&mut self, hint: Hint, icon: RectF, clipped_title: Option<String>) {
        self.anchors.push(Anchor {
            action: SettingsAction::Hint(hint),
            icon,
            clipped_title,
        });
    }

    /// Share tab order between menus, disclosures and contextual help.
    /// Only retain an action and its current on-screen geometry.
    pub(super) fn record_button(&mut self, action: SettingsAction, bounds: RectF) {
        self.anchors.push(Anchor {
            action,
            icon: bounds,
            clipped_title: None,
        });
    }

    pub(super) fn focus_button(&mut self, action: SettingsAction) {
        if self.anchors.iter().any(|a| a.action == action) {
            self.focus = Some(action);
            self.tooltip = None;
        }
    }

    pub(super) fn button_focused(&self, action: SettingsAction) -> bool {
        self.focus == Some(action)
    }

    fn focused_button(&self) -> Option<(SettingsAction, RectF)> {
        let action = self.focus?;
        if matches!(action, SettingsAction::Hint(_)) {
            return None;
        }
        let same = self.anchors.iter().find(|a| a.action == action)?;
        Some((action, same.icon))
    }

    pub(super) fn reset(&mut self) {
        self.anchors.clear();
        self.expanded = None;
        self.just_opened = None;
        self.dismiss();
    }

    pub(super) fn dismiss(&mut self) -> bool {
        let active = self.tooltip.is_some() || self.focus.is_some();
        self.bubble = None;
        self.tooltip = None;
        self.focus = None;
        active
    }

    pub(super) fn toggle(&mut self, setting: Setting) {
        let keep_focus = self.focused(Hint::Details(setting));
        self.dismiss();
        if keep_focus {
            self.focus = Some(SettingsAction::Hint(Hint::Details(setting)));
        }
        self.expanded = (self.expanded != Some(setting)).then_some(setting);
        self.just_opened = self
            .expanded
            .map(|item| SettingsAction::Hint(Hint::Details(item)));
    }

    pub(super) fn opening(&mut self, action: SettingsAction, open: bool) {
        self.just_opened = open.then_some(action);
    }

    pub(super) fn follow_opening(&mut self, action: SettingsAction, progress: f32) -> bool {
        if self.just_opened == Some(action) {
            if progress >= 1.0 {
                self.just_opened = None;
            }
            return true;
        }
        false
    }

    pub(super) fn focused(&self, hint: Hint) -> bool {
        self.focus == Some(SettingsAction::Hint(hint))
    }

    fn activate(&mut self, key: &KeyCode) -> bool {
        let Some(SettingsAction::Hint(Hint::Details(setting))) = self.focus else {
            return false;
        };
        if !matches!(key, KeyCode::Char('\r' | ' '))
            || !self.anchors.iter().any(|a| self.focus == Some(a.action))
        {
            return false;
        }
        self.toggle(setting);
        true
    }

    fn escape(&mut self) -> bool {
        if let Some(SettingsAction::Hint(Hint::Details(setting))) = self.focus {
            if self.expanded == Some(setting) {
                self.expanded = None;
                self.just_opened = None;
            }
        }
        self.dismiss()
    }

    fn ready(&self, now: Instant) -> Option<&Anchor> {
        let (hint, deadline) = self.tooltip?;
        if now < deadline {
            return None;
        }
        self.anchors
            .iter()
            .find(|a| a.action == SettingsAction::Hint(hint))
    }

    fn over_bubble(&self, x: f32, y: f32) -> bool {
        self.bubble
            .is_some_and(|r| r.contains(euclid::point2(x, y)))
    }

    /// Start with an on-screen icon. Once travelling through the list,
    /// include off-screen rows and bring them into view as needed.
    fn step(&mut self, backwards: bool, top: f32, bottom: f32) -> Option<f32> {
        let current = self
            .anchors
            .iter()
            .position(|a| self.focus == Some(a.action));
        let visible = |a: &Anchor| a.icon.min_y() >= top && a.icon.max_y() <= bottom;
        let index = match (current, backwards) {
            (Some(i), true) => i.checked_sub(1)?,
            (Some(i), false) => i + 1,
            (None, true) => self
                .anchors
                .iter()
                .rposition(visible)
                .or_else(|| self.anchors.iter().rposition(|a| a.icon.max_y() <= bottom))
                .or_else(|| self.anchors.len().checked_sub(1))?,
            (None, false) => self
                .anchors
                .iter()
                .position(visible)
                .or_else(|| self.anchors.iter().position(|a| a.icon.min_y() >= top))
                .unwrap_or(0),
        };
        let anchor = self.anchors.get(index)?;
        self.focus = Some(anchor.action);
        self.tooltip = match anchor.action {
            SettingsAction::Hint(hint @ Hint::Tip(_)) => Some((hint, Instant::now())),
            _ => None,
        };
        self.bubble = None;
        Some(if visible(anchor) {
            0.0
        } else {
            anchor.icon.center().y - (top + bottom) / 2.0
        })
    }
}

impl SettingsWindow {
    pub(super) fn help_key(&mut self, event: &KeyEvent, window: &Window) -> bool {
        if event.key == KeyCode::Char('\u{1b}') {
            return self.ui.help.escape();
        }
        if event
            .modifiers
            .intersects(Modifiers::SUPER | Modifiers::CTRL | Modifiers::ALT)
            || self.ui.open_dropdown.is_some()
            || self.ui.input_preedit.is_some()
            || self.ui.drag.is_some()
            || !matches!(
                self.ui.interaction.focused,
                None | Some(SettingsAction::SearchInput)
            )
            || self.ui.help.anchors.is_empty()
        {
            return false;
        }
        if event.key != KeyCode::Char('\t') {
            if self.ui.interaction.focused.is_some() {
                return false;
            }
            if let Some((action, button)) = self.ui.help.focused_button() {
                if matches!(event.key, KeyCode::Char('\r' | ' ')) {
                    self.perform_action(action, window);
                    self.open_dropdown_natively(window, Some(button));
                    return true;
                }
            }
            return self.ui.help.activate(&event.key);
        }
        let margin = self.compact_row_step() / 2.0;
        let top = self.content_scroll_area_top() + margin;
        let bottom = self.content_bottom() - margin;
        let backwards = event.modifiers.contains(Modifiers::SHIFT);
        if let Some(delta) = self.ui.help.step(backwards, top, bottom) {
            self.set_focused_input(None);
            self.ui.interaction.hovered = None;
            self.ui.content_scroll.scroll_by(delta);
        } else {
            self.ui.help.dismiss();
            self.set_focused_input(Some(SettingsAction::SearchInput));
        }
        true
    }

    /// The timer only requests a repaint. The current trigger and its
    /// deadline decide what to show, even after a rapid move between icons.
    pub(super) fn help_mouse(
        &mut self,
        event: &MouseEvent,
        window: &Window,
        action: Option<SettingsAction>,
    ) -> bool {
        let over = self
            .ui
            .help
            .over_bubble(event.coords.x as f32, event.coords.y as f32);
        match event.kind {
            MouseEventKind::Move if over => return true,
            MouseEventKind::Move => {
                if self.ui.interaction.hovered != action {
                    self.ui.help.dismiss();
                    if let Some(SettingsAction::Hint(hint @ Hint::Tip(_))) = action {
                        if self.ui.drag.is_none() && self.ui.interaction.pressed.is_none() {
                            self.ui.help.tooltip = Some((hint, Instant::now() + HOVER_DELAY));
                            let window = window.clone();
                            promise::spawn::spawn_into_main_thread(async move {
                                smol::Timer::after(HOVER_DELAY).await;
                                window.invalidate();
                            })
                            .detach();
                        }
                    }
                }
            }
            MouseEventKind::Press(_)
            | MouseEventKind::VertWheel(_)
            | MouseEventKind::HorzWheel(_) => {
                if matches!(
                    event.kind,
                    MouseEventKind::VertWheel(_) | MouseEventKind::HorzWheel(_)
                ) {
                    self.ui.help.just_opened = None;
                }
                // An info icon can show help immediately. A disclosure
                // must go through the button's ordinary press/release path.
                if let (
                    MouseEventKind::Press(MousePress::Left),
                    Some(SettingsAction::Hint(hint @ Hint::Tip(_))),
                    false,
                ) = (&event.kind, action, over)
                {
                    self.ui.interaction.hovered = action;
                    self.ui.interaction.pressed = None;
                    self.ui.help.dismiss();
                    self.ui.help.tooltip = Some((hint, Instant::now()));
                    window.invalidate();
                    return true;
                }
                if self.ui.help.dismiss() {
                    window.invalidate();
                }
                // Never click through the bubble. Wheel events still scroll the page.
                if over && matches!(event.kind, MouseEventKind::Press(_)) {
                    self.ui.interaction.pressed = None;
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    pub(super) fn paint_hint_overlay(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        content_x: f32,
        max_width: f32,
    ) -> anyhow::Result<()> {
        if self.ui.open_dropdown.is_some() {
            self.ui.help.tooltip = None;
            return Ok(());
        }
        let Some(anchor) = self.ui.help.ready(Instant::now()) else {
            return Ok(());
        };
        let gap = self.ui_px(8.0);
        let top = self.content_scroll_area_top() + gap;
        let right = (content_x + max_width).min(self.dimensions.pixel_width as f32 - gap);
        let mut bounds = rect(
            content_x,
            top,
            right - content_x,
            self.content_bottom() - gap - top,
        );
        let icon = anchor.icon;
        if !bounds.intersects(&icon) || bounds.width() < self.ui_px(80.0) {
            return Ok(());
        }
        let card = self.floating_card_palette();
        let font = self.fonts.command_palette_font_with_size_and_weight(
            crate::native_settings::settings_font_size(&self.native_settings),
            400,
        )?;
        let SettingsAction::Hint(Hint::Tip(key)) = anchor.action else {
            return Ok(());
        };
        let mut text = crate::i18n::tr(key);
        if let Some(title) = &anchor.clipped_title {
            text = format!("{title} — {text}");
        }
        let (pad_x, pad_y) = (self.ui_px(20.0), self.ui_px(14.0));
        let line_height = self.metrics.cell_size.height as f32;
        let spacing = self.ui_px(4.0);
        let step = line_height + spacing;
        let room = (icon.min_y() - bounds.min_y()).max(bounds.max_y() - icon.max_y()) - gap;
        let capacity = ((room + spacing - 2.0 * pad_y) / step).floor() as usize;
        if capacity == 0 {
            return Ok(());
        }
        // Prefer a readable measure, then the full pane. On a narrow
        // window a long safety note can also borrow the sidebar's width.
        let mut width = self.ui_px(660.0).min(bounds.width());
        let mut lines = self.capped_lines(&font, &text, width - pad_x * 2.0, capacity + 1);
        if lines.len() > capacity {
            width = bounds.width();
            lines = self.capped_lines(&font, &text, width - pad_x * 2.0, capacity + 1);
        }
        if lines.len() > capacity {
            bounds = rect(
                gap,
                top,
                self.dimensions.pixel_width as f32 - gap * 2.0,
                bounds.height(),
            );
            width = bounds.width();
            let available = ((bounds.height() + spacing - 2.0 * pad_y) / step).floor() as usize;
            lines = self.capped_lines(&font, &text, width - pad_x * 2.0, available);
        }
        let text_width = lines
            .iter()
            .map(|s| self.measure_text_width(&font, s))
            .fold(0.0f32, f32::max);
        let width = (text_width.ceil() + pad_x * 2.0).min(width);
        let height = pad_y * 2.0 + step * lines.len() as f32 - spacing;
        let bubble = place_bubble(bounds, icon, width, height, pad_x, gap);
        let ctx = crate::ui::draw::DrawContext::new(
            self.render_state
                .as_ref()
                .context("settings render state")?,
            self.dimensions,
            &self.metrics,
        );
        let shadow = if card.is_dark() { 0.54 } else { 0.37 };
        let opacity = match self.ui.help.tooltip {
            Some((_, deadline)) if self.ui.help.focus.is_none() => {
                self.ui.motion.help_opacity(deadline)
            }
            _ => 1.0,
        };
        ctx.draw_elevated_surface(
            layers,
            2,
            bubble,
            card.control_bg.mul_alpha(opacity),
            card.control_border.mul_alpha(opacity),
            LinearRgba::with_components(0.0, 0.0, 0.0, shadow * opacity),
            self.ui_px(16.0),
        )?;
        for (index, line) in lines.iter().enumerate() {
            self.draw_text_on_layer(
                layers,
                2,
                &font,
                bubble.min_x() + pad_x,
                bubble.min_y() + pad_y + step * index as f32,
                line,
                card.text.mul_alpha(opacity),
                width - pad_x * 2.0,
            )?;
        }
        self.ui.help.bubble = Some(bubble);
        Ok(())
    }
}

fn place_bubble(bounds: RectF, icon: RectF, width: f32, height: f32, pad: f32, gap: f32) -> RectF {
    let x = (icon.min_x() - pad)
        .min(bounds.max_x() - width)
        .max(bounds.min_x());
    let above = icon.min_y() - gap - height;
    // On exceptionally short screens the full text can need more than
    // either side of its anchor. Keep it dismissible within the window.
    let below = icon.max_y() + gap;
    let prefer_above = icon.center().y > bounds.center().y || below + height > bounds.max_y();
    let y = if prefer_above && above >= bounds.min_y() {
        above
    } else {
        below.min(bounds.max_y() - height)
    };
    rect(x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Hint::{Details, Tip};

    #[test]
    fn late_repaints_cannot_show_a_previous_hint() {
        let mut help = Help::default();
        help.record(Tip("one"), rect(10.0, 20.0, 14.0, 14.0), None);
        help.record(Tip("two"), rect(10.0, 60.0, 14.0, 14.0), None);
        let now = Instant::now();
        help.tooltip = Some((Tip("one"), now + HOVER_DELAY));
        assert!(help.ready(now).is_none());
        help.tooltip = Some((Tip("two"), now + HOVER_DELAY * 2));
        assert!(help.ready(now + HOVER_DELAY).is_none());
        assert_eq!(
            help.ready(now + HOVER_DELAY * 2).unwrap().action,
            SettingsAction::Hint(Tip("two"))
        );
        assert!(help.dismiss());
        assert!(help.ready(now + HOVER_DELAY * 3).is_none());
        assert!(!help.dismiss());
    }

    #[test]
    fn menus_and_clipped_disclosures_share_the_visible_tab_order() {
        let mut help = Help::default();
        let language = SettingsAction::ToggleLanguageMenu;
        let renderer = SettingsAction::ToggleMainRendererMenu;
        let item = Details(Setting::RestoreOutput);
        help.record_button(language, rect(50., 10., 40., 20.));
        help.record_button(renderer, rect(50., 50., 40., 20.));
        help.focus_button(language);
        assert!(help.step(false, 0., 180.).is_some());
        assert_eq!(help.focused_button().unwrap().0, renderer);
        let mark = help.mark();
        help.record(item, rect(10., 130., 16., 16.), None);
        help.clip_since(mark, rect(0., 90., 100., 48.));
        assert!(help.step(false, 0., 180.).is_none());
        assert!(help.step(true, 0., 180.).is_some());
        assert_eq!(help.focused_button().unwrap().0, language);
        help.begin_frame();
        assert!(help.focused_button().is_none());
    }

    #[test]
    fn keyboard_details_keep_the_tab_order_across_expansion() {
        let mut help = Help::default();
        let output = Details(Setting::RestoreOutput);
        let resume = Details(Setting::ResumePrograms);
        help.record(output, rect(0.0, 10.0, 14.0, 14.0), None);
        help.record(resume, rect(0.0, 70.0, 14.0, 14.0), None);
        help.step(false, 0.0, 150.0);
        assert!(help.focused(output));
        assert!(help.ready(Instant::now()).is_none());
        assert!(!help.activate(&KeyCode::Char('x')));
        assert!(help.activate(&KeyCode::Char('\r')));
        assert_eq!(help.expanded, Some(Setting::RestoreOutput));
        assert!(!help.follow_opening(SettingsAction::Hint(Details(Setting::SessionServer)), 1.0));
        assert!(help.follow_opening(SettingsAction::Hint(Details(Setting::RestoreOutput)), 1.0));
        assert!(!help.follow_opening(SettingsAction::Hint(Details(Setting::RestoreOutput)), 1.0));
        assert!(help.ready(Instant::now()).is_none());
        assert!(help.focused(output));

        help.begin_frame();
        help.record(output, rect(0.0, 10.0, 14.0, 14.0), None);
        help.record(resume, rect(0.0, 280.0, 14.0, 14.0), None);
        assert!(help.step(false, 0.0, 150.0).unwrap() > 0.0);
        assert!(help.focused(resume));
        assert!(help.ready(Instant::now()).is_none());
        assert!(help.activate(&KeyCode::Char(' ')));
        assert_eq!(help.expanded, Some(Setting::ResumePrograms));
        assert!(help.ready(Instant::now()).is_none());
        assert!(help.escape());
        assert!(help.expanded.is_none());
        assert!(!help.focused(resume));
    }

    #[test]
    fn inline_details_outlive_hover_but_never_page_changes() {
        let mut help = Help::default();
        let setting = Setting::RestoreOutput;
        let details = Details(setting);
        help.record(details, rect(0.0, 20.0, 14.0, 14.0), None);
        let now = Instant::now();
        help.tooltip = Some((details, now + HOVER_DELAY));
        help.toggle(setting);
        assert!(help.ready(now + HOVER_DELAY).is_none());
        assert!(!help.focused(details));
        help.dismiss();
        assert_eq!(help.expanded, Some(setting));
        help.toggle(setting);
        assert!(help.expanded.is_none());
        help.toggle(setting);
        help.reset();
        assert!(help.expanded.is_none());
        assert!(help.step(false, 0.0, 200.0).is_none());
    }

    #[test]
    fn only_a_focused_disclosure_in_the_current_layout_can_be_activated() {
        let mut help = Help::default();
        let tip = Tip("ordinary");
        let icon = rect(0.0, 10.0, 14.0, 14.0);
        help.record(tip, icon, None);
        help.step(false, 0.0, 200.0);
        assert_eq!(
            help.ready(Instant::now()).unwrap().action,
            SettingsAction::Hint(tip)
        );
        assert!(!help.activate(&KeyCode::Char(' ')));
        assert!(help.escape());

        help.reset();
        help.record(Details(Setting::RestoreOutput), icon, None);
        help.step(false, 0.0, 200.0);
        help.begin_frame();
        assert!(!help.activate(&KeyCode::Char('\r')));
        assert!(help.expanded.is_none());
    }

    #[test]
    fn keyboard_starts_in_view_and_scrolls_in_both_directions() {
        let mut help = Help::default();
        help.record(Tip("before"), rect(0.0, -40.0, 14.0, 14.0), None);
        help.record(Tip("visible"), rect(0.0, 60.0, 14.0, 14.0), None);
        help.record(Tip("match"), rect(0.0, 150.0, 14.0, 14.0), None);
        help.record(Tip("below"), rect(0.0, 300.0, 14.0, 14.0), None);
        assert_eq!(help.step(false, 40.0, 200.0), Some(0.0));
        assert!(help.focused(Tip("visible")));
        assert_eq!(help.step(false, 40.0, 200.0), Some(0.0));
        assert!(help.focused(Tip("match")));
        assert!(help.step(false, 40.0, 200.0).unwrap() > 0.0);
        assert!(help.focused(Tip("below")));
        assert_eq!(help.step(false, 40.0, 200.0), None);
        help.dismiss();
        assert_eq!(help.step(true, 40.0, 200.0), Some(0.0));
        assert!(help.focused(Tip("match")));
        assert_eq!(help.step(true, 40.0, 200.0), Some(0.0));
        assert!(help.focused(Tip("visible")));
        assert!(help.step(true, 40.0, 200.0).unwrap() < 0.0);
        assert!(help.focused(Tip("before")));
    }

    #[test]
    fn a_relayout_uses_the_new_icon_and_drops_the_old_hit_box() {
        let mut help = Help::default();
        help.record(Tip("one"), rect(0.0, 100.0, 14.0, 14.0), None);
        help.step(false, 0.0, 200.0);
        help.bubble = Some(rect(0.0, 60.0, 100.0, 30.0));
        assert!(help.over_bubble(50.0, 72.0));
        help.begin_frame();
        assert!(!help.over_bubble(50.0, 72.0));
        assert!(help.ready(Instant::now()).is_none());
        help.record(Tip("one"), rect(60.0, 90.0, 14.0, 14.0), None);
        assert_eq!(help.ready(Instant::now()).unwrap().icon.min_x(), 60.0);
    }

    #[test]
    fn bubbles_flip_around_the_icon_and_stay_inside_the_viewport() {
        let bounds = rect(120.0, 40.0, 280.0, 360.0);
        let middle = rect(280.0, 200.0, 14.0, 14.0);
        assert!(bounds.contains_rect(&place_bubble(bounds, middle, 260.0, 320.0, 10.0, 4.0)));
        for x in [120.0, 300.0, 386.0] {
            for y in [40.0, 100.0, 175.0, 250.0, 386.0] {
                let icon = rect(x, y, 14.0, 14.0);
                let bubble = place_bubble(bounds, icon, 190.0, 114.0, 10.0, 4.0);
                assert!(bounds.contains_rect(&bubble));
                assert!(!bubble.intersects(&icon));
                assert_eq!(bubble.min_y() > y, icon.center().y <= bounds.center().y);
            }
        }
    }
}
