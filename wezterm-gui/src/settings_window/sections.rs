//! Specialised Settings pages use the same bands as ordinary preferences.
//! Their live status and warnings stay next to the respective controls.

use super::*;

impl SettingsWindow {
    /// Specialised pages are outside the searchable preference catalogue.
    /// Publish only a successful edit to the window and its live controls.
    pub(super) fn edit_control(
        &mut self,
        action: SettingsAction,
        edit: impl FnOnce(&mut ThinkTermNativeSettings),
    ) -> bool {
        match crate::native_settings::update(edit) {
            Ok(saved) => {
                self.set_native_settings((*saved).clone());
                self.ui.control_error = None;
                true
            }
            Err(_) => {
                self.set_native_settings(crate::native_settings::load());
                self.status = crate::i18n::tr("settings-change-not-saved");
                self.ui.control_error = Some(action);
                self.ui.reveal = Some(Reveal::ControlError);
                false
            }
        }
    }

    pub(super) fn paint_control_error(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        next: f32,
        width: f32,
        action: SettingsAction,
    ) -> anyhow::Result<f32> {
        if self.ui.control_error != Some(action) {
            return Ok(0.0);
        }
        let text = crate::i18n::tr("settings-change-not-saved");
        let lines = self.capped_lines(&self.body_font, &text, width, usize::MAX);
        let extra = self.draw_text_lines(
            layers,
            &self.body_font,
            x,
            next - self.ui_px(8.0),
            &lines,
            self.chrome_palette.danger,
            width,
        )? + self.description_line_step()
            + self.ui_px(6.0);
        if self.ui.reveal == Some(Reveal::ControlError) {
            self.reveal_block(next - self.compact_row_step(), next + extra);
        }
        Ok(extra)
    }

    /// Return the next card's top, including any additional lines.
    pub(super) fn paint_section_note(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        text: &str,
        ink: LinearRgba,
    ) -> anyhow::Result<f32> {
        let lines = self.capped_lines(&self.body_font, text, width, usize::MAX);
        let extra = self.draw_text_lines(layers, &self.body_font, x, y, &lines, ink, width)?;
        Ok(y + self.settings_section_card_gap() + extra)
    }

    pub(super) fn paint_feature_switch(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        (x, width): (f32, f32),
        (icon, color): (SvgIcon, TileColor),
        title: &str,
        enabled: bool,
        action: SettingsAction,
    ) -> anyhow::Result<()> {
        let rule = rows.rule();
        let band = self.compact_row_step();
        let y = rows.band(self, band);
        let (left, room) = self.paint_band_tile(layers, x, y, band, width, icon, color)?;
        if rule {
            self.paint_separator(layers, left, y, room)?;
        }
        let extra =
            self.paint_switch_band(layers, left, y, room, band, title, None, enabled, action)?;
        rows.extend(extra);
        rows.extend(self.paint_control_error(layers, left, rows.band_end(self), room, action)?);
        Ok(())
    }

    pub(super) fn paint_sidebar_settings(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        let scroll = self.ui.content_scroll.offset;
        let start = self.ui_px(CONTENT_SECTION_Y) - scroll;
        let card = self.paint_section_note(
            layers,
            x,
            start,
            width,
            &crate::i18n::tr("settings-sidebar-all-off"),
            self.palette().secondary_text,
        )?;
        let bottom = self.paint_preferences_group(
            layers,
            x,
            card,
            width,
            Group::Sidebar,
            Group::Sidebar.rows(),
        )?;
        self.paint_plugins(layers, x, width, bottom + self.settings_section_card_gap())
    }

    /// The agent detector has a master gate in the Lua configuration.
    /// Its effective off state must never overwrite the stored preference.
    pub(super) fn panel_is_locked(panel: crate::termwindow::RightSidebarMode) -> bool {
        panel == crate::termwindow::RightSidebarMode::Agents
            && !configuration().agent_status_detection
    }

