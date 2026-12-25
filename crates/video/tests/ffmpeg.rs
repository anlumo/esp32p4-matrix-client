//! Our pictures against those of ffmpeg, byte by byte. Needs ffmpeg with libvpx.

use std::path::{Path, PathBuf};
use std::process::Command;

use p4m_video::ivf::IvfReader;
use p4m_video::{Decoder, KeyFrameWanted};

fn ffmpeg(arguments: &[&str]) -> Vec<u8> {
    let run = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(arguments)
        .output()
        .expect("ffmpeg is installed");
    let errors = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{errors}");
    run.stdout
}

/// Encoded as in a call: in real time, one key frame at the start.
fn encode(name: &str, source: &str, kbits: u32, more: &[&str]) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.ivf"));
    let rate = format!("{kbits}k");
    let mut arguments = vec![
        "-f", "lavfi", "-i", source, "-t", "5", "-pix_fmt", "yuv420p",
    ];
    arguments.extend(["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8"]);
    arguments.extend(["-b:v", &rate, "-maxrate", &rate, "-bufsize", &rate]);
    arguments.extend(["-lag-in-frames", "0", "-auto-alt-ref", "0"]);
    arguments.extend(["-g", "9999", "-keyint_min", "9999"]);
    arguments.extend(more);
    arguments.push(path.to_str().unwrap());
    ffmpeg(&arguments);
    path
}

/// Returns the number of pictures.
fn compare(path: &Path) -> usize {
    let stream = std::fs::read(path).unwrap();
    let raw = ["-pix_fmt", "yuv420p", "-fps_mode", "passthrough"];
    let mut arguments = vec!["-c:v", "vp8", "-i", path.to_str().unwrap()];
    arguments.extend(raw);
    arguments.extend(["-f", "rawvideo", "-"]);
    let want = ffmpeg(&arguments);
    let (mut decoder, mut at, mut count) = (Decoder::default(), 0, 0);
    for frame in IvfReader::new(&stream).expect("an IVF file") {
        let frame = frame.expect("a whole frame");
        let Some(picture) = decoder.decode(frame.data, false).unwrap() else {
            continue;
        };
        let ours = picture.to_i420();
        assert!(
            want.get(at..at + ours.len()) == Some(&ours),
            "{path:?}: picture {count} is different"
        );
        at += ours.len();
        count += 1;
    }
    assert_eq!(at, want.len(), "{path:?}: not all pictures");
    count
}

#[test]
fn same_pictures_as_ffmpeg() {
    let sources = ["testsrc2", "mandelbrot"];
    // Bit rates of LiveKit's layers; the second is for a loop filter with much to do.
    let sizes = [("320x180", [160, 60]), ("640x360", [450, 150])];
    for source in sources {
        for (size, rates) in sizes {
            for kbits in rates {
                let input = format!("{source}=size={size}:rate=20");
                let path = encode(&format!("{source}-{size}-{kbits}"), &input, kbits, &[]);
                assert_eq!(compare(&path), 100, "{input}");
            }
        }
    }
}

/// Things that browsers do not use, or only in between.
#[test]
fn unusual_streams() {
    // Neither side is a multiple of 16.
    let odd = encode("odd", "testsrc2=size=334x214:rate=20", 200, &[]);
    assert_eq!(compare(&odd), 100);
    // Hidden pictures, several partitions, other references, other filters.
    let more = ["-auto-alt-ref", "1", "-lag-in-frames", "10", "-slices", "4"];
    let hidden = encode("hidden", "mandelbrot=size=320x180:rate=20", 200, &more);
    assert_eq!(compare(&hidden), 100);
    for profile in ["1", "2", "3"] {
        let more = ["-profile:v", profile, "-error-resilient", "1"];
        let path = encode(
            &format!("profile{profile}"),
            "testsrc2=size=320x180:rate=20",
            160,
            &more,
        );
        assert_eq!(compare(&path), 100, "profile {profile}");
    }
}

/// `P4M_VP8=<file.ivf> cargo test -p p4m-video -- --ignored`, for example with what
/// testserver/test_media.py got from Element Web (target/shots/media).
#[test]
#[ignore = "needs a stream"]
fn a_stream_from_a_file() {
    for path in std::env::var("P4M_VP8").expect("P4M_VP8").split(',') {
        println!("{path}: {} pictures are the same", compare(Path::new(path)));
    }
}

#[test]
fn a_gap_needs_a_key_frame() {
    let path = encode(
        "gap",
        "testsrc2=size=320x180:rate=20",
        160,
        &["-g", "20", "-keyint_min", "20"],
    );
    let stream = std::fs::read(path).unwrap();
    let frames: Vec<_> = IvfReader::new(&stream)
        .unwrap()
        .map(|f| f.unwrap().data)
        .collect();
    let key = |i: usize| frames[i][0] & 1 == 0;
    assert!(key(0) && key(20) && !key(11));

    let (mut whole, mut lossy) = (Decoder::default(), Decoder::default());
    for (i, frame) in frames.iter().enumerate() {
        let want = whole.decode(frame, false).unwrap().unwrap().to_i420();
        // 10 gets lost, and 30 arrives broken.
        if i == 10 {
            continue;
        }
        let frame = if i == 30 { &frame[..2] } else { *frame };
        let got = lossy.decode(frame, i == 11).map(|p| p.unwrap().to_i420());
        if (11..20).contains(&i) || (30..40).contains(&i) {
            assert!(got == Err(KeyFrameWanted), "picture {i}");
        } else {
            assert!(got == Ok(want), "picture {i}");
        }
    }
    assert_eq!(lossy.skipped, 19);
    // A gap before a key frame does not matter.
    assert!(lossy.decode(frames[20], true).is_ok());
}

#[test]
fn garbage_is_refused() {
    let mut decoder = Decoder::default();
    assert_eq!(decoder.decode(&[], false).err(), Some(KeyFrameWanted));
    // A key frame of 16383x16383.
    let large = [0x10, 0, 0, 0x9d, 0x01, 0x2a, 0xff, 0x3f, 0xff, 0x3f, 0, 0];
    assert_eq!(decoder.decode(&large, false).err(), Some(KeyFrameWanted));
}

#[test]
fn packed_for_the_hardware() {
    let path = encode("packed", "testsrc2=size=334x214:rate=20", 200, &[]);
    let stream = std::fs::read(path).unwrap();
    let mut decoder = Decoder::default();
    let frame = IvfReader::new(&stream).unwrap().next().unwrap().unwrap();
    let picture = decoder.decode(frame.data, false).unwrap().unwrap();
    let row = 334 * 3 / 2;
    let mut packed = vec![0; row * 214];
    picture.write_packed(&mut packed);
    for (x, y) in [(0, 0), (1, 0), (333, 0), (17, 101), (332, 212), (333, 213)] {
        let group = &packed[y * row + x / 2 * 3..][..3];
        let chroma = [picture.u, picture.v][y % 2];
        assert_eq!(
            group[0],
            chroma[y / 2 * picture.uv_stride + x / 2],
            "{x} {y}"
        );
        assert_eq!(
            group[1 + x % 2],
            picture.y[y * picture.y_stride + x],
            "{x} {y}"
        );
    }
}
