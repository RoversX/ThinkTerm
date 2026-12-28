//! Short preference rows can share a card with full-width explanations.
//! Callers opt in here. Status, warnings and other dynamic strings continue
//! to use the inline rows, without guessing from the text or its length.

use super::*;

pub(super) enum Control {
    Switch(bool, SettingsAction),
    Value(String),
    Input(String, &'static str, SettingsAction),
    Segments(Vec<(String, SettingsAction)>, usize),
    Stepper {
        value: f64,
        display: Option<String>,
        reset: SettingsAction,
        decrease: SettingsAction,
        increase: SettingsAction,
    },
    Dropdown(SettingsDropdown, SettingsAction, String),
}

impl RowCursor {
    pub(super) fn band_end(&self, window: &SettingsWindow) -> f32 {
        self.y - window.ui_px(28.0)
    }

    pub(super) fn extend(&mut self, extra: f32) {
        self.y += extra;
        self.bottom += extra;
    }

    /// Inline rows start below their rule, while a band includes its own
    /// padding. Leave the regular inset ready for either kind of next row.
    pub(super) fn band(&mut self, window: &SettingsWindow, height: f32) -> f32 {
        let inset = window.ui_px(12.0);
        let rule_gap = window.ui_px(28.0);
        let y = if self.rule() {
            self.band_end(window)
        } else {
            self.y - window.settings_card_top_padding() + inset
        };
        let end = y + height;
        self.y = end + rule_gap;
        self.bottom = end + inset - window.settings_card_bottom_padding();
        self.rows += 1;
        y
    }
}

impl SettingsWindow {
    /// Title, optional help, and the existing control, sharing a centre line.
    /// A long translated choice can borrow unused space from the title.
    pub(super) fn paint_preference(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        area @ (x, width): (f32, f32),
        item: Setting,
        control: Control,
    ) -> anyhow::Result<()> {
        let label = crate::i18n::tr(item.key());
        let hint = item.hint();
        let tile = item.tile(self.ui.row_search.active());
        let band = self.compact_row_step();
        let draw_rule = rows.rule();
        let gap = self.ui_px(24.0);
        let height = self.ui_px(CONTROL_HEIGHT);
        let mut available = width;
        if tile.is_some() {
            available -= self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
        }
        let label_space = self.measure_text_width(&self.ui_font, &label) + self.help_width(hint);
        let needed = match &control {
            Control::Input(..) => (available * 0.42).max(self.ui_px(380.0)),
            Control::Segments(options, _) => self.segmented_control_natural_width(options),
            Control::Stepper { display, .. } => {
                let text = display
                    .as_ref()
                    .map(|s| self.measure_text_width(&self.ui_font, s))
                    .unwrap_or(0.0);
                self.stepper_width(available, text) + self.ui_px(CONTROL_HEIGHT + 14.0)
            }
            _ => 0.0,
        };
        // Keep translated option names readable. If necessary reserve a
        // second line for the control, never for a hover or focus change.
        let stacked = needed > 0.0 && label_space + gap + needed > available;
        let offset = if stacked {
            let lines = self.preference_title_lines(&label, hint, available);
            // Both rows are centred in their bands. Allow the last
            // title line and the first control line to grow with the font.
            let control_height = if matches!(&control, Control::Segments(..)) {
                self.segmented_control_height()
            } else {
                height
            };
            let text_height = self.metrics.cell_size.height as f32;
            height.max((text_height + control_height) / 2.).ceil()
                + self.ui_px(10.0)
                + self.description_line_step() * lines.len().saturating_sub(1) as f32
        } else {
            0.0
        };
        let y = rows.band(self, band + offset);
        // Numbered markers refer to the typography diagram above this
        // card. A search result has no diagram and keeps its ordinary tile.
        let diagram = !self.ui.row_search.active();
        if draw_rule && !(diagram && matches!(item, Setting::TabWidth(_))) {
            let inset = if tile.is_none()
                || (diagram && item == Setting::TextSize(ChromeFontArea::Settings))
            {
                0.0
            } else {
                self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP)
            };
            self.paint_separator(layers, x + inset, y, width - inset)?;
        }
        let (x, width) = match (item, tile) {
            (Setting::TextSize(area), _) if diagram => {
                let badge = self.ui_px(ROW_BADGE_SIDE).round();
                let offset = (self.ui_px(ROW_TILE_SIDE) - badge) / 2.0;
                let index = TYPOGRAPHY_FONT_AREAS
                    .iter()
                    .position(|&a| a == area)
                    .unwrap();
                self.paint_number_badge(
                    layers,
                    x + offset.round(),
                    y + ((band - badge) / 2.0).round(),
                    badge,
                    index + 1,
                )?;
                (x + width - available, available)
            }
            (Setting::TabWidth(_), _) if diagram => (x + width - available, available),
            (Setting::Material, _) if self.window_is_glass() => {
                let side = self.ui_px(ROW_TILE_SIDE).round();
                let top = (y + (band - side) / 2.0).round();
                let sample = self
                    .render_state
                    .as_ref()
                    .context("settings render state")?
                    .glyph_cache
                    .borrow_mut()
                    .cached_settings_backdrop(
                        side as usize,
                        side as usize,
                        (side * 0.25).round() as usize,
                        self.see_through_preview(),
                        self.palette().is_dark,
                    )?
                    .texture_coords();
                self.draw_picture_rect(layers, 0, sample, x, top, side, side)?;
                (x + width - available, available)
            }
            (_, Some((icon, color))) => {
                self.paint_band_tile(layers, x, y, band, width, icon, color)?
            }
            (_, None) => (x, width),
        };
        let title_top = y + (band - height) / 2.0;
        let label_y = self.control_text_y(y, band);
        let top = title_top + offset;
        let mut note = item.qualifier().map(crate::i18n::tr);
        if let Some(text) = note.as_deref() {
            let room = width
                - label_space
                - 2.0 * gap
                - if stacked {
                    0.0
                } else {
                    match &control {
                        Control::Dropdown(_, _, value) => {
                            self.menu_button_rect(0.0, 0.0, width, value).width()
                        }
                        Control::Switch(..) => self.settings_control_width(width),
                        _ => needed,
                    }
                };
            if self.measure_text_width(&self.body_font, text) + 1.0 <= room {
                self.draw_text(
                    layers,
                    &self.body_font,
                    x + label_space + gap,
                    label_y,
                    text,
                    self.palette().muted_text,
                    room,
                )?;
                note = None;
            }
        }
        // On small surfaces the space below the icon is empty. Lend it
        // to a stacked control, keeping the title at the usual inset.
        let (control_x, control_width) = if stacked
            && (width < self.ui_px(440.0)
                || (matches!(&control, Control::Segments(..)) && needed > width))
        {
            area
        } else {
            (x, width)
        };
        let end = match control {
            Control::Switch(enabled, action) => {
                let extra = self
                    .paint_switch_band(layers, x, y, width, band, &label, hint, enabled, action)?;
                rows.extend(extra);
                None
            }
            Control::Dropdown(dropdown, action, value) => {
                let extra = self.paint_band_dropdown_row(
                    layers,
                    (x, y, width, band),
                    dropdown,
                    action,
                    &label,
                    hint,
                    &value,
                    item != Setting::CheckFrequency
                        || crate::native_settings::checks_for_updates(&self.native_settings),
                )?;
                rows.extend(extra);
                None
            }
            Control::Input(value, placeholder, action) => {
                let size = if stacked { control_width } else { needed };
                let left = x + width - size;
                self.paint_value_input_box(
                    layers,
                    rect(left, top, size, height),
                    action,
                    &value,
                    placeholder,
                )?;
                Some(left)
            }
            Control::Value(value) => {
                let size = self
                    .measure_text_width(&self.body_font, &value)
                    .ceil()
                    .min(width * 0.55);
                let left = x + width - size;
                self.draw_text(
                    layers,
                    &self.body_font,
                    left,
                    self.control_text_y(top, height),
                    &value,
                    self.palette().secondary_text,
                    size,
                )?;
                Some(left)
            }
            Control::Segments(options, selected) => {
                let size = needed.min(control_width);
                let left = x + width - size;
                rows.extend(
                    self.paint_segmented_control(layers, left, top, size, &options, selected)?,
                );
                Some(left)
            }
            Control::Stepper {
                value,
                display,
                reset,
                decrease,
                increase,
            } => Some(self.paint_font_size_stepper(
                layers,
                control_x,
                top,
                control_width,
                value,
                display.as_deref(),
                reset,
                decrease,
                increase,
            )?),
        };
        if let Some(end) = end {
            let extra = self.paint_wrapped_label(
                layers,
                x,
                label_y,
                if stacked { width } else { end - x - gap },
                &label,
                hint,
                self.palette().text,
            )?;
            if !stacked {
                rows.extend(extra);
            }
        }
        if let Some(text) = note {
            self.paint_preference_note(layers, rows, area.0, area.1, &text)?;
        }
        Ok(())
    }

