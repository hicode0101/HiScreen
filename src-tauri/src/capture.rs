//! Screen capture: display enumeration, the capture/encode thread and
//! single-frame preview grabs for the host UI thumbnails.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use openh264::encoder::{
    Encoder as H264Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, BitRate,
    UsageType,
};
use openh264::formats::YUVSource;
use openh264::OpenH264API;
use scrap::{Capturer, Display};

use crate::cursor;
use crate::hub::{
    DisplayMeta, Hub, LogLevel, CODEC_H264, FRAME_VIDEO, FRAME_VIDEO_H264, FRAME_VIDEO_TILES,
};

/// Tile side length for the dirty-region video encoding; the streamed frame
/// (after the width cap) is split into a grid of these.
const TILE: usize = 256;
/// A full keyframe is forced at this cadence so a viewer that missed tiles
/// (joined between a cached keyframe and its subscription point) heals.
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(8);
/// Minimum spacing between two "encoder failed" log lines: a persistently
/// failing encoder retries every frame, the log must not.
const ENC_ERR_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Width cap for the host-side preview thumbnails; the persistent grabber
/// and the session preview publisher must agree.
pub const PREVIEW_MAX_WIDTH: u32 = 480;
/// The session publishes preview thumbnails at this cadence; mirrors the
/// frontend preview loop (share.ts PREVIEW_INTERVAL_MS).
const PREVIEW_PUBLISH_INTERVAL: Duration = Duration::from_secs(2);

/// One running capture session for a display; dropping it stops the thread.
pub struct CaptureHandle {
    pub display: DisplayMeta,
    /// Newest downscaled preview thumbnail published by the session thread.
    /// While the session owns the display's duplication it also feeds the
    /// host preview — a second duplication (the persistent grabber) would
    /// conflict with the live capture, so same-display previews come from
    /// here instead.
    pub preview: Arc<Mutex<Option<Vec<u8>>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn display_meta(id: usize, display: &Display) -> DisplayMeta {
    DisplayMeta {
        id,
        name: format!("Display {}", id + 1),
        width: display.width() as u32,
        height: display.height() as u32,
        // scrap itself treats the first enumerated display as "primary"
        // (its Display::primary() just takes the first of Display::all()).
        primary: id == 0,
    }
}

fn find_display(id: usize) -> io::Result<Display> {
    let displays = Display::all()?;
    displays
        .into_iter()
        .nth(id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "display not found"))
}

/// Enumerate all displays for the host UI.
pub fn list_displays() -> io::Result<Vec<DisplayMeta>> {
    let displays = Display::all()?;
    Ok(displays
        .iter()
        .enumerate()
        .map(|(i, d)| display_meta(i, d))
        .collect())
}

/// Start the capture + JPEG encode thread for the given display.
pub fn start(hub: Arc<Hub>, display_id: usize) -> io::Result<CaptureHandle> {
    // Validate the display index up front so callers get an immediate error.
    let displays = Display::all()?;
    let meta = displays
        .get(display_id)
        .map(|d| display_meta(display_id, d))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "display not found"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let preview = Arc::new(Mutex::new(None));
    let preview2 = preview.clone();
    let hub2 = hub.clone();
    let thread = thread::Builder::new()
        .name("hiscreen-capture".into())
        .spawn(move || run_capture(hub2, display_id, stop2, preview2))?;
    Ok(CaptureHandle {
        display: meta,
        preview,
        stop,
        thread: Some(thread),
    })
}

/// Capture loop with automatic retry: a session error (display mode change,
/// device loss) is logged and the capture restarts until the stop flag sets.
fn run_capture(
    hub: Arc<Hub>,
    display_id: usize,
    stop: Arc<AtomicBool>,
    preview: Arc<Mutex<Option<Vec<u8>>>>,
) {
    let mut backoff = 500u64;
    while !stop.load(Ordering::Relaxed) {
        match capture_session(&hub, display_id, &stop, &preview) {
            Ok(()) => return, // stopped by flag
            Err(e) => {
                hub.log(
                    LogLevel::Error,
                    format!("屏幕捕获出错（{}ms 后重试）: {e}", backoff),
                );
                thread::sleep(Duration::from_millis(backoff));
                backoff = (backoff * 2).min(4000);
            }
        }
    }
}

