//! The settings pop-up owns input until it closes. Keep only action IDs
//! and geometry between frames. Labels always come from the live options.

use super::*;
use crate::termwindow::ui::glass::{paint_glass_edge_on, GlassEdge, GlassSurface};
use crate::ui::color::mix;
use window::RectF;

#[derive(Debug, Clone, Copy)]
struct Anchor {
    owner: SettingsDropdown,
    button: RectF,
    trigger: SettingsAction,
    amount: f32,
}

struct Choice {
    label: String,
    description: Option<String>,
    action: SettingsAction,
    selected: bool,
}

/// Dimensions for one paint, shared by hit testing, text and the glass.
struct MenuLayout {
    bounds: RectF,
    viewport: RectF,
    row_height: f32,
    inset_x: f32,
    inset_y: f32,
    radius: f32,
    check_x: f32,
    check_size: f32,
    label_x: f32,
    label_width: f32,
    notes: Vec<Vec<String>>,
}

impl MenuLayout {
    fn highlight(&self, position: f32) -> Option<RectF> {
        // Round off even a partly scrolled row inside the outer rim.
        let inside = self.bounds.inflate(-self.inset_x, -self.inset_x);
        rect(
            inside.min_x(),
            self.viewport.min_y() + position.round() + self.inset_y,
            inside.width(),
            self.row_height - self.inset_y * 2.0,
        )
        .intersection(&inside)
    }

    fn scroll_thumb(&self, scroll: &ScrollState, bar: f32, min_length: f32) -> Option<RectF> {
        let clearance = (self.radius * 0.75).ceil();
        let track = self.bounds.height() - 2.0 * clearance;
        let (y, height) = scroll.thumb_with_min(
            self.bounds.min_y() + clearance,
            track,
            min_length.min(track * 0.5),
        )?;
        Some(rect(self.bounds.max_x() - bar * 2.0, y, bar, height))
    }
}

#[derive(Clone, Copy, Debug)]
struct Marker {
    index: usize,
    top: f32,
    pressed: bool,
}

#[derive(Debug, Clone)]
pub(super) struct MenuState {
    anchor: Option<Anchor>,
    owner: Option<SettingsDropdown>,
    bounds: Option<RectF>,
    actions: Vec<SettingsAction>,
    current: Option<usize>,
    keyboard: Option<usize>,
    pointer: Option<(f32, f32)>,
    // Only inert geometry survives while the closed menu fades.
    marker: Option<Marker>,
    row_height: f32,
    scroll: ScrollState,
}

impl MenuState {
    pub(super) fn new() -> Self {
        Self {
            anchor: None,
            owner: None,
            bounds: None,
            actions: Vec::new(),
            current: None,
            keyboard: None,
            pointer: None,
            marker: None,
            row_height: 1.0,
            scroll: ScrollState::new(),
        }
    }

    pub(super) fn begin_frame(&mut self) {
        self.anchor = None;
    }

    pub(super) fn pointer_left_window(&mut self) {
        self.pointer = None;
    }

    pub(super) fn advance(&mut self, now: Instant) -> bool {
        self.owner.is_some() && self.scroll.advance_animation(now)
    }

    /// The card can still be fading, but its old choices must become
    /// inert on dismissal, even before the next paint.
    fn dismiss(&mut self) {
        self.owner = None;
        self.actions.clear();
        self.current = None;
        self.keyboard = None;
        self.pointer = None;
        self.scroll.scroll_by(0.0);
    }

    fn reset(&mut self) {
        self.dismiss();
        self.bounds = None;
        self.marker = None;
        self.scroll.reset();
    }

    /// The check marks the committed value. A single glass highlight follows
    /// browsing, returning to that value when the pointer leaves the menu.
    fn highlighted(&self, viewport: RectF) -> Option<usize> {
        if let Some((_, y)) = self
            .pointer
            .filter(|&(x, y)| crate::ui::contains(viewport, x, y))
        {
            let index = ((y - viewport.min_y() + self.scroll.offset.round()) / self.row_height)
                .floor() as usize;
            return (index < self.actions.len()).then_some(index);
        }
        self.keyboard.or(self.current)
    }

    fn move_marker(
        &mut self,
        motion: &mut motion::Motion,
        trigger: SettingsAction,
        viewport: RectF,
        pressed: Option<SettingsAction>,
    ) {
        self.marker = self.highlighted(viewport).map(|index| {
            let pressed = pressed == Some(self.actions[index]);
            let y = self.row_height * index as f32 - self.scroll.offset.round();
            // Leaving the menu can take the marker several rows back to
            // the check. Only skip travel for page jumps and hidden rows.
            let visible = |top: f32| top < viewport.height() && top + self.row_height > 0.;
            let animate = !pressed
                && visible(y)
                && self.marker.is_some_and(|old| {
                    visible(old.top) && (self.keyboard.is_none() || old.index.abs_diff(index) <= 2)
                });
            let movement = if !animate {
                motion::RowMove::Snap
            } else if self.keyboard.is_none()
                && self
                    .pointer
                    .is_none_or(|(x, y)| !crate::ui::contains(viewport, x, y))
            {
                motion::RowMove::Return
            } else {
                motion::RowMove::Follow
            };
            let top = motion.menu_row(
                trigger,
                index,
                motion::Span::new(y, y + self.row_height),
                movement,
            );
            Marker {
                index,
                top,
                pressed,
            }
        });
    }