    /// Translated choices and font names can use the space left by a
    /// short title. Keep enough room to wrap beside an unusually long value.
    pub(super) fn preference_dropdown_width(
        &self,
        width: f32,
        title: &str,
        hint: Option<Hint>,
        value: &str,
    ) -> f32 {
        let natural_width = self.dropdown_pill_rect(0.0, 0.0, width, value).width();
        let title_width = self.measure_text_width(&self.ui_font, title)
            + self.help_width(hint)
            + self.ui_px(24.0);
        self.settings_control_width(width)
            .max(natural_width.min((width - title_width).max(width * 0.55)))
    }

    pub(super) fn stepper_width(&self, width: f32, value: f32) -> f32 {
        let wanted = value + self.ui_px(62.0 * 2.0 + 28.0);
        let room = (width - self.ui_px(CONTROL_HEIGHT + 14.0)).max(0.0);
        wanted.clamp(self.ui_px(200.0), self.ui_px(280.0)).min(room)
    }

    /// Critical information stays visible below the entire tiled band,
    /// including when a narrow window puts the choices below the title.
    pub(super) fn paint_preference_note(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        x: f32,
        width: f32,
        note: &str,
    ) -> anyhow::Result<()> {
        let indent = self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
        let room = (width - indent).max(0.0);
        let lines = self.capped_lines(&self.body_font, note, room, usize::MAX);
        let y = rows.band_end(self) - self.ui_px(12.0);
        let offset = self.draw_text_lines(
            layers,
            &self.body_font,
            x + indent,
            y,
            &lines,
            self.palette().secondary_text,
            room,
        )?;
        rows.extend(offset + self.description_line_step() + self.ui_px(4.0));
        Ok(())
    }