fn capture_session(
    hub: &Hub,
    display_id: usize,
    stop: &AtomicBool,
    preview: &Arc<Mutex<Option<Vec<u8>>>>,
) -> io::Result<()> {
    let display = find_display(display_id)?;
    let (w, h) = (display.width(), display.height());
    // The cursor overlay needs the captured monitor's virtual-screen origin
    // to translate the cursor's screen position into frame coordinates.
    let origin = cursor::monitor_origin(display_id);
    let mut capturer = Capturer::new(display)?;

    let mut next_tick = Instant::now();
    // Publish the first frame right away so the host preview does not sit
    // on the pre-share thumbnail for one interval.
    let mut last_publish = Instant::now() - PREVIEW_PUBLISH_INTERVAL;
    let mut tiles: Option<TileState> = None;
    let mut h264: Option<H264Stream> = None;
    let mut codec_mode = hub.codec.load(Ordering::Relaxed);
    let mut last_keyframe = Instant::now() - KEYFRAME_INTERVAL;
    let mut last_enc_err = Instant::now() - ENC_ERR_LOG_INTERVAL;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // A viewer rebuilt its canvas backing store (fullscreen toggle,
        // resize) and asked for a keyframe. Emit one from the most recent
        // frame right away: on a static desktop no captured frame would
        // ever trigger one, and the viewer would stay on its stretched
        // snapshot indefinitely.
        if hub.keyframe_requested.swap(false, Ordering::Relaxed) {
            refresh_keyframe(hub, &mut tiles, &mut h264, &mut last_keyframe);
        }
        // Pick up live quality / fps changes each iteration. frame() polls
        // with a 0 ms internal timeout (WouldBlock when nothing changed),
        // so pacing below drives both the fps and the stop responsiveness.
        // The ABR ladder ceilings (server/mod.rs) cap the user's settings.
        let eff_fps = hub
            .fps
            .load(Ordering::Relaxed)
            .min(hub.ladder_fps.load(Ordering::Relaxed))
            .max(1);
        let frame_dur = Duration::from_millis(1000 / eff_fps as u64);
        match capturer.frame() {
            Ok(frame) => {
                if frame.len() < w * h * 4 {
                    // DXGI can hand back short buffers right after a
                    // resolution change; skip this frame.
                    continue;
                }
                let mut owned: Vec<u8>;
                let frame_data: &[u8] =
                    if hub.cursor_on.load(Ordering::Relaxed) && origin.is_some() {
                        // The duplication image has no pointer in it;
                        // composite the live cursor before encoding (one
                        // buffer copy).
                        owned = frame.to_vec();
                        cursor::draw_cursor(&mut owned, w as i32, h as i32, origin.unwrap());
                        &owned
                    } else {
                        &frame[..]
                    };
                let codec_now = hub.codec.load(Ordering::Relaxed);
                if codec_now != codec_mode {
                    // Codec switched (quality page): drop both pipelines'
                    // state so the new one starts with a clean full frame,
                    // and clear the cached keyframe — it belongs to the
                    // other codec's wire format.
                    codec_mode = codec_now;
                    tiles = None;
                    h264 = None;
                    *hub.last_keyframe.lock().unwrap() = None;
                    last_keyframe = Instant::now() - KEYFRAME_INTERVAL;
                }
                // Downscale to the effective width cap (kept even: YUV 4:2:0
                // requires even dimensions in the H.264 path; the JPEG tile
                // grid is indifferent). Then feed the active encoder.
                let max_w = hub.ladder_max_width.load(Ordering::Relaxed) as usize;
                let scale = ((w as f32 / max_w as f32).ceil() as usize).max(1);
                let scaled: Vec<u8>;
                let (sw, sh, sdata): (usize, usize, &[u8]) = if scale > 1 {
                    let (dw, dh) = (((w / scale).max(1)) & !1, ((h / scale).max(1)) & !1);
                    scaled = downscale_bgra(frame_data, w, h, dw, dh);
                    (dw, dh, &scaled[..])
                } else if codec_mode == CODEC_H264 {
                    // Rare odd-sized capture: one downscale to even dims.
                    let (dw, dh) = (w & !1, h & !1);
                    scaled = downscale_bgra(frame_data, w, h, dw, dh);
                    (dw, dh, &scaled[..])
                } else {
                    (w, h, frame_data)
                };
                if codec_mode == CODEC_H264 {
                    // Full-frame H.264: bitrate follows the effective
                    // quality slider; recreate the encoder only on real
                    // changes (resolution, ladder shift, big slider move).
                    let quality = hub
                        .quality
                        .load(Ordering::Relaxed)
                        .min(hub.ladder_quality.load(Ordering::Relaxed))
                        .clamp(1, 100) as u32;
                    let target_bps = h264_bitrate(sw, sh, eff_fps, quality);
                    let stale = h264
                        .as_ref()
                        .map(|s| {
                            s.w != sw
                                || s.h != sh
                                || (target_bps as f32 - s.bps as f32).abs()
                                    / s.bps.max(1) as f32
                                    > 0.10
                        })
                        .unwrap_or(true);
                    if stale {
                        h264 = Some(H264Stream::new(sw, sh, target_bps, eff_fps));
                        last_keyframe = Instant::now() - KEYFRAME_INTERVAL;
                    }
                    let force_idr = last_keyframe.elapsed() >= KEYFRAME_INTERVAL;
                    let changed = h264.as_ref().unwrap().frame_changed(sdata);
                    if force_idr || changed {
                        match h264.as_mut().unwrap().encode(sdata, force_idr) {
                            Ok(Some((au, idr))) => {
                                publish_h264(hub, au, idr, &mut last_keyframe);
                                h264.as_mut().unwrap().store_prev(sdata);
                            }
                            // Rate-control skip: nothing to send, nothing
                            // lost (the next changed frame carries it).
                            Ok(None) => {}
                            Err(e) => {
                                // Drop the encoder so the next frame starts a
                                // fresh session with an IDR, and say so at
                                // most once in a while instead of per frame.
                                h264 = None;
                                if last_enc_err.elapsed() >= ENC_ERR_LOG_INTERVAL {
                                    last_enc_err = Instant::now();
                                    hub.log(
                                        LogLevel::Warn,
                                        format!("H.264 编码失败，编码器已重建: {e}"),
                                    );
                                }
                            }
                        }
                    }
                } else {
                    if tiles
                        .as_ref()
                        .map(|t| t.w != sw || t.h != sh)
                        .unwrap_or(true)
                    {
                        tiles = Some(TileState::new(sw, sh));
                        last_keyframe = Instant::now() - KEYFRAME_INTERVAL;
                    }
                    let force_kf = last_keyframe.elapsed() >= KEYFRAME_INTERVAL;
                    if tiles.as_mut().unwrap().update(hub, sdata, sw, sh, force_kf) {
                        last_keyframe = Instant::now();
                    }
                }
                maybe_publish_preview(preview, frame_data, w, h, &mut last_publish);
            }
            Err(ref e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
        // Pace encoding to the target fps.
        let now = Instant::now();
        if now < next_tick {
            thread::sleep(next_tick - now);
        } else {
            next_tick = now;
        }
        next_tick += frame_dur;
    }
}

/// Answer a viewer's keyframe request (`Hub::keyframe_requested`): emit a
/// keyframe of the pipeline's most recent frame in the active codec and
/// broadcast it to everyone. For JPEG the full frame carries every tile
/// update since the last keyframe, so it is always current. For H.264 it
/// has to be a *fresh* IDR — the deltas encoded afterwards descend from it,
/// so re-sending an older IDR would re-base every decoder on a stale
/// reference and corrupt the picture until the next scheduled IDR.
fn refresh_keyframe(
    hub: &Hub,
    tiles: &mut Option<TileState>,
    h264: &mut Option<H264Stream>,
    last_keyframe: &mut Instant,
) {
    if let Some(stream) = h264.as_mut() {
        match stream.encode_prev_idr() {
            Ok(Some(au)) => publish_h264(hub, au, true, last_keyframe),
            // Nothing streamed yet: the first real frame is an IDR anyway.
            Ok(None) => {}
            Err(e) => hub.log(LogLevel::Warn, format!("H.264 关键帧刷新失败: {e}")),
        }
    } else if let Some(state) = tiles.as_mut() {
        if state.keyed {
            let prev = std::mem::take(&mut state.prev);
            state.send_keyframe(hub, &prev);
            *last_keyframe = Instant::now();
        }
    }
}

/// Frame `[FRAME_VIDEO_H264][kind][au]`, broadcast to every viewer; an IDR
/// also replaces the cached keyframe that late joiners are seeded from.
fn publish_h264(hub: &Hub, au: Vec<u8>, idr: bool, last_keyframe: &mut Instant) {
    let mut msg = Vec::with_capacity(au.len() + 2);
    msg.push(FRAME_VIDEO_H264);
    msg.push(if idr { 1 } else { 2 });
    msg.extend_from_slice(&au);
    let arc: Arc<[u8]> = Arc::from(msg);
    if idr {
        *hub.last_keyframe.lock().unwrap() = Some(arc.clone());
        *last_keyframe = Instant::now();
    }
    let _ = hub.video.send(arc);
    hub.frames_sent.fetch_add(1, Ordering::Relaxed);
}

/// Dirty-tile video encoder state: keeps the last streamed frame and, per
/// frame, emits a `[FRAME_VIDEO_TILES]` batch of JPEG tiles for the regions
/// that changed — or a full `[FRAME_VIDEO]` keyframe when the frame is new,
/// resized, unchanged-for-too-long (`force_kf`) or almost everything moved.
///
/// Static desktops therefore cost no video bandwidth at all, and small
/// changes (cursor, text edits) cost a few KB instead of a full frame.
struct TileState {
    w: usize,
    h: usize,
    tiles_x: usize,
    tiles_y: usize,
    /// Last streamed frame (BGRA, streamed resolution) — the diff base.
    prev: Vec<u8>,
    /// Scratch buffer for a single tile crop (rows must be contiguous for
    /// the JPEG encoder).
    crop: Vec<u8>,
    /// A full keyframe went out and `prev` holds real pixels (the zeroed
    /// buffer of a fresh state must never be streamed as a black frame).
    keyed: bool,
}

impl TileState {
    fn new(w: usize, h: usize) -> Self {
        let mut t = Self {
            w: 0,
            h: 0,
            tiles_x: 0,
            tiles_y: 0,
            prev: Vec::new(),
            crop: Vec::with_capacity(TILE * TILE * 4),
            keyed: false,
        };
        t.regrid(w, h);
        t
    }

    fn regrid(&mut self, w: usize, h: usize) {
        self.w = w;
        self.h = h;
        self.tiles_x = (w + TILE - 1) / TILE;
        self.tiles_y = (h + TILE - 1) / TILE;
        self.prev = vec![0u8; w * h * 4];
        self.keyed = false;
    }

    fn quality(hub: &Hub) -> u8 {
        hub.quality
            .load(Ordering::Relaxed)
            .min(hub.ladder_quality.load(Ordering::Relaxed))
            .clamp(1, 100) as u8
    }

    /// Stream JPEGs encode as 4:4:4 (no chroma subsampling): the encoder's
    /// default 4:2:0 halves chroma resolution and smears exactly what screen
    /// sharing shows — text, thin lines, UI edges (color fringing reads as
    /// "jaggedness"). Flat screen content tolerates full-res chroma at only
    /// a modest size increase, so sharpness wins outright. Preview
    /// thumbnails keep the cheaper default.
    fn encoder(w: &mut Vec<u8>, quality: u8) -> Encoder<&mut Vec<u8>> {
        let mut enc = Encoder::new(w, quality);
        enc.set_sampling_factor(SamplingFactor::F_1_1);
        enc
    }

    /// Process one streamed frame. Returns true when a keyframe went out.
    fn update(&mut self, hub: &Hub, cur: &[u8], w: usize, h: usize, force_kf: bool) -> bool {
        if force_kf || self.w != w || self.h != h {
            self.regrid(w, h);
            self.send_keyframe(hub, cur);
            return true;
        }

        // Find changed tiles (row-wise memcmp with early exit per row).
        let mut changed: Vec<(usize, usize)> = Vec::new();
        for ty in 0..self.tiles_y {
            for tx in 0..self.tiles_x {
                let (x0, y0, x1, y1) = self.tile_rect(tx, ty);
                if self.tile_differs(cur, x0, y0, x1, y1) {
                    changed.push((tx, ty));
                }
            }
        }
        if changed.is_empty() {
            return false;
        }
        let total = self.tiles_x * self.tiles_y;
        if changed.len() * 4 >= total * 3 {
            // Almost everything moved (e.g. a video fills the screen or a
            // window is dragged across it): one keyframe beats three
            // quarters of the tile grid as separate JPEGs — fewer headers,
            // one contiguous encode, one decode on the viewer.
            self.send_keyframe(hub, cur);
            return true;
        }

        let mut msg = Vec::with_capacity(64 * 1024);
        msg.push(FRAME_VIDEO_TILES);
        msg.extend_from_slice(&0u16.to_le_bytes()); // tile count, filled below
        let quality = Self::quality(hub);
        let mut sent = 0usize;
        for &(tx, ty) in &changed {
            let (x0, y0, x1, y1) = self.tile_rect(tx, ty);
            self.crop.clear();
            for y in y0..y1 {
                let row = (y * w + x0) * 4..(y * w + x1) * 4;
                self.crop.extend_from_slice(&cur[row]);
            }
            let mut jpeg = Vec::with_capacity(32 * 1024);
            if Self::encoder(&mut jpeg, quality)
                .encode(
                    &self.crop,
                    (x1 - x0) as u16,
                    (y1 - y0) as u16,
                    ColorType::Bgra,
                )
                .is_err()
            {
                // Encode failure: leave prev untouched for this tile so the
                // next diff still sees it as changed and retries.
                continue;
            }
            let idx = (ty * self.tiles_x + tx) as u16;
            msg.extend_from_slice(&idx.to_le_bytes());
            msg.extend_from_slice(&(jpeg.len() as u32).to_le_bytes());
            msg.extend_from_slice(&jpeg);
            self.copy_tile_to_prev(cur, x0, y0, x1, y1);
            sent += 1;
        }
        if sent == 0 {
            return false;
        }
        msg[1..3].copy_from_slice(&(sent as u16).to_le_bytes());
        let _ = hub.video.send(Arc::from(msg));
        hub.frames_sent.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn tile_rect(&self, tx: usize, ty: usize) -> (usize, usize, usize, usize) {
        let x0 = tx * TILE;
        let y0 = ty * TILE;
        (
            x0,
            y0,
            (x0 + TILE).min(self.w),
            (y0 + TILE).min(self.h),
        )
    }

    fn tile_differs(&self, cur: &[u8], x0: usize, y0: usize, x1: usize, y1: usize) -> bool {
        for y in y0..y1 {
            let row = (y * self.w + x0) * 4..(y * self.w + x1) * 4;
            if self.prev[row.clone()] != cur[row] {
                return true;
            }
        }
        false
    }

    fn copy_tile_to_prev(&mut self, cur: &[u8], x0: usize, y0: usize, x1: usize, y1: usize) {
        for y in y0..y1 {
            let row = (y * self.w + x0) * 4..(y * self.w + x1) * 4;
            self.prev[row.clone()].copy_from_slice(&cur[row]);
        }
    }

    /// Encode the whole streamed frame as a keyframe, broadcast it and
    /// refresh the cache that late joiners are seeded from.
    fn send_keyframe(&mut self, hub: &Hub, cur: &[u8]) {
        let mut jpeg = Vec::with_capacity(96 * 1024);
        if Self::encoder(&mut jpeg, Self::quality(hub))
            .encode(cur, self.w as u16, self.h as u16, ColorType::Bgra)
            .is_err()
        {
            return;
        }
        self.prev.clear();
        self.prev.extend_from_slice(cur);
        self.keyed = true;
        let mut msg = Vec::with_capacity(jpeg.len() + 1);
        msg.push(FRAME_VIDEO);
        msg.extend_from_slice(&jpeg);
        let arc: Arc<[u8]> = Arc::from(msg);
        *hub.last_keyframe.lock().unwrap() = Some(arc.clone());
        let _ = hub.video.send(arc);
        hub.frames_sent.fetch_add(1, Ordering::Relaxed);
    }
}

/// Publish a downscaled preview thumbnail from the live capture session (at
/// most every PREVIEW_PUBLISH_INTERVAL) so the host preview keeps refreshing
/// while sharing without needing a second duplication. Black pre-composition
/// buffers are skipped so the preview never freezes on a black frame right
/// after the duplication starts.
fn maybe_publish_preview(
    slot: &Arc<Mutex<Option<Vec<u8>>>>,
    frame: &[u8],
    w: usize,
    h: usize,
    last_publish: &mut Instant,
) {
    if last_publish.elapsed() < PREVIEW_PUBLISH_INTERVAL {
        return;
    }
    if frame_mean_rgb(frame) <= 2.0 {
        return;
    }
    if let Ok(jpeg) = encode_thumbnail(frame, w, h, PREVIEW_MAX_WIDTH) {
        *slot.lock().unwrap() = Some(jpeg);
        *last_publish = Instant::now();
    }
}

/// Mean of sampled B+G+R bytes (the alpha byte at i%4==3 is skipped) —
/// near 0 for the black pre-composition buffers DXGI hands out first.
fn frame_mean_rgb(frame: &[u8]) -> f32 {
    let (mut sum, mut n) = (0u64, 0u64);
    let mut i = 0;
    while i + 3 < frame.len() {
        if i % 4 != 3 {
            sum += (frame[i] as u64) + (frame[i + 1] as u64) + (frame[i + 2] as u64);
            n += 1;
        }
        i += 4;
    }
    if n == 0 { 0.0 } else { sum as f32 / n as f32 / 3.0 }
}

/// Long-lived preview capturer: one DXGI duplication kept alive across calls
/// instead of a fresh D3D11 device per second (constant device churn degrades
/// the driver over time). `last_jpeg` is the newest successful thumbnail and
/// is reused when the desktop stays static between polls.
pub struct PreviewGrabber {
    display_id: usize,
    w: usize,
    h: usize,
    capturer: Capturer,
    last_jpeg: Option<Vec<u8>>,
}

impl PreviewGrabber {
    fn new(display_id: usize) -> io::Result<Self> {
        let display = find_display(display_id)?;
        let (w, h) = (display.width(), display.height());
        Ok(Self {
            display_id,
            w,
            h,
            capturer: Capturer::new(display)?,
            last_jpeg: None,
        })
    }
}

// SAFETY: scrap's Capturer holds raw D3D11/DXGI pointers and is not `Send`
// only because scrap never needs to cross threads itself. The grabber is
// exclusively accessed while holding the preview mutex — one thread at a
// time — and D3D11 interfaces are apartment-free, so serialized use from
// different threads is sound.
unsafe impl Send for PreviewGrabber {}

/// Grab the newest preview frame of the given display, downscaled to
/// `max_width`, encoded as JPEG — the host-side display thumbnail and live
/// preview.
///
/// A fresh DXGI duplication may first hand out a pre-composition (black)
/// buffer, and later frames only arrive with desktop updates, so poll briefly
/// for a frame that shows content. Once a thumbnail exists it is returned
/// unchanged whenever no newer frame arrives (static desktop), and failures
/// drop the grabber so the next call rebuilds a fresh duplication.
pub fn preview_frame(
    slot: &mut Option<PreviewGrabber>,
    display_id: usize,
    max_width: u32,
) -> io::Result<Vec<u8>> {
    const DEADLINE: Duration = Duration::from_millis(1500);
    if slot.as_ref().map(|g| g.display_id) != Some(display_id) {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(PreviewGrabber::new(display_id)?);
    }

    let started = Instant::now();
    loop {
        let grabber = slot.as_mut().unwrap();
        match grabber.capturer.frame() {
            Ok(frame) if frame.len() >= grabber.w * grabber.h * 4 => {
                if frame_mean_rgb(&frame) > 2.0 {
                    let jpeg = encode_thumbnail(&frame, grabber.w, grabber.h, max_width)?;
                    grabber.last_jpeg = Some(jpeg.clone());
                    break Ok(jpeg);
                }
                // Pre-composition (black) buffer — keep waiting for content.
            }
            Ok(_) => {} // short buffer right after a resolution change; retry
            Err(ref e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut =>
            {
                // No desktop update since the last poll — reuse the newest
                // thumbnail when one exists.
                if let Some(jpeg) = grabber.last_jpeg.clone() {
                    break Ok(jpeg);
                }
            }
            Err(e) => {
                // Duplication lost (mode change, locked desktop, driver
                // reset) — rebuild a fresh grabber on the next call.
                *slot = None;
                break Err(e);
            }
        }
        if started.elapsed() >= DEADLINE {
            break slot
                .as_mut()
                .unwrap()
                .last_jpeg
                .clone()
                .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "no frame captured"));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn encode_thumbnail(frame: &[u8], w: usize, h: usize, max_width: u32) -> io::Result<Vec<u8>> {
    let scale = ((w as f32 / max_width as f32).ceil() as usize).max(1);
    let (dw, dh) = ((w / scale).max(1), (h / scale).max(1));
    let small = downscale_bgra(frame, w, h, dw, dh);
    let mut jpeg = Vec::with_capacity(32 * 1024);
    let encoder = Encoder::new(&mut jpeg, 70);
    encoder
        .encode(&small, dw as u16, dh as u16, ColorType::Bgra)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
    Ok(jpeg)
}

/// Simple integer box-average downscale of a BGRA buffer (quality is ample
/// for thumbnails and keeps the pipeline dependency-free).
/// Bits-per-second target for the H.264 ladder: a bits-per-pixel budget
/// derived from the effective quality slider. Screen content tolerates a
/// low bpp (flat regions dominate); the floor keeps tiny streams sane and
/// the ceiling bounds a 4K 60fps worst case.
fn h264_bitrate(w: usize, h: usize, fps: u32, quality: u32) -> u32 {
    let bpp = 0.02 + f64::from(quality) * 0.0013; // q85 ≈ 0.13, q35 ≈ 0.066
    let bps = w as f64 * h as f64 * f64::from(fps) * bpp;
    (bps as u32).clamp(250_000, 20_000_000)
}

/// Integer BT.601 (limited range) BGRA → I420 conversion, luma per pixel
/// and chroma averaged over 2×2 blocks in the same pass over rows. Fixed
/// point, no allocation: writes straight into the planar layout
/// `[Y plane w*h][U plane w*h/4][V plane w*h/4]` that `YUVBuffer::from_vec`
/// expects.
fn bgra_to_i420(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let y_len = w * h;
    let (y_plane, uv_plane) = dst.split_at_mut(y_len);
    let (u_plane, v_plane) = uv_plane.split_at_mut(y_len / 4);
    // Luma: Y = (66R + 129G + 25B + 128) >> 8 + 16
    for row in 0..h {
        for col in 0..w {
            let i = (row * w + col) * 4;
            let luma = (66 * src[i + 2] as u32 + 129 * src[i + 1] as u32 + 25 * src[i] as u32 + 128)
                >> 8;
            y_plane[row * w + col] = (luma + 16).min(255) as u8;
        }
    }
    // Chroma: average each 2×2 block's RGB, then convert.
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let mut rs = 0u32;
            let mut gs = 0u32;
            let mut bs = 0u32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = (((cy * 2) + dy) * w + cx * 2 + dx) * 4;
                    rs += src[i + 2] as u32;
                    gs += src[i + 1] as u32;
                    bs += src[i] as u32;
                }
            }
            let (r, g, b) = ((rs / 4) as i32, (gs / 4) as i32, (bs / 4) as i32);
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            u_plane[cy * (w / 2) + cx] = u.clamp(0, 255) as u8;
            v_plane[cy * (w / 2) + cx] = v.clamp(0, 255) as u8;
        }
    }
}

