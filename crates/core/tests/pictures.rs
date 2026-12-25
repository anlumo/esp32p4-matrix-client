//! Our pictures against those of ImageMagick, and damaged files. Needs `magick`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use p4m_core::picture::{decode, Error, JpegUnit, Pixels};

const BIG: (u32, u32) = (5000, 5000);

fn magick(arguments: &[&str]) -> Vec<u8> {
    let run = Command::new("magick").args(arguments).output();
    let run = run.expect("ImageMagick is installed");
    let errors = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{arguments:?}: {errors}");
    run.stdout
}

/// A picture with areas, edges, text-like details and noise.
fn make(name: &str, size: &str, options: &[&str]) -> (PathBuf, Vec<u8>) {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let mut arguments = vec!["-seed", "1", "-size", size, "plasma:tomato-steelblue"];
    arguments.extend(["-fill", "white", "-draw", "circle 30,30 30,55"]);
    arguments.extend(["-fill", "black", "-draw", "line 0,0 60,50"]);
    arguments.extend(options);
    arguments.push(path.to_str().unwrap());
    magick(&arguments);
    let data = std::fs::read(&path).unwrap();
    (path, data)
}

/// Average and largest difference per colour, in steps of 255.
fn difference(ours: &Pixels, theirs: &[u8]) -> (f32, i32) {
    let size = (ours.width * ours.height) as usize;
    assert_eq!(theirs.len(), 3 * size, "{ours:?}");
    let (mut sum, mut most) = (0, 0);
    for (pixel, rgb) in ours.rgb565.iter().zip(theirs.chunks(3)) {
        let found = [
            i32::from(pixel >> 11) * 255 / 31,
            i32::from(pixel >> 5 & 63) * 255 / 63,
            i32::from(pixel & 31) * 255 / 31,
        ];
        for (a, b) in found.iter().zip(rgb) {
            let d = (a - i32::from(*b)).abs();
            sum += d;
            most = most.max(d);
        }
    }
    (sum as f32 / theirs.len() as f32, most)
}

/// With the same size as in the file, or made smaller by both.
fn compare(name: &str, size: &str, options: &[&str], max: (u32, u32)) {
    let (path, data) = make(name, size, options);
    let ours = decode(&data, max, None).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let to = format!("{}x{}!", ours.width, ours.height);
    let file = path.to_str().unwrap();
    let mut arguments = vec![file, "-auto-orient", "-background", "white", "-flatten"];
    arguments.extend(["-filter", "box", "-resize", &to, "-depth", "8", "rgb:-"]);
    let (average, most) = difference(&ours, &magick(&arguments));
    println!("{name}: {ours:?}, average {average:.2}, most {most}");
    // The colours of the screen alone make 2 on average.
    assert!(average < 5.0, "{name}: {average}");
}

#[test]
fn jpegs_look_like_those_of_others() {
    let sampling = ["4:4:4", "4:2:2", "4:2:0", "4:1:1", "4:4:0"];
    for (i, sampling) in sampling.iter().enumerate() {
        for (j, more) in [
            &[][..],
            &["-interlace", "JPEG"],
            &["-define", "jpeg:restart-interval=3"],
        ]
        .iter()
        .enumerate()
        {
            let mut options = vec!["-quality", "92", "-sampling-factor", sampling];
            options.extend(*more);
            compare(&format!("jpeg-{i}{j}.jpg"), "203x157", &options, BIG);
        }
    }
    compare("gray.jpg", "203x157", &["-colorspace", "Gray"], BIG);
    let gray = ["-colorspace", "Gray", "-interlace", "JPEG"];
    compare("gray-progressive.jpg", "203x157", &gray, BIG);
    compare("tiny.jpg", "65x61", &["-crop", "1x1+5+5"], BIG);
}

#[test]
fn large_ones_become_smaller() {
    for (max, name) in [(400, "a"), (700, "b"), (199, "c"), (1200, "d")] {
        for progressive in ["None", "JPEG"] {
            let options = ["-quality", "90", "-interlace", progressive];
            let name = format!("large-{name}-{progressive}.jpg");
            compare(&name, "1601x1203", &options, (max, max));
        }
        compare(&format!("large-{name}.png"), "1601x1203", &[], (max, max));
    }
}

