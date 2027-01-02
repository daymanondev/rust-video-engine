//! Timeline viewport math for zoom, horizontal scroll and ruler ticks.
use super::panel;
use winit::keyboard::{KeyCode, ModifiersState};

const MIN_SPAN: f64 = 10.0;
const MIN_THUMB_PX: f32 = 24.0;
const TICK_STEPS: [u32; 14] = [
    1, 2, 5, 10, 15, 30, 60, 150, 300, 600, 1500, 3000, 6000, 15000,
];
const MIN_TICK_PX: f64 = 28.0;
const EPS: f64 = 1e-6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ZoomAction {
    In,
    Out,
    Fit,
}

pub(super) fn shortcut(key: KeyCode, modifiers: ModifiersState) -> Option<ZoomAction> {
    use KeyCode::*;
    if modifiers.alt_key() {
        return None;
    }
    let command = modifiers - ModifiersState::SHIFT;
    if command != ModifiersState::SUPER && command != ModifiersState::CONTROL {
        return None;
    }
    match key {
        Equal | NumpadAdd => Some(ZoomAction::In),
        Minus | NumpadSubtract => Some(ZoomAction::Out),
        Digit0 | Numpad0 => Some(ZoomAction::Fit),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scale {
    pub left: f32,
    pub range: f64,
    pub start: f64,
    pub span: f64,
    pub total: u32,
    pub px_per_frame: f64,
}

impl Scale {
    pub fn end(self) -> f64 {
        self.start + self.span
    }

    pub fn right(self) -> f32 {
        self.left + self.range as f32
    }

    pub fn x_of(self, frame: f64) -> f32 {
        self.left + ((frame - self.start) * self.px_per_frame) as f32
    }

    pub fn frame_at(self, x: f32) -> u32 {
        let t = ((f64::from(x) - f64::from(self.left)) / self.range).clamp(0.0, 1.0);
        ((self.start + t * self.span).floor() as u32).min(self.total - 1)
    }

    /// Return `(frame, is_major)` ticks visible in the current viewport.
    pub fn ticks(self) -> Vec<(u32, bool)> {
        let step = TICK_STEPS
            .into_iter()
            .find(|&s| f64::from(s) * self.px_per_frame >= MIN_TICK_PX)
            .unwrap_or(*TICK_STEPS.last().unwrap());
        let major = step.saturating_mul(5);
        let first = (self.start.max(0.0).ceil() as u32).div_ceil(step) * step;
        let last = (self.end().min(f64::from(self.total)).floor() as u32).min(self.total);
        let mut out = Vec::new();
        let mut frame = first;
        while frame <= last {
            out.push((frame, frame % major == 0));
            let Some(next) = frame.checked_add(step) else {
                break;
            };
            frame = next;
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct View {
    start: f64,
    span: Option<f64>,
}

impl View {
    pub const fn fit() -> Self {
        Self {
            start: 0.0,
            span: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::fit();
    }

    fn min_span(total: u32) -> f64 {
        f64::from(total.max(1)).min(MIN_SPAN)
    }

    pub fn clamp(&mut self, total: u32) {
        let total_f = f64::from(total.max(1));
        let Some(raw_span) = self.span else {
            self.start = 0.0;
            return;
        };
        let min_s = Self::min_span(total);
        if total_f <= min_s + EPS || !raw_span.is_finite() {
            self.reset();
            return;
        }
        let span = raw_span.clamp(min_s, total_f);
        if span >= total_f - EPS {
            self.reset();
            return;
        }
        self.span = Some(span);
        let max_start = (total_f - span).max(0.0);
        self.start = if self.start.is_finite() {
            self.start.clamp(0.0, max_start)
        } else {
            0.0
        };
    }

    pub fn scale(&self, total: u32, width: f32) -> Scale {
        let total = total.max(1);
        let total_f = f64::from(total);
        let range = f64::from((width - panel::LEFT - panel::RIGHT).max(1.0));
        let mut clamped = *self;
        clamped.clamp(total);
        let span = clamped.span.unwrap_or(total_f);
        let start = clamped.start;
        Scale {
            left: panel::LEFT,
            range,
            start,
            span,
            total,
            px_per_frame: range / span,
        }
    }

    pub fn zoom_factor(&self, total: u32) -> f64 {
        let total_f = f64::from(total.max(1));
        let mut clamped = *self;
        clamped.clamp(total);
        total_f / clamped.span.unwrap_or(total_f)
    }

    pub fn is_zoomed(&self, total: u32) -> bool {
        self.span.is_some() && self.zoom_factor(total) > 1.001
    }

    pub fn label(&self, total: u32) -> String {
        let factor = self.zoom_factor(total);
        if factor >= 10.0 {
            format!("{factor:.0}x")
        } else {
            format!("{factor:.1}x")
        }
    }

    pub fn zoom_at(&mut self, factor: f64, anchor_x: f32, width: f32, total: u32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let total = total.max(1);
        let total_f = f64::from(total);
        let old = *self;
        let scale = self.scale(total, width);
        let t = ((f64::from(anchor_x) - f64::from(panel::LEFT)) / scale.range).clamp(0.0, 1.0);
        let anchor_frame = scale.start + t * scale.span;
        let new_span = (scale.span / factor).clamp(Self::min_span(total), total_f);
        if new_span >= total_f - EPS {
            self.reset();
        } else {
            self.span = Some(new_span);
            self.start = (anchor_frame - t * new_span).clamp(0.0, (total_f - new_span).max(0.0));
        }
        self.changed_from(old)
    }

    pub fn zoom_on_frame(&mut self, factor: f64, frame: u32, width: f32, total: u32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let total = total.max(1);
        let total_f = f64::from(total);
        let old = *self;
        let scale = self.scale(total, width);
        let target = f64::from(frame.min(total - 1)) + 0.5;
        let t = if target >= scale.start && target <= scale.end() {
            ((target - scale.start) / scale.span).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let new_span = (scale.span / factor).clamp(Self::min_span(total), total_f);
        if new_span >= total_f - EPS {
            self.reset();
        } else {
            self.span = Some(new_span);
            self.start = (target - t * new_span).clamp(0.0, (total_f - new_span).max(0.0));
        }
        self.changed_from(old)
    }

    pub fn scroll_pixels(&mut self, delta_px: f32, width: f32, total: u32) -> bool {
        let total = total.max(1);
        let scale = self.scale(total, width);
        if self.span.is_none() || !delta_px.is_finite() {
            return false;
        }
        let next = self.start + f64::from(delta_px) / scale.px_per_frame;
        self.set_start(next, total)
    }

    pub fn set_start(&mut self, start: f64, total: u32) -> bool {
        let old = *self;
        let total = total.max(1);
        self.clamp(total);
        let Some(span) = self.span else {
            return false;
        };
        let max_start = (f64::from(total) - span).max(0.0);
        self.start = if start.is_finite() {
            start.clamp(0.0, max_start)
        } else {
            0.0
        };
        self.changed_from(old)
    }

    pub fn ensure_visible(&mut self, frame: u32, total: u32) -> bool {
        let total = total.max(1);
        let old = *self;
        self.clamp(total);
        let Some(span) = self.span else {
            return false;
        };
        let f = f64::from(frame.min(total - 1));
        let max_start = (f64::from(total) - span).max(0.0);
        if f < self.start {
            self.start = (f - span * 0.85).clamp(0.0, max_start);
        } else if f + 1.0 > self.start + span {
            self.start = (f - span * 0.15).clamp(0.0, max_start);
        }
        self.changed_from(old)
    }

    pub fn scrollbar_thumb(&self, total: u32, width: f32) -> (f32, f32) {
        let total = total.max(1);
        let scale = self.scale(total, width);
        let range = scale.range as f32;
        if self.span.is_none() {
            return (panel::LEFT, range);
        }
        let total_f = f64::from(total);
        let thumb_w = ((scale.span / total_f) as f32 * range)
            .max(MIN_THUMB_PX)
            .min(range);
        let max_start = (total_f - scale.span).max(0.0);
        let travel = (range - thumb_w).max(0.0);
        let frac = if max_start > 0.0 {
            (scale.start / max_start).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        (panel::LEFT + travel * frac, thumb_w)
    }

    pub fn start_from_thumb_left(&self, thumb_left: f32, total: u32, width: f32) -> f64 {
        let total = total.max(1);
        let scale = self.scale(total, width);
        if self.span.is_none() {
            return 0.0;
        }
        let (_, thumb_w) = self.scrollbar_thumb(total, width);
        let travel = (scale.range as f32 - thumb_w).max(0.0);
        if travel <= 0.0 {
            return 0.0;
        }
        let frac = ((thumb_left - panel::LEFT) / travel).clamp(0.0, 1.0);
        f64::from(frac) * (f64::from(total) - scale.span).max(0.0)
    }

    fn changed_from(&self, old: Self) -> bool {
        let start_diff = (self.start - old.start).abs() > EPS;
        let span_diff = match (self.span, old.span) {
            (Some(a), Some(b)) => (a - b).abs() > EPS,
            (None, None) => false,
            _ => true,
        };
        start_diff || span_diff
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{KeyCode, ModifiersState as Mods};

    const WIDTH: f32 = 800.0;
    const TOTAL: u32 = 600;

    #[test]
    fn shortcuts_require_command_without_alt_and_keep_bare_gain_keys() {
        for cmd in [Mods::SUPER, Mods::CONTROL] {
            assert_eq!(shortcut(KeyCode::Equal, cmd), Some(ZoomAction::In));
            assert_eq!(
                shortcut(KeyCode::Equal, cmd | Mods::SHIFT),
                Some(ZoomAction::In)
            );
            assert_eq!(shortcut(KeyCode::NumpadAdd, cmd), Some(ZoomAction::In));
            assert_eq!(shortcut(KeyCode::Minus, cmd), Some(ZoomAction::Out));
            assert_eq!(
                shortcut(KeyCode::NumpadSubtract, cmd),
                Some(ZoomAction::Out)
            );
            assert_eq!(shortcut(KeyCode::Digit0, cmd), Some(ZoomAction::Fit));
            assert_eq!(shortcut(KeyCode::Numpad0, cmd), Some(ZoomAction::Fit));
            assert_eq!(shortcut(KeyCode::Equal, cmd | Mods::ALT), None);
        }
        assert_eq!(shortcut(KeyCode::Equal, Mods::empty()), None);
        assert_eq!(shortcut(KeyCode::Minus, Mods::empty()), None);
        assert_eq!(shortcut(KeyCode::Digit0, Mods::empty()), None);
    }

    #[test]
    fn zoom_at_preserves_anchor_pixel_clamps_min_span_and_resets_to_fit() {
        let mut view = View::fit();
        assert!(!view.is_zoomed(TOTAL));
        assert_eq!(view.label(TOTAL), "1.0x");
        let anchor_x = 300.0;
        let before = view.scale(TOTAL, WIDTH);
        let t = (f64::from(anchor_x) - f64::from(before.left)) / before.range;
        let anchor_frame = before.start + t * before.span;

        assert!(view.zoom_at(4.0, anchor_x, WIDTH, TOTAL));
        assert!(view.is_zoomed(TOTAL));
        assert_eq!(view.label(TOTAL), "4.0x");
        let after = view.scale(TOTAL, WIDTH);
        assert!((after.x_of(anchor_frame) - anchor_x).abs() < 0.01);

        assert!(view.zoom_at(1000.0, anchor_x, WIDTH, TOTAL));
        let max_zoom = view.scale(TOTAL, WIDTH);
        assert!((max_zoom.span - MIN_SPAN).abs() < 1e-6);
        assert_eq!(view.label(TOTAL), "60x");
        assert!(!view.zoom_at(2.0, anchor_x, WIDTH, TOTAL));

        assert!(view.zoom_at(0.001, anchor_x, WIDTH, TOTAL));
        assert_eq!(view, View::fit());
        assert!(!view.is_zoomed(TOTAL));
    }

    #[test]
    fn scroll_and_scrollbar_round_trip_and_clamp() {
        let mut view = View::fit();
        assert!(!view.scroll_pixels(100.0, WIDTH, TOTAL));
        view.zoom_at(4.0, 420.0, WIDTH, TOTAL);
        assert!(view.scroll_pixels(-10_000.0, WIDTH, TOTAL));
        assert_eq!(view.scale(TOTAL, WIDTH).start, 0.0);
        let (thumb_left, thumb_w) = view.scrollbar_thumb(TOTAL, WIDTH);
        assert_eq!(thumb_left, panel::LEFT);
        assert!(thumb_w >= MIN_THUMB_PX);

        let mid_thumb = panel::LEFT + (WIDTH - panel::LEFT - panel::RIGHT - thumb_w) * 0.5;
        let start = view.start_from_thumb_left(mid_thumb, TOTAL, WIDTH);
        assert!(view.set_start(start, TOTAL));
        let (round_left, _) = view.scrollbar_thumb(TOTAL, WIDTH);
        assert!((round_left - mid_thumb).abs() < 0.01);

        view.scroll_pixels(10_000.0, WIDTH, TOTAL);
        let scale = view.scale(TOTAL, WIDTH);
        assert!((scale.end() - f64::from(TOTAL)).abs() < 1e-6);
    }

    #[test]
    fn ensure_visible_pages_when_zoomed_and_ignores_fit() {
        let mut view = View::fit();
        assert!(!view.ensure_visible(500, TOTAL));
        assert_eq!(view, View::fit());

        view.zoom_at(6.0, panel::LEFT, WIDTH, TOTAL); // span = 100, start = 0
        assert!(!view.ensure_visible(50, TOTAL));
        assert!(view.ensure_visible(120, TOTAL));
        let s = view.scale(TOTAL, WIDTH);
        assert!(s.start <= 120.0 && 121.0 <= s.end());
        assert!((s.start - 105.0).abs() < 1e-6);

        assert!(view.ensure_visible(10, TOTAL));
        let s2 = view.scale(TOTAL, WIDTH);
        assert!(s2.start <= 10.0 && 11.0 <= s2.end());
        assert_eq!(s2.start, 0.0);
    }

    #[test]
    fn ticks_adapt_to_zoom_level() {
        let mut view = View::fit();
        let fit_ticks = view.scale(TOTAL, WIDTH).ticks();
        assert!(!fit_ticks.is_empty());
        assert!(fit_ticks.len() <= 30);

        view.zoom_on_frame(30.0, 200, WIDTH, TOTAL); // span = 20 frames over 720 px -> 36 px/frame
        let zoomed_ticks = view.scale(TOTAL, WIDTH).ticks();
        assert!(zoomed_ticks.windows(2).all(|w| w[1].0 - w[0].0 == 1));
        assert!(zoomed_ticks.iter().any(|&(_, major)| major));
    }
}
