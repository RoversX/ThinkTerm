//! Appearance previews use the same resolved colours as ThinkTerm. The
//! drawings are synthetic and never sample the user's windows or terminal.

use super::*;
use crate::ui::color::mix;

impl TileColor {
    /// As on iOS and Android, the colour moves from the tile to the symbol
    /// at night. Lift the finer desktop strokes against the dark glass.
    fn dark_ink(self) -> LinearRgba {
        let (r, g, b) = match self {
            Self::Gray => (0x9B, 0x9B, 0xA0),
            Self::Slate => (0xA4, 0xB6, 0xD3),
            Self::Indigo => (0x85, 0x85, 0xFF),
            Self::Teal => (0x40, 0xC8, 0xE0),
            _ => return self.linear(),
        };
        LinearRgba::with_srgba(r, g, b, 0xFF)
    }

    pub(super) fn tile_colours(self, dark: f32) -> (LinearRgba, LinearRgba) {
        let white = LinearRgba::with_srgba(255, 255, 255, 255);
        let glass = LinearRgba::with_srgba(0x16, 0x16, 0x18, 255);
        if dark <= 0.0 {
            return (self.linear(), white);
        }
        if dark >= 1.0 {
            return (glass, self.dark_ink());
        }
        // Darken the ground slightly ahead of tinting the strokes.
        (
            mix(self.linear(), glass, (dark * 1.2).min(1.0)),
            mix(white, self.dark_ink(), (dark * 1.2 - 0.2).max(0.0)),
        )
    }
}

/// Keep the four modes together or split into two balanced pairs. Long
/// captions can wrap instead of pushing a fourth choice off the right edge.
#[derive(Clone, Copy)]
struct ModeGrid {
    columns: usize,
    width: f32,
    gap: f32,
}

impl ModeGrid {
    fn new(width: f32, gap: f32, minimum: f32) -> Self {
        let columns = if width >= 4.0 * minimum + 3.0 * gap {
            4
        } else {
            2
        };
        Self {
            columns,
            width,
            gap,
        }
    }

    fn cell(self, index: usize) -> (f32, f32) {
        let column = (index % self.columns) as f32;
        let pitch = (self.width + self.gap) / self.columns as f32;
        let left = (column * pitch).round();
        (left, ((column + 1.0) * pitch - self.gap).round() - left)
    }
}

