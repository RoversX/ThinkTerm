//! The card a security key's sign-in shows over the window: plug the key
//! in, touch it, or type its PIN. It holds the keyboard and the pointer
//! while it is up, as the command palette does, and gives way to nothing:
//! the key is waiting.
//!
//! What it shows comes from `crate::security_key_prompt`. It goes up in the
//! window that last had the focus.

use super::{TermWindow, LAST_FOCUSED_WINDOW};
use crate::security_key_prompt::{self, Purpose, Shown, Stage};
use crate::termwindow::ui::icons::SvgIcon;
use crate::ui::{
    draw_button, draw_text_input, rect, ButtonSpec, ButtonVariant, ControlState, DrawContext,
    InteractionState, TextInputSpec, UiContext, UiTokens, WidgetKind,
};
use crate::utilsprites::RenderMetrics;
use anyhow::Context;
use fluent_bundle::FluentArgs;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wezterm_font::LoadedFont;
use window::color::LinearRgba;
use window::{
    KeyCode, KeyEvent, Modifiers, MouseCursor, MouseEvent, MouseEventKind, MousePress, RectF,
    WindowOps,
};

/// Above the command palette: the key is waiting on the person.
const ZINDEX: i8 = 13;

/// Design pixels, the 2x grid: see `DrawContext::px`.
const CARD_WIDTH: f32 = 680.0;
const CARD_PAD: f32 = 44.0;
/// Above the disc: room for its pulse to spread inside the card.
const TOP_PAD: f32 = 72.0;
const CARD_RADIUS: f32 = 64.0;
const DISC: f32 = 124.0;
const ICON: f32 = 60.0;
const GAP_AFTER_DISC: f32 = 30.0;
const LINE_GAP: f32 = 10.0;
const FIELD_HEIGHT: f32 = 68.0;
const BUTTON_HEIGHT: f32 = 64.0;
const BUTTON_GAP: f32 = 16.0;
const SECTION_GAP: f32 = 34.0;
/// A pulse, out from the disc and fading, every this long.
const PULSE: Duration = Duration::from_millis(1600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardAction {
    Cancel,
    Submit,
    Pin,
    /// Copy the new key's public line.
    CopyPublic,
}

/// The card's own state in this window.
#[derive(Default)]
pub(crate) struct SecurityKeyCard {
    widgets: UiContext<CardAction>,
    interaction: InteractionState<CardAction>,
}

fn tr_with(id: &str, args: &[(&str, String)]) -> String {
    let mut fluent = FluentArgs::new();
    for (name, value) in args {
        fluent.set(*name, value.clone());
    }
    crate::i18n::tr_args(id, &fluent)
}

fn tr_count(id: &str, name: &str, count: u32) -> String {
    let mut fluent = FluentArgs::new();
    fluent.set(name, count);
    crate::i18n::tr_args(id, &fluent)
}

/// The card's words for `shown`: title, the line under it, and what it
/// is for.
fn words(shown: &Shown) -> (String, String, String) {
    let create = shown.purpose == Purpose::Create;
    let title = |sign: &str, make: &str| crate::i18n::tr(if create { make } else { sign });
    let (title, detail) = match &shown.stage {
        Stage::InsertKey => (
            crate::i18n::tr("sk-card-insert-title"),
            if create {
                crate::i18n::tr("sk-card-create-insert-detail")
            } else {
                tr_with("sk-card-insert-detail", &[("key", shown.about.key.clone())])
            },
        ),
        Stage::TouchKey(device) => (
            crate::i18n::tr("sk-card-touch-title"),
            tr_with(
                if create {
                    "sk-card-create-touch-detail"
                } else {
                    "sk-card-touch-detail"
                },
                &[("device", device.clone())],
            ),
        ),
        Stage::Pin { retries, wrong } => (
            crate::i18n::tr("sk-card-pin-title"),
            match (retries, wrong) {
                (Some(n), true) => tr_count("sk-card-pin-wrong", "retries", *n),
                (Some(n), false) => tr_count("sk-card-pin-retries", "retries", *n),
                (None, true) => crate::i18n::tr("sk-card-pin-wrong-plain"),
                (None, false) => crate::i18n::tr("sk-card-pin-detail"),
            },
        ),
        Stage::Created { file, .. } => (
            crate::i18n::tr("sk-card-created-title"),
            tr_with("sk-card-created-detail", &[("file", file.clone())]),
        ),
        Stage::Failed(reason) => (
            title("sk-card-failed-title", "sk-card-create-failed-title"),
            reason.clone(),
        ),
    };
    let about = match (create, shown.about.host.is_empty()) {
        (false, _) => tr_with(
            "sk-card-for-host",
            &[
                ("host", shown.about.host.clone()),
                ("key", shown.about.key.clone()),
            ],
        ),
        (true, true) => tr_with("sk-card-create-for", &[("key", shown.about.key.clone())]),
        (true, false) => tr_with(
            "sk-card-create-for-host",
            &[
                ("host", shown.about.host.clone()),
                ("key", shown.about.key.clone()),
            ],
        ),
    };
    (title, detail, about)
}

impl TermWindow {
    /// Whether this is the window the card goes up in: the one that last
    /// had the focus, or every one before any had it.
    fn holds_security_key_card(&self) -> bool {
        match *LAST_FOCUSED_WINDOW.lock() {
            Some(id) => id == self.space_owner_id,
            None => true,
        }
    }

    /// The request the card shows in this window, if it is up here.
    pub(crate) fn security_key_card_up(&self) -> Option<Shown> {
        if !self.holds_security_key_card() {
            return None;
        }
        security_key_prompt::shown()
    }

    fn security_key_card_fonts(&self) -> anyhow::Result<(Rc<LoadedFont>, Rc<LoadedFont>)> {
        let native = crate::native_settings::load_shared();
        let size = crate::native_settings::home_font_size(&native) * 0.95;
        Ok((
            self.fonts
                .title_font_with_size_and_weight(size, 400)
                .context("security key card font")?,
            self.fonts
                .title_font_with_size_and_weight(size * 1.32, 650)
                .context("security key card title font")?,
        ))
    }

    pub(crate) fn paint_security_key_card(&mut self) -> anyhow::Result<()> {
        let Some(shown) = self.security_key_card_up() else {
            self.security_key_card.widgets.clear();
            return Ok(());
        };
        // Out of the window while it paints: the card's glass asks the
        // window how to draw itself.
        let mut card = std::mem::take(&mut self.security_key_card);
        let painted = self.paint_security_key_card_with(&shown, &mut card);
        self.security_key_card = card;
        painted
    }

    fn paint_security_key_card_with(
        &self,
        shown: &Shown,
        card_state: &mut SecurityKeyCard,
    ) -> anyhow::Result<()> {
        let now = Instant::now();
        let waiting = shown.stage.waits_on_key();
        if waiting {
            self.update_next_frame_time(Some(now + Duration::from_millis(16)));
        }
        let cursor_on = (now.duration_since(shown.since).as_millis() / 530) % 2 == 0;
        if !waiting {
            self.update_next_frame_time(Some(now + Duration::from_millis(530)));
        }

        let (body, title) = self.security_key_card_fonts()?;
        let body_metrics = RenderMetrics::with_font_metrics(&body.metrics());
        let title_metrics = RenderMetrics::with_font_metrics(&title.metrics());
        let mut palette = crate::termwindow::ui::context_menu::context_menu_palette(self.chrome());
        crate::native_settings::apply_ui_colors(&mut palette, self.config.ui_colors.as_ref());
        let mut tokens = UiTokens::for_dpi(self.dimensions.dpi);

        card_state.widgets.clear();
        let gl_state = self
            .render_state
            .as_ref()
            .context("security key card render state")?;
        let layer = gl_state
            .layer_for_zindex(ZINDEX)
            .context("security key card layer")?;
        let mut layers = layer.quad_allocator();
        // Its buttons are glass, as the window draws glass on the card.
        let glass = crate::termwindow::ui::glass::GroundGlass {
            window: self,
            ground: palette.control_bg,
            held: palette.control_bg,
            solid: true,
        };
        let ctx = DrawContext::new(gl_state, self.dimensions, &body_metrics).with_glass(&glass);
        let title_ctx = ctx.with_metrics(&title_metrics);

        let window_w = self.dimensions.pixel_width as f32;
        let window_h = self.dimensions.pixel_height as f32;
        let dark = palette.is_dark();

        // The window steps back behind the card.
        ctx.draw_rect(
            &mut layers,
            0,
            0.0,
            0.0,
            window_w,
            window_h,
            LinearRgba::with_components(0.0, 0.0, 0.0, if dark { 0.34 } else { 0.2 }),
        )?;

        let (title_text, detail_text, for_text) = words(shown);
        let public_line = match &shown.stage {
            Stage::Created { public_line, .. } => Some(public_line.clone()),
            _ => None,
        };
        let pad = ctx.px(CARD_PAD);
        let card_w = ctx
            .px(CARD_WIDTH)
            .min(window_w - ctx.px(48.0))
            .max(ctx.px(360.0));
        let inner = card_w - pad * 2.0;
        let line_h = body_metrics.cell_size.height as f32;
        let title_h = title_metrics.cell_size.height as f32;
        let pin = matches!(shown.stage, Stage::Pin { .. });
        // The public line in a box of its own, and the hint under it.
        let public_h = if public_line.is_some() {
            ctx.px(FIELD_HEIGHT) + ctx.px(LINE_GAP) + line_h + ctx.px(BUTTON_GAP)
        } else {
            0.0
        };
        let card_h = ctx.px(TOP_PAD)
            + ctx.px(DISC)
            + ctx.px(GAP_AFTER_DISC)
            + title_h
            + ctx.px(LINE_GAP)
            + line_h
            + ctx.px(LINE_GAP) * 0.6
            + line_h
            + ctx.px(SECTION_GAP)
            + if pin {
                ctx.px(FIELD_HEIGHT) + ctx.px(BUTTON_GAP)
            } else {
                0.0
            }
            + public_h
            + ctx.px(BUTTON_HEIGHT)
            + pad;
        let card_x = ((window_w - card_w) / 2.0).round();
        // A little above the middle, where the eye lands.
        let card_y = ((window_h - card_h) * 0.42).round().max(ctx.px(24.0));
        let card = rect(card_x, card_y, card_w, card_h);
        ctx.draw_elevated_surface(
            &mut layers,
            0,
            card,
            palette.control_bg,
            palette.control_border,
            LinearRgba::with_components(0.0, 0.0, 0.0, if dark { 0.6 } else { 0.38 }),
            ctx.px(CARD_RADIUS),
        )?;

        // The key, in a disc of the accent, pulsing while it waits.
        let cx = card_x + card_w / 2.0;
        let disc = ctx.px(DISC);
        let cy = card_y + ctx.px(TOP_PAD) + disc / 2.0;
        if waiting {
            let elapsed = now.duration_since(shown.since).as_secs_f32();
            let period = PULSE.as_secs_f32();
            for offset in [0.0, 0.5] {
                let phase = ((elapsed / period) + offset).fract();
                let eased = 1.0 - (1.0 - phase).powi(2);
                ctx.draw_disc(
                    &mut layers,
                    0,
                    cx,
                    cy,
                    disc * (1.0 + 0.5 * eased),
                    palette.accent.mul_alpha(0.26 * (1.0 - phase)),
                )?;
            }
        }
        ctx.draw_disc(
            &mut layers,
            0,
            cx,
            cy,
            disc,
            crate::ui::color::mix(
                palette.control_bg,
                palette.accent,
                if dark { 0.3 } else { 0.16 },
            ),
        )?;
        let icon = ctx.px(ICON);
        let (glyph, ink) = match shown.stage {
            Stage::Pin { .. } => (SvgIcon::Shield, palette.accent),
            Stage::Created { .. } => (SvgIcon::CircleCheck, palette.accent),
            Stage::Failed(_) => (SvgIcon::CircleAlert, palette.danger),
            _ => (SvgIcon::KeyRound, palette.accent),
        };
        ctx.draw_svg_icon(
            &mut layers,
            glyph,
            cx - icon / 2.0,
            cy - icon / 2.0,
            icon,
            ink,
        )?;

        // The words, centred.
        let centred = |ctx: &DrawContext,
                       layers: &mut crate::quad::TripleLayerQuadAllocator,
                       font: &Rc<LoadedFont>,
                       y: f32,
                       text: &str,
                       color: LinearRgba|
         -> anyhow::Result<()> {
            let width = ctx.measure_text_width(font, text).min(inner);
            ctx.draw_text(layers, font, cx - width / 2.0, y, text, color, inner)
        };
        let mut y = card_y + ctx.px(TOP_PAD) + disc + ctx.px(GAP_AFTER_DISC);
        centred(
            &title_ctx,
            &mut layers,
            &title,
            y,
            &title_text,
            palette.text,
        )?;
        y += title_h + ctx.px(LINE_GAP);
        let detail_color = match shown.stage {
            Stage::Pin { wrong: true, .. } | Stage::Failed(_) => palette.danger,
            _ => palette.text,
        };
        centred(&ctx, &mut layers, &body, y, &detail_text, detail_color)?;
        y += line_h + ctx.px(LINE_GAP) * 0.6;
        centred(&ctx, &mut layers, &body, y, &for_text, palette.muted_text)?;
        y += line_h + ctx.px(SECTION_GAP);

        if let Some(line) = &public_line {
            let field = rect(card_x + pad, y, inner, ctx.px(FIELD_HEIGHT));
            ctx.draw_rounded_frame(
                &mut layers,
                0,
                field.origin.x,
                field.origin.y,
                field.size.width,
                field.size.height,
                crate::ui::color::mix(palette.control_bg, palette.text, 0.06),
                palette.control_border,
                field.size.height / 2.0,
            )?;
            let text_pad = ctx.px(30.0);
            let shown_line = ctx.text_with_ellipsis(&body, line, inner - text_pad * 2.0);
            ctx.draw_text(
                &mut layers,
                &body,
                field.origin.x + text_pad,
                field.origin.y + (field.size.height - line_h) / 2.0,
                &shown_line,
                palette.muted_text,
                inner - text_pad * 2.0,
            )?;
            y += ctx.px(FIELD_HEIGHT) + ctx.px(LINE_GAP);
            let hint = crate::i18n::tr("sk-card-created-hint");
            centred(&ctx, &mut layers, &body, y, &hint, palette.muted_text)?;
            y += line_h + ctx.px(BUTTON_GAP);
        }

        // The PIN field and the public key's box round off like the
        // buttons under them.
        tokens.control_radius = ctx.px(FIELD_HEIGHT) / 2.0;
        if pin {
            let masked: String = "•".repeat(shown.pin.chars().count());
            draw_text_input(
                &ctx,
                &mut layers,
                &body,
                &mut card_state.widgets,
                &card_state.interaction,
                palette,
                tokens,
                ctx.px(30.0),
                cursor_on,
                TextInputSpec {
                    placeholder: &crate::i18n::tr("sk-card-pin-placeholder"),
                    text: &masked,
                    rect: rect(card_x + pad, y, inner, ctx.px(FIELD_HEIGHT)),
                    focused: true,
                    selected_all: false,
                    action: CardAction::Pin,
                },
                None,
            )?;
            y += ctx.px(FIELD_HEIGHT) + ctx.px(BUTTON_GAP);
        }

        let (pressed, hovered) = (
            card_state.interaction.pressed,
            card_state.interaction.hovered,
        );
        let button_state = |action: CardAction| {
            if pressed == Some(action) {
                ControlState::Pressed
            } else if hovered == Some(action) {
                ControlState::Hovered
            } else {
                ControlState::Normal
            }
        };
        let height = ctx.px(BUTTON_HEIGHT);
        let gap = ctx.px(BUTTON_GAP);
        // The card's buttons, left to right, the last the main one.
        let buttons: Vec<(CardAction, String, ButtonVariant, bool)> = match &shown.stage {
            Stage::Pin { .. } => vec![
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-cancel"),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::Submit,
                    crate::i18n::tr("sk-card-ok"),
                    ButtonVariant::GlassPrimary,
                    !shown.pin.is_empty(),
                ),
            ],
            Stage::Created { .. } => vec![
                (
                    CardAction::CopyPublic,
                    crate::i18n::tr("sk-card-copy-public"),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-done"),
                    ButtonVariant::GlassPrimary,
                    true,
                ),
            ],
            Stage::Failed(_) => vec![(
                CardAction::Cancel,
                crate::i18n::tr("sk-card-done"),
                ButtonVariant::GlassPrimary,
                true,
            )],
            _ => vec![(
                CardAction::Cancel,
                crate::i18n::tr("sk-card-cancel"),
                ButtonVariant::Glass,
                true,
            )],
        };
        let rects: Vec<RectF> = if buttons.len() == 1 {
            let width = (ctx.measure_text_width(&body, &buttons[0].1) + ctx.px(112.0)).min(inner);
            vec![rect(cx - width / 2.0, y, width, height)]
        } else {
            let count = buttons.len() as f32;
            let width = (inner - gap * (count - 1.0)) / count;
            (0..buttons.len())
                .map(|i| rect(card_x + pad + i as f32 * (width + gap), y, width, height))
                .collect()
        };
        for ((action, label, variant, enabled), button) in buttons.iter().zip(rects) {
            let state = if !enabled {
                ControlState::Disabled
            } else {
                button_state(*action)
            };
            draw_button(
                &ctx,
                &mut layers,
                &body,
                &mut card_state.widgets,
                palette,
                ButtonSpec {
                    label,
                    action: *action,
                    rect: button,
                    state,
                    kind: WidgetKind::Button,
                    variant: *variant,
                },
            )?;
        }
        Ok(())
    }

    /// The card takes every key while it is up. Returns whether it is up.
    pub(crate) fn security_key_card_key(
        &mut self,
        key: &KeyEvent,
        context: &dyn WindowOps,
    ) -> bool {
        let Some(shown) = self.security_key_card_up() else {
            return false;
        };
        if !key.key_is_down {
            return true;
        }
        let pin = matches!(shown.stage, Stage::Pin { .. });
        let plain = (key.modifiers - Modifiers::SHIFT)
            .remove_positional_mods()
            .is_empty();
        let done = matches!(shown.stage, Stage::Created { .. } | Stage::Failed(_));
        match &key.key {
            KeyCode::Char('\u{1b}') => security_key_prompt::cancel(shown.id),
            KeyCode::Char('\r') | KeyCode::Char('\n') if done => {
                security_key_prompt::cancel(shown.id)
            }
            KeyCode::Char('\r') | KeyCode::Char('\n') if pin => {
                if !shown.pin.is_empty() {
                    security_key_prompt::submit_pin(shown.id);
                }
            }
            KeyCode::Char('\u{8}') | KeyCode::Char('\u{7f}') if pin => {
                security_key_prompt::edit_pin(shown.id, |text| {
                    text.pop();
                });
            }
            KeyCode::Char(c) if pin && plain && !c.is_control() => {
                let c = *c;
                security_key_prompt::edit_pin(shown.id, |text| {
                    // A FIDO PIN is at most 63 bytes.
                    if text.len() + c.len_utf8() <= 63 {
                        text.push(c);
                    }
                });
            }
            KeyCode::Composed(text) if pin => {
                let typed = text.clone();
                security_key_prompt::edit_pin(shown.id, |pin| {
                    for c in typed.chars().filter(|c| !c.is_control()) {
                        if pin.len() + c.len_utf8() <= 63 {
                            pin.push(c);
                        }
                    }
                });
            }
            _ => {}
        }
        context.invalidate();
        true
    }

    /// The card takes every pointer event while it is up. Returns whether
    /// it is up.
    pub(crate) fn mouse_event_security_key_card(
        &mut self,
        event: &MouseEvent,
        context: &dyn WindowOps,
    ) -> bool {
        let Some(shown) = self.security_key_card_up() else {
            return false;
        };
        let x = event.coords.x as f32;
        let y = event.coords.y as f32;
        let card = &mut self.security_key_card;
        let hit = card.widgets.hit_test(x, y).map(|target| target.action);
        match event.kind {
            MouseEventKind::Move => {
                let hovered = hit.filter(|action| *action != CardAction::Pin);
                if card.interaction.hovered != hovered {
                    card.interaction.hovered = hovered;
                    context.invalidate();
                }
                context.set_cursor(Some(match hit {
                    Some(CardAction::Pin) => MouseCursor::Text,
                    Some(_) => MouseCursor::Hand,
                    None => MouseCursor::Arrow,
                }));
            }
            MouseEventKind::Press(MousePress::Left) => {
                card.interaction.pressed = hit;
                context.invalidate();
            }
            MouseEventKind::Release(MousePress::Left) => {
                let pressed = card.interaction.pressed.take();
                if pressed.is_some() && pressed == hit {
                    match hit {
                        Some(CardAction::Cancel) => security_key_prompt::cancel(shown.id),
                        Some(CardAction::Submit) if !shown.pin.is_empty() => {
                            security_key_prompt::submit_pin(shown.id)
                        }
                        Some(CardAction::CopyPublic) => {
                            if let Stage::Created { public_line, .. } = &shown.stage {
                                self.copy_to_clipboard(
                                    config::keyassignment::ClipboardCopyDestination::Clipboard,
                                    public_line.clone(),
                                );
                            }
                        }
                        _ => {}
                    }
                }
                context.invalidate();
            }
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wezterm_ssh::SecurityKeyUse;

    fn shown(stage: Stage) -> Shown {
        Shown {
            id: 1,
            purpose: Purpose::SignIn,
            about: SecurityKeyUse {
                host: "lab".into(),
                key: "id_ecdsa_sk".into(),
            },
            stage,
            since: Instant::now(),
            pin: String::new(),
        }
    }

    #[test]
    fn each_stage_says_what_to_do() {
        crate::i18n::install();
        let (title, detail, _) = words(&shown(Stage::TouchKey("YubiKey 5C".into())));
        assert!(!title.is_empty());
        assert!(detail.contains("YubiKey 5C"));
        let (_, detail, _) = words(&shown(Stage::InsertKey));
        assert!(detail.contains("id_ecdsa_sk"));
        let (_, detail, _) = words(&shown(Stage::Pin {
            retries: Some(3),
            wrong: true,
        }));
        assert!(detail.contains('3'));
    }
}
