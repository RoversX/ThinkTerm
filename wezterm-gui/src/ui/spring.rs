//! A two-edge spring for the active marker in tabs and segmented controls.
//! Position and speed are sampled together so a reversal keeps its momentum.

use std::time::Duration;

pub(crate) const SLIDE: Spring = Spring {
    frequency: 21.0,
    damping: 0.65,
};
pub(crate) const MAX_SETTLE: Duration = Duration::from_millis(450);

/// Both edges move together, including between labels of different widths.
/// Positions are local to the control, so scrolling never drags the indicator.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Span {
    pub(crate) left: f32,
    pub(crate) right: f32,
}

impl Span {
    pub(crate) fn new(left: f32, right: f32) -> Self {
        Self { left, right }
    }

    pub(crate) fn point(value: f32) -> Self {
        Self::new(value, value)
    }

    pub(crate) fn towards(self, other: Span, amount: f32) -> Self {
        if amount >= 1.0 {
            return other;
        }
        Self {
            left: self.left + (other.left - self.left) * amount,
            right: self.right + (other.right - self.right) * amount,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample {
    pub(crate) position: Span,
    pub(crate) velocity: Span,
}

impl Sample {
    pub(crate) fn still(position: Span) -> Self {
        Self {
            position,
            velocity: Span::point(0.0),
        }
    }

    /// Limit carry on a reversal to the remaining travel and one marker
    /// width over the next 70 ms. Preserve any change in marker width.
    pub(crate) fn redirected(mut self, target: Span) -> Self {
        let width = (self.position.right - self.position.left).max(1.0);
        let speed = (self.velocity.left + self.velocity.right) * 0.5;
        let ahead = (target.left - self.position.left) * speed.signum();
        let limit = (ahead.max(0.0) + width) / 0.070;
        let excess = speed - speed.clamp(-limit, limit);
        self.velocity.left -= excess;
        self.velocity.right -= excess;
        self
    }

    /// Let the leading edge pull away slightly during travel. At the end
    /// of the track it stops first and the other edge catches up, so the
    /// thumb can compress and recover without painting past the inset.
    pub(crate) fn thumb(self, track: Span) -> Span {
        let width = (self.position.right - self.position.left).clamp(0.0, track.right - track.left);
        let speed = ((self.velocity.left + self.velocity.right) * 0.5).abs();
        let stretch = (speed * 0.005).min(width * 0.07);
        let min_width = width * 0.88;
        Span::new(
            (self.position.left - stretch).clamp(track.left, track.right - min_width),
            (self.position.right + stretch).clamp(track.left + min_width, track.right),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Spring {
    /// Undamped angular frequency in radians per second.
    pub(crate) frequency: f32,
    pub(crate) damping: f32,
}

impl Spring {
    /// Adjacent choices use the same response as a settings segment.
    /// Increase damping on longer jumps to keep the rebound local.
    pub(crate) fn for_travel(from: Span, to: Span) -> Self {
        let width = (to.right - to.left).max(1.0);
        let delta = to.left - from.left;
        let distance = 1.0 - (width / delta.abs().max(width)).sqrt();
        Self {
            frequency: SLIDE.frequency + 2.0 * distance,
            damping: SLIDE.damping + 0.25 * distance,
        }
    }

    /// Evaluate both edges at the frame timestamp. No integration steps
    /// depend on the refresh rate, skipped paints or a repeated atlas pass.
    pub(crate) fn sample(&self, from: Sample, to: Span, elapsed: Duration) -> Sample {
        if elapsed >= MAX_SETTLE {
            return Sample::still(to);
        }
        let t = elapsed.as_secs_f32();
        let decay = self.frequency * self.damping;
        let omega2 = self.frequency * self.frequency;
        let rate = (omega2 - decay * decay).sqrt();
        let (sin, cos) = (rate * t).sin_cos();
        let envelope = (-decay * t).exp();
        // Keep the first overshoot. Taper the return to rest before the
        // second swing would move the mask back by a fraction of a pixel.
        // Include the derivative so a click during landing stays continuous.
        let half_period = std::f32::consts::PI / rate;
        let landing = half_period * (2.0 / 3.0);
        let u = ((t - half_period) / landing).clamp(0.0, 1.0);
        let weight = (1.0 - u).powi(2) * (1.0 + 2.0 * u);
        let slope = -6.0 * u * (1.0 - u) / landing;
        let edge = |x: f32, velocity: f32, target: f32| {
            let offset = x - target;
            let position = envelope * (offset * cos + (velocity + decay * offset) * sin / rate);
            let speed =
                envelope * (velocity * cos - (omega2 * offset + decay * velocity) * sin / rate);
            (
                target + weight * position,
                weight * speed + slope * position,
            )
        };
        let (left, vl) = edge(from.position.left, from.velocity.left, to.left);
        let (right, vr) = edge(from.position.right, from.velocity.right, to.right);
        // Crossing the target at speed must not end a rebound. Stop asking
        // for frames once the remaining motion is below a fraction of a pixel.
        if (left - to.left).abs().max((right - to.right).abs()) < 0.12
            && vl.abs().max(vr.abs()) < 3.0
        {
            return Sample::still(to);
        }
        Sample {
            position: Span::new(left, right),
            velocity: Span::new(vl, vr),
        }
    }
}
