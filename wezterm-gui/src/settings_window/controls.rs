//! The settings window owns the movement. Controls read their real values on
//! every pass, so a rejected save never leaves a thumb on the wrong side.

use super::*;
use crate::ui::color::mix;
use motion::Span;

struct Segments {
    widths: Vec<f32>,
    inset: f32,
}

impl Segments {
    /// Comparable options share a width. A longer translation gets the room
    /// it needs without making every other option as large.
    fn new(mut widths: Vec<f32>, inset: f32) -> Self {
        let smallest = widths.iter().copied().fold(f32::MAX, f32::min);
        let largest = widths.iter().copied().fold(0.0, f32::max);
        if largest <= smallest * 1.32 {
            widths.fill(largest);
        }
        Self { widths, inset }
    }

    fn needs_icon_only_layout(&self, width: f32, with_short_label: f32) -> bool {
        width - self.inset * 2.0 < with_short_label * self.widths.len() as f32
    }

    fn natural_width(&self) -> f32 {
        self.widths.iter().sum::<f32>() + 2.0 * self.inset
    }

    /// Two neighbouring segments share an exact edge. The outer ones
    /// include the ends of the track, including its inset, in their target.
    fn layout(&self, width: f32) -> Vec<Span> {
        let inset = self.inset.min(width * 0.5);
        let inner = (width - inset * 2.0).max(0.0);
        let sum = self.widths.iter().sum::<f32>().max(1.0);
        // When the row has more space than needed, all labels that fit
        // equal columns line up with the previews in the next row.
        let pitch = inner / self.widths.len().max(1) as f32;
        let equal = self.widths.iter().all(|w| *w <= pitch);
        let mut right = inset;
        self.widths
            .iter()
            .enumerate()
            .map(|(index, natural)| {
                let left = right;
                right = if index + 1 == self.widths.len() {
                    width - inset
                } else if equal {
                    right + pitch
                } else {
                    right + inner * natural / sum
                };
                Span::new(left.round(), right.round())
            })
            .collect()
    }
}

impl SettingsWindow {
    pub(super) fn segmented_control_height(&self) -> f32 {
        self.ui_px(60.0)
            .round()
            .max(self.metrics.cell_size.height as f32 + self.ui_px(12.0))
    }

    /// Rotated chevrons use the same 48-frame turn as sidebar folders.
    /// The atlas is keyed by icon, size and frame, so the step must agree.
    pub(super) fn paint_chevron(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        area: window::RectF,
        quarter_turns: f32,
        color: LinearRgba,
    ) -> anyhow::Result<()> {
        let size = area.width().min(area.height()).round();
        if size < 1.0 {
            return Ok(());
        }
        const TURN: u8 = 48;
        let frame = (quarter_turns * f32::from(TURN / 4)).round() as u8;
        let sprite = self
            .render_state
            .as_ref()
            .context("settings render state")?
            .glyph_cache
            .borrow_mut()
            .cached_rotated_svg_icon(SvgIcon::ChevronRight, size as usize, frame, TURN)?
            .texture_coords();
        self.draw_icon_mask(
            layers,
            sprite,
            (area.center().x - size / 2.0).round(),
            (area.center().y - size / 2.0).round(),
            size,
            color,
        )
    }