    fn choice(&self, index: Option<usize>) -> Option<SettingsAction> {
        let index = index?;
        if self.current == Some(index) {
            return None;
        }
        self.actions.get(index).copied()
    }

    fn sync(&mut self, owner: SettingsDropdown, choices: &[Choice]) {
        if self.owner != Some(owner)
            || !self
                .actions
                .iter()
                .copied()
                .eq(choices.iter().map(|c| c.action))
        {
            self.reset();
            self.owner = Some(owner);
            self.actions.extend(choices.iter().map(|c| c.action));
        }
        self.current = choices.iter().position(|c| c.selected);
    }

    fn layout(&mut self, bounds: RectF, viewport: f32, row_height: f32) {
        let changed = self.bounds.is_none()
            || self.row_height != row_height
            || self.scroll.viewport_extent != viewport;
        self.bounds = Some(bounds);
        self.row_height = row_height;
        self.scroll
            .set_extents(viewport, row_height * self.actions.len() as f32);
        if changed {
            self.reveal(self.keyboard.or(self.current));
        }
    }

    fn reveal(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            let y = self.row_height * index as f32 - self.scroll.offset;
            let delta =
                rows::reveal_delta(y, y + self.row_height, 0.0, self.scroll.viewport_extent);
            self.scroll.scroll_by(delta);
        }
    }

    fn scroll_rows(&mut self, notches: i16, animate: bool) {
        let step = self.row_height.min(self.scroll.viewport_extent).max(1.0);
        let dest = (self.scroll.target_offset / step).round() - f32::from(notches);
        let target = (dest * step).clamp(0.0, self.scroll.max_offset());
        if animate {
            self.scroll.target_offset = target;
        } else {
            self.scroll.scroll_by(target - self.scroll.offset);
        }
    }

    fn wheel(&mut self, event: &MouseEvent, scale: f32, animate: bool) {
        // Keep high-resolution trackpad deltas. On X11 one physical tick
        // can mean five terminal lines, more than an entire short menu.
        if let Some(pixels) = crate::ui::precise_wheel_delta_pixels(event) {
            self.scroll.scroll_by(pixels);
        } else if let MouseEventKind::VertWheel(amount) = event.kind {
            if let Some(lines) = event.precise_wheel_lines {
                self.scroll
                    .scroll_by(crate::ui::wheel_travel_pixels(lines, scale));
            } else {
                self.scroll_rows(event.wheel_notches.unwrap_or(amount), animate);
            }
        }
    }

    fn navigate(&mut self, key: &KeyCode) -> bool {
        let Some(last) = self.actions.len().checked_sub(1) else {
            return false;
        };
        let page = (self.scroll.viewport_extent / self.row_height)
            .floor()
            .max(1.0) as usize;
        // Switching from pointer to keyboard navigation starts on the
        // visible highlight. Merely hovering still cannot commit a choice.
        let start = self
            .keyboard
            .or(self.marker.map(|m| m.index))
            .or(self.current);
        let next = match key {
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::DownArrow => start.map_or(0, |i| if i == last { 0 } else { i + 1 }),
            KeyCode::UpArrow => start.map_or(last, |i| i.checked_sub(1).unwrap_or(last)),
            KeyCode::PageUp => start.unwrap_or(0).saturating_sub(page),
            KeyCode::PageDown => (start.unwrap_or(0) + page).min(last),
            _ => return false,
        };
        self.keyboard = Some(next);
        self.pointer = None;
        self.reveal(Some(next));
        true
    }
}

/// Fit on the side that can show the whole list, preferring below. If both
/// sides need scrolling, use the roomier one and avoid partial rows at rest.
fn place_menu(
    area: RectF,
    button: RectF,
    width: f32,
    rows: usize,
    row_height: f32,
    padding: f32,
    gap: f32,
) -> (RectF, bool) {
    let below = area.max_y() - button.max_y() - gap;
    let above = button.min_y() - area.min_y() - gap;
    let pad = padding * 2.0;
    let full = row_height * rows as f32 + pad;
    let up = full > below && above > below;
    let available = if up { above } else { below };
    let visible = ((available - pad) / row_height).floor().max(1.0);
    let height = (visible * row_height + pad).min(full).min(area.height());
    let width = width.min(area.width());
    let x = (button.max_x() - width)
        .max(area.min_x())
        .min(area.max_x() - width);
    let y = if up {
        button.min_y() - gap - height
    } else {
        button.max_y() + gap
    };
    (
        rect(
            x,
            y.max(area.min_y()).min(area.max_y() - height),
            width,
            height,
        ),
        up,
    )
}

