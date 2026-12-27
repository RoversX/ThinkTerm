//! The card a security key's sign-in shows over the window: plug the key
//! in, touch it, or type its PIN. It holds the keyboard and the pointer
//! while it is up, as the command palette does, and gives way to nothing:
//! the key is waiting.
//!
//! What it shows comes from `crate::security_key_prompt`. It goes up in the
//! window that last had the focus.

use super::{TermWindow, LAST_FOCUSED_WINDOW};
use crate::security_key_prompt::{self, KeyOptions, Purpose, Shown, Stage};
use crate::ssh_host_keys::Action as HostAction;
use crate::termwindow::ui::icons::SvgIcon;
use crate::ui::{
    apply_wheel, draw_button, draw_text_input, rect, ButtonSpec, ButtonVariant, ControlState,
    DrawContext, InteractionState, ScrollState, TextInputSpec, UiContext, UiTokens, WidgetKind,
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
/// The most loaded keys shown per page.
const MOST_LISTED: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardAction {
    Cancel,
    Submit,
    Pin,
    /// Copy the new key's public line.
    CopyPublic,
    CopyFingerprint,
    /// The kind of key to make: Ed25519, or ECDSA.
    SetEd25519(bool),
    /// The PIN at every sign-in, or a touch alone.
    SetVerify(bool),
    /// Kept on the security key, or only in a file here.
    SetResident(bool),
    /// The loaded key at this place is the host's.
    Choose(usize),
    Page(usize),
    RecoverCopy,
    ReviewHost(HostAction),
}

/// The card's own state in this window.
#[derive(Default)]
pub(crate) struct SecurityKeyCard {
    widgets: UiContext<CardAction>,
    interaction: InteractionState<CardAction>,
    painted: Option<(u64, Instant)>,
    copied_until: Option<Instant>,
    page: usize,
    review_scroll: Option<ScrollState>,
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
    let load = shown.purpose == Purpose::Load;
    let title = |sign: &str, make: &str, read: &str| {
        crate::i18n::tr(match shown.purpose {
            Purpose::SignIn => sign,
            Purpose::Create => make,
            Purpose::Load => read,
        })
    };
    let (title, detail) = match &shown.stage {
        Stage::HostChanged(review) => {
            // A match is a hint, never proof that the selected host is safe.
            let mut detail = crate::i18n::tr("ssh-host-key-warning");
            if let Some((_, label)) = &review.other {
                detail.push(' ');
                detail.push_str(&tr_with("ssh-host-key-recognized", &[("name", label.clone())]));
            }
            return (
                crate::i18n::tr("ssh-host-key-changed"),
                detail,
                String::new(),
            );
        }
        Stage::InsertKey => (
            crate::i18n::tr("sk-card-insert-title"),
            match shown.purpose {
                Purpose::Create => crate::i18n::tr("sk-card-create-insert-detail"),
                Purpose::Load => crate::i18n::tr("sk-card-load-insert-detail"),
                Purpose::SignIn => {
                    tr_with("sk-card-insert-detail", &[("key", shown.about.key.clone())])
                }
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
                (None, false) => title(
                    "sk-card-pin-detail",
                    "sk-card-create-pin-detail",
                    "sk-card-load-pin-detail",
                ),
            },
        ),
        Stage::Options => (
            crate::i18n::tr("sk-card-options-title"),
            options_hint(shown.options),
        ),
        Stage::Loaded { files } => (
            tr_count("sk-card-loaded-title", "count", files.len() as u32),
            if files.len() == 1 {
                crate::i18n::tr("sk-card-loaded-one")
            } else {
                crate::i18n::tr("sk-card-loaded-pick")
            },
        ),
        Stage::Recover { file } => (
            crate::i18n::tr("sk-card-recover-title"),
            tr_with("sk-card-recover-detail", &[("file", file.clone())]),
        ),
        Stage::Passphrase { wrong } => (
            crate::i18n::tr("sk-card-passphrase-title"),
            if *wrong {
                crate::i18n::tr("sk-card-passphrase-wrong")
            } else {
                crate::i18n::tr("sk-card-passphrase-detail")
            },
        ),
        Stage::Created { file, .. } => (
            crate::i18n::tr("sk-card-created-title"),
            tr_with("sk-card-created-detail", &[("file", file.clone())]),
        ),
        Stage::Failed(reason) => (
            title(
                "sk-card-failed-title",
                "sk-card-create-failed-title",
                "sk-card-load-failed-title",
            ),
            reason.clone(),
        ),
    };
    // While no key file is named yet -- choosing what to make, or reading
    // what the key keeps -- only the host it is for.
    let for_host = || {
        if shown.about.host.is_empty() {
            String::new()
        } else {
            tr_with("sk-card-for", &[("host", shown.about.host.clone())])
        }
    };
    if (load && !matches!(shown.stage, Stage::Passphrase { .. }))
        || (create && shown.about.key.is_empty())
    {
        return (title, detail, for_host());
    }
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

/// The line under the options' title: what the key chosen so far is.
fn options_hint(options: KeyOptions) -> String {
    crate::i18n::tr(match (options.resident, options.verify) {
        (true, true) => "sk-card-options-resident-verify",
        (true, false) => "sk-card-options-resident",
        (false, true) => "sk-card-options-verify",
        (false, false) if options.ed25519 => "sk-card-options-ed25519",
        (false, false) => "sk-card-options-plain",
    })
}

fn detail_lines(stage: &Stage, detail: String, measure: impl FnMut(&str) -> f32) -> Vec<String> {
    if matches!(
        stage,
        Stage::HostChanged(_) | Stage::Failed(_) | Stage::Recover { .. }
    ) {
        crate::termwindow::ui::right_sidebar::wrap_snippet_text_for_width(
            &detail, 8, false, measure,
        )
    } else {
        vec![detail]
    }
}

/// The rows of choices the card shows above its buttons: the options'
/// three pairs, or a loaded key a row. Each choice: its action, its label,
/// and whether it is the one chosen.
fn choice_rows(
    shown: &Shown,
    page: usize,
    page_size: usize,
) -> Vec<Vec<(CardAction, String, bool)>> {
    let tr = crate::i18n::tr;
    match &shown.stage {
        Stage::HostChanged(review) => {
            if review.other.is_some() {
                vec![vec![(
                    CardAction::ReviewHost(HostAction::Select),
                    tr("ssh-host-key-other"),
                    false,
                )]]
            } else {
                vec![
                    vec![(
                        CardAction::ReviewHost(HostAction::Add),
                        tr("ssh-host-key-add"),
                        false,
                    )],
                    vec![(
                        CardAction::ReviewHost(HostAction::Replace),
                        tr("ssh-host-key-replace"),
                        false,
                    )],
                ]
            }
        }
        Stage::Options => {
            let options = shown.options;
            vec![
                vec![
                    (
                        CardAction::SetEd25519(false),
                        tr("sk-card-option-ecdsa"),
                        !options.ed25519,
                    ),
                    (
                        CardAction::SetEd25519(true),
                        tr("sk-card-option-ed25519"),
                        options.ed25519,
                    ),
                ],
                vec![
                    (
                        CardAction::SetVerify(false),
                        tr("sk-card-option-touch"),
                        !options.verify,
                    ),
                    (
                        CardAction::SetVerify(true),
                        tr("sk-card-option-touch-pin"),
                        options.verify,
                    ),
                ],
                vec![
                    (
                        CardAction::SetResident(false),
                        tr("sk-card-option-file"),
                        !options.resident,
                    ),
                    (
                        CardAction::SetResident(true),
                        tr("sk-card-option-kept"),
                        options.resident,
                    ),
                ],
            ]
        }
        Stage::Loaded { files } => files
            .iter()
            .enumerate()
            .skip(page * page_size)
            .take(page_size)
            .map(|(index, file)| vec![(CardAction::Choose(index), file.clone(), false)])
            .collect(),
        _ => vec![],
    }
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
            self.security_key_card.painted = None;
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
        if card_state.painted != Some((shown.id, shown.since)) {
            card_state.interaction = InteractionState::default();
            card_state.copied_until = None;
            card_state.page = 0;
            card_state.review_scroll = None;
        }
        if card_state
            .review_scroll
            .as_mut()
            .is_some_and(|scroll| scroll.advance_animation(now))
        {
            self.update_next_frame_time(Some(now + Duration::from_millis(8)));
        }
        card_state.painted = Some((shown.id, shown.since));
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
        let reviewing = matches!(shown.stage, Stage::HostChanged(_));
        let compact = reviewing && (window_h < ctx.px(1000.0) || window_w < ctx.px(750.0));
        let pad = ctx.px(if compact { 22.0 } else { CARD_PAD });
        let card_w = ctx
            .px(if reviewing { 1000.0 } else { CARD_WIDTH })
            .min(window_w - ctx.px(48.0))
            .max(ctx.px(360.0));
        let inner = card_w - pad * 2.0;
        let details = detail_lines(&shown.stage, detail_text, |text| {
            ctx.measure_text_width(&body, text) / inner.max(1.0)
        });
        let line_h = body_metrics.cell_size.height as f32;
        let title_h = title_metrics.cell_size.height as f32;
        let pin = shown.stage.takes_text();
        // The public line in a box of its own, and the hint under it.
        let public_h = if public_line.is_some() {
            ctx.px(FIELD_HEIGHT) + ctx.px(LINE_GAP) + line_h + ctx.px(BUTTON_GAP)
        } else {
            0.0
        };
        let fingerprints = match &shown.stage {
            Stage::HostChanged(review) => {
                crate::ssh_host_keys::fingerprint_lines(&review.fingerprint, |text| {
                    ctx.measure_text_width(&body, text) / (inner - ctx.px(24.0)).max(1.0)
                })
            }
            _ => Vec::new(),
        };
        let key_h = if reviewing {
            line_h * fingerprints.len() as f32 + ctx.px(24.0)
        } else {
            0.0
        };
        let top_pad = ctx.px(if compact {
            20.0
        } else if reviewing {
            42.0
        } else {
            TOP_PAD
        });
        let disc = ctx.px(if compact {
            52.0
        } else if reviewing {
            92.0
        } else {
            DISC
        });
        let after_disc = ctx.px(if compact { 10.0 } else { GAP_AFTER_DISC });
        let section_gap = ctx.px(if compact { 14.0 } else { SECTION_GAP });
        let base_height = top_pad
            + disc
            + after_disc
            + key_h
            + if reviewing { ctx.px(12.0) } else { 0.0 }
            + title_h
            + ctx.px(LINE_GAP)
            + line_h * details.len() as f32
            + ctx.px(LINE_GAP) * 0.6
            + line_h
            + section_gap
            + if pin {
                ctx.px(FIELD_HEIGHT) + ctx.px(BUTTON_GAP)
            } else {
                0.0
            }
            + public_h
            + ctx.px(BUTTON_HEIGHT)
            + pad;
        let row_height = ctx.px(BUTTON_HEIGHT) + ctx.px(BUTTON_GAP);
        let page_size =
            (((window_h - ctx.px(48.0) - base_height) / row_height) as usize).clamp(1, MOST_LISTED);
        let pages = match &shown.stage {
            Stage::Loaded { files } => files.len().div_ceil(page_size).max(1),
            _ => 1,
        };
        card_state.page = card_state.page.min(pages - 1);
        let rows = choice_rows(shown, card_state.page, page_size);
        let rows_h = rows.len() as f32 * row_height;
        let card_h = base_height + rows_h;
        let card_x = ((window_w - card_w) / 2.0).round();
        // A little above the middle, where the eye lands.
        let mut card_y = ((window_h - card_h) * 0.42).round().max(ctx.px(24.0));
        if reviewing {
            // Keep every fingerprint character readable, even when the
            // available height cannot fit the warning and all actions.
            let scroll = card_state
                .review_scroll
                .get_or_insert_with(ScrollState::new);
            scroll.set_extents(window_h, card_h + ctx.px(48.0));
            card_y -= scroll.offset;
        }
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
        let cy = card_y + top_pad + disc / 2.0;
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
                if reviewing {
                    palette.danger
                } else {
                    palette.accent
                },
                if reviewing {
                    0.14
                } else if dark {
                    0.3
                } else {
                    0.16
                },
            ),
        )?;
        let icon = ctx.px(ICON).min(disc * 0.6);
        let (glyph, ink) = match shown.stage {
            Stage::Pin { .. } => (SvgIcon::Shield, palette.accent),
            Stage::Created { .. } => (SvgIcon::CircleCheck, palette.accent),
            Stage::Failed(_) | Stage::HostChanged(_) => (SvgIcon::CircleAlert, palette.danger),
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
        let mut y = card_y + top_pad + disc + after_disc;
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
            Stage::Pin { wrong: true, .. }
            | Stage::Passphrase { wrong: true }
            | Stage::Failed(_) => palette.danger,
            _ => palette.text,
        };
        for detail in &details {
            centred(&ctx, &mut layers, &body, y, detail, detail_color)?;
            y += line_h;
        }
        y += ctx.px(LINE_GAP) * 0.6;
        let for_text = if let Stage::HostChanged(review) = &shown.stage {
            let suffix = format!(" · {}", review.address);
            let room = (inner - ctx.measure_text_width(&body, &suffix)).max(0.0);
            format!(
                "{}{suffix}",
                ctx.text_with_ellipsis(&body, &review.label, room)
            )
        } else {
            for_text
        };
        centred(&ctx, &mut layers, &body, y, &for_text, palette.muted_text)?;
        y += line_h;
        if reviewing {
            y += ctx.px(12.0);
            ctx.draw_rounded_rect(
                &mut layers,
                0,
                cx - inner / 2.0,
                y,
                inner,
                key_h,
                palette.separator.mul_alpha(0.45),
                ctx.px(14.0),
            )?;
            y += ctx.px(12.0);
            for line in fingerprints {
                centred(&ctx, &mut layers, &body, y, &line, palette.text)?;
                y += line_h;
            }
            y += ctx.px(12.0);
        }
        y += section_gap;
        // The choices, drawn with the buttons below.
        let rows_y = y;
        y += rows_h;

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
                    placeholder: &crate::i18n::tr(
                        if matches!(shown.stage, Stage::Passphrase { .. }) {
                            "sk-card-passphrase-placeholder"
                        } else {
                            "sk-card-pin-placeholder"
                        },
                    ),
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
        // The choices: side by side in a row, the chosen one in the accent.
        for (n, row) in rows.iter().enumerate() {
            let count = row.len() as f32;
            let width = (inner - gap * (count - 1.0)) / count;
            let row_y = rows_y + n as f32 * (height + gap);
            for (i, (action, label, chosen)) in row.iter().enumerate() {
                let label = ctx.text_with_ellipsis(&body, label, width - ctx.px(48.0));
                draw_button(
                    &ctx,
                    &mut layers,
                    &body,
                    &mut card_state.widgets,
                    palette,
                    ButtonSpec {
                        label: &label,
                        action: *action,
                        rect: rect(
                            card_x + pad + i as f32 * (width + gap),
                            row_y,
                            width,
                            height,
                        ),
                        state: button_state(*action),
                        kind: WidgetKind::Button,
                        variant: if *chosen {
                            ButtonVariant::GlassPrimary
                        } else {
                            ButtonVariant::Glass
                        },
                    },
                )?;
            }
        }
        // The card's buttons, left to right, the last the main one.
        let buttons: Vec<(CardAction, String, ButtonVariant, bool)> = match &shown.stage {
            Stage::Pin { .. } | Stage::Passphrase { .. } => vec![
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
            Stage::Options => vec![
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-cancel"),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::Submit,
                    crate::i18n::tr("sk-card-continue"),
                    ButtonVariant::GlassPrimary,
                    true,
                ),
            ],
            Stage::Recover { .. } => vec![
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-cancel"),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::RecoverCopy,
                    crate::i18n::tr("sk-card-recover-copy"),
                    ButtonVariant::GlassPrimary,
                    true,
                ),
            ],
            Stage::Loaded { .. } if pages > 1 => vec![
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-cancel"),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::Page(card_state.page.saturating_sub(1)),
                    crate::i18n::tr("sk-card-prev-page"),
                    ButtonVariant::Glass,
                    card_state.page > 0,
                ),
                (
                    CardAction::Page((card_state.page + 1).min(pages - 1)),
                    crate::i18n::tr("sk-card-next-page"),
                    ButtonVariant::Glass,
                    card_state.page + 1 < pages,
                ),
            ],
            Stage::HostChanged(_) => vec![
                (
                    CardAction::CopyFingerprint,
                    crate::i18n::tr(if card_state.copied_until.is_some_and(|end| now < end) {
                        "ssh-host-key-copied"
                    } else {
                        "ssh-host-key-copy"
                    }),
                    ButtonVariant::Glass,
                    true,
                ),
                (
                    CardAction::Cancel,
                    crate::i18n::tr("sk-card-cancel"),
                    ButtonVariant::Glass,
                    true,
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

    fn copy_host_fingerprint(&mut self, shown: &Shown) {
        if let Stage::HostChanged(review) = &shown.stage {
            if self.security_key_card.painted == Some((shown.id, shown.since)) {
                self.copy_to_clipboard(
                    config::keyassignment::ClipboardCopyDestination::Clipboard,
                    review.fingerprint.clone(),
                );
                self.security_key_card.copied_until = Some(Instant::now() + Duration::from_secs(2));
            }
        }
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
        if matches!(shown.stage, Stage::HostChanged(_)) {
            let step = self.ui_f32(68.0);
            let card = &mut self.security_key_card;
            if let Some(scroll) = card.review_scroll.as_mut() {
                let delta = match key.key {
                    KeyCode::UpArrow => -step,
                    KeyCode::DownArrow => step,
                    KeyCode::PageUp => -scroll.viewport_extent,
                    KeyCode::PageDown => scroll.viewport_extent,
                    KeyCode::Home => -scroll.content_extent,
                    KeyCode::End => scroll.content_extent,
                    _ => 0.0,
                };
                if delta != 0.0 {
                    scroll.scroll_by(delta);
                    card.interaction = InteractionState::default();
                    card.widgets.clear();
                    context.invalidate();
                    return true;
                }
            }
        }
        let pin = shown.stage.takes_text();
        let mods = (key.modifiers - Modifiers::SHIFT).remove_positional_mods();
        if matches!(shown.stage, Stage::HostChanged(_))
            && (mods == Modifiers::CTRL || mods == Modifiers::SUPER)
            && matches!(
                crate::inputmap::shortcut_event(key).key,
                KeyCode::Char('c' | 'C')
            )
        {
            self.copy_host_fingerprint(&shown);
            context.invalidate();
            return true;
        }
        // A character AltGr made (Ctrl+Alt on Windows) is typed as well.
        let plain = mods.is_empty() || mods == Modifiers::CTRL | Modifiers::ALT;
        // A passphrase is as often pasted, from a password manager, as typed
        // -- on a non-Latin layout too, by the key's Latin letter.
        let paste = matches!(
            crate::inputmap::shortcut_event(key).key,
            KeyCode::Char('v') | KeyCode::Char('V')
        ) && (mods == Modifiers::CTRL || mods == Modifiers::SUPER);
        if pin && paste {
            if let Some(window) = self.window.as_ref().cloned() {
                let future = window.get_clipboard(::window::Clipboard::Clipboard);
                let id = shown.id;
                let since = shown.since;
                promise::spawn::spawn(async move {
                    if let Ok(text) = future.await {
                        security_key_prompt::append_text(id, since, &text);
                    }
                })
                .detach();
            }
            return true;
        }
        let done = matches!(shown.stage, Stage::Created { .. } | Stage::Failed(_));
        match &key.key {
            KeyCode::Char('\u{1b}') => security_key_prompt::cancel(shown.id),
            KeyCode::Char('\r') | KeyCode::Char('\n') if done => {
                security_key_prompt::cancel(shown.id)
            }
            KeyCode::Char('\r') | KeyCode::Char('\n') if shown.stage == Stage::Options => {
                security_key_prompt::choose(shown.id, 0)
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
                security_key_prompt::append_text(shown.id, shown.since, &c.to_string());
            }
            KeyCode::Composed(text) if pin => {
                security_key_prompt::append_text(shown.id, shown.since, text);
            }
            _ => {}
        }
        context.invalidate();
        true
    }

    fn review_host_key(&mut self, action: HostAction, review: Box<crate::ssh_host_keys::Review>) {
        use super::content_view::RemoteHostCommand;
        use super::ssh_hosts_view::{SshHostsView, SSH_HOSTS_CONTENT_VIEW_KEY};
        let id = match self.content_view_id_for_key(SSH_HOSTS_CONTENT_VIEW_KEY) {
            Some(id) => {
                self.activate_content_view(id);
                id
            }
            None => {
                self.open_content_view(Box::new(SshHostsView::new().in_window(self.window.clone())))
            }
        };
        if let Some(view) = self.content_view_mut_by_id(id) {
            let host_id = review.id.clone();
            view.run_remote_host_command(&host_id, RemoteHostCommand::ReviewKey(action, review));
        }
        self.invalidate_window();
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
        let scale = self.ui_f32(1.0);
        let card = &mut self.security_key_card;
        if card.painted != Some((shown.id, shown.since)) {
            // A click on the old card cannot answer a new recovery prompt.
            context.invalidate();
            return true;
        }
        let hit = card.widgets.hit_test(x, y).map(|target| target.action);
        match event.kind {
            MouseEventKind::VertWheel(_) => {
                if card
                    .review_scroll
                    .as_mut()
                    .is_some_and(|scroll| apply_wheel(event, scroll, scale))
                {
                    card.interaction = InteractionState::default();
                    card.widgets.clear();
                    context.invalidate();
                }
            }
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
                        Some(CardAction::ReviewHost(action)) => {
                            if let Stage::HostChanged(review) = shown.stage {
                                security_key_prompt::cancel(shown.id);
                                self.review_host_key(action, review);
                            }
                        }
                        Some(CardAction::Cancel) => security_key_prompt::cancel(shown.id),
                        Some(CardAction::Submit) if shown.stage == Stage::Options => {
                            security_key_prompt::choose(shown.id, 0)
                        }
                        Some(CardAction::SetEd25519(on)) => {
                            security_key_prompt::set_options(shown.id, |o| o.ed25519 = on)
                        }
                        Some(CardAction::SetVerify(on)) => {
                            security_key_prompt::set_options(shown.id, |o| o.verify = on)
                        }
                        Some(CardAction::SetResident(on)) => {
                            security_key_prompt::set_options(shown.id, |o| o.resident = on)
                        }
                        Some(CardAction::Choose(index))
                            if matches!(shown.stage, Stage::Loaded { .. }) =>
                        {
                            security_key_prompt::choose(shown.id, index)
                        }
                        Some(CardAction::RecoverCopy)
                            if matches!(shown.stage, Stage::Recover { .. }) =>
                        {
                            security_key_prompt::choose(shown.id, 0)
                        }
                        Some(CardAction::Page(page))
                            if matches!(shown.stage, Stage::Loaded { .. }) =>
                        {
                            card.page = page;
                            card.widgets.clear();
                        }
                        Some(CardAction::Submit) if !shown.pin.is_empty() => {
                            security_key_prompt::submit_pin(shown.id)
                        }
                        Some(CardAction::CopyFingerprint) => self.copy_host_fingerprint(&shown),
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
                saved_host_id: None,
                host: "lab".into(),
                key: "id_ecdsa_sk".into(),
            },
            stage,
            since: Instant::now(),
            pin: String::new(),
            options: KeyOptions::default(),
        }
    }

    #[test]
    fn host_key_warning_only_offers_review_or_an_already_matching_host() {
        let mut review = crate::ssh_host_keys::Review {
            id: "example".into(),
            route: "example".into(),
            label: "Linux".into(),
            address: "192.0.2.10:22".into(),
            expected: None,
            fingerprint: format!("SHA256:{}", "A".repeat(43)),
            other: None,
        };
        crate::i18n::install();
        let buttons = |r| {
            let card = shown(Stage::HostChanged(Box::new(r)));
            let (_, detail, _) = words(&card);
            assert!(detail.starts_with(&crate::i18n::tr("ssh-host-key-warning")));
            choice_rows(&card, 0, 1)
                .into_iter()
                .flatten()
                .map(|(action, _, _)| action)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            buttons(review.clone()),
            [
                CardAction::ReviewHost(HostAction::Add),
                CardAction::ReviewHost(HostAction::Replace),
            ]
        );
        review.other = Some(("system-b".into(), "Windows".into()));
        assert_eq!(
            buttons(review),
            [CardAction::ReviewHost(HostAction::Select)]
        );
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

    #[test]
    fn the_windows_recovery_command_fits_in_a_wrapped_failure() {
        crate::i18n::install();
        let message =
            security_key_prompt::error_text(&wezterm_ssh::SecurityKeyError::ListNeedsAdministrator)
                .unwrap();
        let card = shown(Stage::Failed(message));
        let (_, detail, _) = words(&card);
        let lines = detail_lines(&card.stage, detail, |text| {
            text.chars().count() as f32 / 28.0
        });
        assert!(lines.len() > 1);
        assert!(lines.join(" ").contains("ssh-keygen -K"));
    }

    #[test]
    fn every_page_selects_the_original_credential_index() {
        let card = shown(Stage::Loaded {
            files: (0..14).map(|n| n.to_string()).collect(),
        });
        for page_size in 1..=MOST_LISTED {
            let actions: Vec<_> = (0..14usize.div_ceil(page_size))
                .flat_map(|page| choice_rows(&card, page, page_size))
                .flatten()
                .map(|(action, _, _)| action)
                .collect();
            assert_eq!(actions, (0..14).map(CardAction::Choose).collect::<Vec<_>>());
        }
    }
}
