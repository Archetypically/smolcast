//! The bare "s." logo mark from `assets/smolcast.svg` (`<g id="mark">`),
//! rasterized to separate alpha masks for the letter and the full stop so the
//! palette footer can tint them with the active theme's text and accent colors
//! (decision 045).
//!
//! Keep this geometry in step with `assets/smolcast.svg`, `website/public/app.js`,
//! `website/public/404.html`, `website/media/film.js`, and
//! `website/public/stipple.svg` whenever the mark changes.

/// Width of the footer logo slot in points.
pub const WIDTH_PT: f32 = 16.0;
/// Height of the footer logo slot in points.
pub const HEIGHT_PT: f32 = 12.0;

// Exact bounds of `<g id="mark">` in `assets/smolcast.svg`.
const MIN_X: f32 = 71.73;
const MAX_X: f32 = 194.0;
const MIN_Y: f32 = 83.57;
const MAX_Y: f32 = 174.13;
const MARK_W: f32 = MAX_X - MIN_X;
const MARK_H: f32 = MAX_Y - MIN_Y;

const DOT_CX: f32 = 177.0;
const DOT_CY: f32 = 156.0;
const DOT_R: f32 = 17.0;

const CURVE_STEPS: usize = 16;
const SUBROWS: usize = 8;

enum Seg {
    Line([f32; 2]),
    Cubic([f32; 2], [f32; 2], [f32; 2]),
}

const START: [f32; 2] = [111.84, 174.13];

// Verbatim contour of the "s" `<path>` inside `<g id="mark">` in
// `assets/smolcast.svg`.
const SEGMENTS: [Seg; 16] = [
    Seg::Cubic([134.48, 174.13], [150.23, 162.81], [150.23, 145.5]),
    Seg::Cubic([150.23, 132.79], [142.19, 125.24], [124.72, 121.8]),
    Seg::Line([108.32, 118.6]),
    Seg::Cubic([101.67, 117.2], [97.82, 114.33], [97.82, 109.9]),
    Seg::Cubic([97.82, 104.73], [102.82, 100.71], [111.1, 100.71]),
    Seg::Cubic([119.64, 100.71], [125.54, 105.88], [125.71, 112.86]),
    Seg::Line([148.1, 112.86]),
    Seg::Cubic([147.61, 94.81], [132.84, 83.57], [110.45, 83.57]),
    Seg::Cubic([87.89, 83.57], [73.7, 94.4], [73.7, 110.8]),
    Seg::Cubic([73.7, 124.26], [82.64, 132.79], [99.46, 136.07]),
    Seg::Line([114.63, 139.02]),
    Seg::Cubic([121.69, 140.42], [125.87, 143.12], [125.87, 147.72]),
    Seg::Cubic([125.87, 153.05], [120.37, 156.82], [111.43, 156.82]),
    Seg::Cubic([102.0, 156.82], [96.42, 152.31], [95.52, 144.77]),
    Seg::Line([71.73, 144.77]),
    Seg::Cubic([73.21, 163.39], [89.37, 174.13], [111.84, 174.13]),
];

/// Coverage masks (row-major, 0..=255) for the letter "s" and its full stop.
pub struct MarkMasks {
    pub width: u32,
    pub height: u32,
    pub letter: Vec<u8>,
    pub dot: Vec<u8>,
}

/// Rasterize the "s." mark left-aligned and vertically centered in a
/// `width × height` pixel image using 8× vertical supersampling and exact
/// horizontal span coverage.
pub fn rasterize(width: u32, height: u32) -> MarkMasks {
    if width == 0 || height == 0 {
        return MarkMasks {
            width,
            height,
            letter: Vec::new(),
            dot: Vec::new(),
        };
    }

    let w = width as usize;
    let h = height as usize;
    let scale = (width as f32 / MARK_W).min(height as f32 / MARK_H);
    let origin_x = MIN_X;
    let origin_y = MIN_Y - (height as f32 / scale - MARK_H) * 0.5;
    let to_px = |[x, y]: [f32; 2]| [(x - origin_x) * scale, (y - origin_y) * scale];

    let mut edges = Vec::with_capacity(SEGMENTS.len() * CURVE_STEPS);
    let mut prev = START;
    for seg in &SEGMENTS {
        match *seg {
            Seg::Line(end) => {
                edges.push((to_px(prev), to_px(end)));
                prev = end;
            }
            Seg::Cubic(c1, c2, end) => {
                let mut a = prev;
                for step in 1..=CURVE_STEPS {
                    let t = step as f32 / CURVE_STEPS as f32;
                    let mt = 1.0 - t;
                    let b = [
                        mt * mt * mt * prev[0]
                            + 3.0 * mt * mt * t * c1[0]
                            + 3.0 * mt * t * t * c2[0]
                            + t * t * t * end[0],
                        mt * mt * mt * prev[1]
                            + 3.0 * mt * mt * t * c1[1]
                            + 3.0 * mt * t * t * c2[1]
                            + t * t * t * end[1],
                    ];
                    edges.push((to_px(a), to_px(b)));
                    a = b;
                }
                prev = end;
            }
        }
    }

    let [dot_cx, dot_cy] = to_px([DOT_CX, DOT_CY]);
    let dot_r = DOT_R * scale;
    let mut letter = vec![0u8; w * h];
    let mut dot = vec![0u8; w * h];
    let mut letter_row = vec![0f32; w];
    let mut dot_row = vec![0f32; w];
    let mut xs = Vec::with_capacity(8);

    for py in 0..h {
        letter_row.fill(0.0);
        dot_row.fill(0.0);
        for sub in 0..SUBROWS {
            let y = py as f32 + (sub as f32 + 0.5) / SUBROWS as f32;
            xs.clear();
            for &([x0, y0], [x1, y1]) in &edges {
                if (y0 <= y && y < y1) || (y1 <= y && y < y0) {
                    let t = (y - y0) / (y1 - y0);
                    xs.push(x0 + t * (x1 - x0));
                }
            }
            xs.sort_by(f32::total_cmp);
            for &[x_left, x_right] in xs.as_chunks::<2>().0 {
                add_span(&mut letter_row, x_left, x_right);
            }

            let dy = y - dot_cy;
            if dy.abs() < dot_r {
                let dx = (dot_r * dot_r - dy * dy).sqrt();
                add_span(&mut dot_row, dot_cx - dx, dot_cx + dx);
            }
        }

        let offset = py * w;
        for px in 0..w {
            letter[offset + px] = to_alpha(letter_row[px]);
            dot[offset + px] = to_alpha(dot_row[px]);
        }
    }

    MarkMasks {
        width,
        height,
        letter,
        dot,
    }
}

fn add_span(row: &mut [f32], x_left: f32, x_right: f32) {
    if x_right <= x_left {
        return;
    }
    let start = x_left.floor().max(0.0) as usize;
    let end = (x_right.ceil().max(0.0) as usize).min(row.len());
    for (px, cell) in row.iter_mut().enumerate().take(end).skip(start) {
        let a = (px as f32).max(x_left);
        let b = (px as f32 + 1.0).min(x_right);
        if b > a {
            *cell += b - a;
        }
    }
}

fn to_alpha(sum: f32) -> u8 {
    ((sum / SUBROWS as f32).clamp(0.0, 1.0) * 255.0).round() as u8
}