impl SettingsWindow {
    fn menu_choices(&self, owner: SettingsDropdown) -> Vec<Choice> {
        if let SettingsDropdown::PluginBackground(key) = owner {
            return self
                .plugin_background_options(key)
                .into_iter()
                .map(|(label, note, action, selected)| Choice {
                    label,
                    description: Some(note),
                    action,
                    selected,
                })
                .collect();
        }
        self.dropdown_menu_options(owner)
            .into_iter()
            .map(|(label, action, selected)| Choice {
                label,
                description: None,
                action,
                selected,
            })
            .collect()
    }

    pub(super) fn close_dropdown(&mut self) {
        self.menu_repaint = None;
        self.ui.open_dropdown = None;
        self.ui.menu.dismiss();
        self.ui.interaction.pressed = None;
        self.ui.interaction.hovered = None;
    }

    fn select_menu_option(&mut self, index: Option<usize>, window: &Window) {
        let choice = self.ui.menu.choice(index);
        self.close_dropdown();
        if let Some(action) = choice {
            self.perform_action(action, window);
        }
    }

    pub(super) fn dropdown_key(&mut self, event: &KeyEvent, window: &Window) -> bool {
        let Some(owner) = self.ui.open_dropdown else {
            return false;
        };
        if event
            .modifiers
            .intersects(Modifiers::SUPER | Modifiers::CTRL | Modifiers::ALT)
        {
            return false;
        }
        if matches!(event.key, KeyCode::Char('\u{1b}' | '\t')) {
            let tab = event.key == KeyCode::Char('\t');
            if tab {
                if let Some(anchor) = self.ui.menu.anchor {
                    self.ui.help.focus_button(anchor.trigger);
                }
            }
            self.close_dropdown();
            // Continue the normal Tab traversal from the trigger.
            return !tab;
        }
        // A key can arrive between the click and the first paint.
        if self.ui.menu.owner != Some(owner) {
            self.ui.menu.sync(owner, &self.menu_choices(owner));
        }
        if self.ui.menu.navigate(&event.key) {
            self.ui.interaction.hovered = None;
        } else if matches!(event.key, KeyCode::Char('\r' | ' ')) {
            self.select_menu_option(self.ui.menu.keyboard, window);
        }
        true
    }

    pub(super) fn dropdown_mouse(
        &mut self,
        event: &MouseEvent,
        window: &Window,
        action: Option<SettingsAction>,
    ) -> bool {
        let inside = self.ui.menu.bounds.is_some_and(|bounds| {
            crate::ui::contains(bounds, event.coords.x as f32, event.coords.y as f32)
        });
        let Some(owner) = self.ui.open_dropdown else {
            // A queued release can still hit the previous frame's menu.
            if inside
                && matches!(
                    event.kind,
                    MouseEventKind::Press(_) | MouseEventKind::Release(_)
                )
            {
                self.ui.interaction.pressed = None;
                return true;
            }
            return false;
        };
        let item = action.filter(|a| {
            inside && self.ui.menu.owner == Some(owner) && self.ui.menu.actions.contains(a)
        });
        // A stationary pointer can change rows while the list scrolls.
        let had_pointer = self.ui.menu.pointer.is_some();
        self.ui.menu.pointer = inside.then_some((event.coords.x as f32, event.coords.y as f32));
        match event.kind {
            MouseEventKind::Press(_) if !inside => {
                self.close_dropdown();
            }
            MouseEventKind::Press(MousePress::Left) => {
                self.ui.menu.keyboard = None;
                self.ui.menu.scroll.scroll_by(0.0);
                self.ui.interaction.pressed = item;
                self.ui.interaction.hovered = item;
            }
            MouseEventKind::Release(MousePress::Left) => {
                let pressed = self.ui.interaction.pressed.take();
                if let Some(action) = item.filter(|&a| Some(a) == pressed) {
                    let index = self.ui.menu.actions.iter().position(|&a| a == action);
                    self.select_menu_option(index, window);
                }
            }
            MouseEventKind::VertWheel(_) | MouseEventKind::HorzWheel(_) => {
                if !inside {
                    self.close_dropdown();
                    window.invalidate();
                    return false;
                }
                self.ui.menu.keyboard = None;
                self.ui.interaction.hovered = None;
                self.ui.interaction.pressed = None;
                let scale = self.ui_scale();
                self.ui.menu.wheel(event, scale, self.ui.motion.enabled());
            }
            MouseEventKind::Move => {
                if self.ui.menu.keyboard.take().is_none()
                    && self.ui.interaction.hovered == item
                    && (item.is_some() || (!inside && !had_pointer))
                {
                    return true;
                }
                self.ui.interaction.hovered = item;
                window.set_cursor(Some(if item.is_some() {
                    MouseCursor::Hand
                } else {
                    MouseCursor::Arrow
                }));
            }
            _ => return true,
        }
        window.invalidate();
        true
    }

