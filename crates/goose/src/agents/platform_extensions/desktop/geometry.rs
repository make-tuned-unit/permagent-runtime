//! Coordinate math for pixel-level computer use: Retina scale, multi-display
//! layouts, AppKit-vs-AX origin flips, and model-screenshot scaling.
//!
//! The AX tree is point-based (top-left origin of the primary display, y down,
//! secondary displays at signed offsets). Screenshots are PIXELS: a Retina
//! display captures at `scale`x. Vision models see a further-downscaled image.
//! Getting any of these wrong clicks the wrong place, silently, so the math is
//! pure and exhaustively tested.

/// A point in global screen space (points, top-left origin, y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

/// A rectangle in global screen space (points).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn contains(&self, p: Pt) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }

    pub fn center(&self) -> Pt {
        Pt {
            x: self.x + self.w / 2.0,
            y: self.y + self.h / 2.0,
        }
    }

    pub fn area(&self) -> f64 {
        self.w.max(0.0) * self.h.max(0.0)
    }

    pub fn intersection_area(&self, other: &Rect) -> f64 {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.w).min(other.x + other.w);
        let y1 = (self.y + self.h).min(other.y + other.h);
        (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
    }
}

/// One display: its frame in points and its backing scale (2.0 on Retina).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    pub id: u32,
    pub frame: Rect,
    pub scale: f64,
}

/// The display containing `p`, if any. A point on a shared edge belongs to the
/// display whose frame starts there (half-open rectangles), never both.
pub fn display_containing(displays: &[Display], p: Pt) -> Option<&Display> {
    displays.iter().find(|d| d.frame.contains(p))
}

/// Global point -> pixel coordinates inside that display's native screenshot.
pub fn point_to_display_pixels(d: &Display, p: Pt) -> (f64, f64) {
    ((p.x - d.frame.x) * d.scale, (p.y - d.frame.y) * d.scale)
}

/// Pixel coordinates inside a display's native screenshot -> global point.
pub fn display_pixels_to_point(d: &Display, px: f64, py: f64) -> Pt {
    Pt {
        x: d.frame.x + px / d.scale,
        y: d.frame.y + py / d.scale,
    }
}

/// How a screenshot is downscaled before the model sees it: longest edge is
/// capped (never upscaled). Returns the scale factor in (0, 1].
pub fn model_downscale(native_w_px: f64, native_h_px: f64, max_long_edge: f64) -> f64 {
    let long = native_w_px.max(native_h_px);
    if long <= 0.0 || long <= max_long_edge {
        1.0
    } else {
        max_long_edge / long
    }
}

/// A click the model chose in ITS screenshot space -> a global point.
/// `shot_scale` is [`model_downscale`]'s result for that display.
pub fn model_click_to_point(d: &Display, shot_scale: f64, mx: f64, my: f64) -> Pt {
    display_pixels_to_point(d, mx / shot_scale, my / shot_scale)
}

/// Clamp a point into a display so a rounding overshoot cannot land on the
/// neighbouring display (the 1-point inset keeps it strictly inside).
pub fn clamp_into(d: &Display, p: Pt) -> Pt {
    let f = d.frame;
    Pt {
        x: p.x.clamp(f.x, f.x + f.w - 1.0),
        y: p.y.clamp(f.y, f.y + f.h - 1.0),
    }
}

/// Convert an AppKit rect (bottom-left origin, y up, relative to the primary
/// display's bottom-left) into AX/global top-left coordinates.
pub fn appkit_to_global(r: Rect, primary_height: f64) -> Rect {
    Rect {
        x: r.x,
        y: primary_height - (r.y + r.h),
        w: r.w,
        h: r.h,
    }
}

/// Fraction (0..=1) of `frame` visible on any display. 0 = fully offscreen.
pub fn visible_fraction(frame: &Rect, displays: &[Display]) -> f64 {
    let area = frame.area();
    if area <= 0.0 {
        return 0.0;
    }
    let visible: f64 = displays
        .iter()
        .map(|d| frame.intersection_area(&d.frame))
        .sum();
    (visible / area).min(1.0)
}

