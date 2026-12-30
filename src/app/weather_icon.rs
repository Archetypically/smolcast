//! Weather icons (plan §17), painted as strokes in the text color like the
//! search glyph and the back arrow. Windows' icon font has a cloud but no
//! rain, snow or fog to go with it.
//!
//! Each icon is drawn on a 24-unit grid. A cloud is one outline of three
//! circles on a flat base, and what stands behind it stops short of it.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use crate::core::weather::Sky;

const GRID: f32 = 24.0;

/// Part of a circle, from one angle to another in degrees, clockwise from
/// the right.
struct Arc(Pos2, f32, f32, f32);

const CLOUD: [Arc; 3] = [
    Arc(pos2(7.5, 15.0), 4.0, 90.0, 255.5),
    Arc(pos2(11.5, 11.0), 5.0, 178.5, 354.6),
    Arc(pos2(17.0, 14.75), 4.25, 262.9, 450.0),
];
const MOON: [Arc; 2] = [
    Arc(pos2(12.0, 12.0), 8.0, 14.7, 265.2),
    Arc(pos2(16.0, 8.64), 6.56, 224.7, 55.3),
];
/// The same moon, smaller, up to where a cloud covers it.
const MOON_BEHIND: [Arc; 2] = [
    Arc(pos2(7.5, 7.5), 5.5, 127.6, 265.2),
    Arc(pos2(10.25, 5.19), 4.51, 224.7, 141.2),
];
/// The sun behind a cloud, from one side of it to the other.
const SUN_BEHIND: Arc = Arc(pos2(8.0, 8.0), 3.5, 132.5, 310.9);

/// Paint `sky` in `rect`, a square.
pub fn paint(painter: &Painter, rect: Rect, sky: Sky, daylight: bool, color: Color32) {
    let scale = rect.width() / GRID;
    let draw = Draw {
        painter,
        origin: rect.min,
        scale,
        stroke: Stroke::new((1.6 * scale).max(1.25), color),
    };
    // What falls from a cloud needs room under it.
    let raised = vec2(0.0, -3.5);
    match sky {
        Sky::Clear if daylight => {
            let center = pos2(12.0, 12.0);
            draw.path(&[Arc(center, 4.25, 0.0, 360.0)], Vec2::ZERO, true);
            draw.rays(center, 7.25, 9.75, 0..8);
        }
        Sky::Clear => draw.path(&MOON, Vec2::ZERO, true),
        Sky::PartlyCloudy => {
            if daylight {
                draw.path(&[SUN_BEHIND], Vec2::ZERO, false);
                draw.rays(SUN_BEHIND.0, 5.75, 7.5, 3..8);
            } else {
                draw.path(&MOON_BEHIND, Vec2::ZERO, false);
            }
            draw.path(&CLOUD, vec2(1.0, 1.0), true);
        }
        Sky::Cloudy => draw.path(&CLOUD, vec2(0.0, -1.5), true),
        Sky::Fog => {
            draw.path(&CLOUD, raised, true);
            draw.line(&[pos2(5.0, 18.5), pos2(19.5, 18.5)]);
            draw.line(&[pos2(8.0, 21.75), pos2(16.5, 21.75)]);
        }
        Sky::Rain => {
            draw.path(&CLOUD, raised, true);
            for x in [8.0, 12.25, 16.5] {
                draw.line(&[pos2(x + 0.75, 18.25), pos2(x - 0.75, 21.75)]);
            }
        }
        Sky::Snow => {
            draw.path(&CLOUD, raised, true);
            for (x, y) in [
                (8.0, 18.75),
                (12.25, 18.75),
                (16.5, 18.75),
                (10.1, 22.0),
                (14.4, 22.0),
            ] {
                painter.circle_filled(draw.at(pos2(x, y)), 1.1 * scale, color);
            }
        }
        Sky::Thunder => {
            draw.path(&CLOUD, raised, true);
            draw.line(&[
                pos2(13.25, 17.0),
                pos2(10.25, 20.0),
                pos2(13.75, 20.0),
                pos2(10.75, 23.0),
            ]);
        }
    }
}

struct Draw<'a> {
    painter: &'a Painter,
    origin: Pos2,
    scale: f32,
    stroke: Stroke,
}

impl Draw<'_> {
    fn at(&self, grid: Pos2) -> Pos2 {
        self.origin + grid.to_vec2() * self.scale
    }

    fn line(&self, points: &[Pos2]) {
        let points = points.iter().map(|&p| self.at(p)).collect();
        self.painter.add(Shape::line(points, self.stroke));
    }

    /// One outline through `arcs` in order, moved by `offset`.
    fn path(&self, arcs: &[Arc], offset: Vec2, closed: bool) {
        const STEPS: usize = 16;
        let points = arcs
            .iter()
            .flat_map(|&Arc(center, radius, from, to)| {
                (0..=STEPS).map(move |i| {
                    let angle = from + (to - from) * i as f32 / STEPS as f32;
                    center + Vec2::angled(angle.to_radians()) * radius + offset
                })
            })
            .map(|p| self.at(p))
            .collect();
        self.painter.add(if closed {
            Shape::closed_line(points, self.stroke)
        } else {
            Shape::line(points, self.stroke)
        });
    }

    /// Sun rays between two radii, at `eighths` of a turn.
    fn rays(&self, center: Pos2, from: f32, to: f32, eighths: std::ops::Range<u8>) {
        for i in eighths {
            let toward = Vec2::angled(f32::from(i) * std::f32::consts::FRAC_PI_4);
            self.line(&[center + toward * from, center + toward * to]);
        }
    }
}