    pub(super) fn menu_button_rect(&self, x: f32, y: f32, width: f32, value: &str) -> RectF {
        let natural = self.measure_text_width(&self.control_font, value) + self.ui_px(88.0);
        let button = natural.ceil().max(self.ui_px(208.0)).min(width.max(0.0));
        rect(x + width - button, y, button, self.ui_px(CONTROL_HEIGHT))
    }

    pub(super) fn paint_menu_button(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        pill: RectF,
        label: &str,
        owner: SettingsDropdown,
        action: SettingsAction,
        enabled: bool,
    ) -> anyhow::Result<()> {
        if pill.width() <= 0.0 {
            return Ok(());
        }
        let palette = self.palette();
        let open = enabled && self.ui.open_dropdown == Some(owner);
        let pressed = enabled && self.ui.interaction.pressed == Some(action);
        let hovered = enabled && self.ui.interaction.hovered == Some(action);
        let focused = enabled && self.ui.help.button_focused(action);
        let amount = self.ui.motion.menu(action, open);
        let over = self.ui.motion.hover(action, hovered || pressed);
        if enabled {
            self.ui_context.push(pill, WidgetKind::Button, action);
            self.ui.help.record_button(action, pill);
            if open || (self.ui.open_dropdown.is_none() && amount > 0.0) {
                self.ui.menu.anchor = Some(Anchor {
                    owner,
                    button: pill,
                    trigger: action,
                    amount,
                });
            }
        }

        let accent = self.frame_palette().accent;
        // The value stays on the page. Only the floating menu uses glass.
        let fill = mix(
            palette.control_bg,
            if pressed {
                palette.control_pressed_bg
            } else {
                palette.control_hover_bg
            },
            amount.max(over),
        );
        let border = if focused {
            accent
        } else if self.native_settings.accessibility.show_button_shapes || self.menu_high_contrast()
        {
            palette.control_border
        } else {
            palette
                .control_border
                .mul_alpha(if palette.is_dark { 0.42 } else { 0.62 })
        };
        self.draw_rounded_frame(
            layers,
            0,
            pill.min_x(),
            pill.min_y(),
            pill.width(),
            pill.height(),
            fill,
            border,
            pill.height() * 0.5,
        )?;
        let arrow = self.ui_px(26.0).min(pill.width() * 0.65);
        let margin = self.ui_px(20.0).min((pill.width() - arrow) / 2.0);
        let arrow_x = pill.max_x() - margin - arrow;
        self.paint_chevron(
            layers,
            rect(arrow_x, pill.center().y - arrow / 2.0, arrow, arrow),
            1.0 + 2.0 * amount,
            mix(palette.secondary_text, accent, amount),
        )?;
        let budget = (arrow_x - pill.min_x() - margin - self.ui_px(12.0)).max(0.0);
        self.draw_text(
            layers,
            &self.control_font,
            pill.min_x() + margin,
            self.control_text_y(pill.min_y(), pill.height()),
            label,
            if enabled {
                palette.text
            } else {
                palette.muted_text
            },
            budget,
        )
    }
}

