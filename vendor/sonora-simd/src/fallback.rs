//! Scalar fallback implementations of SIMD operations.
//!
//! Changed for the ESP32-P4: four elements at a time, so that the processor does not wait
//! for each result, without a check of the length for each element, and with multiply and
//! add in one instruction. `tests` compares them with the plain loops.

const N: usize = 4;

/// All slices as long as the first one, in pieces of four, and what is left.
macro_rules! pieces {
    ($x:expr, $length:expr) => {
        $x[..$length].as_chunks::<N>()
    };
}
macro_rules! pieces_mut {
    ($x:expr, $length:expr) => {
        $x[..$length].as_chunks_mut::<N>()
    };
}

pub(crate) fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    let length = a.len().min(b.len());
    let ((a, a_rest), (b, b_rest)) = (pieces!(a, length), pieces!(b, length));
    let mut sums = [0.0f32; N];
    for (a, b) in a.iter().zip(b) {
        for i in 0..N {
            sums[i] = a[i].mul_add(b[i], sums[i]);
        }
    }
    let rest: f32 = a_rest.iter().zip(b_rest).map(|(x, y)| x * y).sum();
    (sums[0] + sums[1]) + (sums[2] + sums[3]) + rest
}

pub(crate) fn dual_dot_product(input: &[f32], k1: &[f32], k2: &[f32]) -> (f32, f32) {
    (dot_product(input, k1), dot_product(input, k2))
}

/// Sinc resampler convolution: dual dot product with interpolation in f64.
///
/// Matches C++ `Convolve_C` which interpolates in `double` precision.
pub(crate) fn convolve_sinc(
    input: &[f32],
    k1: &[f32],
    k2: &[f32],
    kernel_interpolation_factor: f64,
) -> f32 {
    let (sum1, sum2) = dual_dot_product(input, k1, k2);
    // Interpolate in f64 matching C++ Convolve_C:
    //   static_cast<float>((1.0 - kernel_interpolation_factor) * sum1 +
    //                       kernel_interpolation_factor * sum2);
    ((1.0 - kernel_interpolation_factor) * sum1 as f64 + kernel_interpolation_factor * sum2 as f64)
        as f32
}

/// `z[i] = f(z[i], a[i], b[i])`
#[inline(always)]
fn combine(z: &mut [f32], a: &[f32], b: &[f32], f: impl Fn(f32, f32, f32) -> f32) {
    let length = z.len();
    let ((a, a_rest), (b, b_rest)) = (pieces!(a, length), pieces!(b, length));
    let (z, z_rest) = pieces_mut!(z, length);
    for ((z, a), b) in z.iter_mut().zip(a).zip(b) {
        *z = std::array::from_fn(|i| f(z[i], a[i], b[i]));
    }
    for ((z, a), b) in z_rest.iter_mut().zip(a_rest).zip(b_rest) {
        *z = f(*z, *a, *b);
    }
}

pub(crate) fn multiply_accumulate(acc: &mut [f32], a: &[f32], b: &[f32]) {
    combine(acc, a, b, |z, a, b| a.mul_add(b, z));
}

pub(crate) fn sum(x: &[f32]) -> f32 {
    x.iter().sum()
}

pub(crate) fn elementwise_sqrt(x: &mut [f32]) {
    for v in x.iter_mut() {
        *v = v.sqrt();
    }
}

pub(crate) fn elementwise_multiply(x: &[f32], y: &[f32], z: &mut [f32]) {
    combine(z, x, y, |_, x, y| x * y);
}

pub(crate) fn elementwise_accumulate(x: &[f32], z: &mut [f32]) {
    combine(z, x, x, |z, x, _| z + x);
}

pub(crate) fn power_spectrum(re: &[f32], im: &[f32], out: &mut [f32]) {
    combine(out, re, im, |_, re, im| re.mul_add(re, im * im));
}

pub(crate) fn elementwise_min(a: &[f32], b: &[f32], out: &mut [f32]) {
    combine(out, a, b, |_, a, b| a.min(b));
}

pub(crate) fn elementwise_max(a: &[f32], b: &[f32], out: &mut [f32]) {
    combine(out, a, b, |_, a, b| a.max(b));
}