/// Where to click an element: its center, nudged to the largest visible part
/// when it straddles a display edge or is partly offscreen. `None` when the
/// element has no visible area (do not click blind).
pub fn click_target(frame: &Rect, displays: &[Display]) -> Option<Pt> {
    let best = displays
        .iter()
        .map(|d| (d, frame.intersection_area(&d.frame)))
        .filter(|(_, a)| *a > 0.0)
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))?;
    let f = best.0.frame;
    let x0 = frame.x.max(f.x);
    let y0 = frame.y.max(f.y);
    let x1 = (frame.x + frame.w).min(f.x + f.w);
    let y1 = (frame.y + frame.h).min(f.y + f.h);
    Some(Pt {
        x: (x0 + x1) / 2.0,
        y: (y0 + y1) / 2.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retina_main() -> Display {
        Display {
            id: 1,
            frame: Rect {
                x: 0.0,
                y: 0.0,
                w: 1512.0,
                h: 982.0,
            },
            scale: 2.0,
        }
    }
    /// External 1080p, non-Retina, placed to the right and raised.
    fn external_right() -> Display {
        Display {
            id: 2,
            frame: Rect {
                x: 1512.0,
                y: -98.0,
                w: 1920.0,
                h: 1080.0,
            },
            scale: 1.0,
        }
    }
    /// External display to the LEFT: negative x origin.
    fn external_left() -> Display {
        Display {
            id: 3,
            frame: Rect {
                x: -1920.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
            },
            scale: 1.0,
        }
    }

    #[test]
    fn retina_round_trip_is_exact() {
        let d = retina_main();
        let p = Pt {
            x: 400.5,
            y: 300.25,
        };
        let (px, py) = point_to_display_pixels(&d, p);
        assert_eq!((px, py), (801.0, 600.5));
        assert_eq!(display_pixels_to_point(&d, px, py), p);
    }

    #[test]
    fn secondary_display_offsets_are_subtracted() {
        let d = external_right();
        let (px, py) = point_to_display_pixels(&d, Pt { x: 1612.0, y: 2.0 });
        assert_eq!((px, py), (100.0, 100.0));
        let l = external_left();
        let (px, py) = point_to_display_pixels(
            &l,
            Pt {
                x: -1820.0,
                y: 50.0,
            },
        );
        assert_eq!((px, py), (100.0, 50.0));
    }

    #[test]
    fn display_lookup_handles_shared_edges_and_negative_space() {
        let ds = [retina_main(), external_right(), external_left()];
        assert_eq!(
            display_containing(&ds, Pt { x: 1511.9, y: 10.0 })
                .unwrap()
                .id,
            1
        );
        // The shared edge belongs to the display that STARTS there.
        assert_eq!(
            display_containing(&ds, Pt { x: 1512.0, y: 10.0 })
                .unwrap()
                .id,
            2
        );
        assert_eq!(
            display_containing(&ds, Pt { x: -1.0, y: 5.0 }).unwrap().id,
            3
        );
        assert!(display_containing(&ds, Pt { x: 9999.0, y: 0.0 }).is_none());
        // Above the main display but still on the raised external one.
        assert_eq!(
            display_containing(
                &ds,
                Pt {
                    x: 2000.0,
                    y: -50.0
                }
            )
            .unwrap()
            .id,
            2
        );
        assert!(display_containing(&ds, Pt { x: 100.0, y: -50.0 }).is_none());
    }

    #[test]
    fn model_downscale_never_upscales_and_caps_long_edge() {
        assert_eq!(model_downscale(1000.0, 500.0, 1568.0), 1.0);
        let s = model_downscale(3024.0, 1964.0, 1568.0);
        assert!((s - 1568.0 / 3024.0).abs() < 1e-12);
        assert_eq!(model_downscale(0.0, 0.0, 1568.0), 1.0);
    }

    #[test]
    fn model_click_maps_back_through_both_scalings() {
        // Retina main: native 3024x1964 px, shown to the model at 1568 wide.
        let d = retina_main();
        let s = model_downscale(1512.0 * 2.0, 982.0 * 2.0, 1568.0);
        // The model clicks the middle of its image.
        let p = model_click_to_point(&d, s, 1568.0 / 2.0, (1964.0 * s) / 2.0);
        assert!(
            (p.x - 756.0).abs() < 1e-9 && (p.y - 491.0).abs() < 1e-9,
            "{p:?}"
        );
    }

    #[test]
    fn clamp_keeps_points_on_their_display() {
        let d = retina_main();
        let p = clamp_into(
            &d,
            Pt {
                x: 1512.0,
                y: 982.0,
            },
        );
        assert_eq!(
            p,
            Pt {
                x: 1511.0,
                y: 981.0
            }
        );
        assert!(d.frame.contains(p));
        assert_eq!(
            clamp_into(&d, Pt { x: -5.0, y: -5.0 }),
            Pt { x: 0.0, y: 0.0 }
        );
    }

    #[test]
    fn appkit_flip_matches_ax_origin() {
        // A 100x50 window whose bottom-left is at (20, 30) on a 982pt-high main
        // display has its top edge at y = 982 - 80 = 902 in AX space.
        let r = appkit_to_global(
            Rect {
                x: 20.0,
                y: 30.0,
                w: 100.0,
                h: 50.0,
            },
            982.0,
        );
        assert_eq!(
            r,
            Rect {
                x: 20.0,
                y: 902.0,
                w: 100.0,
                h: 50.0
            }
        );
        // Round trip.
        let back = appkit_to_global(r, 982.0);
        assert_eq!(
            back,
            Rect {
                x: 20.0,
                y: 30.0,
                w: 100.0,
                h: 50.0
            }
        );
    }

    #[test]
    fn visibility_and_click_target_for_straddling_and_offscreen_frames() {
        let ds = [retina_main(), external_right()];
        let inside = Rect {
            x: 100.0,
            y: 100.0,
            w: 200.0,
            h: 100.0,
        };
        assert_eq!(visible_fraction(&inside, &ds), 1.0);
        assert_eq!(click_target(&inside, &ds), Some(inside.center()));

        // Straddles the boundary: 300 wide, 100 on main, 200 on the external.
        let straddle = Rect {
            x: 1412.0,
            y: 100.0,
            w: 300.0,
            h: 100.0,
        };
        let t = click_target(&straddle, &ds).unwrap();
        assert_eq!(display_containing(&ds, t).unwrap().id, 2, "{t:?}");

        let gone = Rect {
            x: 9000.0,
            y: 9000.0,
            w: 50.0,
            h: 50.0,
        };
        assert_eq!(visible_fraction(&gone, &ds), 0.0);
        assert_eq!(click_target(&gone, &ds), None);
        let zero = Rect {
            x: 10.0,
            y: 10.0,
            w: 0.0,
            h: 0.0,
        };
        assert_eq!(click_target(&zero, &ds), None);
    }
}