    pub(super) fn paint_sidebar_panels(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        area: (f32, f32),
    ) -> anyhow::Result<()> {
        for panel in Self::RIGHT_SIDEBAR_PANELS {
            let enabled = self.right_sidebar_panel_enabled(panel);
            let (icon, color) = Self::right_sidebar_panel_tile(panel);
            if Self::panel_is_locked(panel) {
                let band = self.compact_row_step();
                let y = rows.band(self, band);
                let (left, room) =
                    self.paint_band_tile(layers, area.0, y, band, area.1, icon, TileColor::Gray)?;
                self.paint_separator(layers, left, y, room)?;
                let size = self.ui_px(SWITCH_WIDTH);
                let height = self.ui_px(SWITCH_HEIGHT);
                let x = left + room - size;
                let top = y + (band - height) / 2.0;
                rows.extend(self.paint_wrapped_label(
                    layers,
                    left,
                    self.control_text_y(y, band),
                    room - size - self.ui_px(24.0),
                    &Self::right_sidebar_panel_label(panel),
                    None,
                    self.palette().secondary_text,
                )?);
                let action = SettingsAction::ToggleRightSidebarPanel(panel);
                self.paint_switch(layers, x, top, false, action)?;
                self.draw_rounded_rect(
                    layers,
                    2,
                    x,
                    top,
                    size,
                    height,
                    self.palette().card_bg.mul_alpha(0.60),
                    height / 2.0,
                )?;
                self.paint_preference_note(
                    layers,
                    rows,
                    area.0,
                    area.1,
                    &crate::i18n::tr("settings-sidebar-agent-disabled"),
                )?;
                continue;
            }
            self.paint_feature_switch(
                layers,
                rows,
                area,
                (icon, if enabled { color } else { TileColor::Gray }),
                &Self::right_sidebar_panel_label(panel),
                enabled,
                SettingsAction::ToggleRightSidebarPanel(panel),
            )?;
        }
        Ok(())
    }

    pub(super) fn paint_web_switches(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        area @ (x, width): (f32, f32),
        listening: bool,
        status: &str,
    ) -> anyhow::Result<()> {
        // The diagram already shows an inactive local listener. An address,
        // a remote host or an error always gets its own visible line.
        for (tile, name, enabled, action, note) in [
            (
                (SvgIcon::Globe, TileColor::Blue),
                "settings-web-enable",
                listening,
                SettingsAction::ToggleWebServer,
                status.to_owned(),
            ),
            (
                (SvgIcon::Wifi, TileColor::Teal),
                "settings-web-reachable",
                self.native_settings.web.reachable,
                SettingsAction::ToggleWebReachable,
                crate::i18n::tr("settings-web-reachable-description"),
            ),
            (
                (SvgIcon::Server, TileColor::Purple),
                "settings-web-relay",
                self.native_settings.web.relay,
                SettingsAction::ToggleWebRelay,
                crate::i18n::tr("settings-web-relay-description"),
            ),
        ] {
            self.paint_feature_switch(
                layers,
                rows,
                area,
                tile,
                &crate::i18n::tr(name),
                enabled,
                action,
            )?;
            if !note.is_empty() {
                self.paint_preference_note(layers, rows, x, width, &note)?;
            }
        }
        let band = self.compact_row_step();
        let y = rows.band(self, band);
        let (left, room) =
            self.paint_band_tile(layers, x, y, band, width, SvgIcon::Timer, TileColor::Orange)?;
        self.paint_separator(layers, left, y, room)?;
        rows.extend(self.paint_band_dropdown_row(
            layers,
            (left, y, room, band),
            SettingsDropdown::WebLinkTtl,
            SettingsAction::ToggleWebLinkTtlMenu,
            &crate::i18n::tr("settings-web-ttl"),
            None,
            &web_link_ttl_label(self.native_settings.web.link_ttl_secs),
            true,
        )?);
        rows.extend(self.paint_control_error(
            layers,
            left,
            rows.band_end(self),
            room,
            SettingsAction::ToggleWebLinkTtlMenu,
        )?);
        Ok(())
    }

