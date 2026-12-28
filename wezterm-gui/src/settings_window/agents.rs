//! Dynamic Status and agent integrations. Tools and agents share a disclosure
//! row, but only tools have switches. Detection is independent of visibility.

use super::*;

fn path_status_key(on_path: bool) -> &'static str {
    if on_path {
        "settings-integration-on-path"
    } else {
        "settings-integration-off-path"
    }
}

impl SettingsWindow {
    pub(super) fn paint_dynamic_status_card(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        card_y: f32,
        max_width: f32,
    ) -> anyhow::Result<f32> {
        let padding = self.ui_px(36.0);
        let row_x = x + padding;
        let row_width = max_width - padding * 2.0;
        let tools = mux::task_status::tools();
        let layout = CardLayout {
            bottom: self.ui_px(12.0),
            ..self.card_layout()
        };
        self.paint_card_as(layers, x, card_y, max_width, layout, |this, layers, top| {
            let diagram_bottom =
                this.paint_dynamic_status_diagram(layers, row_x, top, row_width, &tools)?;
            let mut y = diagram_bottom + this.ui_px(24.0);
            let band = this.compact_row_step();
            let enabled = this
                .native_settings
                .chrome
                .dynamic_status_enabled
                .unwrap_or(true);
            this.paint_separator(layers, row_x, y, row_width)?;
            y += band
                + this.paint_switch_band(
                    layers,
                    row_x,
                    y,
                    row_width,
                    band,
                    &crate::i18n::tr("settings-dynamic-status-show"),
                    Some(Hint::Tip("settings-dynamic-status-show-description")),
                    enabled,
                    SettingsAction::ToggleDynamicStatus,
                )?;
            y += this.paint_control_error(
                layers,
                row_x,
                y,
                row_width,
                SettingsAction::ToggleDynamicStatus,
            )?;
            for tool in &tools {
                y = this.paint_task_tool_row(layers, row_x, y, row_width, tool, enabled, true)?;
            }

            let (tx, tw) = this.paint_band_tile(
                layers,
                row_x,
                y,
                band,
                row_width,
                SvgIcon::Plus,
                TileColor::Gray,
            )?;
            let extra = this.paint_button_band(
                layers,
                tx,
                y,
                tw,
                band,
                &crate::i18n::tr("settings-task-tools-other"),
                Some(Hint::Tip("settings-task-tools-other-hint")),
                &crate::i18n::tr("settings-plugins-open-folder"),
                SettingsAction::OpenTaskRulesFolder,
                true,
            )?;
            // Keep the actual directory visible. Only the static explanation
            // of the rule format belongs in the help bubble.
            this.paint_detection_details(
                layers,
                row_x,
                y + band + extra,
                row_width,
                &[home_relative(&mux::task_status::rules_dir())],
            )
        })
    }