#[test]
fn pngs_of_all_kinds() {
    let kinds: [(&str, &[&str]); 8] = [
        ("rgb", &["-define", "png:color-type=2"]),
        ("rgb16", &["-define", "png:color-type=2", "-depth", "16"]),
        ("palette", &["-colors", "17", "-define", "png:color-type=3"]),
        ("gray", &["-define", "png:color-type=0"]),
        ("gray1", &["-monochrome", "-define", "png:color-type=0"]),
        ("alpha", &["-alpha", "set", "-channel", "A", "-fx", "i/w"]),
        (
            "gray-alpha",
            &["-alpha", "set", "-define", "png:color-type=4"],
        ),
        ("interlaced", &["-interlace", "PNG"]),
    ];
    for (name, options) in kinds {
        compare(&format!("{name}.png"), "203x157", options, BIG);
    }
}

#[test]
fn webps() {
    compare("lossy.webp", "203x157", &["-quality", "90"], BIG);
    compare(
        "lossy-small.webp",
        "803x657",
        &["-quality", "90"],
        (300, 300),
    );
    let lossless = ["-define", "webp:lossless=true"];
    compare("lossless.webp", "203x157", &lossless, BIG);
    let alpha = ["-alpha", "set", "-channel", "A", "-fx", "i/w"];
    compare("alpha.webp", "203x157", &alpha, BIG);
    let (_, data) = make("large.webp", "1600x1200", &[]);
    assert_eq!(decode(&data, (100, 100), None), Err(Error::TooLarge));
}

#[test]
fn photos_are_shown_upright() {
    let (_, plain) = make("upright.jpg", "120x80", &[]);
    for orientation in 1..=8 {
        // An EXIF part with only this one value.
        let mut exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0, 0]);
        let mut data = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, exif.len() as u8 + 2];
        data.extend(exif);
        data.extend(&plain[2..]);
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("turned.jpg");
        std::fs::write(&path, &data).unwrap();
        let ours = decode(&data, BIG, None).unwrap();
        let file = path.to_str().unwrap();
        let theirs = magick(&[file, "-auto-orient", "-depth", "8", "rgb:-"]);
        let turned = orientation > 4;
        assert_eq!(ours.width, if turned { 80 } else { 120 }, "{orientation}");
        let (average, _) = difference(&ours, &theirs);
        assert!(average < 5.0, "{orientation}: {average}");
        // Swapped limits for those that lie on their side.
        let small = decode(&data, (60, 60), None).unwrap();
        assert_eq!(small.width.max(small.height), 60);
    }
}

/// Decodes with ImageMagick, as the chip would: whole blocks, everything at once.
struct Unit;

impl JpegUnit for Unit {
    fn decode(
        &self,
        jpeg: &[u8],
        width: usize,
        height: usize,
        take: &mut dyn FnMut(&[u8]),
    ) -> bool {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("unit.jpg");
        std::fs::write(&path, jpeg).unwrap();
        let size = format!("{width}x{height}");
        let file = path.to_str().unwrap();
        let fill = [
            "-background",
            "red",
            "-extent",
            &size,
            "-depth",
            "8",
            "rgb:-",
        ];
        take(&magick(&[&[file], &fill[..]].concat()));
        true
    }
}

#[test]
fn hardware_gives_the_same_picture() {
    for max in [BIG, (100, 100)] {
        let (_, data) = make("for-unit.jpg", "203x157", &["-sampling-factor", "4:2:0"]);
        let with = decode(&data, max, Some(&Unit)).unwrap();
        let without = decode(&data, max, None).unwrap();
        assert_eq!((with.width, with.height), (without.width, without.height));
        let rgb: Vec<u8> = with
            .rgb565
            .iter()
            .flat_map(|p| {
                [p >> 11 << 3, p >> 5 & 63, p & 31]
                    .iter()
                    .zip([1, 255, 255])
                    .zip([1, 63, 31])
                    .map(|((c, times), by)| (u32::from(*c) * times / by) as u8)
                    .collect::<Vec<_>>()
            })
            .collect();
        let (average, _) = difference(&without, &rgb);
        assert!(average < 6.0, "{average}");
    }
}