    /// Lay out a fold at its final width. Only the visible height affects
    /// subsequent rows. Clipping the hits as well as the quads keeps the
    /// covered controls from stealing clicks from the next group.
    pub(super) fn paint_disclosure(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        top: f32,
        amount: f32,
        paint: impl FnOnce(&mut Self, &mut TripleLayerQuadAllocator<'_>) -> anyhow::Result<f32>,
    ) -> anyhow::Result<f32> {
        if amount <= 0.0 {
            return Ok(top);
        }
        if amount >= 1.0 {
            return paint(self, layers);
        }
        let mut body = HeapQuadAllocator::default();
        let first = self.ui_context.len();
        let focus = self.ui.help.mark();
        let end = paint(self, &mut TripleLayerQuadAllocator::Heap(&mut body))?;
        let height = ((end - top).max(0.0) * amount).round();
        let width = self.dimensions.pixel_width as f32;
        let visible = rect(0.0, top, width, height);
        self.ui_context.clip_since(first, visible);
        self.ui.help.clip_since(focus, visible);
        if height > 0.0 {
            let clip = crate::quad::QuadClipRect::from_top_left_pixels(
                0.0,
                top,
                width,
                top + height,
                &self.dimensions,
            );
            body.apply_to_clipped(layers, clip, amount.sqrt())?;
        }
        Ok(top + height)
    }

    fn segment_layout(&self, options: &[(String, SettingsAction)]) -> Segments {
        let widths = options
            .iter()
            .map(|(text, action)| {
                let glyph = if matches!(action, SettingsAction::SetAppIcon(_)) {
                    self.ui_px(56.0)
                } else {
                    0.0
                };
                let label = self.measure_text_width(&self.ui_font, text).ceil();
                (label + glyph + self.ui_px(40.0)).max(self.ui_px(88.0))
            })
            .collect();
        Segments::new(widths, self.ui_px(4.0).round().max(1.0))
    }

    pub(super) fn segment_spans(
        &self,
        options: &[(String, SettingsAction)],
        width: f32,
    ) -> Vec<Span> {
        self.segment_layout(options).layout(width)
    }

    pub(super) fn segmented_control_natural_width(
        &self,
        options: &[(String, SettingsAction)],
    ) -> f32 {
        self.segment_layout(options).natural_width()
    }

    /// Return any height beyond a single line. Measure all choices before
    /// painting so switching can never change the size of the control.
    pub(super) fn paint_segmented_control(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        options: &[(String, SettingsAction)],
        selected: usize,
    ) -> anyhow::Result<f32> {
        if options.is_empty() || width <= 0.0 {
            return Ok(0.0);
        }
        let palette = self.palette();
        let mut layout = self.segment_layout(options);
        // The artwork is the option in the icon picker. Never create
        // wrapped text rows when even a short word would be invisible.
        let icons_only = matches!(options[0].1, SettingsAction::SetAppIcon(_))
            && layout.needs_icon_only_layout(
                width,
                self.ui_px(70.0) + self.metrics.cell_size.height as f32 * 2.5,
            );
        if icons_only {
            layout.widths.fill(1.0);
        }
        let spans = layout.layout(width);
        // Let the thumb follow a press immediately. A release outside
        // the original option returns it to the saved choice.
        let preview = options
            .iter()
            .position(|&(_, action)| {
                self.ui.interaction.pressed == Some(action)
                    && self.ui.interaction.hovered == Some(action)
            })
            .unwrap_or(selected);
        let thumb = match spans.get(preview) {
            Some(&target) => self.ui.motion.selection(
                options[0].1,
                preview,
                target,
                Span::new(spans[0].left, spans[spans.len() - 1].right),
            ),
            None => Span::new(0.0, 0.0),
        };
        let single = self.segmented_control_height();
        let y = (y + (self.ui_px(CONTROL_HEIGHT) - single) / 2.0).round();
        let inset = layout.inset;
        let radius = single / 2.0;
        let thumb_radius = radius - inset;
        let icon_size = self.ui_px(44.0).min(single - inset * 2.0);
        let icon_space = icon_size + self.ui_px(10.0);
        let padding = self.ui_px(14.0);
        let available = |span: Span, action: SettingsAction| {
            let glyph = if matches!(action, SettingsAction::SetAppIcon(_)) {
                icon_space
            } else {
                0.0
            };
            (span.right - span.left - padding - glyph).max(1.0)
        };
        let mut lines = Vec::new();
        let mut extra: f32 = 0.0;
        if !icons_only && layout.natural_width() > width {
            for ((text, action), span) in options.iter().zip(&spans) {
                let room = available(*span, *action);
                let wrapped = self.capped_lines(&self.ui_font, text, room, usize::MAX);
                extra = extra
                    .max(self.description_line_step() * wrapped.len().saturating_sub(1) as f32);
                lines.push(wrapped);
            }
        }
        let height = single + extra;
        let inner = height - 2.0 * inset;
        self.draw_rounded_rect(layers, 0, x, y, width, height, palette.sidebar_bg, radius)?;

        // Give the renderer the same layers as the selected sidebar row.
        // Pre-blending them here would pick one colour space for both
        // OpenGL and WebGPU and tint the fill with the stroke below it.
        let top = y + inset;
        let edges = Span::new(x + thumb.left, x + thumb.right);
        let thumb_width = edges.right - edges.left;
        if thumb_width > 0.0 {
            self.paint_active_row_shadow(
                layers,
                edges.left,
                top,
                thumb_width,
                inner,
                thumb_radius,
            )?;
            self.paint_thumb(
                layers,
                edges,
                top,
                inner,
                thumb_radius,
                palette.nav_selected_bg,
            )?;
            self.draw_rounded_frame(
                layers,
                0,
                edges.left,
                top,
                thumb_width,
                inner,
                LinearRgba::TRANSPARENT,
                palette.nav_selected_border,
                thumb_radius,
            )?;
        }
        for (i, ((text, action), span)) in options.iter().zip(spans).enumerate() {
            let action = *action;
            let enabled = !matches!(
                action,
                SettingsAction::SetWindowMaterial(WindowMaterial::SeeThrough)
            ) || crate::native_settings::window_opacity_supported();
            let pressed = enabled && self.ui.interaction.pressed == Some(action);
            let hovered = enabled && self.ui.interaction.hovered == Some(action);
            let length = span.right - span.left;
            let left = x + span.left;
            if enabled {
                let a = if i == 0 { 0.0 } else { span.left };
                let b = if i + 1 == options.len() {
                    width
                } else {
                    span.right
                };
                self.ui_context
                    .push(rect(x + a, y, b - a, height), WidgetKind::Button, action);
            }
            let overlap = (thumb.right.min(span.right) - thumb.left.max(span.left)).max(0.0);
            let covered = (overlap / length.max(1.0)).clamp(0.0, 1.0);
            let hover = self.ui.motion.hover(action, hovered);
            let hover = if pressed && hovered { 1.0 } else { hover };
            if hover > 0.0 && covered < 1.0 {
                let tint = if pressed {
                    palette.nav_pressed_bg
                } else {
                    palette.nav_hover_bg
                };
                self.draw_rounded_rect(
                    layers,
                    0,
                    left,
                    top,
                    length,
                    inner,
                    tint.mul_alpha((1.0 - covered) * hover),
                    thumb_radius,
                )?;
            }
            let color = if !enabled {
                palette.muted_text
            } else {
                mix(
                    palette.secondary_text,
                    palette.selected_text,
                    covered.max(hover),
                )
            };
            let icon = match action {
                SettingsAction::SetAppIcon(icon) => Some(icon),
                _ => None,
            };
            if let Some(icon) = icon.filter(|_| icons_only) {
                let side = icon_size.min(length);
                self.draw_app_icon_choice(
                    layers,
                    icon,
                    left + (length - side) / 2.0,
                    y + (height - side) / 2.0,
                    side,
                )?;
                continue;
            }
            let glyph = if icon.is_some() { icon_space } else { 0.0 };
            let room = available(span, action);
            let label = lines
                .get(i)
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(text));
            let label_width = label
                .iter()
                .map(|line| self.measure_text_width(&self.ui_font, line))
                .fold(0.0, f32::max)
                .min(room);
            let start = left + ((length - label_width - glyph) / 2.0).round().max(0.0);
            if let Some(icon) = icon {
                self.draw_app_icon_choice(
                    layers,
                    icon,
                    start,
                    y + (height - icon_size) / 2.0,
                    icon_size,
                )?;
            }
            let line_step = self.description_line_step();
            let text_top =
                self.control_text_y(y, height - line_step * label.len().saturating_sub(1) as f32);
            for (line, part) in label.iter().enumerate() {
                let offset = if label.len() > 1 {
                    ((label_width - self.measure_text_width(&self.ui_font, part)) / 2.0)
                        .max(0.0)
                        .round()
                } else {
                    0.0
                };
                self.draw_text(
                    layers,
                    &self.ui_font,
                    start + glyph + offset,
                    text_top + line as f32 * line_step,
                    part,
                    color,
                    room,
                )?;
            }
        }
        Ok(extra)
    }