/// The wallpaper is shared by all four modes. Pick a few resolutions and
/// aspect ratios so a resize never fills the glyph atlas with a new bitmap
/// for every pixel of travel. The actual grid and its hit boxes stay exact.
fn wallpaper_size(width: f32, height: f32) -> (usize, usize, usize) {
    let h = [96, 160, 224, 288]
        .iter()
        .copied()
        .find(|&h| height <= h as f32)
        .unwrap_or(288);
    let ratio = width / height.max(1.0);
    let aspect = [1.82_f32, 2.3, 2.9, 3.7, 4.8, 6.2]
        .iter()
        .copied()
        .find(|&r| ratio <= 1.12 * r)
        .unwrap_or(6.2);
    (
        (h as f32 * aspect).round() as usize,
        h,
        (h as f32 * 0.17).round() as usize,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpacityLayout {
    Inline,
    BelowTitle,
    SeparateTrack,
}

impl OpacityLayout {
    /// Reserve the reset slot and the widest value continuously. Starting
    /// a drag must not move either endpoint under the pointer.
    fn fit(
        room: f32,
        indented: f32,
        caption: f32,
        controls: f32,
        knob: f32,
        min_track: f32,
    ) -> (Self, f32) {
        if indented >= caption + controls + min_track {
            (Self::Inline, indented - caption - controls)
        } else if indented >= controls + min_track {
            (Self::BelowTitle, indented - controls)
        } else if room >= controls + min_track {
            (Self::BelowTitle, room - controls)
        } else {
            (Self::SeparateTrack, (room - knob).max(1.0))
        }
    }
}

impl SettingsWindow {
    pub(super) fn paint_theme_modes(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let chosen = self.native_settings.appearance.theme_mode;
        let previews = self.theme_previews();
        let palette = self.palette();
        let gap = self.ui_px(24.0).round();
        let minimum = self
            .ui_px(216.0)
            .max(self.metrics.cell_size.height as f32 * 5.5);
        let grid = ModeGrid::new(width, gap, minimum);
        let height = (grid.cell(0).1 * 0.55).round().min(self.ui_px(206.0));
        let radius = (height * 0.17).round();
        let (texture_w, texture_h, texture_radius) = wallpaper_size(grid.cell(0).1, height);
        let desktop = self
            .render_state
            .as_ref()
            .context("settings render state")?
            .glyph_cache
            .borrow_mut()
            .cached_settings_backdrop(
                texture_w,
                texture_h,
                texture_radius,
                crate::termwindow::ui::icons::PreviewGlass::None,
                false,
            )?
            .texture_coords();
        let mut top = y;
        let mut end = y;
        for (index, mode) in NativeThemeMode::ALL.iter().copied().enumerate() {
            if index != 0 && index % grid.columns == 0 {
                top = end + gap;
            }
            let (offset, w) = grid.cell(index);
            let left = x.round() + offset;
            let top = top.round();
            let action = SettingsAction::SetThemeMode(mode);
            let selected = self.ui.motion.highlight(action, mode == chosen);
            let hover = self.ui.interaction.hovered == Some(action);
            // A small gap keeps the accent distinct from the blue desktop.
            // Neither the wallpaper nor the miniature moves on selection.
            let pressed = hover && self.ui.interaction.pressed == Some(action);
            let emphasis = if pressed {
                1.0
            } else {
                selected.max(if hover { 0.4 } else { 0.0 })
            };
            if emphasis > 0.0 {
                let edge = self.ui_px(4.0).round().max(1.0);
                for (outset, fill) in [
                    (edge * 2.0, self.chrome_palette.accent.mul_alpha(emphasis)),
                    (edge, palette.window_bg),
                ] {
                    self.draw_rounded_rect(
                        layers,
                        0,
                        left - outset,
                        top - outset,
                        w + 2.0 * outset,
                        height + 2.0 * outset,
                        fill,
                        radius + outset,
                    )?;
                }
            }
            self.draw_picture_rect(layers, 0, desktop, left, top, w, height)?;

            let inset_x = (height * 0.14).round();
            let inset_y = (height * 0.095).round();
            let window = (
                left + inset_x,
                top + inset_y,
                w - 2.0 * inset_x,
                height - 2.0 * inset_y,
                (height * 0.09).round(),
            );
            self.draw_rounded_rect(
                layers,
                0,
                window.0,
                window.1 + self.ui_px(3.0).round(),
                window.2,
                window.3,
                LinearRgba::with_components(0.0, 0.0, 0.0, 0.18),
                window.4,
            )?;
            match mode {
                NativeThemeMode::System => {
                    // Clip two copies of one drawing at exactly the same
                    // edge. The prompt and text still line up at any scale.
                    let middle = (left + w / 2.0).round();
                    for (colors, a, b) in [
                        (&previews.light, left, middle),
                        (&previews.dark, middle, left + w),
                    ] {
                        let mut half = HeapQuadAllocator::default();
                        self.paint_mode_preview(
                            &mut TripleLayerQuadAllocator::Heap(&mut half),
                            window,
                            colors,
                            None,
                        )?;
                        let clip = crate::quad::QuadClipRect::from_top_left_pixels(
                            a,
                            top,
                            b,
                            top + height,
                            &self.dimensions,
                        );
                        half.apply_to_clipped(layers, clip, 1.0)?;
                    }
                }
                NativeThemeMode::Light => {
                    self.paint_mode_preview(layers, window, &previews.light, None)?
                }
                NativeThemeMode::Dark => {
                    self.paint_mode_preview(layers, window, &previews.dark, None)?
                }
                NativeThemeMode::FollowTerminal => self.paint_mode_preview(
                    layers,
                    window,
                    &previews.follow,
                    Some(previews.follow_ink),
                )?,
            }
            if mode == chosen {
                // The check acknowledges a click before other windows have
                // finished reacting to a change in the terminal scheme.
                let selected = 0.65 + 0.35 * selected;
                let side = self.ui_px(30.0).min(window.3 * 0.32).round();
                let margin = (window.3 * 0.085).round();
                let check_x = window.0 + window.2 - margin - side;
                let check_y = window.1 + window.3 - margin - side;
                self.draw_rounded_rect(
                    layers,
                    0,
                    check_x,
                    check_y,
                    side,
                    side,
                    self.chrome_palette.accent.mul_alpha(selected),
                    side / 2.0,
                )?;
                self.draw_svg_icon(
                    layers,
                    SvgIcon::Check,
                    check_x + side * 0.14,
                    check_y + side * 0.14,
                    side * 0.72,
                    self.chrome_palette.on_accent.mul_alpha(selected),
                )?;
            }
            let label = localized_theme_mode_label(mode);
            let text_y = top + height + self.ui_px(14.0);
            let lines = self.capped_lines(&self.body_font, &label, w, usize::MAX);
            let ink = mix(palette.secondary_text, palette.text, selected);
            for (line, text) in lines.iter().enumerate() {
                let start = (w - self.measure_text_width(&self.body_font, text)).max(0.0) / 2.0;
                self.draw_text(
                    layers,
                    &self.body_font,
                    left + start.round(),
                    text_y + self.description_line_step() * line as f32,
                    text,
                    ink,
                    w,
                )?;
            }
            let bottom = text_y + self.description_line_step() * lines.len() as f32;
            self.ui_context
                .push(rect(left, top, w, bottom - top), WidgetKind::Button, action);
            end = end.max(bottom);
        }
        Ok(end)
    }

    fn paint_mode_preview(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        window: (f32, f32, f32, f32, f32),
        colors: &crate::ui::UiPalette,
        ink: Option<[LinearRgba; 2]>,
    ) -> anyhow::Result<()> {
        let (x, y, width, height, _) = window;
        let sidebar = (width * 0.27).round();
        let backdrop = opaque(colors.window_bg);
        let main = if colors.is_dark() {
            backdrop
        } else {
            opaque(colors.control_bg)
        };
        let rail = opaque(colors.workspace_sidebar_bg);
        self.paint_window_shape(layers, window, sidebar, main, rail)?;
        let ctx = crate::ui::draw::DrawContext::new(
            self.render_state
                .as_ref()
                .context("settings render state")?,
            self.dimensions,
            &self.metrics,
        );
        let bar = (height * 0.04).round().max(2.0);
        let pad = (sidebar * 0.17).round();
        let faint = colors.text.mul_alpha(0.28);
        let strong = colors.text.mul_alpha(0.70);
        let [prompt, output] = ink.unwrap_or([colors.accent, colors.text.mul_alpha(0.45)]);
        // A small title bar above three rows in the sidebar.
        let header = (height * 0.23).round();
        for i in 0..3 {
            let dot_x = x + pad + i as f32 * 1.8 * bar;
            ctx.draw_capsule(layers, 0, dot_x, y + (header - bar) / 2.0, bar, bar, faint)?;
        }
        for (index, length) in [0.64, 0.88, 0.56].iter().enumerate() {
            let row_y = y + header + (index as f32 * 0.17 + 0.08) * height;
            if index == 0 {
                self.draw_rounded_rect(
                    layers,
                    0,
                    x + pad / 2.0,
                    row_y - bar * 1.3,
                    sidebar - pad,
                    bar * 3.6,
                    colors.text.mul_alpha(0.10),
                    bar,
                )?;
            }
            ctx.draw_capsule(
                layers,
                0,
                x + pad,
                row_y,
                (sidebar - 2.0 * pad) * length,
                bar,
                faint,
            )?;
        }
        let left = x + sidebar;
        let room = width - sidebar;
        self.draw_rect(
            layers,
            0,
            left,
            y + header,
            room,
            self.ui_px(2.0).round().max(1.0),
            colors.text.mul_alpha(0.09),
        )?;
        let start = left + (room * 0.09).round();
        ctx.draw_capsule(
            layers,
            0,
            start,
            y + (header - bar) / 2.0,
            room * 0.28,
            bar,
            faint,
        )?;
        let line_y = y + header + height * 0.14;
        let step = height * 0.135;
        self.draw_svg_icon(
            layers,
            SvgIcon::ChevronRight,
            start - bar * 0.6,
            line_y - bar,
            bar * 3.0,
            prompt,
        )?;
        ctx.draw_capsule(
            layers,
            0,
            start + bar * 3.2,
            line_y,
            room * 0.36,
            bar,
            strong,
        )?;
        ctx.draw_capsule(layers, 0, start, line_y + step, room * 0.62, bar, output)?;
        ctx.draw_capsule(
            layers,
            0,
            start,
            line_y + step * 2.0,
            room * 0.24,
            bar,
            faint,
        )?;
        self.draw_rect(
            layers,
            0,
            start,
            line_y + step * 3.0 - bar * 0.4,
            bar * 1.5,
            bar * 2.5,
            prompt,
        )
    }

    pub(super) fn paint_opacity_band(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        area @ (left, room): (f32, f32),
    ) -> anyhow::Result<()> {
        use crate::native_settings::WINDOW_OPACITY_LEAST;
        let palette = self.palette();
        let accent = self.chrome_palette.accent;
        let ui_font = Rc::clone(&self.ui_font);
        let band = self.compact_row_step();
        let height = self.ui_px(CONTROL_HEIGHT);
        let gap = self.ui_px(20.0);
        let hint = Setting::Opacity.hint();
        let title = crate::i18n::tr(Setting::Opacity.key());
        let title_width = self.measure_text_width(&ui_font, &title).ceil() + self.help_width(hint);
        let caption = title_width + self.ui_px(14.0) + self.beta_badge_width();
        let width = (room - self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP)).max(0.0);
        let value_width = [window_opacity_label(None), window_opacity_label(Some(100))]
            .iter()
            .map(|label| self.measure_text_width(&ui_font, label).ceil())
            .fold(self.ui_px(60.0), f32::max)
            + 1.0;
        let knob = self.ui_px(26.0);
        let fixed = height + gap * 1.5 + knob + value_width;
        let (layout, available) =
            OpacityLayout::fit(room, width, caption + gap, fixed, knob, self.ui_px(120.0));
        let stacked = layout != OpacityLayout::Inline;
        let step = height + self.ui_px(8.0);
        let offset = match layout {
            OpacityLayout::Inline => 0.0,
            OpacityLayout::BelowTitle => step,
            OpacityLayout::SeparateTrack => 2.0 * step,
        };
        let rule = rows.rule();
        let y = rows.band(self, band + offset);
        let (icon, color) = Setting::Opacity.tile(false).context("opacity tile")?;
        let (x, width) = self.paint_band_tile(layers, left, y, band, room, icon, color)?;
        if rule {
            self.paint_separator(layers, x, y, width)?;
        }
        let text_space = if stacked { width } else { caption };
        let title_y = self.control_text_y(y, band);
        let extra =
            self.paint_wrapped_label(layers, x, title_y, text_space, &title, hint, palette.text)?;
        rows.extend(extra);
        self.paint_beta_badge(
            layers,
            x + title_width + self.ui_px(14.0),
            title_y,
            x + if stacked { width } else { caption + gap },
        )?;

        let control_y = y + offset + extra + (band - height) * 0.5;
        let center_y = control_y + height / 2.0;
        let groove = self.ui_px(5.0);
        let track_width = available.min(self.ui_px(285.0));
        let separate = layout == OpacityLayout::SeparateTrack;
        let trailing = if separate { 0.0 } else { value_width + gap };
        let control_x = x + width - trailing - track_width - knob;
        let track_left = control_x + knob / 2.0;
        let (value_y, value_room, reset_x) = if separate {
            (control_y - step, (room - height - gap).max(0.0), left)
        } else {
            (control_y, value_width, control_x - height - gap * 0.5)
        };
        let supported = crate::native_settings::window_opacity_supported();
        let chosen = self
            .native_settings
            .appearance
            .window_opacity
            .filter(|_| supported)
            .map(|percent| percent.clamp(WINDOW_OPACITY_LEAST, 100));
        let percent = chosen
            .unwrap_or_else(|| {
                (configuration().window_background_opacity.clamp(0.0, 1.0) * 100.0).round() as u8
            })
            .clamp(WINDOW_OPACITY_LEAST, 100);

        let along =
            f32::from(percent - WINDOW_OPACITY_LEAST) / f32::from(100 - WINDOW_OPACITY_LEAST);
        let knob_x = track_left + track_width * along;
        let set = chosen.is_some();
        self.draw_rounded_rect(
            layers,
            0,
            track_left,
            center_y - groove / 2.0,
            track_width,
            groove,
            palette.track_off,
            groove / 2.0,
        )?;
        self.draw_rounded_rect(
            layers,
            0,
            track_left,
            center_y - groove / 2.0,
            knob_x - track_left,
            groove,
            if set { accent } else { palette.muted_text },
            groove / 2.0,
        )?;
        let knob_fill = if supported {
            LinearRgba::with_components(1.0, 1.0, 1.0, 1.0)
        } else {
            palette.control_hover_bg
        };
        self.draw_rounded_frame(
            layers,
            0,
            knob_x - knob / 2.0,
            center_y - knob / 2.0,
            knob,
            knob,
            knob_fill,
            palette.control_border,
            knob / 2.0,
        )?;
        // Cut first and then measured, so a value that had to be cut still
        // sits flush right with the others.
        let value = self.text_with_ellipsis(&ui_font, &window_opacity_label(chosen), value_room);
        let value_text_width = self.measure_text_width(&ui_font, &value);
        self.draw_text(
            layers,
            &ui_font,
            x + width - value_text_width,
            self.control_text_y(value_y, height),
            &value,
            if set {
                palette.text
            } else {
                palette.secondary_text
            },
            value_room,
        )?;
        if supported {
            self.ui.window_opacity_track = Some((track_left, track_width));
            self.ui_context.push(
                rect(control_x, control_y, track_width + knob, height),
                WidgetKind::Button,
                SettingsAction::WindowOpacitySlider,
            );
        } else {
            self.ui.window_opacity_track = None;
        }

        if set {
            self.paint_icon_button(
                layers,
                reset_x,
                value_y,
                height,
                SvgIcon::RotateCcw,
                SettingsAction::SetWindowOpacity(None),
            )?;
        }
        if cfg!(windows) || !supported {
            let key = if supported {
                "settings-window-opacity-windows"
            } else {
                "settings-window-opacity-no-compositor"
            };
            self.paint_preference_note(layers, rows, area.0, area.1, &crate::i18n::tr(key))?;
        }
        Ok(())
    }

    /// Spend spare width on a sample. Let it shrink before shortening a
    /// translated name or wrapping the title beside a very long scheme.
    pub(super) fn paint_color_scheme_row(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let palette = self.palette();
        let name = self.effective_color_scheme_label(&configuration());
        let label = crate::i18n::tr(Setting::ColorScheme.key());
        let terminal = self.terminal_colors(self.native_settings.appearance.theme_mode);
        let height = self.ui_px(CONTROL_HEIGHT);
        let top = y + (self.compact_row_step() - height) / 2.0;
        let gap = self.ui_px(16.0);
        let inset = self.ui_px(12.0);
        let icon = self.ui_px(22.0);
        let label_w = self.measure_text_width(&self.ui_font, &label).ceil() + 1.0;
        let fixed = 2.0 * inset + gap + icon;
        let stacked = label_w + gap + fixed + self.ui_px(114.0) > width;
        let label_top = self.control_text_y(top, height);
        let mut offset = 0.0;
        if stacked {
            offset = height
                + self.ui_px(8.0)
                + self.paint_wrapped_label(
                    layers,
                    x,
                    label_top,
                    width,
                    &label,
                    None,
                    palette.text,
                )?;
        }
        let top = top + offset;
        let room = if stacked {
            width
        } else {
            (width - label_w - 2.0 * gap).max(width * 0.52)
        };
        let name_w = (self.measure_text_width(&self.body_font, &name).ceil() + 1.0)
            .min((room - fixed).max(0.0));
        let sample_room = room - fixed - name_w - gap;
        let dot = self.ui_px(14.0).round().max(1.0);
        let step = dot + self.ui_px(6.0).round();
        let sample_text = self.measure_text_width(&self.ui_font, "Aa").ceil() + 1.0;
        let swatch = |n: usize| 2.0 * inset + step * (n - 1) as f32 + dot;
        let full = swatch(8) + inset + sample_text;
        let (sample, dots) = if sample_room >= full {
            (full, 8)
        } else if sample_room >= swatch(6) {
            (swatch(6), 6)
        } else {
            (0.0, 0)
        };
        let sample_gap = if dots == 0 { 0.0 } else { gap };
        let size = fixed + name_w + sample + sample_gap;
        let left = x + width - size;
        let action = SettingsAction::OpenColorSchemePicker;
        self.ui_context
            .push(rect(left, top, size, height), WidgetKind::Button, action);
        let hovered = self.ui.interaction.hovered == Some(action);
        let pressed = self.ui.interaction.pressed == Some(action);
        if hovered || pressed || self.native_settings.accessibility.show_button_shapes {
            let fill = if pressed {
                palette.control_pressed_bg
            } else if hovered {
                palette.control_hover_bg
            } else {
                palette.control_bg
            };
            self.draw_rounded_rect(layers, 0, left, top, size, height, fill, height / 2.0)?;
        }
        if sample > 0.0 {
            let sx = left + inset;
            let h = (self.metrics.cell_size.height as f32 + self.ui_px(8.0)).min(height);
            let sy = top + (height - h) / 2.0;
            self.draw_rounded_frame(
                layers,
                0,
                sx,
                sy,
                sample,
                h,
                opaque(terminal.background),
                palette.control_border,
                h / 2.0,
            )?;
            for i in 0..dots {
                self.draw_rounded_rect(
                    layers,
                    0,
                    sx + inset + i as f32 * step,
                    top + (height - dot) / 2.0,
                    dot,
                    dot,
                    terminal.ansi[i + 1],
                    dot / 2.0,
                )?;
            }
            if dots == 8 {
                self.draw_text(
                    layers,
                    &self.ui_font,
                    sx + sample - inset - sample_text,
                    self.control_text_y(top, height),
                    "Aa",
                    terminal.foreground,
                    sample_text,
                )?;
            }
        }
        self.draw_text(
            layers,
            &self.body_font,
            left + inset + sample + sample_gap,
            self.control_text_y(top, height),
            &name,
            palette.text,
            name_w,
        )?;
        self.draw_svg_icon(
            layers,
            SvgIcon::ChevronRight,
            x + width - inset - icon,
            top + (height - icon) / 2.0,
            icon,
            palette.muted_text,
        )?;
        if stacked {
            return Ok(offset);
        }
        self.paint_wrapped_label(
            layers,
            x,
            label_top,
            left - x - gap,
            &label,
            None,
            palette.text,
        )
    }

    /// Draw each sample over its label on a single sliding selector.
    /// Both halves of a choice have the same action and horizontal bounds.
    pub(super) fn paint_thread_choice_row(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        draw_top_rule: bool,
        choice: ThreadChoice,
    ) -> anyhow::Result<f32> {
        use crate::native_settings::{NativeThreadIcons, NativeThreadStatus};
        if draw_top_rule {
            self.paint_separator(layers, x, y - self.ui_px(28.0), width)?;
        }
        let appearance = &self.native_settings.appearance;
        let item = Setting::ThreadStyle(choice);
        let (status_action, current_status): (fn(NativeThreadStatus) -> SettingsAction, _) =
            match choice {
                ThreadChoice::AgentStatus => {
                    (SettingsAction::SetAgentStatus, appearance.agents_status)
                }
                _ => (
                    SettingsAction::SetThreadStatus,
                    appearance.sidebar_thread_status,
                ),
            };
        let options: Vec<(String, SettingsAction)> = if choice == ThreadChoice::Icons {
            NativeThreadIcons::ALL
                .iter()
                .map(|layout| {
                    (
                        localized_thread_icons_label(*layout),
                        SettingsAction::SetThreadIcons(*layout),
                    )
                })
                .collect()
        } else {
            NativeThreadStatus::ALL
                .iter()
                .map(|status| {
                    (
                        localized_thread_status_label(*status),
                        status_action(*status),
                    )
                })
                .collect()
        };
        let active = if choice == ThreadChoice::Icons {
            SettingsAction::SetThreadIcons(appearance.sidebar_thread_icons)
        } else {
            status_action(current_status)
        };
        let selected = options
            .iter()
            .position(|(_, action)| *action == active)
            .unwrap_or(options.len());
        let title_y = self.control_text_y(y + self.ui_px(4.0), self.ui_px(CONTROL_HEIGHT));
        let extra = self.paint_wrapped_label(
            layers,
            x,
            title_y,
            width,
            &crate::i18n::tr(item.key()),
            None,
            self.palette().text,
        )?;
        let top = title_y + extra + self.description_line_step() + self.ui_px(6.0);
        let spans = self.segment_spans(&options, width);
        let shortest = spans.iter().map(|s| s.right - s.left).fold(width, f32::min);
        let height = (shortest * 0.48).min(self.ui_px(92.0)).round();
        for ((_, action), span) in options.iter().zip(spans) {
            let space = span.right - span.left;
            let w = (space - self.ui_px(12.0)).min(height * 2.5).max(0.0);
            let left = x + span.left + (space - w) / 2.0;
            match action {
                SettingsAction::SetThreadIcons(layout) => {
                    self.draw_thread_icons_preview(layers, *layout, left, top, w, height)?
                }
                SettingsAction::SetThreadStatus(status)
                | SettingsAction::SetAgentStatus(status) => {
                    self.draw_thread_status_preview(layers, *status, left, top, w, height)?
                }
                _ => {}
            }
            self.ui_context.push(
                rect(x + span.left, top, space, height),
                WidgetKind::Button,
                *action,
            );
        }
        let track = top + height + self.ui_px(4.0);
        let extra = self.paint_segmented_control(layers, x, track, width, &options, selected)?;
        Ok((track + extra + self.ui_px(CONTROL_HEIGHT + 12.0)
            - (y + self.settings_row_visual_height()))
        .max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_dark_tile_keeps_its_symbol_visible_without_recolouring_daylight() {
        use TileColor::*;
        let white = LinearRgba::with_srgba(255, 255, 255, 255);
        for tint in [
            Blue, Indigo, Purple, Pink, Red, Orange, Yellow, Green, Teal, Gray, Slate,
        ] {
            assert_eq!(tint.tile_colours(0.0), (tint.linear(), white));
            let (base, symbol) = tint.tile_colours(1.0);
            let brightest = crate::ui::tile::lighten(base, ROW_TILE.fill_top_lighten - 0.06);
            assert!(symbol.contrast_ratio(&brightest) >= 3.0, "{:?}", tint);
            for step in 1..100 {
                let (ground, ink) = tint.tile_colours(step as f32 / 100.0);
                assert!(ink.relative_luminance() > ground.relative_luminance());
            }
        }
    }

    #[test]
    fn resizing_through_a_monitor_uses_a_bounded_set_of_wallpapers() {
        let mut sizes = std::collections::HashSet::new();
        for width in 168..=7680 {
            let grid = ModeGrid::new(width as f32, 24., 216.);
            let w = grid.cell(0).1;
            let h = (w * 0.55).round().min(206.);
            sizes.insert(wallpaper_size(w, h));
        }
        assert!(sizes.len() < 12);
        assert!(sizes.iter().all(|&(w, h, _)| w < 2048 && h <= 288));
    }

    #[test]
    fn opacity_track_keeps_every_step_even_with_a_long_default_label() {
        use crate::native_settings::{WINDOW_OPACITY_LEAST, WINDOW_OPACITY_STEP};
        for room in 82..=700 {
            let width = room as f32;
            for label in [31., 87., 130.] {
                let fixed = 28. + 15. + 13. + label;
                let (layout, track) = OpacityLayout::fit(width, width - 40., 128., fixed, 13., 60.);
                assert!(track >= 60.0);
                let reserved = if layout == OpacityLayout::SeparateTrack {
                    13.
                } else {
                    fixed
                };
                assert!(track + reserved <= width);
                let steps = (0..=track as usize)
                    .map(|x| window_opacity_at(x as f32, 0., track))
                    .collect::<std::collections::HashSet<_>>();
                assert_eq!(
                    steps.len(),
                    usize::from((100 - WINDOW_OPACITY_LEAST) / WINDOW_OPACITY_STEP) + 1
                );
            }
        }
    }

    #[test]
    fn the_mode_grid_has_balanced_pairs_at_narrow_widths_and_fills_every_row() {
        for width in 280..1100 {
            let grid = ModeGrid::new(width as f32, 12., 108.);
            assert_eq!(grid.columns, if width < 468 { 2 } else { 4 });
            assert_eq!(grid.cell(0).0, 0.0);
            for i in 0..4 {
                let (left, w) = grid.cell(i);
                assert!(w >= 108.0);
                assert!((w - grid.cell(0).1).abs() <= 1.);
                if (i + 1) % grid.columns != 0 {
                    assert_eq!(left + w + grid.gap, grid.cell(i + 1).0);
                } else {
                    assert_eq!(left + w, grid.width);
                }
            }
        }
    }
}
