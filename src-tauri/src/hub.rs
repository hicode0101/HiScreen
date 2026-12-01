//! Shared runtime state ("hub") for screen sharing: encoded-frame broadcast
//! channels, the viewer registry, the ring-buffer event log and the current
//! share status. Every long-lived thread (capture, audio, HTTP server) and
//! every WebSocket task talks to the hub instead of to each other.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::broadcast;

use crate::audio::AudioBus;

/// Nickname rules: 1..=12 characters, letters/digits plus `_` and `-` only.
/// Enforced server-side (the viewer page filters live, but never trust it).
pub fn valid_nick(nick: &str) -> bool {
    let n = nick.chars().count();
    n >= 1
        && n <= 12
        && nick
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// First byte of every binary WebSocket frame identifies the payload type.
pub const FRAME_VIDEO: u8 = 1;
pub const FRAME_AUDIO: u8 = 2;
/// Batch of changed-tile JPEGs relative to the previous frame.
pub const FRAME_VIDEO_TILES: u8 = 3;

/// Width cap for the streamed video. 30 full-resolution JPEGs/s (quality 80:
/// ~0.5–1 MB per 1080p frame, several MB at 4K) exceed what typical LAN/Wi-Fi
/// links carry, so oversized displays are downscaled before encoding. The
/// ABR controller may lower this further through `ladder_max_width`.
pub const STREAM_MAX_WIDTH: u32 = 1920;

/// Wrong-password attempts per IP before it is locked out temporarily.
pub const PW_MAX_FAILS: u32 = 5;
/// How long an IP stays locked out after exhausting its attempts.
pub const PW_BAN_DURATION: Duration = Duration::from_secs(300);
/// How long an IP the host kicked stays blocked from reconnecting.
pub const KICK_BAN_DURATION: Duration = Duration::from_secs(600);

/// Outcome of recording one wrong password attempt.
pub enum PwFail {
    /// Still below the limit; carries the running per-IP count.
    Counted(u32),
    /// Limit reached; the IP is locked out starting now (seconds remaining).
    Banned(u64),
}

/// IP → ban-expiry map with lazy expiry lookup. The shared machinery behind
/// the password lockout (`PwGuard`) and the host-initiated kick ban.
#[derive(Default)]
pub struct BanList {
    bans: HashMap<IpAddr, Instant>,
}

impl BanList {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ban `ip` until an absolute instant (also how tests backdate entries).
    pub fn ban_until(&mut self, ip: IpAddr, until: Instant) {
        self.bans.insert(ip, until);
    }

    /// Ban `ip` for `dur` starting now.
    pub fn ban(&mut self, ip: IpAddr, dur: Duration) {
        self.ban_until(ip, Instant::now() + dur);
    }

    /// Seconds left on `ip`'s ban; expired entries are dropped lazily here.
    pub fn ban_left_secs(&mut self, ip: &IpAddr) -> Option<u64> {
        let until = self.bans.get(ip).copied()?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.bans.remove(ip);
            return None;
        }
        Some(left.as_secs() + u64::from(left.subsec_millis() > 0))
    }

    pub fn clear(&mut self) {
        self.bans.clear();
    }
}

/// Per-IP failure accounting for the connection password. Lives on the hub
/// so counts survive reconnects from the same address; a success wipes the
/// record, exhausting the limit starts a timed ban.
pub struct PwGuard {
    fails: HashMap<IpAddr, u32>,
    bans: BanList,
}

impl PwGuard {
    pub fn new() -> Self {
        Self {
            fails: HashMap::new(),
            bans: BanList::new(),
        }
    }

    /// Seconds left on `ip`'s ban; expired entries are dropped lazily here.
    pub fn ban_left_secs(&mut self, ip: &IpAddr) -> Option<u64> {
        self.bans.ban_left_secs(ip)
    }

    /// Record one wrong attempt. Returns `Banned` when this attempt tipped
    /// the IP over the limit (the ban starts now and the count resets, so a
    /// fresh round begins once the ban lapses).
    pub fn add_fail(&mut self, ip: &IpAddr) -> PwFail {
        let fails = self.fails.entry(*ip).or_insert(0);
        *fails += 1;
        if *fails >= PW_MAX_FAILS {
            self.fails.remove(ip);
            self.bans.ban(*ip, PW_BAN_DURATION);
            PwFail::Banned(PW_BAN_DURATION.as_secs())
        } else {
            PwFail::Counted(*fails)
        }
    }