/// Planar I420 frame in the layout the encoder consumes, implementing the
/// crate's `YUVSource` trait.
struct I420Frame {
    data: Vec<u8>, // [Y plane w*h][U plane w*h/4][V plane w*h/4]
    w: usize,
    h: usize,
}

impl I420Frame {
    fn new(w: usize, h: usize) -> Self {
        Self {
            data: vec![0u8; (w * h * 3) / 2],
            w,
            h,
        }
    }
}

impl YUVSource for I420Frame {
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

/// One running OpenH264 session for the full-frame H.264 pipeline. Keeps
/// the last streamed frame for change detection (a static desktop costs no
/// bandwidth — identical to the JPEG dirty-tile behavior) and produces
/// Annex-B access units (NALs carry their start codes, so WebCodecs can
/// consume them without an avcC description).
struct H264Stream {
    encoder: H264Encoder,
    yuv: Option<I420Frame>,
    prev: Vec<u8>,
    w: usize,
    h: usize,
    bps: u32,
}

impl H264Stream {
    fn new(w: usize, h: usize, bps: u32, fps: u32) -> Self {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bps))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            // Screen content tuning: no motion-blur assumptions, faster
            // intra decisions, better text crispness at the same bitrate.
            .usage_type(UsageType::ScreenContentRealTime)
            // We control the IDR cadence ourselves (KEYFRAME_INTERVAL +
            // forced IDR on lifecycle events). An explicit large period
            // disables the built-in one — zero would mean "auto", which
            // inserts IDRs aggressively on screen content. Scene-change
            // detection is likewise off: an IDR we did not schedule would
            // look like a delta to the wire kind byte.
            .intra_frame_period(IntraFramePeriod::from_num_frames(10_000))
            .scene_change_detect(false);
        let encoder =
            H264Encoder::with_api_config(OpenH264API::from_source(), config).expect("openh264 encoder");
        Self {
            encoder,
            yuv: Some(I420Frame::new(w, h)),
            prev: Vec::new(),
            w,
            h,
            bps,
        }
    }

    /// Full-frame equality with the last streamed frame.
    fn frame_changed(&self, cur: &[u8]) -> bool {
        self.prev.as_slice() != cur
    }

    fn store_prev(&mut self, cur: &[u8]) {
        self.prev.clear();
        self.prev.extend_from_slice(cur);
    }

    /// Encode one BGRA frame into an Annex-B access unit. Returns
    /// `Ok(Some((au, is_idr)))`, `Ok(None)` when the encoder produced no
    /// output (rate-control skip), or an error. The scratch YUV buffer is
    /// put back on every path: losing it once would silence the stream for
    /// the rest of the session (every later call would find it gone).
    fn encode(&mut self, cur: &[u8], force_idr: bool) -> io::Result<Option<(Vec<u8>, bool)>> {
        let Some(mut yuv) = self.yuv.take() else {
            return Ok(None);
        };
        let result = self.encode_yuv(&mut yuv, cur, force_idr);
        self.yuv = Some(yuv);
        result
    }

    fn encode_yuv(
        &mut self,
        yuv: &mut I420Frame,
        cur: &[u8],
        force_idr: bool,
    ) -> io::Result<Option<(Vec<u8>, bool)>> {
        if force_idr {
            self.encoder.force_intra_frame();
        }
        bgra_to_i420(cur, self.w, self.h, &mut yuv.data);
        let bs = self
            .encoder
            .encode(yuv)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let idr = matches!(bs.frame_type(), FrameType::IDR | FrameType::I);
        let mut out = Vec::with_capacity(32 * 1024);
        bs.write_vec(&mut out);
        if out.is_empty() {
            return Ok(None);
        }
        Ok(Some((out, idr)))
    }

    /// IDR of the last streamed frame (`prev`): what a viewer's keyframe
    /// request is answered with (see `refresh_keyframe`). OpenH264 honours
    /// the forced intra flag even when the frame is identical to the one
    /// just encoded, so a static desktop still gets a real IDR. `Ok(None)`
    /// before the first frame was streamed.
    fn encode_prev_idr(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.prev.is_empty() {
            return Ok(None);
        }
        let prev = std::mem::take(&mut self.prev);
        let result = self.encode(&prev, true);
        self.prev = prev;
        Ok(result?.map(|(au, _)| au))
    }
}

