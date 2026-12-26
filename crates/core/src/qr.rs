//! Reads QR codes in pictures of the camera. `quircs` finds them, and reads those that are
//! sharp. The camera has a fixed focus, so a phone in front of it is mostly not; for that
//! there is [`Fit`].

use quircs::{Code, Data, Quirc};

/// It keeps its memory, which is four bytes per pixel.
pub struct Reader {
    quirc: Quirc,
    size: (usize, usize),
    black: Vec<u8>,
}

impl Reader {
    pub fn new(width: usize, height: usize) -> Self {
        let mut quirc = Quirc::default();
        quirc.resize(width, height);
        Self {
            quirc,
            size: (width, height),
            black: vec![0; width * height],
        }
    }

    /// The texts of all codes in a picture, which has one byte per pixel. The squares of a
    /// code need 3 to 4 pixels.
    pub fn read(&mut self, pixels: &[u8]) -> Vec<String> {
        let (width, height) = self.size;
        self.black.copy_from_slice(pixels);
        black_and_white(&mut self.black, width);
        let codes = self.quirc.identify(width, height, &self.black).flatten();
        let codes: Vec<_> = codes.map(|code| code.decode().ok()).collect();
        let picture = Picture { pixels, width };
        let codes = codes.into_iter().zip(&self.quirc.grids);
        let codes = codes.filter_map(|(code, grid)| {
            code.or_else(|| {
                let marks = grid.caps.map(|mark| self.quirc.capstones[mark].center);
                // In the order of the grid: below, corner, right.
                let [below, corner, right] = marks.map(|p| Point(p.x as f32, p.y as f32));
                blurred(&picture, [corner, right, below], grid.grid_size)
            })
        });
        codes
            .map(|code| String::from_utf8_lossy(&code.payload).into_owned())
            .collect()
    }

    /// What was in the last picture, readable or not: the corner marks, of which a code
    /// has three, and the codes.
    pub fn seen(&self) -> (usize, usize) {
        (self.quirc.num_capstones(), self.quirc.count())
    }
}