    /// A successful authentication wipes the IP's failure record.
    pub fn clear_fails(&mut self, ip: &IpAddr) {
        self.fails.remove(ip);
    }

    /// (Re)enabling the password starts a fresh round: lift all lockouts.
    pub fn clear_all(&mut self) {
        self.fails.clear();
        self.bans.clear();
    }
}

const MAX_LOGS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum LogLevel {
    #[serde(rename = "info")]
    Info,
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "warn")]
    Warn,
    #[serde(rename = "error")]
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    /// Wall-clock timestamp formatted as `HH:MM:SS`.
    pub ts: u64,
    pub level: LogLevel,
    pub msg: String,
}

/// Metadata about one physical display (id = index into scrap's enumeration).
#[derive(Debug, Clone, Serialize)]
pub struct DisplayMeta {
    pub id: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// One connected web viewer. Latency / audio use atomics because the per-viewer
/// WebSocket task updates them while commands read the whole registry.
pub struct ViewerEntry {
    pub id: usize,
    pub os: Mutex<String>,
    pub browser: Mutex<String>,
    pub addr: String,
    /// Viewer-chosen nickname (validated by `valid_nick`); empty = unset.
    pub nick: Mutex<String>,
    pub audio_on: AtomicBool,
    pub latency_ms: AtomicU32,
    pub since_ms: u64,
    /// Cumulative viewer-reported counters, accumulated from the per-second
    /// `stats` messages. The ABR controller samples them into per-tick rates.
    pub arrived_total: AtomicU32,
    pub painted_total: AtomicU32,
    pub dropped_total: AtomicU32,
    pub bytes_total: AtomicU64,
    /// Frames this viewer's broadcast subscription skipped (channel lag).
    pub lagged_total: AtomicU32,
    /// Dropping the receiving half of this channel closes the viewer's socket.
    pub kick: tokio::sync::mpsc::UnboundedSender<()>,
}

impl ViewerEntry {
    pub fn browser_ref(&self) -> String {
        self.browser.lock().unwrap().clone()
    }