/// A file that claims to be huge costs neither time nor memory.
#[test]
fn claims_are_not_believed() {
    let (_, mut data) = make("claims.jpg", "64x64", &[]);
    let at = data.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    data[at + 5..at + 9].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    assert_eq!(decode(&data, (100, 100), None), Err(Error::TooLarge));
    let (_, mut data) = make("claims.png", "64x64", &[]);
    data[16..24].copy_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0]);
    let crc = crc32fast::hash(&data[12..29]).to_be_bytes();
    data[29..33].copy_from_slice(&crc);
    assert_eq!(decode(&data, (100, 100), None), Err(Error::TooLarge));
    // Progressive with 6 megapixels: 36 MB of coefficients.
    let options = ["-interlace", "JPEG", "-quality", "50"];
    let (_, data) = make("progressive.jpg", "3000x2000", &options);
    assert_eq!(decode(&data, (100, 100), None), Err(Error::TooLarge));
}

/// Whatever is in a file: no panic, and an end in time. On the board a panic is a
/// restart.
#[test]
fn damaged_files_do_no_harm() {
    let kinds: [(&str, &[&str]); 7] = [
        ("damaged.jpg", &["-quality", "80"]),
        ("damaged-p.jpg", &["-interlace", "JPEG"]),
        ("damaged-r.jpg", &["-define", "jpeg:restart-interval=2"]),
        ("damaged.png", &[]),
        ("damaged-i.png", &["-interlace", "PNG", "-colors", "9"]),
        ("damaged.webp", &["-quality", "80"]),
        ("damaged-l.webp", &["-define", "webp:lossless=true"]),
    ];
    let mut random = 1_u32;
    let mut next = move |below: usize| {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random as usize % below
    };
    let (mut good, mut slowest) = (0, 0.0_f32);
    for (name, options) in kinds {
        let (_, data) = make(name, "90x70", options);
        for round in 0..3000 {
            let mut data = data.clone();
            for _ in 0..1 + next(4) {
                // Half of them in the headers.
                let area = if next(2) == 0 {
                    data.len()
                } else {
                    700.min(data.len())
                };
                let at = next(area);
                data[at] = [next(256) as u8, 0, 0xFF, data[at] ^ 1 << next(8)][next(4)];
            }
            if round % 5 == 0 {
                data.truncate(next(data.len()));
            }
            let start = Instant::now();
            let result = decode(&data, (60 + next(60) as u32, 60), None);
            good += usize::from(result.is_ok());
            slowest = slowest.max(start.elapsed().as_secs_f32());
        }
    }
    println!("{good} of 21000 gave a picture, the slowest took {slowest:.2} s");
    assert!(good > 1000);
}

/// How long photos take: cargo test -p p4m-core --release --test pictures -- --ignored --nocapture
#[test]
#[ignore = "a measurement"]
fn time() {
    for (name, size, options) in [
        ("photo-12.jpg", "4032x3024", &["-quality", "90"][..]),
        ("photo-2.jpg", "1600x1200", &["-interlace", "JPEG"]),
        ("thumbnail.jpg", "800x600", &["-quality", "80"]),
        ("screen.png", "1170x2532", &[]),
        ("post.webp", "1080x1350", &["-quality", "80"]),
    ] {
        let (_, data) = make(name, size, options);
        for max in [(400, 300), (1200, 720)] {
            let start = Instant::now();
            let pixels = decode(&data, max, None).unwrap();
            let time = start.elapsed().as_secs_f32() * 1000.0;
            println!(
                "{name} {} KB to {pixels:?}: {time:.1} ms",
                data.len() / 1024
            );
        }
    }
}
