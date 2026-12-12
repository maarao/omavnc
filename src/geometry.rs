//! Where the remote screen sits in the window, and mapping the pointer and
//! the wheel into RFB terms. Plain numbers so it's testable without GPUI.

use rfb::buttons;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// The framebuffer drawn at `rect` (window coordinates, logical pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub rect: Rect,
    pub fb_w: u32,
    pub fb_h: u32,
}

impl Placement {
    /// Scaled to fit `area` with the aspect ratio kept, centered (letterboxed).
    pub fn fit(area: Rect, fb_w: u32, fb_h: u32) -> Self {
        if fb_w == 0 || fb_h == 0 || area.w <= 0.0 || area.h <= 0.0 {
            return Self {
                rect: Rect {
                    x: area.x,
                    y: area.y,
                    w: 0.0,
                    h: 0.0,
                },
                fb_w,
                fb_h,
            };
        }
        let scale = (area.w / fb_w as f32).min(area.h / fb_h as f32);
        let (w, h) = (fb_w as f32 * scale, fb_h as f32 * scale);
        Self {
            rect: Rect {
                x: area.x + (area.w - w) / 2.0,
                y: area.y + (area.h - h) / 2.0,
                w,
                h,
            },
            fb_w,
            fb_h,
        }
    }

    /// One framebuffer pixel per device pixel. When the framebuffer is
    /// smaller than `area` it's centered; when larger, `pan` (0..=1 on each
    /// axis) picks which part shows.
    pub fn one_to_one(
        area: Rect,
        fb_w: u32,
        fb_h: u32,
        scale_factor: f32,
        pan: (f32, f32),
    ) -> Self {
        let (w, h) = (fb_w as f32 / scale_factor, fb_h as f32 / scale_factor);
        let axis = |start: f32, avail: f32, size: f32, pan: f32| {
            if size <= avail {
                start + (avail - size) / 2.0
            } else {
                start - (size - avail) * pan.clamp(0.0, 1.0)
            }
        };
        Self {
            rect: Rect {
                x: axis(area.x, area.w, w, pan.0),
                y: axis(area.y, area.h, h, pan.1),
                w,
                h,
            },
            fb_w,
            fb_h,
        }
    }

    /// Logical pixels per framebuffer pixel.
    pub fn scale(&self) -> f32 {
        if self.fb_w == 0 {
            0.0
        } else {
            self.rect.w / self.fb_w as f32
        }
    }

    /// Window position to framebuffer pixel, clamped to the framebuffer.
    pub fn fb_point(self, x: f32, y: f32) -> (u16, u16) {
        let s = self.scale();
        if s <= 0.0 {
            return (0, 0);
        }
        let clamp = |v: f32, max: u32| {
            (v.floor().max(0.0) as u32)
                .min(max.saturating_sub(1))
                .min(u16::MAX as u32) as u16
        };
        (
            clamp((x - self.rect.x) / s, self.fb_w),
            clamp((y - self.rect.y) / s, self.fb_h),
        )
    }

    /// Framebuffer pixel to window position (its top-left corner).
    #[cfg(test)]
    pub fn window_point(self, x: f32, y: f32) -> (f32, f32) {
        let s = self.scale();
        (self.rect.x + x * s, self.rect.y + y * s)
    }
}

/// How far the pointer at `pos` pans a 1:1 view that's larger than the
/// window: none in the middle, rising to `max_speed` px per frame at the edge.
pub fn edge_pan_speed(pos: f32, start: f32, len: f32, zone: f32, max_speed: f32) -> f32 {
    let from_start = pos - start;
    let from_end = start + len - pos;
    if from_start < zone {
        -max_speed * (1.0 - (from_start / zone).clamp(0.0, 1.0))
    } else if from_end < zone {
        max_speed * (1.0 - (from_end / zone).clamp(0.0, 1.0))
    } else {
        0.0
    }
}

/// Turns wheel and touchpad deltas into RFB wheel clicks. Positive `y` is
/// away from the user (GPUI's convention), positive `x` is to the left.
#[derive(Debug, Default)]
pub struct Wheel {
    x: f32,
    y: f32,
}

/// Logical pixels of smooth scrolling per wheel click.
pub const PIXELS_PER_CLICK: f32 = 40.0;

impl Wheel {
    /// Adds a delta in clicks (lines); returns the button bit of each whole
    /// click, in order.
    pub fn add_lines(&mut self, dx: f32, dy: f32) -> Vec<u8> {
        self.x += dx;
        self.y += dy;
        self.drain()
    }

    pub fn add_pixels(&mut self, dx: f32, dy: f32) -> Vec<u8> {
        self.add_lines(dx / PIXELS_PER_CLICK, dy / PIXELS_PER_CLICK)
    }