    pub fn nick_ref(&self) -> String {
        self.nick.lock().unwrap().clone()
    }
}

#[derive(Debug, Clone)]
pub struct ShareState {
    pub sharing: bool,
    pub display: Option<DisplayMeta>,
}

pub struct Hub {
    /// Encoded JPEG frames (type byte + jpeg bytes) shared by all viewers.
    pub video: broadcast::Sender<Arc<[u8]>>,
    /// Raw PCM i16 48 kHz mono chunks (type byte + payload).
    pub audio: broadcast::Sender<Arc<[u8]>>,
    /// JSON control messages (meta updates, broadcast notices).
    pub control: broadcast::Sender<String>,
    pub viewers: Mutex<Vec<Arc<ViewerEntry>>>,
    pub next_viewer_id: AtomicUsize,
    pub logs: Mutex<VecDeque<LogEntry>>,
    pub share: Mutex<ShareState>,
    /// Whether audio streaming is enabled (toggled live).
    pub audio_on: AtomicBool,
    /// Whether mic mixing is active: routes system audio into the mixer bus
    /// and lets the 20 ms mixer pacer own the audio broadcast.
    pub mic_on: AtomicBool,
    /// Mic capture volume in percent (0..=200, 100 = unity).
    pub mic_gain_pct: AtomicU32,
    /// Last mic level in dBFS × 10 (-900..=0) for the host UI meter.
    pub mic_level_db10: AtomicI32,
    /// Pending 48 kHz mono samples for the mixer (system + mic sources).
    pub audio_bus: AudioBus,
    /// Whether the mouse cursor is composited into the video frames.
    pub cursor_on: AtomicBool,
    /// Whether viewers must enter the connection password to join.
    /// Session-only (never restored from the config): off at every launch.
    pub pw_on: AtomicBool,
    /// Current connection password (4..=6 ASCII letters/digits); only
    /// checked by the WS auth gate while `pw_on` is set.
    pub password: Mutex<String>,
    /// Per-IP wrong-attempt counts and timed bans for the password gate.
    pub pw_guard: Mutex<PwGuard>,
    /// IPs the host disconnected from the audience view: their reconnect
    /// requests are rejected outright for KICK_BAN_DURATION, independent of
    /// the password gate. Session-only (never restored from the config).
    pub kick_bans: Mutex<BanList>,
    pub fps: AtomicU32,
    pub quality: AtomicU32,
    /// Latest full-frame keyframe message ([FRAME_VIDEO][jpeg]) for viewers
    /// that join mid-session: it is sent right after the meta, then the
    /// following tile updates reconstruct on top of it. Refreshed on every
    /// emitted keyframe (session start, size change, periodic, full-screen).
    pub last_keyframe: Mutex<Option<Arc<[u8]>>>,
    /// ABR ladder ceilings, written by the controller task. The effective
    /// stream parameters are min(user setting, ladder value) read at the
    /// point of use, so the UI sliders keep working at every level.
    pub ladder_fps: AtomicU32,
    pub ladder_quality: AtomicU32,
    pub ladder_max_width: AtomicU32,
    /// Cumulative count of encoded video messages (keyframes + tile batches).
    pub frames_sent: AtomicU32,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Hub {
    pub fn new(fps: u32, quality: u32, audio_on: bool, cursor_on: bool) -> Self {
        let (video_tx, _) = broadcast::channel(4);
        let (audio_tx, _) = broadcast::channel(64);
        let (control_tx, _) = broadcast::channel(32);
        Self {
            video: video_tx,
            audio: audio_tx,
            control: control_tx,
            viewers: Mutex::new(Vec::new()),
            next_viewer_id: AtomicUsize::new(1),
            logs: Mutex::new(VecDeque::new()),
            share: Mutex::new(ShareState {
                sharing: false,
                display: None,
            }),
            audio_on: AtomicBool::new(audio_on),
            mic_on: AtomicBool::new(false),
            mic_gain_pct: AtomicU32::new(100),
            mic_level_db10: AtomicI32::new(-900),
            audio_bus: AudioBus::default(),
            cursor_on: AtomicBool::new(cursor_on),
            pw_on: AtomicBool::new(false),
            password: Mutex::new(String::new()),
            pw_guard: Mutex::new(PwGuard::new()),
            kick_bans: Mutex::new(BanList::new()),
            fps: AtomicU32::new(fps),
            quality: AtomicU32::new(quality),
            last_keyframe: Mutex::new(None),
            ladder_fps: AtomicU32::new(60), // unconstrained until ABR lowers it
            ladder_quality: AtomicU32::new(100),
            ladder_max_width: AtomicU32::new(STREAM_MAX_WIDTH),
            frames_sent: AtomicU32::new(0),
        }
    }

    /// Append an event to the ring-buffer log (also goes to stderr in debug).
    pub fn log(&self, level: LogLevel, msg: impl Into<String>) {
        let msg = msg.into();
        #[cfg(debug_assertions)]
        eprintln!("[hiscreen:{level:?}] {msg}");
        let mut logs = self.logs.lock().unwrap();
        logs.push_back(LogEntry {
            // Epoch millis; the frontend renders it in the local timezone.
            ts: now_ms(),
            level,
            msg,
        });
        while logs.len() > MAX_LOGS {
            logs.pop_front();
        }
    }

    /// Publish a control JSON string to every connected viewer.
    pub fn push_control(&self, json: String) {
        let _ = self.control.send(json);
    }

    /// Rebuild and broadcast the current meta object (share state + params).
    pub fn broadcast_meta(&self) {
        let share = self.share.lock().unwrap();
        let json = serde_json::json!({
            "type": "meta",
            "sharing": share.sharing,
            "display": share.display,
            "fps": self.fps.load(Ordering::Relaxed),
            "audio": self.audio_on.load(Ordering::Relaxed),
        });
        drop(share);
        self.push_control(json.to_string());
    }

    /// Send a text notice to every viewer (and log it locally).
    /// `duration_secs` is how long viewers keep the banner on screen.
    pub fn broadcast_notice(&self, text: &str, duration_secs: u64) {
        let json = serde_json::json!({
            "type": "notice",
            "text": text,
            "duration": duration_secs,
        });
        self.push_control(json.to_string());
        self.log(LogLevel::Info, format!("广播通知({duration_secs}s): {text}"));
    }

    /// Serialize the current meta object (used as the first WS message).
    pub fn meta_json(&self) -> String {
        let share = self.share.lock().unwrap();
        let json = serde_json::json!({
            "type": "meta",
            "sharing": share.sharing,
            "display": share.display,
            "fps": self.fps.load(Ordering::Relaxed),
            "audio": self.audio_on.load(Ordering::Relaxed),
        });
        json.to_string()
    }
}

#[cfg(test)]
mod pw_guard_tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 0, n))
    }

    #[test]
    fn success_clears_failures() {
        let mut g = PwGuard::new();
        let a = ip(1);
        for _ in 0..PW_MAX_FAILS - 1 {
            assert!(matches!(g.add_fail(&a), PwFail::Counted(_)));
        }
        g.clear_fails(&a);
        // A fresh round after the success still does not tip over.
        for _ in 0..PW_MAX_FAILS - 1 {
            assert!(matches!(g.add_fail(&a), PwFail::Counted(_)));
        }
        assert_eq!(g.ban_left_secs(&a), None);
    }

    #[test]
    fn fifth_fail_bans_for_five_minutes() {
        let mut g = PwGuard::new();
        let a = ip(2);
        for _ in 0..PW_MAX_FAILS - 1 {
            assert!(matches!(g.add_fail(&a), PwFail::Counted(_)));
        }
        match g.add_fail(&a) {
            PwFail::Banned(secs) => assert!((299..=300).contains(&secs)),
            _ => panic!("expected the fifth failure to start a ban"),
        }
        // The count resets under the ban; a fresh round starts after it.
        assert!(matches!(g.add_fail(&a), PwFail::Counted(1)));
    }

    #[test]
    fn ban_expiry_lifts_the_lock() {
        let mut g = PwGuard::new();
        let a = ip(3);
        for _ in 0..PW_MAX_FAILS {
            let _ = g.add_fail(&a);
        }
        assert!(g.ban_left_secs(&a).is_some());
        // Pretend time has passed: replace the expiry with a stale instant.
        g.bans.ban_until(a, Instant::now() - PW_BAN_DURATION);
        assert_eq!(g.ban_left_secs(&a), None);
    }

    #[test]
    fn counts_are_per_ip() {
        let mut g = PwGuard::new();
        let (a, b, c) = (ip(4), ip(5), IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert!(matches!(g.add_fail(&a), PwFail::Counted(1)));
        assert!(matches!(g.add_fail(&a), PwFail::Counted(2)));
        assert!(matches!(g.add_fail(&b), PwFail::Counted(1)));
        // IPv4 and IPv6 loopback are distinct addresses.
        assert!(matches!(g.add_fail(&c), PwFail::Counted(1)));
        g.clear_fails(&a);
        assert!(matches!(g.add_fail(&a), PwFail::Counted(1)));
    }

    #[test]
    fn clear_all_lifts_bans_and_counts() {
        let mut g = PwGuard::new();
        let a = ip(6);
        for _ in 0..PW_MAX_FAILS {
            let _ = g.add_fail(&a);
        }
        g.clear_all();
        assert_eq!(g.ban_left_secs(&a), None);
        assert!(matches!(g.add_fail(&a), PwFail::Counted(1)));
    }
}