    pub(super) fn paint_switch(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        enabled: bool,
        action: SettingsAction,
    ) -> anyhow::Result<()> {
        use crate::ui::widgets::toggle_track_color;
        let paused = action.paused_by_e_ink(self.native_settings.motion);
        let hovered = !paused && self.ui.interaction.hovered == Some(action);
        let pressed = hovered && self.ui.interaction.pressed == Some(action);
        let width = self.ui_px(SWITCH_WIDTH);
        let height = self.ui_px(SWITCH_HEIGHT);
        let inset = self.ui_px(SWITCH_KNOB_INSET);
        let knob = height - inset * 2.0;
        let (t, thumb) = self
            .ui
            .motion
            .toggle(action, enabled, pressed, width - height, knob);
        let palette = *self.frame_palette();
        let track = mix(
            toggle_track_color(palette, false, hovered, pressed),
            toggle_track_color(palette, true, hovered, pressed),
            t,
        );
        let track = if paused { track.mul_alpha(0.40) } else { track };
        self.draw_rounded_rect(layers, 0, x, y, width, height, track, height / 2.0)?;
        let edges = Span::new(x + inset + thumb.left, x + inset + thumb.right);
        self.paint_thumb(
            layers,
            edges,
            y + inset + self.ui_px(1.5),
            knob,
            knob / 2.0,
            LinearRgba::with_components(0.0, 0.0, 0.0, 0.12),
        )?;
        self.paint_thumb(
            layers,
            edges,
            y + inset,
            knob,
            knob / 2.0,
            palette.on_accent,
        )
    }