fn downscale_bgra(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut dst = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1);
        for dx in 0..dw {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1);
            let (mut b, mut g, mut r, mut a) = (0u32, 0u32, 0u32, 0u32);
            let mut count = 0u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let i = (y * sw + x) * 4;
                    b += src[i] as u32;
                    g += src[i + 1] as u32;
                    r += src[i + 2] as u32;
                    a += src[i + 3] as u32;
                    count += 1;
                }
            }
            let o = (dy * dw + dx) * 4;
            dst[o] = (b / count) as u8;
            dst[o + 1] = (g / count) as u8;
            dst[o + 2] = (r / count) as u8;
            dst[o + 3] = (a / count) as u8;
        }
    }
    dst
}

#[cfg(test)]
mod h264_tests {
    use super::*;

    /// Bitrate mapping stays inside sane bounds across the slider range.
    #[test]
    fn bitrate_scales_with_quality_and_clamps() {
        let lo = h264_bitrate(1920, 1080, 10, 10);
        let hi = h264_bitrate(1920, 1080, 30, 100);
        assert!(lo >= 250_000);
        assert!(hi <= 20_000_000);
        assert!(hi > lo * 10);
        // Tiny stream still gets the floor.
        assert!(h264_bitrate(320, 180, 5, 10) >= 250_000);
    }