#[cfg(test)]
mod kick_ban_tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, n))
    }

    #[test]
    fn kicked_ip_is_blocked_for_ten_minutes() {
        let mut b = BanList::new();
        let a = ip(1);
        assert_eq!(b.ban_left_secs(&a), None);
        b.ban(a, KICK_BAN_DURATION);
        let secs = b.ban_left_secs(&a).expect("kicked IP must be blocked");
        assert!((599..=600).contains(&secs));
    }

    #[test]
    fn kick_ban_expiry_lifts_the_block() {
        let mut b = BanList::new();
        let a = ip(2);
        b.ban(a, KICK_BAN_DURATION);
        assert!(b.ban_left_secs(&a).is_some());
        // Pretend the ten minutes have passed.
        b.ban_until(a, Instant::now() - KICK_BAN_DURATION);
        assert_eq!(b.ban_left_secs(&a), None);
    }

    #[test]
    fn re_kick_refreshes_the_window() {
        let mut b = BanList::new();
        let a = ip(3);
        b.ban(a, KICK_BAN_DURATION);
        // Nearly lapsed, then the host kicks again once the IP sneaks back in.
        b.ban_until(a, Instant::now() - Duration::from_secs(1));
        b.ban(a, KICK_BAN_DURATION);
        let secs = b.ban_left_secs(&a).expect("re-kick must refresh the ban");
        assert!((599..=600).contains(&secs));
    }
}