/// Every part of the picture gets a limit of its own. `quircs` has one for all of it, and
/// with that a window or a white wall behind the phone hides the code. The method is that
/// of ZXing (`HybridBinarizer`).
pub fn black_and_white(pixels: &mut [u8], width: usize) {
    /// Pixels in both directions.
    const BLOCK: usize = 8;
    /// Less than this is noise, so the block is all black or all white.
    const CONTRAST: u8 = 24;

    let (columns, rows) = (width / BLOCK, pixels.len() / width / BLOCK);
    let mut levels = vec![0_u8; columns * rows];
    for row in 0..rows {
        for column in 0..columns {
            let (mut sum, mut least, mut most) = (0, u8::MAX, 0);
            for y in 0..BLOCK {
                let start = (row * BLOCK + y) * width + column * BLOCK;
                for &pixel in &pixels[start..start + BLOCK] {
                    sum += u32::from(pixel);
                    least = least.min(pixel);
                    most = most.max(pixel);
                }
            }
            let index = row * columns + column;
            levels[index] = if most - least > CONTRAST {
                (sum / (BLOCK * BLOCK) as u32) as u8
            } else if row > 0 && column > 0 {
                // Black, if it is darker than the limit around it.
                let [left, above, corner] = [index - 1, index - columns, index - columns - 1]
                    .map(|index| u32::from(levels[index]));
                let around = ((2 * left + above + corner) / 4) as u8;
                if least < around {
                    around
                } else {
                    least / 2
                }
            } else {
                least / 2
            };
        }
    }
    for row in 0..rows {
        for column in 0..columns {
            let first = row.saturating_sub(2).min(rows.saturating_sub(5));
            let left = column.saturating_sub(2).min(columns.saturating_sub(5));
            let (last, right) = ((first + 5).min(rows), (left + 5).min(columns));
            let lines = levels.chunks_exact(columns).take(last).skip(first);
            let sum: u32 = lines
                .flat_map(|line| &line[left..right])
                .map(|level| u32::from(*level))
                .sum();
            let limit = sum / ((last - first) * (right - left)) as u32;
            for y in 0..BLOCK {
                let start = (row * BLOCK + y) * width + column * BLOCK;
                for pixel in &mut pixels[start..start + BLOCK] {
                    *pixel = if u32::from(*pixel) <= limit {
                        0
                    } else {
                        u8::MAX
                    };
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Point(f32, f32);

struct Picture<'a> {
    pixels: &'a [u8],
    width: usize,
}

impl Picture<'_> {
    fn at(&self, Point(x, y): Point) -> f32 {
        let height = self.pixels.len() / self.width;
        let x = (x.max(0.0) as usize).min(self.width - 1);
        let y = (y.max(0.0) as usize).min(height - 1);
        f32::from(self.pixels[y * self.width + x])
    }
}

/// A second try for a code that was found but not read. `marks` are the middles of the
/// three corner marks: corner, right, below. `size` is a guess: blur also hides how many
/// squares there are.
fn blurred(picture: &Picture, marks: [Point; 3], size: i32) -> Option<Data> {
    /// Out of focus the squares around it shine into a square. So much of each of the four
    /// neighbours is taken away again.
    const SHARES: [f32; 5] = [0.0, 0.1, 0.2, 0.3, 0.45];

    let sizes = [0, 4, -4, 8].map(|more| size + more);
    let sizes = sizes.into_iter().filter(|size| (21..=57).contains(size));
    let mut fits: Vec<_> = sizes.map(|size| Fit::new(picture, marks, size)).collect();
    fits.sort_by(|a, b| b.score.total_cmp(&a.score));
    fits.iter().find_map(|fit| {
        let squares = fit.squares(picture);
        let mut codes = SHARES
            .iter()
            .map(|share| sharpened(&squares, fit.size, *share));
        codes.find_map(|code| code.decode().ok())
    })
}

/// Where the squares of a code are.
///
/// The corner marks are easy to find, but the fourth corner has only a small one, which
/// `quircs` mistakes for something else as soon as it is not sharp. So all corners are
/// moved until the patterns that every code has fit best.
struct Fit {
    size: i32,
    /// The middles of the corner marks, and the point where a fourth would have its own:
    /// corner, right, opposite, below.
    corners: [Point; 4],
    score: f32,
}

impl Fit {
    fn new(picture: &Picture, [corner, right, below]: [Point; 3], size: i32) -> Self {
        let opposite = Point(right.0 + below.0 - corner.0, right.1 + below.1 - corner.1);
        let mut fit = Self {
            size,
            corners: [corner, right, opposite, below],
            score: 0.0,
        };
        let known = known_squares(size);
        let small_mark: Vec<_> = known
            .iter()
            .copied()
            .filter(|(x, y, _)| *x > size - 10 && *y > size - 10)
            .collect();
        // One square in pixels, along the sides.
        let sides = (size - 7) as f32;
        let across = Point((right.0 - corner.0) / sides, (right.1 - corner.1) / sides);
        let down = Point((below.0 - corner.0) / sides, (below.1 - corner.1) / sides);

        // The phone is not held straight, so the fourth corner can be some squares away.
        if !small_mark.is_empty() {
            let steps = || (-10..=10).map(|step| step as f32 * 0.5);
            let mut best = f32::MIN;
            for (a, b) in steps().flat_map(|a| steps().map(move |b| (a, b))) {
                let mut corners = fit.corners;
                corners[2].0 = opposite.0 + a * across.0 + b * down.0;
                corners[2].1 = opposite.1 + a * across.1 + b * down.1;
                // Without a reason it stays in the middle.
                let score = score(picture, &Map::new(corners, size), &small_mark);
                let score = score - (a.abs() + b.abs());
                if score > best {
                    best = score;
                    fit.corners[2] = corners[2];
                }
            }
        }
        fit.score = score(picture, &Map::new(fit.corners, size), &known);
        for step in [0.5, 0.25, 0.25, 0.12, 0.06] {
            for i in 0..4 {
                for (a, b) in [(step, 0.0), (-step, 0.0), (0.0, step), (0.0, -step)] {
                    let mut corners = fit.corners;
                    corners[i].0 += a * across.0 + b * down.0;
                    corners[i].1 += a * across.1 + b * down.1;
                    let score = score(picture, &Map::new(corners, size), &known);
                    if score > fit.score {
                        (fit.score, fit.corners) = (score, corners);
                    }
                }
            }
        }
        fit
    }

    /// How bright each square is, line by line, with one more on all sides.
    fn squares(&self, picture: &Picture) -> Vec<f32> {
        const PARTS: [f32; 3] = [0.3, 0.5, 0.7];
        let map = Map::new(self.corners, self.size);
        let square = |x: i32, y: i32| {
            let parts = PARTS.iter().flat_map(|v| PARTS.map(|u| (u, *v)));
            let sum: f32 = parts
                .map(|(u, v)| picture.at(map.at(x as f32 + u, y as f32 + v)))
                .sum();
            sum / 9.0
        };
        let all = (-1..=self.size).flat_map(|y| (-1..=self.size).map(move |x| (x, y)));
        all.map(|(x, y)| square(x, y)).collect()
    }
}

/// From squares of the code to pixels of the picture, with perspective.
struct Map {
    scale: f32,
    m: [f32; 8],
}

impl Map {
    /// From a square with these corners (P. Heckbert, "Fundamentals of Texture Mapping").
    fn new([p0, p1, p2, p3]: [Point; 4], size: i32) -> Self {
        let (dx1, dy1) = (p1.0 - p2.0, p1.1 - p2.1);
        let (dx2, dy2) = (p3.0 - p2.0, p3.1 - p2.1);
        let (sx, sy) = (p0.0 - p1.0 + p2.0 - p3.0, p0.1 - p1.1 + p2.1 - p3.1);
        let det = dx1 * dy2 - dx2 * dy1;
        let (g, h) = if det.abs() < 1.0 {
            (0.0, 0.0)
        } else {
            ((sx * dy2 - dx2 * sy) / det, (dx1 * sy - sx * dy1) / det)
        };
        Self {
            scale: 1.0 / (size - 7) as f32,
            m: [
                p1.0 - p0.0 + g * p1.0,
                p3.0 - p0.0 + h * p3.0,
                p0.0,
                p1.1 - p0.1 + g * p1.1,
                p3.1 - p0.1 + h * p3.1,
                p0.1,
                g,
                h,
            ],
        }
    }

    /// `x` and `y` in squares from the outer corner of the code.
    fn at(&self, x: f32, y: f32) -> Point {
        let (u, v) = ((x - 3.5) * self.scale, (y - 3.5) * self.scale);
        let [a, b, c, d, e, f, g, h] = self.m;
        let depth = g * u + h * v + 1.0;
        Point((a * u + b * v + c) / depth, (d * u + e * v + f) / depth)
    }
}

/// The squares that are the same in all codes of this size, and whether they are dark.
fn known_squares(size: i32) -> Vec<(i32, i32, bool)> {
    let mut known = Vec::new();
    // Corner marks: rings around the middle, with a bright one around them.
    for (x0, y0) in [(3, 3), (size - 4, 3), (3, size - 4)] {
        for (dx, dy) in (-4..=4).flat_map(|dy| (-4..=4).map(move |dx| (dx, dy))) {
            let ring = i32::max(i32::abs(dx), i32::abs(dy));
            known.push((x0 + dx, y0 + dy, !matches!(ring, 2 | 4)));
        }
    }
    // Between them black and white take turns.
    for i in 8..size - 8 {
        known.push((i, 6, i % 2 == 0));
        known.push((6, i, i % 2 == 0));
    }
    // The smallest codes have no mark in the fourth corner.
    if size > 21 {
        for (dx, dy) in (-2..=2).flat_map(|dy| (-2..=2).map(move |dx| (dx, dy))) {
            let ring = i32::max(i32::abs(dx), i32::abs(dy));
            known.push((size - 7 + dx, size - 7 + dy, ring != 1));
        }
    }
    known
}

/// How much darker the squares are that should be dark.
fn score(picture: &Picture, map: &Map, known: &[(i32, i32, bool)]) -> f32 {
    let (mut sums, mut counts) = ([0.0; 2], [0.0; 2]);
    for &(x, y, dark) in known {
        let index = usize::from(dark);
        sums[index] += picture.at(map.at(x as f32 + 0.5, y as f32 + 0.5));
        counts[index] += 1.0;
    }
    sums[0] / counts[0] - sums[1] / counts[1]
}

/// The code from the brightness of its squares, see [`Fit::squares`].
fn sharpened(squares: &[f32], size: i32, share: f32) -> Code {
    /// Squares in each direction that decide what is dark.
    const AROUND: usize = 4;
    let count = size as usize;
    let row = count + 2;
    let sharp = |i: usize| {
        let (x, y) = (i % row, i / row);
        if x == 0 || y == 0 || x == row - 1 || y == row - 1 {
            return squares[i];
        }
        let others: f32 = [i - 1, i + 1, i - row, i + row]
            .map(|i| squares[i])
            .iter()
            .sum();
        squares[i] + share * (4.0 * squares[i] - others)
    };
    let sharp: Vec<f32> = (0..row * row).map(sharp).collect();
    let mut code = Code {
        size,
        ..Default::default()
    };
    for i in 0..count * count {
        let (x, y) = (i % count + 1, i / count + 1);
        let (left, right) = (x.saturating_sub(AROUND), (x + AROUND).min(row - 1));
        let (top, bottom) = (y.saturating_sub(AROUND), (y + AROUND).min(row - 1));
        let lines = (top..=bottom).flat_map(|y| &sharp[y * row + left..=y * row + right]);
        let mean = lines.sum::<f32>() / ((right - left + 1) * (bottom - top + 1)) as f32;
        if sharp[y * row + x] < mean {
            code.cell_bitmap[i / 8] |= 1 << (i % 8);
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use qrcode::{Color, QrCode};

    use super::*;

    /// A picture like that of the camera: the code turned by `angle`, `size` pixels per
    /// module, on a bright phone in a dark room, with soft edges and noise.
    fn picture(text: &str, size: f32, angle: f32) -> Vec<u8> {
        tilted_picture(text, size, angle, 0.0)
    }

    /// With `tilt` one side of the phone is closer to the camera.
    fn tilted_picture(text: &str, size: f32, angle: f32, tilt: f32) -> Vec<u8> {
        const W: usize = 1280;
        const H: usize = 720;
        let code = QrCode::new(text).unwrap();
        let (modules, colors) = (code.width() as i32, code.to_colors());
        let (sin, cos) = angle.to_radians().sin_cos();
        let mut noise = 1_u32;
        let mut pixels = Vec::with_capacity(W * H);
        for y in 0..H {
            for x in 0..W {
                let mut sum = 0;
                for (dx, dy) in [(0.0, 0.0), (0.7, 0.0), (0.0, 0.7), (0.7, 0.7)] {
                    let x = (x as f32 + dx - 700.0) / size;
                    let y = (y as f32 + dy - 340.0) / size;
                    let depth = 1.0 + tilt * x;
                    let (x, y) = (x / depth, y / depth);
                    let half = modules as f32 / 2.0;
                    let column = (x * cos + y * sin + half).floor() as i32;
                    let row = (y * cos - x * sin + half).floor() as i32;
                    let inside = |a: i32, edge: i32| (-edge..modules + edge).contains(&a);
                    sum += if !inside(column, 4) || !inside(row, 4) {
                        40
                    } else if inside(column, 0)
                        && inside(row, 0)
                        && colors[(row * modules + column) as usize] == Color::Dark
                    {
                        60
                    } else {
                        210
                    };
                }
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                pixels.push((sum / 4 + (noise >> 28) as i32 - 8) as u8);
            }
        }
        pixels
    }

    #[test]
    fn codes_are_found_in_pictures() {
        let text = "WIFI:T:WPA;S:Zuhause mit langem Namen;P:ein-langes-Passwort-2026!;;";
        let mut reader = Reader::new(1280, 720);
        for angle in (0..360).step_by(30) {
            for size in [3.5, 6.0, 12.0] {
                let found = reader.read(&picture(text, size, angle as f32));
                assert_eq!(found, [text], "{size} pixels, {angle} degrees");
            }
        }
    }

    /// One limit between black and white for all of the picture fails here.
    #[test]
    fn a_window_or_a_bright_wall_does_not_hide_the_code() {
        let text = "WIFI:T:WPA;S:Zuhause;P:geheim123;;";
        let mut reader = Reader::new(1280, 720);
        for (left, right) in [(235, 40), (190, 190), (235, 130)] {
            let mut pixels = picture(text, 6.0, 10.0);
            for (i, pixel) in pixels.iter_mut().enumerate() {
                let (x, y) = (i % 1280, i / 1280);
                if x.abs_diff(700) > 160 || y.abs_diff(340) > 160 {
                    *pixel = if x < 600 { left } else { right };
                } else {
                    // A phone that is not bright.
                    *pixel = 30 + *pixel / 3;
                }
            }
            assert_eq!(reader.read(&pixels), [text], "{left} and {right}");
        }
    }

    /// Like a lens that is out of focus: each pixel becomes the mean of a disc.
    fn out_of_focus(pixels: &[u8], diameter: f32) -> Vec<u8> {
        let radius = diameter / 2.0;
        let reach = radius as i32;
        let around = (-reach..=reach).flat_map(|y| (-reach..=reach).map(move |x| (x, y)));
        let disc: Vec<_> = around
            .filter(|(x, y)| ((x * x + y * y) as f32) <= radius * radius)
            .collect();
        let mean = |i: usize| {
            let (x, y) = ((i % 1280) as i32, (i / 1280) as i32);
            let sum: u32 = disc
                .iter()
                .map(|(dx, dy)| {
                    let (x, y) = ((x + dx).clamp(0, 1279), (y + dy).clamp(0, 719));
                    u32::from(pixels[(y * 1280 + x) as usize])
                })
                .sum();
            (sum / disc.len() as u32) as u8
        };
        (0..pixels.len()).map(mean).collect()
    }

    /// As a phone close to the camera looks. `quircs` alone reads three of these eight.
    #[test]
    fn codes_out_of_focus_are_read() {
        let text = "WIFI:S:Zuhause mit Namen;T:SAE;P:geheim-12345;H:false;;";
        let mut reader = Reader::new(1280, 720);
        for (angle, tilt) in [(0.0, 0.0), (20.0, 0.004), (95.0, -0.004), (200.0, 0.002)] {
            for size in [5.0, 9.0] {
                let pixels = tilted_picture(text, size, angle, tilt);
                let pixels = out_of_focus(&pixels, 1.4 * size);
                let found = reader.read(&pixels);
                assert_eq!(found, [text], "{size} pixels, {angle} degrees, {tilt}");
            }
        }
    }

    #[test]
    fn nothing_is_found_without_a_code() {
        let mut reader = Reader::new(1280, 720);
        assert!(reader.read(&[128; 1280 * 720]).is_empty());
        let mut noise = 1_u32;
        let mut pixels = vec![0; 1280 * 720];
        pixels.fill_with(|| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (noise >> 24) as u8
        });
        assert!(reader.read(&pixels).is_empty());
    }
}