/// Adds the product of `x`, or its conjugate, and `h`.
#[inline(always)]
fn complex<const CONJUGATE: bool>(
    x_re: &[f32],
    x_im: &[f32],
    h_re: &[f32],
    h_im: &[f32],
    acc_re: &mut [f32],
    acc_im: &mut [f32],
) {
    let length = acc_re.len();
    let step = |x: (f32, f32), h: (f32, f32), acc: (f32, f32)| {
        let x_im = if CONJUGATE { x.1 } else { -x.1 };
        let re = x_im.mul_add(h.1, x.0.mul_add(h.0, acc.0));
        let im = (-x_im).mul_add(h.0, x.0.mul_add(h.1, acc.1));
        (re, im)
    };
    let (x_re, x_re_rest) = pieces!(x_re, length);
    let (x_im, x_im_rest) = pieces!(x_im, length);
    let (h_re, h_re_rest) = pieces!(h_re, length);
    let (h_im, h_im_rest) = pieces!(h_im, length);
    let (acc_re, acc_re_rest) = pieces_mut!(acc_re, length);
    let (acc_im, acc_im_rest) = pieces_mut!(acc_im, length);
    let x = x_re.iter().zip(x_im);
    let h = h_re.iter().zip(h_im);
    let acc = acc_re.iter_mut().zip(acc_im);
    for ((x, h), acc) in x.zip(h).zip(acc) {
        let new: [(f32, f32); N] = std::array::from_fn(|i| {
            step((x.0[i], x.1[i]), (h.0[i], h.1[i]), (acc.0[i], acc.1[i]))
        });
        *acc.0 = new.map(|(re, _)| re);
        *acc.1 = new.map(|(_, im)| im);
    }
    let x = x_re_rest.iter().zip(x_im_rest);
    let h = h_re_rest.iter().zip(h_im_rest);
    let acc = acc_re_rest.iter_mut().zip(acc_im_rest);
    for ((x, h), acc) in x.zip(h).zip(acc) {
        (*acc.0, *acc.1) = step((*x.0, *x.1), (*h.0, *h.1), (*acc.0, *acc.1));
    }
}

pub(crate) fn complex_multiply_accumulate(
    x_re: &[f32],
    x_im: &[f32],
    h_re: &[f32],
    h_im: &[f32],
    acc_re: &mut [f32],
    acc_im: &mut [f32],
) {
    // Note: AEC3 uses conjugate multiply convention (+ for real, - for imag):
    //   real = x_re*h_re + x_im*h_im
    //   imag = x_re*h_im - x_im*h_re
    complex::<true>(x_re, x_im, h_re, h_im, acc_re, acc_im);
}

pub(crate) fn complex_multiply_accumulate_standard(
    x_re: &[f32],
    x_im: &[f32],
    h_re: &[f32],
    h_im: &[f32],
    acc_re: &mut [f32],
    acc_im: &mut [f32],
) {
    // Standard complex multiply: (x_re + j*x_im) * (h_re + j*h_im)
    //   real = x_re*h_re - x_im*h_im
    //   imag = x_re*h_im + x_im*h_re
    complex::<false>(x_re, x_im, h_re, h_im, acc_re, acc_im);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dot_product_empty() {
        assert_eq!(dot_product(&[], &[]), 0.0);
    }

    #[test]
    fn test_dot_product_single() {
        assert_eq!(dot_product(&[3.0], &[4.0]), 12.0);
    }

    #[test]
    fn test_sum_empty() {
        assert_eq!(sum(&[]), 0.0);
    }

    fn some(length: usize, seed: u32) -> Vec<f32> {
        (0..length as u32)
            .map(|i| ((i * 7919 + seed * 104_729) % 2003) as f32 / 1000.0 - 1.0)
            .collect()
    }

    fn close(a: &[f32], b: &[f32]) {
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(b) {
            assert!((a - b).abs() < 1e-5, "{a} {b}");
        }
    }

    /// The loops of the original.
    #[test]
    fn the_same_as_one_by_one() {
        for length in [0, 1, 3, 4, 5, 64, 65, 67, 128] {
            let [a, b, c, d, e, f] = [1, 2, 3, 4, 5, 6].map(|seed| some(length, seed));
            let all = 0..length;

            for conjugate in [true, false] {
                let sign = if conjugate { 1.0 } else { -1.0 };
                let (mut re, mut im) = (e.clone(), f.clone());
                let function = if conjugate {
                    complex_multiply_accumulate
                } else {
                    complex_multiply_accumulate_standard
                };
                function(&a, &b, &c, &d, &mut re, &mut im);
                let right = |i| e[i] + (a[i] * c[i] + sign * b[i] * d[i]);
                close(&re, &all.clone().map(right).collect::<Vec<_>>());
                let right = |i| f[i] + (a[i] * d[i] - sign * b[i] * c[i]);
                close(&im, &all.clone().map(right).collect::<Vec<_>>());
            }

            let check = |f: &dyn Fn(&mut [f32]), right: &dyn Fn(usize) -> f32| {
                let mut z = e.clone();
                f(&mut z);
                close(&z, &all.clone().map(right).collect::<Vec<_>>());
            };
            check(&|z| multiply_accumulate(z, &a, &b), &|i| e[i] + a[i] * b[i]);
            check(&|z| elementwise_multiply(&a, &b, z), &|i| a[i] * b[i]);
            check(&|z| elementwise_accumulate(&a, z), &|i| e[i] + a[i]);
            check(&|z| power_spectrum(&a, &b, z), &|i| a[i] * a[i] + b[i] * b[i]);
            check(&|z| elementwise_min(&a, &b, z), &|i| a[i].min(b[i]));
            check(&|z| elementwise_max(&a, &b, z), &|i| a[i].max(b[i]));
            let right: f32 = all.clone().map(|i| a[i] * b[i]).sum();
            close(&[dot_product(&a, &b)], &[right]);
        }
    }
}
