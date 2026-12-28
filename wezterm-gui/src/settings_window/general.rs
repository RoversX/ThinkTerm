//! Read-only configuration facts and application actions on the General page.

use super::*;

impl SettingsWindow {
    fn settings_file_info(&self) -> (String, LinearRgba) {
        let palette = self.palette();
        let path = Self::native_settings_path();
        let display = home_relative(&path);
        // A failed metadata query is not evidence that the defaults apply.
        // Keep the same home-relative display path even in the error case.
        match path.try_exists() {
            Ok(true) => (display, palette.secondary_text),
            Ok(false) => (
                settings_tr("settings-native-settings-default", &[("path", display)]),
                palette.secondary_text,
            ),
            Err(_) => (
                format!("{} · {display}", crate::i18n::tr("common-error")),
                self.chrome_palette.danger,
            ),
        }
    }

    pub(super) fn paint_configuration_row(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        (x, width): (f32, f32),
        item: Setting,
    ) -> anyhow::Result<()> {
        let palette = self.palette();
        let (value, ink) = match item {
            Setting::ConfigSource => (Self::config_source_summary(), palette.secondary_text),
            Setting::SettingsFile => self.settings_file_info(),
            _ => unreachable!("read-only configuration item"),
        };
        let band = self.compact_row_step();
        let rule = rows.rule();
        let row_y = rows.band(self, band);
        let (icon, color) = item.tile(false).context("configuration tile")?;
        let (left, room) = self.paint_band_tile(layers, x, row_y, band, width, icon, color)?;
        if rule {
            self.paint_separator(layers, left, row_y, room)?;
        }
        // Keep the version beside the title even when the path moves
        // to a line of its own. Neither fact is an editable field.
        let title_y = self.control_text_y(row_y, band);
        let mut title = crate::i18n::tr(item.key());
        let mut title_width = self.measure_text_width(&self.ui_font, &title).ceil();
        if item == Setting::SettingsFile {
            let version = format!("v{}", self.native_settings.version);
            let size = self.measure_text_width(&self.body_font, &version).ceil();
            let offset = title_width + self.ui_px(16.0);
            title_width = offset + size;
            if title_width <= room {
                self.draw_text(
                    layers,
                    &self.body_font,
                    left + offset,
                    title_y,
                    &version,
                    palette.muted_text,
                    size,
                )?;
            } else {
                title = format!("{title} · {version}");
            }
        }
        let extra =
            self.paint_wrapped_label(layers, left, title_y, room, &title, None, palette.text)?;
        let value_width = self.measure_text_width(&self.body_font, &value).ceil();
        let stacked = title_width + self.ui_px(32.0) + value_width > room;
        rows.extend(extra);
        if stacked {
            let lines = self.capped_lines(&self.body_font, &value, room, usize::MAX);
            let step = self.description_line_step();
            rows.extend(
                step + self.draw_text_lines(
                    layers,
                    &self.body_font,
                    left,
                    title_y + extra + step,
                    &lines,
                    ink,
                    room,
                )?,
            );
        } else {
            self.draw_text(
                layers,
                &self.body_font,
                left + room - value_width,
                title_y,
                &value,
                ink,
                value_width,
            )?;
        }
        Ok(())
    }

    pub(super) fn paint_application_actions(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let enabled = !installing_update();
        let side = self.ui_px(40.0);
        let pad = self.ui_px(18.0);
        let gap = self.ui_px(28.0);
        let mut left = x;
        let mut top = y;
        let mut bottom = y;
        for (item, action) in [
            (Setting::Restart, SettingsAction::RestartApplication),
            (Setting::Quit, SettingsAction::QuitApplication),
        ] {
            let title = crate::i18n::tr(item.key());
            let chrome = side + pad * 3.0;
            let natural = self.measure_text_width(&self.ui_font, &title).ceil() + chrome;
            let button_width = natural.min(width - pad);
            if left > x && left + button_width > x + width {
                left = x;
                top = bottom + self.ui_px(18.0);
            }
            let text_room = (button_width - chrome).max(1.0);
            let lines = self.capped_lines(&self.ui_font, &title, text_room, usize::MAX);
            let extra = lines.len().saturating_sub(1) as f32 * self.description_line_step();
            let height = (side + self.ui_px(28.0))
                .max(self.metrics.cell_size.height as f32 + self.ui_px(20.0) + extra);
            let state = if !enabled {
                ControlState::Disabled
            } else if self.ui.interaction.pressed == Some(action) {
                ControlState::Pressed
            } else if self.ui.interaction.hovered == Some(action) {
                ControlState::Hovered
            } else {
                ControlState::Normal
            };
            let (fill, border, text) = ButtonVariant::Secondary.colors(state, self.chrome_palette);
            self.draw_rounded_frame(
                layers,
                0,
                left,
                top,
                button_width,
                height,
                fill,
                border,
                self.ui_px(20.0),
            )?;
            let (icon, color) = item.tile(false).context("application tile")?;
            self.paint_tile(
                layers,
                left + pad,
                top + (height - side) / 2.0,
                side,
                icon,
                color,
            )?;
            self.draw_text_lines(
                layers,
                &self.ui_font,
                left + side + pad * 2.0,
                self.control_text_y(top, height - extra),
                &lines,
                text,
                text_room,
            )?;
            // Only the visible button takes a click. The gutter between the
            // two actions and the remainder of the row stay inert.
            if enabled {
                self.ui_context.push(
                    rect(left, top, button_width, height),
                    WidgetKind::Button,
                    action,
                );
            }
            left += button_width + gap;
            bottom = bottom.max(top + height);
        }

        let note = if !enabled {
            Some(crate::i18n::tr("settings-exit-after-update"))
        } else if self.main_renderer_restart_required() {
            Some(settings_tr(
                "settings-restart-status",
                &[("status", crate::i18n::tr("common-required"))],
            ))
        } else {
            None
        };
        if let Some(note) = note {
            let lines = self.capped_lines(&self.body_font, &note, width, usize::MAX);
            bottom += self.ui_px(16.0);
            bottom += self.draw_text_lines(
                layers,
                &self.body_font,
                x,
                bottom,
                &lines,
                self.palette().secondary_text,
                width,
            )? + self.metrics.cell_size.height as f32;
        }
        Ok(bottom)
    }
}