    /// Blue and green blocks convert to distinct I420 planes (smoke check
    /// of the fixed-point conversion, including the 2x2 chroma average).
    /// BGRA layout: `[B G R A]`.
    #[test]
    fn bgra_to_i420_separates_colors() {
        let (w, h) = (4, 4);
        let mut bgra = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                bgra[i + 3] = 255;
                if x < 2 {
                    bgra[i] = 255; // blue
                } else {
                    bgra[i + 1] = 255; // green
                }
            }
        }
        let mut i420 = vec![0u8; (w * h * 3) / 2];
        bgra_to_i420(&bgra, w, h, &mut i420);
        // Blue luma (≈41) sits well below green luma (≈145).
        assert!(i420[0] < 60, "blue luma {}", i420[0]);
        assert!(i420[2] > 110, "green luma {}", i420[2]);
        // U plane: blue is U-heavy (≈240), green is U-light (≈54).
        let u_base = w * h;
        assert!(i420[u_base] > 180, "blue U {}", i420[u_base]);
        assert!(i420[u_base + 1] < 90, "green U {}", i420[u_base + 1]);
        // V plane: blue ≈110, green ≈34.
        let v_base = u_base + (w * h) / 4;
        assert!(i420[v_base] > 95 && i420[v_base] < 130, "blue V {}", i420[v_base]);
        assert!(i420[v_base + 1] < 60, "green V {}", i420[v_base + 1]);
    }

    /// Encode smoke test: the first frame is an IDR whose Annex-B output
    /// starts with SPS/PPS, an unchanged frame is never an IDR, a changed
    /// one is output, and the forced-IDR path re-keys on demand.
    #[test]
    fn encode_idr_delta_and_forced_idr() {
        let (w, h) = (64usize, 48usize);
        let mut stream = H264Stream::new(w, h, 500_000, 30);
        let frame_a = vec![128u8; w * h * 4];
        let mut frame_b = frame_a.clone();
        for i in 0..w * h {
            frame_b[i * 4] = if i % 8 < 4 { 40 } else { 220 };
        }

        let (au1, idr1) = stream
            .encode(&frame_a, true)
            .expect("first frame encodes")
            .expect("first frame is output");
        assert!(idr1, "first output must be an IDR");
        assert!(au1.len() > 8);
        // Annex-B start code, then SPS (NAL type 7 = 0x67) right after it.
        assert_eq!(&au1[0..4], &[0, 0, 0, 1]);
        assert_eq!(au1[4] & 0x1f, 7, "SPS must lead the IDR access unit");

        stream.store_prev(&frame_a);
        assert!(!stream.frame_changed(&frame_a));
        // Unchanged frame: rate control may or may not emit output; if it
        // does, it must not be an IDR.
        if let Some((_, idr)) = stream.encode(&frame_a, false).expect("encodes") {
            assert!(!idr);
        }

        stream.store_prev(&frame_a);
        let (au3, idr3) = stream
            .encode(&frame_b, false)
            .expect("changed frame encodes")
            .expect("changed frame is output");
        assert!(au3.len() > 4);
        // Usually a delta — but OpenH264 may treat the large change as a
        // scene change and emit an intra frame on its own. That is fine
        // either way: the frame type (not our schedule) decides the wire
        // kind byte, and every intra frame must lead with SPS/PPS — the
        // viewer's WebCodecs path reconfigures from that in-band data.
        if idr3 {
            assert_eq!(&au3[0..4], &[0, 0, 0, 1]);
            assert_eq!(au3[4] & 0x1f, 7, "SPS must lead the IDR access unit");
        }

        // Force an IDR on a further-changed frame.
        let mut frame_c = frame_b.clone();
        for i in 0..w * h {
            frame_c[i * 4 + 1] = if i % 8 < 4 { 30 } else { 230 };
        }
        let (au4, idr4) = stream
            .encode(&frame_c, true)
            .expect("forced IDR encodes")
            .expect("forced IDR is output");
        assert!(idr4, "the forced intra flag must yield an IDR");
        assert_eq!(&au4[0..4], &[0, 0, 0, 1]);
        assert_eq!(au4[4] & 0x1f, 7, "SPS must lead the IDR access unit");

        // The scratch YUV buffer survived every path above: the stream is
        // still live (losing it once used to silence it for good).
        stream.store_prev(&frame_c);
        let mut frame_d = frame_c.clone();
        frame_d[0] ^= 0xff;
        assert!(
            stream.encode(&frame_d, false).expect("encodes").is_some(),
            "encoder must keep producing after a full sequence"
        );
    }

    /// `encode_prev_idr` (the keyframe refresh served to viewers) must give
    /// a real IDR even when the last frame is identical to what the encoder
    /// just produced — a static desktop is exactly that case — and must
    /// leave `prev` intact for the change detection that follows.
    #[test]
    fn rekey_is_an_idr_even_on_a_static_frame() {
        let (w, h) = (64usize, 48usize);
        let mut stream = H264Stream::new(w, h, 500_000, 30);
        let mut frame = vec![128u8; w * h * 4];
        for i in 0..w * h {
            frame[i * 4] = if i % 8 < 4 { 40 } else { 220 };
        }
        assert!(stream.encode(&frame, true).expect("encodes").is_some());
        stream.store_prev(&frame);
        let au = stream
            .encode_prev_idr()
            .expect("rekey encodes")
            .expect("static desktop must still get an IDR");
        assert_eq!(&au[0..4], &[0, 0, 0, 1]);
        assert_eq!(au[4] & 0x1f, 7, "the refresh must be an IDR");
        assert!(!stream.frame_changed(&frame), "prev must survive the refresh");
    }

    /// Decoded luma plane of one frame (OpenH264's own decoder stands in
    /// for the viewer's WebCodecs decoder), kept with its stride.
    struct Luma {
        data: Vec<u8>,
        stride: usize,
    }

    impl Luma {
        /// Mean luma over a rectangle (inset from the frame edges).
        fn rect_mean(&self, x0: usize, x1: usize, y0: usize, y1: usize) -> f32 {
            let mut sum = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    sum += self.data[y * self.stride + x] as u64;
                }
            }
            sum as f32 / ((x1 - x0) * (y1 - y0)) as f32
        }
    }

    /// Decode access units in order: each one's luma plane (None when it
    /// produced no picture) plus the number of decoder errors.
    fn decode_lumas<'a>(aus: &[&'a [u8]]) -> (Vec<Option<Luma>>, usize) {
        let mut decoder = openh264::decoder::Decoder::new().expect("decoder");
        let mut out = Vec::new();
        let mut errors = 0usize;
        for au in aus {
            let mut luma = None;
            for packet in openh264::nal_units(au) {
                match decoder.decode(packet) {
                    Ok(Some(yuv)) => {
                        luma = Some(Luma {
                            data: yuv.y().to_vec(),
                            stride: yuv.strides().0,
                        })
                    }
                    Ok(None) => {}
                    Err(_) => errors += 1,
                }
            }
            out.push(luma);
        }
        (out, errors)
    }

    /// Why keyframe refreshes must be *fresh* IDRs. Three frames: A gray,
    /// B = A with a black left half, C = B with a white right half; the
    /// encoder streams A (IDR), B, C. A viewer that re-decodes the cached
    /// IDR of A in front of C re-bases its decoder on the gray picture: C
    /// was encoded as a delta of B, so its unchanged left half decodes as
    /// gray instead of black (the classic "stale IDR" corruption). The
    /// refresh produced by `encode_prev_idr` (an IDR of B) decodes C right.
    #[test]
    fn stale_idr_corrupts_following_deltas_but_a_fresh_idr_does_not() {
        let (w, h) = (64usize, 48usize);
        let mut a = vec![128u8; w * h * 4];
        for px in a.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let mut b = a.clone();
        let mut c = b.clone();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                if x < w / 2 {
                    b[i] = 0;
                    b[i + 1] = 0;
                    b[i + 2] = 0; // black
                    c[i] = 0;
                    c[i + 1] = 0;
                    c[i + 2] = 0;
                } else {
                    c[i] = 255;
                    c[i + 1] = 255;
                    c[i + 2] = 255; // white
                }
            }
        }

        let mut enc = H264Stream::new(w, h, 2_000_000, 30);
        let (au_a, idr_a) = enc.encode(&a, true).unwrap().unwrap();
        assert!(idr_a);
        enc.store_prev(&a);
        let (au_b, idr_b) = enc.encode(&b, false).unwrap().unwrap();
        assert!(!idr_b);
        enc.store_prev(&b);
        let idr_b = enc.encode_prev_idr().unwrap().expect("IDR of B");
        assert_eq!(idr_b[4] & 0x1f, 7);
        let (au_c, idr_c) = enc.encode(&c, false).unwrap().unwrap();
        assert!(!idr_c);

        let (fresh, errors) = decode_lumas(&[&au_a, &au_b, &idr_b, &au_c]);
        assert_eq!(errors, 0);
        let last = fresh[3].as_ref().expect("C decodes");
        let (left, right) = (
            last.rect_mean(4, w / 2 - 4, 4, h - 4),
            last.rect_mean(w / 2 + 4, w - 4, 4, h - 4),
        );
        // Limited-range luma: black ≈ 16, white ≈ 235.
        assert!(left < 40.0, "fresh IDR: C's left half must be black, got {left}");
        assert!(right > 200.0, "fresh IDR: C's right half must be white, got {right}");

        // Same stream, but the viewer re-decoded the cached IDR of A
        // (what a plain keyframe resend used to hand out).
        let (stale, errors) = decode_lumas(&[&au_a, &au_b, &au_a, &au_c]);
        let last = stale[3].as_ref();
        let stale_left = last.map(|l| l.rect_mean(4, w / 2 - 4, 4, h - 4));
        let corrupt = errors > 0 || stale_left.map(|m| m > 90.0).unwrap_or(true);
        assert!(
            corrupt,
            "re-decoding the stale IDR must break the next delta (errors {errors}, left mean {stale_left:?})"
        );
    }
}