impl SettingsWindow {
    fn menu_layout(&self, anchor: Anchor, area: RectF, choices: &[Choice]) -> Option<MenuLayout> {
        // Concentric corners, including the first and last choices.
        let inset_x = self.ui_px(DROPDOWN_HOVER_INSET_X).round();
        let inset_y = self.ui_px(DROPDOWN_HOVER_INSET_Y).round();
        let padding = (inset_x - inset_y).max(0.0);
        if choices.is_empty() || area.height() <= 2.0 * padding || area.width() < 1.0 {
            return None;
        }
        let font = &self.control_font;
        let body = &self.body_font;
        let inset = self.ui_px(32.0);
        let check = self.ui_px(30.0);
        let label_inset = inset + check + self.ui_px(12.0);
        let reserved = inset + label_inset;
        // Let a short explanation fit in one line without making long
        // localized notes stretch the pop-up across the entire window.
        let note_width = self
            .ui_px(840.0)
            .min((area.width() * 0.76 - reserved).max(self.ui_px(540.0)));
        let widest = choices
            .iter()
            .map(|choice| {
                let title = self.measure_text_width(font, &choice.label).ceil();
                let note = choice
                    .description
                    .as_ref()
                    .map_or(0.0, |s| self.measure_text_width(body, s).min(note_width));
                title.max(note)
            })
            .fold(0.0, f32::max);
        let width = (widest + reserved + 2.0)
            .max(anchor.button.width())
            .max(self.ui_px(308.0))
            .ceil()
            .min(area.width());
        let room = (width - reserved).max(1.0);
        let notes: Vec<Vec<String>> = choices
            .iter()
            .map(|c| {
                c.description.as_ref().map_or_else(Vec::new, |note| {
                    self.capped_lines(body, note, room, usize::MAX)
                })
            })
            .collect();
        let line = self.description_line_step();
        let extra = notes.iter().map(Vec::len).max().unwrap_or(0) as f32 * line;
        let single = self.dropdown_row_height().max(self.ui_px(64.0));
        let row_height = (single + extra).ceil();
        let gap = self.ui_px(12.0).round();
        let (mut bounds, up) = place_menu(
            area,
            anchor.button,
            width,
            choices.len(),
            row_height,
            padding,
            gap,
        );
        let shift = (1.0 - anchor.amount) * gap;
        bounds.origin.y = (bounds.min_y() + if up { shift } else { -shift })
            .round()
            .max(area.min_y())
            .min(area.max_y() - bounds.height());
        let viewport = rect(
            bounds.min_x(),
            bounds.min_y() + padding,
            width,
            bounds.height() - padding * 2.0,
        );

        Some(MenuLayout {
            bounds,
            viewport,
            row_height,
            inset_x,
            inset_y,
            radius: (single.ceil() * 0.5 - inset_y).round() + inset_x,
            check_x: bounds.min_x() + inset,
            check_size: check,
            label_x: bounds.min_x() + label_inset,
            label_width: room,
            notes,
        })
    }

    pub(super) fn menu_high_contrast(&self) -> bool {
        matches!(
            self.effective_appearance(),
            Appearance::DarkHighContrast | Appearance::LightHighContrast
        )
    }

    /// Use the same light, shaded ends and colour correction as the
    /// main window's context menu. Only one row carries this highlight.
    fn paint_menu_marker(
        &self,
        items: &mut TripleLayerQuadAllocator<'_>,
        layout: &MenuLayout,
        card: &crate::ui::UiPalette,
        mark: Marker,
    ) -> anyhow::Result<()> {
        let Some(bounds) = layout.highlight(mark.top) else {
            return Ok(());
        };
        let bounds = bounds.round();
        let radius = (layout.radius - layout.inset_x).min(bounds.height() * 0.5);
        let ground = card.control_bg;
        let step = if mark.pressed {
            0.14
        } else if card.is_dark() {
            0.10
        } else {
            0.08
        };
        let edge = GlassEdge::over(ground);
        let contrast = self.menu_high_contrast();
        let fill = mix(ground, card.text, step);
        let drawn = if contrast {
            fill
        } else {
            edge.fill(fill, ground, self.glass_mixes_linear())
        };
        self.draw_rounded_frame(
            items,
            DROPDOWN_LAYER,
            bounds.min_x(),
            bounds.min_y(),
            bounds.width(),
            bounds.height(),
            drawn,
            if contrast { card.control_border } else { drawn },
            radius,
        )?;
        // Soften the outline on a near-white card to distinguish it from a text field.
        let strength = if edge == GlassEdge::Light { 0.55 } else { 1.0 };
        paint_glass_edge_on(
            self,
            items,
            DROPDOWN_LAYER,
            bounds,
            radius,
            edge,
            !contrast,
            contrast,
            drawn,
            ground,
            strength,
        )
    }