    fn drain(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut take = |acc: &mut f32, pos: u8, neg: u8| {
            while *acc >= 1.0 {
                *acc -= 1.0;
                out.push(pos);
            }
            while *acc <= -1.0 {
                *acc += 1.0;
                out.push(neg);
            }
        };
        take(&mut self.y, buttons::WHEEL_UP, buttons::WHEEL_DOWN);
        take(&mut self.x, buttons::WHEEL_LEFT, buttons::WHEEL_RIGHT);
        out
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 500.0,
    };

    #[test]
    fn fit_letterboxes_and_keeps_aspect() {
        // 4:3 into 2:1: pillarboxed.
        let p = Placement::fit(AREA, 800, 600);
        assert_eq!(p.rect.h, 500.0);
        assert!((p.rect.w - 666.6667).abs() < 0.01);
        assert!((p.rect.x - 166.6667).abs() < 0.01);
        assert_eq!(p.rect.y, 0.0);
        // Wide into 2:1: letterboxed top and bottom.
        let p = Placement::fit(AREA, 4000, 1000);
        assert_eq!(p.rect.w, 1000.0);
        assert_eq!(p.rect.h, 250.0);
        assert_eq!(p.rect.y, 125.0);
    }

    #[test]
    fn pointer_maps_to_framebuffer_pixels() {
        let p = Placement::fit(AREA, 2000, 1000);
        assert_eq!(p.fb_point(0.0, 0.0), (0, 0));
        assert_eq!(p.fb_point(500.0, 250.0), (1000, 500));
        assert_eq!(p.fb_point(999.9, 499.9), (1999, 999));
        // Outside the picture clamps to the edge.
        assert_eq!(p.fb_point(-50.0, 9999.0), (0, 999));
        let (x, y) = p.window_point(1000.0, 500.0);
        assert_eq!((x, y), (500.0, 250.0));
    }

    #[test]
    fn mapping_accounts_for_letterbox_offset() {
        let p = Placement::fit(AREA, 500, 500); // 500x500 at x=250
        assert_eq!(p.rect.x, 250.0);
        assert_eq!(p.fb_point(250.0, 0.0), (0, 0));
        assert_eq!(p.fb_point(499.0, 249.0), (249, 249));
    }

    #[test]
    fn one_to_one_uses_device_pixels_and_pans() {
        // 2x display: a 1000-px framebuffer is 500 logical px, centered.
        let p = Placement::one_to_one(AREA, 1000, 400, 2.0, (0.0, 0.0));
        assert_eq!(
            p.rect,
            Rect {
                x: 250.0,
                y: 150.0,
                w: 500.0,
                h: 200.0
            }
        );
        assert_eq!(p.fb_point(250.0, 150.0), (0, 0));
        // Larger than the window: pan picks the visible part.
        let p = Placement::one_to_one(AREA, 3000, 1000, 1.0, (1.0, 0.5));
        assert_eq!(p.rect.x, -2000.0);
        assert_eq!(p.rect.y, -250.0);
        assert_eq!(p.fb_point(999.0, 0.0), (2999, 250));
    }

    #[test]
    fn empty_framebuffer_is_safe() {
        let p = Placement::fit(AREA, 0, 0);
        assert_eq!(p.fb_point(10.0, 10.0), (0, 0));
        assert_eq!(p.scale(), 0.0);
    }

    #[test]
    fn edge_panning() {
        assert_eq!(edge_pan_speed(500.0, 0.0, 1000.0, 40.0, 20.0), 0.0);
        assert_eq!(edge_pan_speed(0.0, 0.0, 1000.0, 40.0, 20.0), -20.0);
        assert_eq!(edge_pan_speed(1000.0, 0.0, 1000.0, 40.0, 20.0), 20.0);
        assert_eq!(edge_pan_speed(980.0, 0.0, 1000.0, 40.0, 20.0), 10.0);
    }

    #[test]
    fn wheel_clicks() {
        let mut w = Wheel::default();
        assert_eq!(w.add_lines(0.0, 1.0), vec![buttons::WHEEL_UP]);
        assert_eq!(
            w.add_lines(0.0, -2.0),
            vec![buttons::WHEEL_DOWN, buttons::WHEEL_DOWN]
        );
        assert_eq!(w.add_lines(1.0, 0.0), vec![buttons::WHEEL_LEFT]);
        assert_eq!(w.add_lines(-1.0, 0.0), vec![buttons::WHEEL_RIGHT]);
        // Smooth scrolling accumulates until a whole click.
        assert!(w.add_pixels(0.0, PIXELS_PER_CLICK * 0.6).is_empty());
        assert_eq!(
            w.add_pixels(0.0, PIXELS_PER_CLICK * 0.6),
            vec![buttons::WHEEL_UP]
        );
        w.reset();
        assert!(w.add_pixels(0.0, PIXELS_PER_CLICK * 0.5).is_empty());
    }
}
