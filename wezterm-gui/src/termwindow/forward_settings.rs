//! Local forwards in the Tailscale inspector. Rules stay visible while the
//! add form is open, with the listening endpoint above its destination.
use super::*;

impl SshHostsView {
    pub(super) fn forward_to_add(&self) -> Option<crate::tailnet::EditForward> {
        if self.tailnet.forward_save.is_some() {
            return None;
        }
        let local: u16 = self.tailnet.fields[FORWARD_LOCAL]
            .text()
            .trim()
            .parse()
            .ok()?;
        let port: u16 = self.tailnet.fields[FORWARD_REMOTE]
            .text()
            .trim()
            .parse()
            .ok()?;
        let device = self.tailnet.device.as_ref()?;
        (local >= 1024 && port != 0 && self.tailnet.devices.contains(device))
            .then(|| crate::tailnet::EditForward::Add(local, device.clone(), port))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_forward_settings(
        &mut self,
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        area: RectF,
        view: &TailnetView,
    ) -> anyhow::Result<f32> {
        let tr = crate::i18n::tr;
        let x = area.origin.x + ctx.px(20.0);
        let width = (area.size.width - ctx.px(40.0)).max(0.0);
        let line = ctx.metrics.cell_size.height as f32;
        let gap = ctx.px(FIELD_GAP);
        let button = ctx.px(BTN_H);
        let row = Self::toggle_row_height(ctx);
        let field = Self::field_row_height(ctx);
        self.tailnet.devices.clone_from(&view.forward_devices);
        if let Some(saved) = self.tailnet.forward_save.and_then(crate::tailnet::saved) {
            self.tailnet.forward_save = None;
            if saved {
                self.tailnet.forward_form = false;
                self.tailnet.fields[FORWARD_LOCAL].set_text_end(String::new());
                self.tailnet.fields[FORWARD_REMOTE].set_text_end(String::new());
                if matches!(self.focus, Focus::Tailnet(FORWARD_LOCAL | FORWARD_REMOTE)) {
                    self.focus = Focus::Search;
                }
            }
        }
        let form = self.tailnet.forward_form;
        let choices = form && self.tailnet.choosing_device;
        let mut rows = vec![row];
        rows.extend(std::iter::repeat_n(row + line * 2.0, view.forwards.len()));
        rows.push(if !form && view.forward_devices.is_empty() {
            line
        } else {
            button
        });
        if form {
            if choices {
                rows.extend(std::iter::repeat_n(button, view.forward_devices.len()));
            }
            rows.extend([field, button]);
        }
        let height =
            Self::inspector_card_height(ctx, section_ctx.metrics.cell_size.height as f32, &rows);
        let mut y = Self::paint_inspector_card(
            ctx,
            section_ctx,
            layers,
            section_font,
            palette,
            tokens,
            &tr("forward-title"),
            rect(area.origin.x, area.origin.y, area.size.width, height),
        )?;
        y = self.paint_toggle_row(
            ctx,
            layers,
            font,
            palette,
            &tr("forward-restore"),
            view.restore_forwards,
            SshViewAction::RestoreForwards(!view.restore_forwards),
            x,
            y,
            width,
        )? + gap;
        for rule in &view.forwards {
            let trash = ctx.px(32.0);
            let toggle_width = (width - trash - gap).max(0.0);
            self.paint_toggle_row(
                ctx,
                layers,
                font,
                palette,
                &format!("127.0.0.1:{}", rule.local),
                rule.enabled,
                SshViewAction::EnableForward(rule.local, !rule.enabled),
                x,
                y,
                toggle_width,
            )?;
            draw_icon_button(
                ctx,
                layers,
                &mut self.widgets,
                &self.interaction,
                palette,
                x + width - trash,
                y + (row - trash) / 2.0,
                trash,
                SvgIcon::Trash2,
                SshViewAction::RemoveForward(rule.local),
            )?;
            y += row;
            ctx.draw_text(
                layers,
                font,
                x,
                y,
                &format!("→ {}", rule.destination),
                palette.secondary_text,
                width,
            )?;
            y += line;
            let (status, tone) = if let Some(error) = &rule.error {
                (error.clone(), Tone::Trouble)
            } else if rule.listening {
                (tr("forward-listening"), Tone::Up)
            } else if !rule.enabled {
                (tr("forward-stopped"), Tone::Off)
            } else {
                (tr("forward-waiting"), Tone::Waiting)
            };
            ctx.draw_disc(
                layers,
                1,
                x + ctx.px(4.0),
                y + line / 2.0,
                ctx.px(7.0),
                tone.color(palette),
            )?;
            ctx.draw_text(
                layers,
                font,
                x + ctx.px(14.0),
                y,
                &status,
                palette.muted_text,
                width - ctx.px(14.0),
            )?;
            y += line + gap;
        }
        let draw = |this: &mut Self,
                    layers: &mut TripleLayerQuadAllocator<'_>,
                    label: &str,
                    action,
                    x,
                    y,
                    w,
                    variant,
                    enabled|
         -> anyhow::Result<()> {
            let state = if enabled {
                this.button_state(action)
            } else {
                ControlState::Disabled
            };
            draw_button(
                ctx,
                layers,
                font,
                &mut this.widgets,
                palette,
                ButtonSpec {
                    label,
                    action,
                    rect: rect(x, y, w, button),
                    state,
                    kind: WidgetKind::Button,
                    variant,
                },
            )
        };
        if form {
            let picked = self
                .tailnet
                .device
                .as_ref()
                .filter(|d| view.forward_devices.contains(d));
            let label = picked
                .map(|d| d.host.clone())
                .unwrap_or_else(|| tr("forward-device"));
            draw(
                self,
                layers,
                &label,
                SshViewAction::ForwardDevices,
                x,
                y,
                width,
                ButtonVariant::Glass,
                true,
            )?;
            y += button + gap;
            if choices {
                for (index, device) in view.forward_devices.iter().enumerate() {
                    draw(
                        self,
                        layers,
                        &device.host,
                        SshViewAction::ForwardDevice(index),
                        x,
                        y,
                        width,
                        ButtonVariant::Secondary,
                        true,
                    )?;
                    y += button + gap;
                }
            }
            let half = (width - gap) / 2.0;
            for (id, label, hint, left) in [
                (FORWARD_LOCAL, "forward-local", "1024–65535", x),
                (FORWARD_REMOTE, "forward-remote", "1–65535", x + half + gap),
            ] {
                let value = self.tailnet.fields[id].text().to_string();
                self.paint_input_row(
                    ctx,
                    layers,
                    font,
                    palette,
                    tokens,
                    cursor_on,
                    &tr(label),
                    Focus::Tailnet(id),
                    SshViewAction::FocusTailnetField(id),
                    &value,
                    hint,
                    left,
                    y,
                    half,
                )?;
            }
            y += field + gap;
            draw(
                self,
                layers,
                &tr("ssh-cancel"),
                SshViewAction::ForwardForm(false),
                x,
                y,
                half,
                ButtonVariant::Glass,
                true,
            )?;
            draw(
                self,
                layers,
                &tr("forward-start"),
                SshViewAction::AddForward,
                x + half + gap,
                y,
                half,
                ButtonVariant::Primary,
                self.forward_to_add().is_some(),
            )?;
        } else if view.forward_devices.is_empty() {
            ctx.draw_text(
                layers,
                font,
                x,
                y,
                &tr("forward-no-device"),
                palette.muted_text,
                width,
            )?;
        } else {
            draw(
                self,
                layers,
                &tr("forward-add"),
                SshViewAction::ForwardForm(true),
                x,
                y,
                width,
                ButtonVariant::Glass,
                true,
            )?;
        }
        Ok(area.origin.y + height)
    }
}