    /// Paint the shared disclosure target, reserving the leading icon slot.
    /// A long name or translation moves the status below the title.
    fn paint_detection_header(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        (x, y, width): (f32, f32, f32),
        name: &str,
        status_key: &'static str,
        expanded: bool,
        action: SettingsAction,
    ) -> anyhow::Result<(f32, f32)> {
        let palette = self.palette();
        let status = crate::i18n::tr(status_key);
        let gap = self.ui_px(24.0);
        let indent = self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
        let tx = x + indent;
        let room = (width - indent).max(0.0);
        let arrow = self.ui_px(24.0);
        let arrow_gap = self.ui_px(10.0);
        let status_width = self.measure_text_width(&self.body_font, &status).ceil();
        let name_width = self.measure_text_width(&self.ui_font, name).ceil();
        let stack = name_width + arrow_gap + arrow + gap + status_width > room;
        let wrapped = (status_width > room)
            .then(|| self.capped_lines(&self.body_font, &status, room.max(1.0), usize::MAX));
        let status_lines = wrapped
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(&status));
        let band = self.compact_row_step();
        let height = if stack {
            band + self.description_line_step() * status_lines.len() as f32
        } else {
            band
        };
        let amount = self.ui.motion.disclosure(action, expanded);
        let focused = self.ui.help.button_focused(action);
        let over = self.ui.motion.hover(
            action,
            self.ui.interaction.hovered == Some(action)
                || self.ui.interaction.pressed == Some(action)
                || focused,
        );
        if over > 0.0 {
            self.draw_rounded_rect(
                layers,
                0,
                x - self.ui_px(8.0),
                y + self.ui_px(4.0),
                width + self.ui_px(16.0),
                height - self.ui_px(8.0),
                palette.control_hover_bg.mul_alpha(over),
                self.ui_px(CONTROL_RADIUS),
            )?;
        }
        let ty = self.control_text_y(y, band);
        let title_room = if stack {
            room
        } else {
            room - gap - status_width
        };
        let shown = self.text_with_ellipsis(
            &self.ui_font,
            name,
            (title_room - arrow_gap - arrow).max(0.0),
        );
        self.draw_text(
            layers,
            &self.ui_font,
            tx,
            ty,
            &shown,
            palette.text,
            title_room,
        )?;
        self.paint_chevron(
            layers,
            rect(
                tx + self.measure_text_width(&self.ui_font, &shown) + arrow_gap,
                self.ui_text_center_y(ty) - arrow / 2.0,
                arrow,
                arrow,
            ),
            amount,
            if focused {
                self.chrome_palette.accent
            } else {
                palette.secondary_text
            },
        )?;
        let (sx, sy, sw) = if stack {
            (tx, ty + self.description_line_step(), room)
        } else {
            (x + width - status_width, ty, status_width)
        };
        self.draw_text_lines(
            layers,
            &self.body_font,
            sx,
            sy,
            status_lines,
            palette.secondary_text,
            sw,
        )?;
        let bounds = rect(x, y, width, height);
        self.ui_context.push(bounds, WidgetKind::Button, action);
        self.ui.help.record_button(action, bounds);
        Ok((height, amount))
    }

    /// Explanations share the name column. Measure and paint together so an
    /// expanded last row and wrapped paths always contribute to scroll height.
    fn paint_detection_details(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        details: &[String],
    ) -> anyhow::Result<f32> {
        let indent = self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
        let room = (width - indent).max(1.0);
        let mut top = y;
        for text in details {
            let lines = self.capped_lines(&self.body_font, text, room, usize::MAX);
            top += self.draw_text_lines(
                layers,
                &self.body_font,
                x + indent,
                top,
                &lines,
                self.palette().secondary_text,
                room,
            )? + self.description_line_step()
                + self.ui_px(4.0);
        }
        Ok(top + self.ui_px(12.0))
    }

    /// Return the bottom of the complete row, including any expanded rules.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_task_tool_row(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        row_x: f32,
        y: f32,
        row_width: f32,
        tool: &mux::task_status::Tool,
        active: bool,
        draw_top_rule: bool,
    ) -> anyhow::Result<f32> {
        let key = plugin_key(&tool.id);
        let expanded = self.task_tool_expanded == Some(key);
        let on_path = crate::agent_status::tool_on_path(&tool.id);
        let side = self.ui_px(ROW_TILE_SIDE);
        let indent = side + self.ui_px(ROW_TILE_GAP);
        if draw_top_rule {
            self.paint_separator(layers, row_x + indent, y, row_width - indent)?;
        }
        let control_width = self.ui_px(SWITCH_WIDTH + 32.0);
        // At the narrowest sizes even a stacked name and status no longer
        // fit beside the switch. Move its target below the disclosure.
        let below = row_width - control_width - indent < self.ui_px(128.0);
        let header_width = if below {
            row_width
        } else {
            row_width - control_width
        };
        let (height, amount) = self.paint_detection_header(
            layers,
            (row_x, y, header_width),
            &task_tool_display_name(tool),
            path_status_key(on_path),
            expanded,
            SettingsAction::ToggleTaskToolDetails(key),
        )?;
        let icon = task_tool_icon(tool);
        self.draw_tab_icon(
            layers,
            icon.circle,
            &icon.glyph,
            icon.glyph_color.linear(),
            row_x,
            y + ((height - side) / 2.0).round(),
            side,
        )?;

        // Keep the rules readable and expandable while the parent switch
        // is off. Only the tool's switch is unavailable in that state.
        let on = !self
            .native_settings
            .chrome
            .task_tools_off
            .iter()
            .any(|id| *id == tool.id);
        let action = SettingsAction::ToggleTaskTool(key);
        let switch_x = row_x + row_width - self.ui_px(SWITCH_WIDTH);
        let (control_y, control_height) = if below {
            (y + height, self.compact_row_step())
        } else {
            (y, height)
        };
        let bottom = control_y + control_height;
        let switch_y = control_y + (control_height - self.ui_px(SWITCH_HEIGHT)) / 2.0;
        self.paint_switch(layers, switch_x, switch_y, on, action)?;
        if active {
            self.ui_context.push(
                rect(
                    row_x + row_width - control_width,
                    control_y,
                    control_width,
                    control_height,
                ),
                WidgetKind::Button,
                action,
            );
        } else {
            self.draw_rounded_rect(
                layers,
                2,
                switch_x,
                switch_y,
                self.ui_px(SWITCH_WIDTH),
                self.ui_px(SWITCH_HEIGHT),
                self.palette().card_bg.mul_alpha(0.6),
                self.ui_px(SWITCH_HEIGHT) / 2.0,
            )?;
        }
        let bottom = bottom
            + self.paint_control_error(
                layers,
                row_x + indent,
                bottom,
                row_width - indent,
                action,
            )?;
        if amount <= 0.0 {
            return Ok(bottom);
        }

        let detection = crate::i18n::tr(if on_path {
            "settings-task-tool-found"
        } else {
            "settings-task-tool-missing"
        });
        let bundled = tool.file.is_none();
        let reads = crate::i18n::tr(match tool.id.as_str() {
            "brew" if bundled => "settings-task-tool-reads-brew",
            "apt" if bundled => "settings-task-tool-reads-apt",
            _ => "settings-task-tool-reads-own",
        });
        let rules = match &tool.file {
            Some(file) => settings_tr(
                "settings-task-tool-rules-own",
                &[("file", home_relative(file))],
            ),
            None => settings_tr(
                "settings-task-tool-rules-bundled",
                &[
                    ("folder", home_relative(&mux::task_status::rules_dir())),
                    ("id", tool.id.clone()),
                ],
            ),
        };
        let end = self.paint_disclosure(layers, bottom, amount, |this, body| {
            this.paint_detection_details(body, row_x, bottom, row_width, &[detection, reads, rules])
        })?;
        self.follow_disclosure(SettingsAction::ToggleTaskToolDetails(key), amount, y, end);
        Ok(end)
    }

    pub(super) fn paint_agents(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        max_width: f32,
    ) -> anyhow::Result<()> {
        use crate::agent_status::{AgentIcon, IntegrationKind, SUPPORTED_AGENTS};
        let scroll = self.ui.content_scroll.offset;
        let section_y = self.ui_px(CONTENT_SECTION_Y) - scroll;
        let bottom = self.paint_dynamic_status_card(layers, x, section_y, max_width)?;
        let bottom = self.paint_server_terminals_card(layers, x, bottom, max_width)?;
        let bottom = self.paint_reverse_access_card(layers, x, bottom, max_width)?;
        let card_y = self.paint_card_heading(
            layers,
            x,
            bottom,
            max_width,
            &crate::i18n::tr("settings-agents-integrations-heading"),
        )?;
        let padding = self.ui_px(36.0);
        let row_x = x + padding;
        let width = max_width - padding * 2.0;
        let tile = self.ui_px(ROW_TILE_SIDE);
        let indent = tile + self.ui_px(ROW_TILE_GAP);
        let palette = self.palette();
        let layout = CardLayout {
            top: self.ui_px(12.0),
            bottom: self.ui_px(12.0),
            ..self.card_layout()
        };
        let bottom = self.paint_card_as(
            layers,
            x,
            card_y,
            max_width,
            layout,
            |this, layers, mut y| {
                for (index, &(id, _, kind)) in SUPPORTED_AGENTS.iter().enumerate() {
                    if index != 0 {
                        this.paint_separator(layers, row_x + indent, y, width - indent)?;
                    }
                    let expanded = this.agents_expanded == Some(id);
                    let on_path = crate::agent_status::agent_on_path(id);
                    let status_key = match kind {
                        IntegrationKind::Native => "settings-integration-native-label",
                        IntegrationKind::Pending => "settings-integration-pending-label",
                        IntegrationKind::ScreenRules => path_status_key(on_path),
                    };
                    let (height, amount) = this.paint_detection_header(
                        layers,
                        (row_x, y, width),
                        &crate::agent_status::display_name(id),
                        status_key,
                        expanded,
                        SettingsAction::ToggleAgentDetails(id),
                    )?;

                    let tile_y = y + ((height - tile) / 2.0).round();
                    this.draw_rounded_frame(
                        layers,
                        0,
                        row_x,
                        tile_y,
                        tile,
                        tile,
                        palette.control_bg,
                        palette.rule,
                        this.ui_px(8.0),
                    )?;
                    let mark = tile * 0.62;
                    let mark_x = row_x + (tile - mark) / 2.0;
                    let mark_y = tile_y + (tile - mark) / 2.0;
                    match crate::agent_status::brand_icon(id, this.effective_appearance()) {
                        Some(AgentIcon::Color(brand)) => {
                            this.draw_brand_icon(layers, brand, mark_x, mark_y, mark)?
                        }
                        Some(AgentIcon::Mono(icon)) => {
                            this.draw_svg_icon(layers, icon, mark_x, mark_y, mark, palette.text)?
                        }
                        None => this.draw_svg_icon(
                            layers,
                            SvgIcon::Bot,
                            mark_x,
                            mark_y,
                            mark,
                            palette.text,
                        )?,
                    }
                    y += height;
                    if amount > 0.0 {
                        let mut details = agent_detail_lines(id, kind);
                        if kind == IntegrationKind::ScreenRules && !on_path {
                            details
                                .insert(0, crate::i18n::tr("settings-integration-screen-missing"));
                        }
                        let top = y - height;
                        y = this.paint_disclosure(layers, y, amount, |this, body| {
                            this.paint_detection_details(body, row_x, y, width, &details)
                        })?;
                        this.follow_disclosure(
                            SettingsAction::ToggleAgentDetails(id),
                            amount,
                            top,
                            y,
                        );
                    }
                }
                Ok(y)
            },
        )?;
        self.finish_preferences_layout(bottom, scroll);
        Ok(())
    }
}