    fn paint_menu_rows(
        &mut self,
        items: &mut TripleLayerQuadAllocator<'_>,
        layout: &MenuLayout,
        card: &crate::ui::UiPalette,
        choices: &[Choice],
        interactive: bool,
    ) -> anyhow::Result<()> {
        let marker = self.ui.menu.marker;
        if let Some(mark) = marker {
            self.paint_menu_marker(items, layout, card, mark)?;
        }
        let note_color = if self.menu_high_contrast() {
            card.secondary_text
        } else {
            mix(card.control_bg, card.text, 0.74)
        };
        let line = self.description_line_step();
        let offset = self.ui.menu.scroll.offset.round();
        let first = (offset / layout.row_height).floor() as usize;
        for (index, choice) in choices.iter().enumerate().skip(first) {
            let y = layout.viewport.min_y() + layout.row_height * index as f32 - offset;
            let row = rect(
                layout.viewport.min_x(),
                y,
                layout.viewport.width(),
                layout.row_height,
            );
            let Some(hit) = row.intersection(&layout.viewport) else {
                break;
            };
            if interactive {
                self.ui_context.push(hit, WidgetKind::Button, choice.action);
            }
            // Centre each title together with its own wrapped explanation.
            let notes = &layout.notes[index];
            let single = layout.row_height - notes.len() as f32 * line;
            let title_y = self.control_text_y(y, single);
            let active = choice.selected || marker.is_some_and(|mark| mark.index == index);
            self.draw_text_on_layer(
                items,
                DROPDOWN_LAYER,
                &self.control_font,
                layout.label_x,
                title_y,
                &choice.label,
                if active {
                    card.text
                } else {
                    card.secondary_text
                },
                layout.label_width,
            )?;
            for (i, note) in notes.iter().enumerate() {
                self.draw_text_on_layer(
                    items,
                    DROPDOWN_LAYER,
                    &self.body_font,
                    layout.label_x,
                    title_y + (i + 1) as f32 * line,
                    note,
                    note_color,
                    layout.label_width,
                )?;
            }
            if choice.selected {
                self.draw_svg_icon(
                    items,
                    SvgIcon::Check,
                    layout.check_x,
                    y + (single - layout.check_size) / 2.0,
                    layout.check_size,
                    card.accent,
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn paint_open_dropdown_overlay(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
    ) -> anyhow::Result<()> {
        let margin = self.ui_px(12.0);
        let top = self.content_scroll_area_top() + margin;
        let area = rect(
            margin,
            top,
            (self.dimensions.pixel_width as f32 - margin * 2.0).max(0.0),
            (self.content_bottom() - margin - top).max(0.0),
        );
        let Some(anchor) = self.ui.menu.anchor.filter(|a| area.intersects(&a.button)) else {
            self.ui.open_dropdown = None;
            self.ui.menu.reset();
            return Ok(());
        };
        let choices = self.menu_choices(anchor.owner);
        let Some(layout) = self.menu_layout(anchor, area, &choices) else {
            self.ui.open_dropdown = None;
            self.ui.menu.reset();
            return Ok(());
        };
        let bounds = layout.bounds;
        let viewport = layout.viewport;

        let interactive = self.ui.open_dropdown == Some(anchor.owner);
        if interactive {
            if self.ui.menu.owner != Some(anchor.owner) {
                self.ui.content_scroll.scroll_by(0.0);
            }
            self.ui.menu.sync(anchor.owner, &choices);
            self.ui
                .menu
                .layout(bounds, viewport.height(), layout.row_height);
            self.ui.menu.move_marker(
                &mut self.ui.motion,
                anchor.trigger,
                viewport,
                self.ui.interaction.pressed,
            );
        } else {
            self.ui.menu.dismiss();
            self.ui.menu.bounds = Some(bounds);
        }

        // Settle the opaque surface before the labels come in. During
        // dismissal, remove the labels first so two sets of text never
        // compete for the same pixels.
        let surface_alpha = (anchor.amount * 3.0).min(1.0);
        let content_alpha = ((anchor.amount * 3.0 - 1.0) * 0.5).clamp(0.0, 1.0);
        let mut surface = HeapQuadAllocator::default();
        let mut card_layers = TripleLayerQuadAllocator::Heap(&mut surface);
        let card = self.paint_dropdown_card(&mut card_layers, bounds, layout.radius)?;
        let mut list = HeapQuadAllocator::default();
        self.paint_menu_rows(
            &mut TripleLayerQuadAllocator::Heap(&mut list),
            &layout,
            &card,
            &choices,
            interactive && content_alpha > 0.0,
        )?;
        let clip = |r: RectF| {
            crate::quad::QuadClipRect::from_top_left_pixels(
                r.min_x(),
                r.min_y(),
                r.max_x(),
                r.max_y(),
                &self.dimensions,
            )
        };
        list.apply_to_clipped(&mut card_layers, clip(viewport), content_alpha)?;
        let bar = self.ui_px(4.0).round().max(2.0);
        if let Some(thumb) = layout.scroll_thumb(&self.ui.menu.scroll, bar, self.ui_px(32.0)) {
            self.draw_rounded_rect(
                &mut card_layers,
                DROPDOWN_LAYER,
                thumb.min_x(),
                thumb.min_y(),
                thumb.width(),
                thumb.height(),
                card.secondary_text.mul_alpha(0.48 * content_alpha),
                bar / 2.0,
            )?;
        }
        if surface_alpha >= 1.0 {
            surface.apply_to(layers)
        } else {
            let clip = clip(rect(
                0.,
                self.content_scroll_area_top(),
                self.dimensions.pixel_width as f32,
                self.content_viewport_extent(),
            ));
            surface.apply_to_clipped(layers, clip, surface_alpha)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(count: usize, current: Option<usize>) -> Vec<Choice> {
        (0..count)
            .map(|i| Choice {
                label: i.to_string(),
                description: None,
                action: SettingsAction::SetDefaultShell(Some(i)),
                selected: current == Some(i),
            })
            .collect()
    }

    #[test]
    fn placement_prefers_below_then_above_and_fits_the_window() {
        let area = rect(6., 43., 500., 300.);
        let layout =
            |y, count| place_menu(area, rect(396., y, 100., 28.), 175., count, 32., 6., 6.);
        assert_eq!(layout(59., 7), (rect(321., 93., 175., 236.), false));
        assert_eq!(layout(300., 7), (rect(321., 58., 175., 236.), true));
        for width in [10., 200., 800.] {
            for y in 43..315 {
                let anchor = rect(20., y as f32, 200., 28.);
                let (card, up) = place_menu(area, anchor, width, 500, 32., 6., 6.);
                assert!(card.min_x() >= area.min_x() && card.max_x() <= area.max_x());
                assert!(card.min_y() >= area.min_y() && card.max_y() <= area.max_y());
                assert!(if up {
                    card.max_y() < anchor.min_y()
                } else {
                    card.min_y() > anchor.max_y()
                });
                assert_eq!((card.height() - 12.) % 32., 0.);
            }
        }
    }

    #[test]
    fn cancelling_then_reopening_before_the_fade_ends_discards_the_pending_choice() {
        let mut menu = MenuState::new();
        let options = choices(7, Some(2));
        let owner = SettingsDropdown::DefaultShell;
        menu.sync(owner, &options);
        assert_eq!(menu.choice(menu.keyboard), None);
        assert_eq!(menu.choice(Some(2)), None);
        assert!(menu.navigate(&KeyCode::DownArrow));
        assert_eq!(menu.choice(menu.keyboard), Some(options[3].action));
        menu.dismiss();
        assert_eq!(menu.choice(Some(3)), None);
        menu.sync(owner, &options);
        assert_eq!(menu.keyboard, None);
        assert_eq!(menu.choice(menu.keyboard), None);
        assert!(menu.navigate(&KeyCode::UpArrow));
        assert_eq!(menu.keyboard, Some(1));
    }

    #[test]
    fn a_short_menu_scrolls_to_the_selection_and_keeps_keyboard_focus_visible() {
        let mut menu = MenuState::new();
        let options = choices(301, Some(270));
        menu.sync(SettingsDropdown::DefaultShell, &options);
        let bounds = rect(10., 50., 180., 140.);
        menu.layout(bounds, 128., 32.);
        assert_eq!(menu.scroll.offset + 128., 271. * 32.);
        for (key, index) in [
            (KeyCode::End, 300),
            (KeyCode::DownArrow, 0),
            (KeyCode::PageDown, 4),
            (KeyCode::Home, 0),
            (KeyCode::UpArrow, 300),
            (KeyCode::PageUp, 296),
        ] {
            assert!(menu.navigate(&key));
            assert_eq!(menu.choice(menu.keyboard), Some(options[index].action));
            let y = index as f32 * 32. - menu.scroll.offset;
            assert!(y >= 0.0 && y + 32. <= 128.);
        }
        menu.layout(bounds, 50., 44.);
        let y = 296. * 44. - menu.scroll.offset;
        assert!(y >= 0. && y + 44. <= 50.);
    }

    #[test]
    fn a_stationary_pointer_tracks_wheel_rows_and_hands_off_to_the_keyboard() {
        let mut menu = MenuState::new();
        let mut motion = motion::Motion::default();
        let trigger = SettingsAction::ToggleLanguageMenu;
        let viewport = rect(20., 100., 180., 96.);
        menu.sync(SettingsDropdown::Language, &choices(7, Some(0)));
        menu.layout(viewport, 96., 32.);
        menu.pointer = Some((80., 145.));
        assert_eq!(menu.highlighted(viewport), Some(1));
        menu.scroll_rows(-1, true);
        menu.scroll_rows(-1, true);
        assert_eq!(menu.scroll.offset, 0.);
        assert_eq!(menu.scroll.target_offset, 64.);
        let start = Instant::now();
        for i in 1..=30 {
            menu.advance(start + Duration::from_millis(16 * i));
        }
        assert_eq!(menu.scroll.offset, 64.);
        assert_eq!(menu.highlighted(viewport), Some(3));
        menu.scroll_rows(1, false);
        assert_eq!(menu.scroll.offset, 32.);
        menu.move_marker(&mut motion, trigger, viewport, None);
        assert_eq!(menu.marker.unwrap().index, 2);
        assert!(menu.choice(menu.keyboard).is_none());
        assert!(menu.navigate(&KeyCode::DownArrow));
        assert_eq!(menu.keyboard, Some(3));
        assert_eq!(menu.highlighted(viewport), Some(3));
        menu.dismiss();
        assert!(menu.marker.is_some());
        assert!(menu.choice(Some(3)).is_none());
        menu.reset();
        assert!(menu.marker.is_none());
    }

    #[test]
    fn pointer_exit_returns_across_visible_rows_and_can_reverse_midway() {
        let mut menu = MenuState::new();
        let mut motion = motion::Motion::default();
        let start = Instant::now();
        let viewport = rect(20., 100., 180., 224.);
        menu.sync(SettingsDropdown::Language, &choices(7, Some(1)));
        menu.layout(viewport, viewport.height(), 32.);
        let mut frame = |ms, pointer| {
            motion.begin(start + Duration::from_millis(ms), true, None);
            menu.pointer = pointer;
            menu.move_marker(
                &mut motion,
                SettingsAction::ToggleLanguageMenu,
                viewport,
                None,
            );
            (menu.marker.unwrap().top, motion.finish())
        };

        let last = Some((80., 308.));
        assert_eq!(frame(0, None), (32., false));
        let (top, moving) = frame(16, last);
        assert!(moving && top > 32. && top < 64.);
        assert_eq!(frame(300, last), (192., false));
        let (top, moving) = frame(310, None);
        assert!(moving && top > 160. && top < 192.);
        let mid = frame(370, None);
        assert!(mid.1 && mid.0 > 32. && mid.0 < top);
        assert_eq!(frame(370, last), mid);
        assert_eq!(frame(630, last), (192., false));
        assert_eq!(frame(640, None), (top, true));
        assert_eq!(frame(900, None), (32., false));
        assert_eq!(menu.current, Some(1));
        assert_eq!(menu.choice(menu.keyboard), None);
    }

    #[test]
    fn page_jumps_and_offscreen_checks_do_not_sweep_the_menu() {
        let mut menu = MenuState::new();
        let mut motion = motion::Motion::default();
        let viewport = rect(20., 100., 180., 128.);
        menu.sync(SettingsDropdown::Language, &choices(12, Some(0)));
        menu.layout(viewport, viewport.height(), 32.);
        let now = Instant::now();
        let mut frame = |menu: &mut MenuState| {
            motion.begin(now, true, None);
            menu.move_marker(
                &mut motion,
                SettingsAction::ToggleLanguageMenu,
                viewport,
                None,
            );
            (menu.marker.unwrap().top, motion.finish())
        };

        assert_eq!(frame(&mut menu), (0., false));
        assert!(menu.navigate(&KeyCode::End));
        assert_eq!(frame(&mut menu), (96., false));
        menu.keyboard = None;
        menu.pointer = Some((80., 114.));
        assert_eq!(frame(&mut menu), (96., true));
        menu.pointer_left_window();
        assert_eq!(frame(&mut menu), (-256., false));
        menu.pointer = Some((80., 114.));
        assert_eq!(frame(&mut menu), (0., false));
    }

    #[test]
    fn scrolled_glass_and_thumb_stay_inside_the_rounded_rim() {
        let layout = MenuLayout {
            bounds: rect(0., 0., 180., 134.),
            viewport: rect(0., 3., 180., 128.),
            row_height: 32.,
            inset_x: 5.,
            inset_y: 2.,
            radius: 19.,
            check_x: 16.,
            check_size: 15.,
            label_x: 37.,
            label_width: 127.,
            notes: Vec::new(),
        };
        assert_eq!(layout.highlight(0.), Some(rect(5., 5., 170., 28.)));
        assert_eq!(layout.highlight(96.), Some(rect(5., 101., 170., 28.)));
        assert!(layout.highlight(-32.).is_none());
        let mut scroll = ScrollState::new();
        scroll.set_extents(128., 320.);
        for y in -31..=127 {
            scroll.scroll_by(1.);
            if let Some(mark) = layout.highlight(y as f32) {
                assert!(mark.min_y() >= 5. && mark.max_y() <= 129.);
            }
            let thumb = layout.scroll_thumb(&scroll, 2., 16.).unwrap();
            assert!(thumb.min_y() >= 14. && thumb.max_y() <= 120.);
            assert!(thumb.min_x() > 175. && thumb.max_x() < 180.);
        }
    }

    #[test]
    fn replacing_the_options_cannot_reuse_an_old_index() {
        let mut menu = MenuState::new();
        let owner = SettingsDropdown::Language;
        menu.sync(owner, &choices(3, None));
        assert!(menu.navigate(&KeyCode::UpArrow));
        assert_eq!(menu.keyboard, Some(2));
        menu.sync(owner, &choices(1, Some(0)));
        assert_eq!(menu.choice(menu.keyboard), None);
        assert_eq!(menu.keyboard, None);
        menu.sync(owner, &[]);
        assert!(!menu.navigate(&KeyCode::DownArrow));
    }
}
