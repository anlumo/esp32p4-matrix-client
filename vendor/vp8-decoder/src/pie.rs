//! The hot loops on the vector unit of the ESP32-P4 (`pie.S`). Not part of the published
//! crate. The results are the same bit for bit; what does not fit the unit (positions
//! that are not aligned, the simple loop filter, bilinear prediction) is left to the
//! portable code: then these functions return `false` and change nothing.

use core::mem::MaybeUninit;

use crate::loop_filter::Limits;
use crate::predict::SIXTAP_FILTERS;

unsafe extern "C" {
    fn vp8_pie_start();
    fn vp8_pie_copy16(to: *mut u8, to_stride: usize, from: *const u8, stride: usize, rows: usize);
    fn vp8_pie_copy8(to: *mut u8, to_stride: usize, from: *const u8, stride: usize, rows: usize);
    fn vp8_pie_copy4(to: *mut u8, to_stride: usize, from: *const u8, stride: usize, rows: usize);
    fn vp8_pie_load(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_horizontal16(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_horizontal8(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_vertical16(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_vertical8(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_vertical4(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_store16(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_store8(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_store4(to: *mut u8, from: *const u8, stride: usize, rows: usize, f: &Filter);
    fn vp8_pie_subblock_edge(q0: *mut u8, step: usize, limits: &EdgeLimits);
    fn vp8_pie_macroblock_edge(q0: *mut u8, step: usize, limits: &EdgeLimits);
    fn vp8_pie_columns_in(first: *const u8, second: *const u8, stride: usize, to: *mut u8);
    fn vp8_pie_columns_out(first: *mut u8, second: *mut u8, stride: usize, from: *const u8);
    fn vp8_pie_transpose16(from: *const u8, stride: usize, to: *mut u8, to_stride: usize);
    fn vp8_pie_pairs_in(
        first: *const u8,
        second: *const u8,
        stride: usize,
        to: *mut u8,
        rows: usize,
    );
    fn vp8_pie_pairs_out(
        first: *mut u8,
        second: *mut u8,
        stride: usize,
        from: *const u8,
        rows: usize,
    );
    fn vp8_pie_add_dc(to: *mut u8, stride: usize, dc: i32);
    fn vp8_pie_pack(y: *const u8, uv: *const u8, to: *mut u8, blocks: usize);
}

/// Before the first of the others in a task: rounding down, and addresses are aligned.
pub(crate) fn start() {
    // SAFETY: it only sets the mode of the unit, which belongs to this task.
    unsafe { vp8_pie_start() }
}

#[repr(C, align(16))]
struct Filter {
    taps: [i8; 16],
    rounding: [i8; 16],
    sign: [u8; 16],
}

/// The first one is never used as a filter: 128 does not fit.
static FILTERS: [Filter; 8] = {
    const EMPTY: Filter = Filter {
        taps: [0; 16],
        rounding: [64; 16],
        sign: [0x80; 16],
    };
    let mut filters = [EMPTY; 8];
    let mut i = 1;
    while i < 8 {
        let mut k = 0;
        while k < 6 {
            filters[i].taps[k] = SIXTAP_FILTERS[i][k] as i8;
            k += 1;
        }
        i += 1;
    }
    filters
};

/// Rows of 16 bytes on the stack.
#[repr(C, align(16))]
struct Rows<const N: usize>(MaybeUninit<[[u8; 16]; N]>);

impl<const N: usize> Rows<N> {
    fn new() -> Self {
        Self(MaybeUninit::uninit())
    }

    fn row(&mut self, i: usize) -> *mut u8 {
        debug_assert!(i < N);
        // SAFETY: inside of the array.
        unsafe { self.0.as_mut_ptr().cast::<[u8; 16]>().add(i).cast() }
    }
}

fn aligned(p: *const u8, stride: usize, to: usize) -> bool {
    (p as usize | stride).is_multiple_of(to)
}

/// As `predict::filter_block` with the six-tap filters. The kernels read whole vectors, up
/// to 46 bytes after the first pixel of a row.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(crate) fn predict<const N: usize>(
    dst: &mut [u8],
    dst_pos: usize,
    dst_stride: usize,
    src: &[u8],
    stride: usize,
    origin: usize,
    rows: usize,
    fx: usize,
    fy: usize,
) -> bool {
    let (above, below) = if fy == 0 { (0, 0) } else { (2, 3) };
    let before = above * stride + if fx == 0 { 0 } else { 2 };
    let inside = rows > 0
        && rows <= 16
        && dst_pos + (rows - 1) * dst_stride + N <= dst.len()
        && origin >= before
        && origin + (rows - 1 + below) * stride + 46 <= src.len();
    if !inside || !aligned(dst[dst_pos..].as_ptr(), dst_stride, N) {
        return false;
    }
    let mut between = Rows::<21>::new();
    // SAFETY: the ranges were checked above, and `between` has room for all rows.
    unsafe {
        let to = dst.as_mut_ptr().add(dst_pos);
        let from = src.as_ptr().add(origin - before);
        if fx == 0 && fy == 0 {
            match N {
                16 => vp8_pie_copy16(to, dst_stride, from, stride, rows),
                8 => vp8_pie_copy8(to, dst_stride, from, stride, rows),
                _ => vp8_pie_copy4(to, dst_stride, from, stride, rows),
            }
            return true;
        }
        let (fx_filter, fy_filter) = (&FILTERS[fx & 7], &FILTERS[fy & 7]);
        let (tmp, all) = (between.row(0), rows + above + below);
        match (fx, N) {
            (0, _) => vp8_pie_load(tmp, from, stride, all, fx_filter),
            (_, 16) => vp8_pie_horizontal16(tmp, from, stride, all, fx_filter),
            _ => vp8_pie_horizontal8(tmp, from, stride, all, fx_filter),
        }
        match (fy, N) {
            (0, 16) => vp8_pie_store16(to, tmp, dst_stride, rows, fy_filter),
            (0, 8) => vp8_pie_store8(to, tmp, dst_stride, rows, fy_filter),
            (0, _) => vp8_pie_store4(to, tmp, dst_stride, rows, fy_filter),
            (_, 16) => vp8_pie_vertical16(to, tmp, dst_stride, rows, fy_filter),
            (_, 8) => vp8_pie_vertical8(to, tmp, dst_stride, rows, fy_filter),
            _ => vp8_pie_vertical4(to, tmp, dst_stride, rows, fy_filter),
        }
    }
    true
}

/// Limits and constants, in the order in which `pie.S` reads them.
#[repr(C, align(16))]
struct EdgeLimits([u8; 32]);

impl EdgeLimits {
    fn new(l: Limits) -> Self {
        let mut all = [0; 32];
        all[..7].copy_from_slice(&[1, l.edge, l.interior, l.hev, 0x80, 3, 63]);
        all[16..19].copy_from_slice(&[27, 18, 9]);
        Self(all)
    }
}

/// Where a macroblock lies in the picture.
pub(crate) struct Place {
    pub row: usize,
    pub col: usize,
    /// Of its first pixel in Y, and in U and V.
    pub y: usize,
    pub uv: usize,
}

/// As `loop_filter::filter_mb` with the normal filter: the left edge, the vertical edges
/// inside, the top edge, the horizontal edges inside. `inner`: with those inside.
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_mb(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    stride: usize,
    uv_stride: usize,
    at: &Place,
    (outside, inside): (Limits, Limits),
    inner: bool,
) -> bool {
    let (left, top) = (at.col > 0, at.row > 0);
    // Four rows above and four pixels to the left are read too.
    let fits = |plane: &[u8], pos: usize, stride: usize, size: usize| {
        stride >= size
            && pos >= if top { 4 * stride } else { 0 } + if left { 4 } else { 0 }
            && pos + (size - 1) * stride + size <= plane.len()
            && aligned(plane[pos..].as_ptr(), stride, size)
    };
    if !fits(y, at.y, stride, 16) || !fits(u, at.uv, uv_stride, 8) || !fits(v, at.uv, uv_stride, 8)
    {
        return false;
    }
    let (outside, inside) = (EdgeLimits::new(outside), EdgeLimits::new(inside));
    // SAFETY: all of the macroblock is in the planes, and with `left` and `top` what is
    // next to it. The buffers have a row for each column that is put into them.
    unsafe {
        let y = y.as_mut_ptr().add(at.y);
        if left || inner {
            // Columns -4 to 15 as rows, so that a vertical edge is like a horizontal one.
            let mut turned = Rows::<20>::new();
            let second = y.add(8 * stride);
            if left {
                vp8_pie_columns_in(y.sub(4), second.sub(4), stride, turned.row(0));
            }
            if inner {
                vp8_pie_transpose16(y, stride, turned.row(4), 16);
            } else {
                vp8_pie_columns_in(y, second, stride, turned.row(4));
            }
            if left {
                vp8_pie_macroblock_edge(turned.row(4), 16, &outside);
            }
            if inner {
                for edge in [8, 12, 16] {
                    vp8_pie_subblock_edge(turned.row(edge), 16, &inside);
                }
                vp8_pie_transpose16(turned.row(4), 16, y, stride);
            } else {
                vp8_pie_columns_out(y, second, stride, turned.row(4));
            }
            if left {
                vp8_pie_columns_out(y.sub(4), second.sub(4), stride, turned.row(0));
            }
        }
        if top {
            vp8_pie_macroblock_edge(y, stride, &outside);
        }
        if inner {
            for row in [4, 8, 12] {
                vp8_pie_subblock_edge(y.add(row * stride), stride, &inside);
            }
        }

        // U and V side by side.
        let (u, v) = (u.as_mut_ptr().add(at.uv), v.as_mut_ptr().add(at.uv));
        let mut both = Rows::<12>::new();
        if left || inner {
            let first = if left { 0 } else { 1 };
            let last = if inner { 3 } else { 2 };
            for i in first..last {
                let (u, v) = (u.add(4 * i).sub(4), v.add(4 * i).sub(4));
                vp8_pie_columns_in(u, v, uv_stride, both.row(4 * i));
            }
            if left {
                vp8_pie_macroblock_edge(both.row(4), 16, &outside);
            }
            if inner {
                vp8_pie_subblock_edge(both.row(8), 16, &inside);
            }
            for i in first..last {
                let (u, v) = (u.add(4 * i).sub(4), v.add(4 * i).sub(4));
                vp8_pie_columns_out(u, v, uv_stride, both.row(4 * i));
            }
        }
        if top || inner {
            let above = if top { 4 } else { 0 };
            let rows = above + if inner { 8 } else { 4 };
            let (u, v) = (u.sub(above * uv_stride), v.sub(above * uv_stride));
            let first = both.row(4 - above);
            vp8_pie_pairs_in(u, v, uv_stride, first, rows);
            if top {
                vp8_pie_macroblock_edge(both.row(4), 16, &outside);
            }
            if inner {
                vp8_pie_subblock_edge(both.row(8), 16, &inside);
            }
            vp8_pie_pairs_out(u, v, uv_stride, first, rows);
        }
    }
    true
}

/// Adds `value` to 4 x 4 pixels.
pub(crate) fn add_dc(value: i32, dst: &mut [u8], pos: usize, stride: usize) -> bool {
    if pos + 3 * stride + 4 > dst.len() || !aligned(dst[pos..].as_ptr(), stride, 4) {
        return false;
    }
    // SAFETY: checked above.
    unsafe { vp8_pie_add_dc(dst.as_mut_ptr().add(pos), stride, value.clamp(-255, 255)) };
    true
}

/// As `frame::pack_row`.
pub(crate) fn pack_row(y: &[u8], uv: &[u8], to: &mut [u8]) -> bool {
    let blocks = y.len() / 32;
    let fits = y.len().is_multiple_of(32) && uv.len() >= y.len() / 2 && to.len() >= 48 * blocks;
    if !fits || blocks == 0 || ![y.as_ptr(), uv.as_ptr(), to.as_ptr()].iter().all(|p| aligned(*p, 0, 16)) {
        return false;
    }
    // SAFETY: checked above.
    unsafe { vp8_pie_pack(y.as_ptr(), uv.as_ptr(), to.as_mut_ptr(), blocks) };
    true
}