    /// A moving cap advances in quarter pixels using the existing disc
    /// masks. Keep joins on whole pixels so even a translucent shadow
    /// never has a gap or a double-painted seam.
    fn paint_thumb(
        &self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        edges: Span,
        top: f32,
        height: f32,
        radius: f32,
        color: LinearRgba,
    ) -> anyhow::Result<()> {
        let width = edges.right - edges.left;
        if height > 2.0 * radius + 0.01 || width < height * 0.85 {
            // Wrapped labels and very narrow options have straight sides.
            return self
                .draw_rounded_rect(layers, 0, edges.left, top, width, height, color, radius);
        }
        let ctx = crate::ui::draw::DrawContext::new(
            self.render_state
                .as_ref()
                .context("settings render state")?,
            self.dimensions,
            &self.metrics,
        );
        let middle = (edges.left + edges.right) / 2.0;
        let y = top.round();
        let h = height.round();
        let cy = y + h / 2.0;
        if (width - height).abs() < 0.01 {
            return ctx.draw_disc(layers, 0, middle, cy, h, color);
        }

        // A 40.5 px switch uses a 41 px disc. Its two centres should
        // still converge to the same point as the thumb comes to rest.
        let left = edges.left + height / 2.0;
        let right = edges.right - height / 2.0;
        // The two caps can press together when a switch hits the stop.
        let a = left.min(middle).round();
        let b = right.max(middle).round();
        for (cx, start, end) in [
            (left, edges.left.floor() - 1.0, a),
            (right, b, edges.right.ceil() + 1.0),
        ] {
            let mut cap = HeapQuadAllocator::default();
            ctx.draw_disc(
                &mut TripleLayerQuadAllocator::Heap(&mut cap),
                0,
                cx,
                cy,
                h,
                color,
            )?;
            let clip = crate::quad::QuadClipRect::from_top_left_pixels(
                start,
                y,
                end,
                y + h,
                &self.dimensions,
            );
            cap.apply_to_clipped(layers, clip, 1.0)?;
        }
        self.draw_rect(layers, 0, a, y, b - a, h, color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similar_widths_and_full_width_previews_share_columns() {
        let pills = Segments::new(vec![44., 48., 48.], 2.);
        assert_eq!(pills.natural_width(), 148.);
        assert_eq!(
            pills.layout(148.),
            vec![
                Span::new(2., 50.),
                Span::new(50., 98.),
                Span::new(98., 146.)
            ]
        );
        let samples = Segments::new(vec![44., 76., 60., 44.], 2.);
        assert_eq!(
            samples.layout(404.),
            vec![
                Span::new(2., 102.),
                Span::new(102., 202.),
                Span::new(202., 302.),
                Span::new(302., 402.)
            ]
        );
    }

    #[test]
    fn a_cramped_icon_picker_has_one_row_of_equal_slots() {
        let mut icons = Segments::new(vec![104., 104., 83.], 2.);
        assert!(icons.needs_icon_only_layout(102., 78.));
        assert!(!icons.needs_icon_only_layout(280., 78.));
        icons.widths.fill(1.0);
        for span in icons.layout(102.) {
            assert!((span.right - span.left) >= 32.);
        }
    }

    #[test]
    fn translation_widths_use_their_space_without_gaps_or_overflow() {
        let pills = Segments::new(vec![124., 44., 84.], 2.);
        assert_eq!(pills.natural_width(), 256.);
        assert_eq!(
            pills.layout(256.),
            vec![
                Span::new(2., 126.),
                Span::new(126., 170.),
                Span::new(170., 254.)
            ]
        );
        for width in 1..900 {
            let w = width as f32;
            let spans = pills.layout(w);
            assert!(spans
                .iter()
                .all(|s| s.left >= 0.0 && s.left <= s.right && s.right <= w));
            assert!(spans.windows(2).all(|pair| pair[0].right == pair[1].left));
            if w >= 4.0 {
                assert_eq!(spans[0].left, 2.0);
                assert_eq!(spans[2].right, w - 2.0);
            }
        }
    }
}