    pub(super) fn paint_share_sync(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        let scroll = self.ui.content_scroll.offset;
        let y = self.ui_px(CONTENT_SECTION_Y) - scroll;
        let bottom = self.paint_card(layers, x, y, width, |this, layers, top| {
            let mut rows = RowCursor::new(top, this);
            let pad = this.ui_px(36.0);
            let area = (x + pad, width - pad * 2.0);
            let title = crate::i18n::tr("settings-sharing");
            this.paint_feature_switch(
                layers,
                &mut rows,
                area,
                (SvgIcon::Share, TileColor::Green),
                &title,
                this.native_settings.sharing.enabled,
                SettingsAction::ToggleSharing,
            )?;
            let indent = this.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
            let label_end = area.0 + indent + this.measure_text_width(&this.ui_font, &title);
            let band = this.compact_row_step();
            let title_y = this.control_text_y(y + this.ui_px(12.0), band);
            this.paint_beta_badge(
                layers,
                label_end + this.ui_px(14.0),
                title_y,
                area.0 + area.1 - this.ui_px(SWITCH_WIDTH + 24.0),
            )?;
            // On Windows only terminals on connected Linux and Mac servers
            // can be shared. Keep that scope visible before enabling sharing.
            let key = if cfg!(windows) {
                "settings-sharing-description-windows"
            } else {
                "settings-sharing-description"
            };
            this.paint_preference_note(layers, &mut rows, area.0, area.1, &crate::i18n::tr(key))?;
            let note = crate::i18n::tr("settings-sharing-experimental");
            let room = area.1 - indent;
            let lines = this.capped_lines(&this.body_font, &note, room, usize::MAX);
            let extra = this.draw_text_lines(
                layers,
                &this.body_font,
                area.0 + indent,
                rows.band_end(this),
                &lines,
                this.palette().secondary_text,
                room,
            )?;
            rows.extend(extra + this.description_line_step() + this.ui_px(10.0));
            Ok(rows.bottom)
        })?;
        self.finish_preferences_layout(bottom, scroll);
        Ok(())
    }

    pub(super) fn paint_backup(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        let scroll = self.ui.content_scroll.offset;
        let y = self.ui_px(CONTENT_SECTION_Y) - scroll;
        let start = self.paint_section_note(
            layers,
            x,
            y,
            width,
            &crate::i18n::tr("settings-backup-description"),
            self.palette().secondary_text,
        )?;
        let staged = crate::state_backup::import_staged();
        let failed = crate::state_backup::last_import_error();
        let pad = self.ui_px(36.0);
        let left = x + pad;
        let room = width - 2.0 * pad;
        let layout = CardLayout {
            description_lines: usize::MAX,
            ..self.card_layout()
        };
        let bottom = self.paint_card_as(layers, x, start, width, layout, |this, layers, top| {
            let mut rows = RowCursor::new(top, this);
            for (title, text, button, action) in [
                (
                    "settings-backup-export",
                    "settings-backup-export-description",
                    "settings-backup-export-button",
                    SettingsAction::ExportBackup,
                ),
                (
                    "settings-backup-import",
                    "settings-backup-import-description",
                    "settings-backup-import-button",
                    SettingsAction::ImportBackup,
                ),
                (
                    "settings-backup-import-ready",
                    "settings-backup-import-ready-description",
                    "settings-backup-quit-button",
                    SettingsAction::QuitApplication,
                ),
            ] {
                if action == SettingsAction::QuitApplication && !staged {
                    continue;
                }
                rows.add(this.paint_action_setting_row(
                    layers,
                    left,
                    rows.y,
                    room,
                    &crate::i18n::tr(title),
                    &crate::i18n::tr(
                        if action == SettingsAction::QuitApplication && installing_update() {
                            "settings-exit-after-update"
                        } else {
                            text
                        },
                    ),
                    &crate::i18n::tr(button),
                    action,
                    rows.rule(),
                )?);
            }
            if let Some(error) = failed {
                let title = crate::i18n::tr("settings-backup-import-failed");
                this.paint_separator(layers, left, rows.band_end(this), room)?;
                let extra = this.paint_wrapped_label(
                    layers,
                    left,
                    rows.y,
                    room,
                    &title,
                    None,
                    this.chrome_palette.danger,
                )?;
                let lines = this.capped_lines(&this.body_font, &error, room, usize::MAX);
                let y = rows.y + extra + this.description_line_step();
                return Ok(y
                    + this.draw_text_lines(
                        layers,
                        &this.body_font,
                        left,
                        y,
                        &lines,
                        this.palette().secondary_text,
                        room,
                    )?
                    + this.description_line_step());
            }
            Ok(rows.bottom)
        })?;
        self.finish_preferences_layout(bottom, scroll);
        Ok(())
    }
}