    pub(super) fn help_width(&self, hint: Option<Hint>) -> f32 {
        if hint.is_some() {
            self.ui_px(HINT_ICON_SIDE + HINT_ICON_GAP)
        } else {
            0.0
        }
    }

    fn preference_title_lines(&self, label: &str, hint: Option<Hint>, width: f32) -> Vec<String> {
        let room = (width - self.help_width(hint)).max(1.0);
        self.capped_lines(&self.ui_font, label, room, usize::MAX)
    }

    /// Long translations wrap before the control. The icon travels with the
    /// last line, and every line of a disclosure stays clickable.
    pub(super) fn paint_wrapped_label(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        label: &str,
        hint: Option<Hint>,
        color: LinearRgba,
    ) -> anyhow::Result<f32> {
        if self.measure_text_width(&self.ui_font, label) + self.help_width(hint) <= width {
            self.paint_preference_label(layers, x, y, width, label, hint, color)?;
            return Ok(0.0);
        }
        let lines = self.preference_title_lines(label, hint, width);
        let Some((last, before)) = lines.split_last() else {
            return Ok(0.0);
        };
        self.draw_text_lines(layers, &self.ui_font, x, y, before, color, width)?;
        let extra = self.description_line_step() * before.len() as f32;
        if let Some(key @ Hint::Details(_)) = hint {
            self.ui_context.push(
                rect(x, y, width, extra),
                WidgetKind::Button,
                SettingsAction::Hint(key),
            );
        }
        self.paint_preference_label(layers, x, y + extra, width, last, hint, color)?;
        Ok(extra)
    }

    /// The label owns all of the space up to the control, including the
    /// help target. Ellipsising the label must never push the icon over it.
    pub(super) fn paint_preference_label(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        label_y: f32,
        width: f32,
        label: &str,
        hint: Option<Hint>,
        color: LinearRgba,
    ) -> anyhow::Result<()> {
        let width = width.max(0.0);
        let label_width = (width - self.help_width(hint)).max(0.0);
        self.draw_text(layers, &self.ui_font, x, label_y, label, color, label_width)?;
        let Some(key) = hint else { return Ok(()) };
        let side = self.ui_px(HINT_ICON_SIDE);
        if width < side {
            return Ok(());
        }
        let shown = self.text_with_ellipsis(&self.ui_font, label, label_width);
        let advance = self.measure_text_width(&self.ui_font, &shown);
        let left = x + (advance + self.ui_px(HINT_ICON_GAP)).min(width - side);
        let top = self.ui_text_center_y(label_y) - side / 2.0;
        let anchor = rect(left, top, side, side);
        let reach = self.ui_px(8.0);
        let (hit, kind) = match key {
            Hint::Tip(_) => (anchor.inflate(reach, reach), WidgetKind::Hint),
            Hint::Details(_) => {
                let hit = rect(x, top - reach, left + side + reach - x, side + reach * 2.0);
                (hit, WidgetKind::Button)
            }
        };
        self.ui_context.push(hit, kind, SettingsAction::Hint(key));
        self.ui
            .help
            .record(key, anchor, (label != shown).then(|| label.to_owned()));
        let color = if self.ui.help.focused(key) {
            let ring = side + reach * 2.0;
            self.draw_rounded_rect(
                layers,
                0,
                left - reach,
                top - reach,
                ring,
                ring,
                self.chrome_palette.accent.mul_alpha(0.15),
                ring / 2.0,
            )?;
            self.chrome_palette.accent
        } else if self.ui.interaction.hovered == Some(SettingsAction::Hint(key)) {
            self.palette().text
        } else {
            self.palette().muted_text
        };
        match key {
            Hint::Tip(_) => self.draw_svg_icon(layers, SvgIcon::Info, left, top, side, color),
            Hint::Details(item) => {
                let amount = self.ui.motion.disclosure(
                    SettingsAction::Hint(key),
                    self.ui.help.expanded == Some(item),
                );
                self.paint_chevron(layers, anchor, amount, color)
            }
        }
    }
}
