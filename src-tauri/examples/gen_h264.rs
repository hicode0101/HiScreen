//! Generates an H.264 test stream for the mock host's E2E viewer tests:
//! a moving white square over a gradient background, packaged as
//! `[len u32 LE][kind u8][annexb au]` records.
//!
//! Usage: `cargo run --example gen_h264 -- <output.h264> [width] [height]`
//! The frame type detection mirrors the capture pipeline: IDR (or I) frames
//! map to wire kind 1, everything else to kind 2.

use std::io::Write;

use openh264::encoder::{
    Encoder as H264Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, BitRate,
    UsageType,
};
use openh264::formats::YUVSource;
use openh264::OpenH264API;

struct Yuv {
    w: usize,
    h: usize,
    data: Vec<u8>, // [Y w*h][U w*h/4][V w*h/4]
}

impl Yuv {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            data: vec![0u8; (w * h * 3) / 2],
        }
    }
}

impl YUVSource for Yuv {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w / 2, self.w / 2)
    }
    fn y(&self) -> &[u8] {
        &self.data[0..self.w * self.h]
    }
    fn u(&self) -> &[u8] {
        let base = self.w * self.h;
        &self.data[base..base + base / 4]
    }
    fn v(&self) -> &[u8] {
        let base = self.w * self.h;
        &self.data[base + base / 4..]
    }
}

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "test.h264".into());
    let w: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(640);
    let h: usize = std::env::args()
        .nth(3)
        .and_then(|s| s.parse().ok())
        .unwrap_or(360);
    let fps = 30.0f32;
    let frames = 90usize; // 3 s of content at 30 fps

    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(1_500_000))
        .max_frame_rate(FrameRate::from_hz(fps))
        .usage_type(UsageType::ScreenContentRealTime)
        .intra_frame_period(IntraFramePeriod::from_num_frames(10_000))
        .scene_change_detect(false);
    let mut enc =
        H264Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder");
    let mut yuv = Yuv::new(w, h);

    let file = std::fs::File::create(&path).expect("create output");
    let mut out = std::io::BufWriter::new(file);
    let mut kinds = [0usize; 3]; // IDR / delta counters via index math below

    for i in 0..frames {
        // Gradient luma + neutral chroma, then a moving white square.
        for y in 0..h {
            for x in 0..w {
                yuv.data[y * w + x] = ((x * 2 + y * 3) % 200 + 30) as u8;
            }
        }
        let (uw, uh) = (w / 2, h / 2);
        for j in 0..uw * uh {
            yuv.data[w * h + j] = 128;
            yuv.data[w * h + uw * uh + j] = 128;
        }
        let sq = 80usize;
        let sx = ((i * 7) % (w - sq)) & !1;
        let sy = ((i * 5) % (h - sq)) & !1;
        for dy in 0..sq {
            for dx in 0..sq {
                yuv.data[(sy + dy) * w + sx + dx] = 235;
            }
        }
        for dy in 0..sq / 2 {
            for dx in 0..sq / 2 {
                yuv.data[w * h + ((sy / 2 + dy) * uw + sx / 2 + dx)] = 128;
                yuv.data[w * h + uw * uh + ((sy / 2 + dy) * uw + sx / 2 + dx)] = 128;
            }
        }

        if i % 30 == 0 {
            enc.force_intra_frame();
        }
        let bs = enc.encode(&yuv).expect("encode frame");
        let mut au = Vec::new();
        bs.write_vec(&mut au);
        let kind = if matches!(bs.frame_type(), FrameType::IDR | FrameType::I) {
            kinds[0] += 1;
            1u8
        } else {
            kinds[1] += 1;
            2u8
        };
        out.write_all(&(au.len() as u32).to_le_bytes()).unwrap();
        out.write_all(&[kind]).unwrap();
        out.write_all(&au).unwrap();
    }
    out.flush().unwrap();
    println!("wrote {} frames ({} IDR) to {}", frames, kinds[0], path);
}
