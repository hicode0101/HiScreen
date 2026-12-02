//! Shared runtime state ("hub") for screen sharing: encoded-frame broadcast
//! channels, the viewer registry, the ring-buffer event log and the current
//! share status. Every long-lived thread (capture, audio, HTTP server) and
//! every WebSocket task talks to the hub instead of to each other.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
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

/// Longest OS / browser label kept from a viewer's hello (they only feed the
/// host UI tooltips and the log; the field is client-supplied and unbounded).
pub const MAX_AGENT_LEN: usize = 32;

/// Shorten a client-supplied label to `MAX_AGENT_LEN` characters.
pub fn clip_agent(s: &str) -> String {
    match s.char_indices().nth(MAX_AGENT_LEN) {
        Some((idx, _)) => s[..idx].to_string(),
        None => s.to_string(),
    }
}

/// Chat length cap in Unicode chars (emoji count as one each); enforced
/// after the sender's text has been trimmed and stripped of control chars.
pub const MAX_CHAT_LEN: usize = 300;
/// Viewer flood gate: at most this many messages per `CHAT_RATE_WINDOW`.
pub const CHAT_RATE_MAX: usize = 5;
/// Time window for the viewer chat flood gate.
pub const CHAT_RATE_WINDOW: Duration = Duration::from_secs(5);
/// Nickname-change flood gate: every accepted change announces itself to the
/// whole chat room and the host log, so it is limited like chat (looser).
pub const NICK_RATE_MAX: usize = 3;
pub const NICK_RATE_WINDOW: Duration = Duration::from_secs(10);
/// Chat history ring-buffer size (served to late joiners and the host UI).
pub const MAX_CHAT_LOG: usize = 100;

/// One chat message. `role` is "host", "viewer" or "system"; viewer senders
/// show their nickname, falling back to their IP while none is set. System
/// events carry an optional `kind` (`nick_set` / `nick_change` announcements)
/// that clients render as localized text; `ip` holds the actor's address
/// when the wording needs it.
#[derive(Debug, Clone, Serialize)]
pub struct ChatMsg {
    pub ts: u64,
    pub role: String,
    pub from: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
}

/// First byte of every binary WebSocket frame identifies the payload type.
pub const FRAME_VIDEO: u8 = 1;
pub const FRAME_AUDIO: u8 = 2;
/// Batch of changed-tile JPEGs relative to the previous frame.
pub const FRAME_VIDEO_TILES: u8 = 3;
/// One H.264 access unit (Annex-B): `[4][kind u8][au]`, kind 1 = IDR
/// (carries SPS/PPS), kind 2 = delta frame.
pub const FRAME_VIDEO_H264: u8 = 4;

/// Video codec selection (`Hub.codec`): JPEG dirty-tile pipeline or the
/// H.264 (OpenH264) full-frame pipeline decoded via WebCodecs.
pub const CODEC_JPEG: u8 = 0;
pub const CODEC_H264: u8 = 1;

/// Wire string for a codec, used in `meta` and the `codec` control message.
pub fn codec_name(codec: u8) -> &'static str {
    if codec == CODEC_H264 {
        "h264"
    } else {
        "jpeg"
    }
}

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
    /// Recent chat send times for the viewer flood gate (`allow_chat`).
    pub chat_times: Mutex<VecDeque<Instant>>,
    /// Recent nickname-change times (`allow_nick`).
    pub nick_times: Mutex<VecDeque<Instant>>,
    /// The hello (OS · browser identification) is honoured once per
    /// connection: every repeat would re-announce the join to the chat room
    /// and re-log the identification.
    pub hello_seen: AtomicBool,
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

    /// Flood gate for viewer chat: at most `CHAT_RATE_MAX` messages per
    /// `CHAT_RATE_WINDOW`. Host messages never pass through here.
    pub fn allow_chat(&self) -> bool {
        Self::flood_gate(
            &mut self.chat_times.lock().unwrap(),
            CHAT_RATE_MAX,
            CHAT_RATE_WINDOW,
        )
    }

    /// Flood gate for nickname changes (`NICK_RATE_MAX` per
    /// `NICK_RATE_WINDOW`): each accepted change is announced to the room.
    pub fn allow_nick(&self) -> bool {
        Self::flood_gate(
            &mut self.nick_times.lock().unwrap(),
            NICK_RATE_MAX,
            NICK_RATE_WINDOW,
        )
    }

    /// Sliding-window gate over recent event times; records the event when
    /// it is admitted.
    fn flood_gate(times: &mut VecDeque<Instant>, max: usize, window: Duration) -> bool {
        let now = Instant::now();
        while let Some(front) = times.front() {
            if now.duration_since(*front) > window {
                times.pop_front();
            } else {
                break;
            }
        }
        if times.len() >= max {
            return false;
        }
        times.push_back(now);
        true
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
    /// Recent chat messages (ring buffer) served to late joiners and polled
    /// by the host UI; live messages ride the control broadcast.
    pub chat_log: Mutex<VecDeque<ChatMsg>>,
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
    /// A viewer rebuilt its canvas and asked for a keyframe (`resend`): the
    /// capture loop emits a fresh one from its last frame at its next
    /// iteration — even on a static desktop, where no captured frame would
    /// trigger one — and clears the flag.
    pub keyframe_requested: AtomicBool,
    /// ABR ladder ceilings, written by the controller task. The effective
    /// stream parameters are min(user setting, ladder value) read at the
    /// point of use, so the UI sliders keep working at every level.
    pub ladder_fps: AtomicU32,
    pub ladder_quality: AtomicU32,
    pub ladder_max_width: AtomicU32,
    /// Current ABR level (0 = unconstrained). Broadcast to viewers so their
    /// "slow network" hint reflects an actual downgrade, never the static
    /// resolution cap that also applies on a healthy link.
    pub ladder_level: AtomicU32,
    /// Cumulative count of encoded video messages (keyframes + tile batches).
    pub frames_sent: AtomicU32,
    /// Video codec in use: `CODEC_JPEG` (dirty-tile JPEG) or `CODEC_H264`
    /// (full-frame H.264 via OpenH264, decoded with WebCodecs on viewers).
    /// Switching is host-driven (quality page) and also broadcast as a
    /// `codec` control message so live viewers swap pipelines in place.
    pub codec: AtomicU8,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Hub {
    pub fn new(fps: u32, quality: u32, audio_on: bool, cursor_on: bool) -> Self {
        // Video cap 16: enough slack to absorb short bursts (viewer joins
        // emit keyframes, busy scenes emit dense tile batches) without
        // overflowing the moment a subscriber's TCP write stalls. Overflow
        // skips still bound latency, but the ABR must not read every such
        // skip as congestion — see the loosened health thresholds there.
        let (video_tx, _) = broadcast::channel(16);
        let (audio_tx, _) = broadcast::channel(64);
        let (control_tx, _) = broadcast::channel(32);
        Self {
            video: video_tx,
            audio: audio_tx,
            control: control_tx,
            viewers: Mutex::new(Vec::new()),
            next_viewer_id: AtomicUsize::new(1),
            logs: Mutex::new(VecDeque::new()),
            chat_log: Mutex::new(VecDeque::new()),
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
            keyframe_requested: AtomicBool::new(false),
            ladder_fps: AtomicU32::new(60), // unconstrained until ABR lowers it
            ladder_quality: AtomicU32::new(100),
            ladder_max_width: AtomicU32::new(STREAM_MAX_WIDTH),
            ladder_level: AtomicU32::new(0),
            frames_sent: AtomicU32::new(0),
            codec: AtomicU8::new(CODEC_JPEG),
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
        // Delegate to meta_json so both paths always carry the same fields
        // (this one previously drifted and dropped the ABR level).
        self.push_control(self.meta_json());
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

    /// Append a chat message to the ring buffer and broadcast it to every
    /// viewer on the control channel. Timestamps are strictly monotonic so
    /// the host UI's `chat_since` polling can never skip or double-show one.
    pub fn push_chat(&self, role: &str, from: String, text: String) -> ChatMsg {
        self.push_chat_ex(role, from, text, None, None)
    }

    /// System event with a client-localized rendering `kind` (`nick_set` /
    /// `nick_change`): `from` labels the actor, `ip` carries their address.
    pub fn push_system(&self, kind: &str, from: String, ip: Option<String>, text: String) -> ChatMsg {
        self.push_chat_ex("system", from, text, Some(kind.to_string()), ip)
    }

    fn push_chat_ex(
        &self,
        role: &str,
        from: String,
        text: String,
        kind: Option<String>,
        ip: Option<String>,
    ) -> ChatMsg {
        let mut log = self.chat_log.lock().unwrap();
        let last_ts = log.back().map(|m| m.ts).unwrap_or(0);
        let msg = ChatMsg {
            ts: now_ms().max(last_ts.saturating_add(1)),
            role: role.to_string(),
            from,
            text,
            kind,
            ip,
        };
        log.push_back(msg.clone());
        while log.len() > MAX_CHAT_LOG {
            log.pop_front();
        }
        drop(log);
        let mut json = serde_json::json!({
            "type": "chat",
            "ts": msg.ts,
            "role": msg.role,
            "from": msg.from,
            "text": msg.text,
        });
        if let Some(k) = &msg.kind {
            json["kind"] = serde_json::json!(k);
        }
        if let Some(a) = &msg.ip {
            json["ip"] = serde_json::json!(a);
        }
        self.push_control(json.to_string());
        msg
    }

    /// Chat messages newer than `ts` (pass 0 for the whole ring buffer).
    pub fn chat_since(&self, ts: u64) -> Vec<ChatMsg> {
        self.chat_log
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.ts > ts)
            .cloned()
            .collect()
    }

    /// Serialize the current meta object (used as the first WS message).
    pub fn meta_json(&self) -> String {        let share = self.share.lock().unwrap();
        let json = serde_json::json!({
            "type": "meta",
            "sharing": share.sharing,
            "display": share.display,
            "fps": self.fps.load(Ordering::Relaxed),
            "audio": self.audio_on.load(Ordering::Relaxed),
            "abr": self.ladder_level.load(Ordering::Relaxed),
            "codec": codec_name(self.codec.load(Ordering::Relaxed)),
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

#[cfg(test)]
mod chat_tests {
    use super::*;

    #[test]
    fn chat_log_is_ring_buffered_with_monotonic_ts() {
        let hub = Hub::new(30, 80, true, true);
        for i in 0..MAX_CHAT_LOG + 20 {
            hub.push_chat("viewer", format!("v{i}"), format!("m{i}"));
        }
        let log = hub.chat_log.lock().unwrap();
        assert_eq!(log.len(), MAX_CHAT_LOG);
        // Strictly increasing: the poller's ts>lastTs filter stays correct
        // even when several messages land within the same millisecond.
        let ts: Vec<u64> = log.iter().map(|m| m.ts).collect();
        for w in ts.windows(2) {
            assert!(w[0] < w[1]);
        }
        drop(log);
        // Everything below the cap is dropped, so `since(0)` returns the cap.
        assert_eq!(hub.chat_since(0).len(), MAX_CHAT_LOG);
        let newest = hub.chat_log.lock().unwrap().back().unwrap().clone();
        let tail = hub.chat_since(newest.ts);
        assert!(tail.is_empty());
        let prev = newest.ts - 1;
        assert_eq!(hub.chat_since(prev).len(), 1);
    }

    #[test]
    fn viewer_chat_flood_gate_slides() {
        let entry = ViewerEntry {
            id: 1,
            os: Mutex::new(String::new()),
            browser: Mutex::new(String::new()),
            addr: "192.168.0.9".into(),
            nick: Mutex::new(String::new()),
            chat_times: Mutex::new(VecDeque::new()),
            nick_times: Mutex::new(VecDeque::new()),
            hello_seen: AtomicBool::new(false),
            audio_on: AtomicBool::new(true),
            latency_ms: AtomicU32::new(0),
            since_ms: 0,
            arrived_total: AtomicU32::new(0),
            painted_total: AtomicU32::new(0),
            dropped_total: AtomicU32::new(0),
            bytes_total: AtomicU64::new(0),
            lagged_total: AtomicU32::new(0),
            kick: tokio::sync::mpsc::unbounded_channel().0,
        };
        for _ in 0..CHAT_RATE_MAX {
            assert!(entry.allow_chat());
        }
        assert!(!entry.allow_chat()); // window full
        // Backdating every send time past the window frees the gate again.
        *entry.chat_times.lock().unwrap() = {
            let mut old = VecDeque::new();
            old.push_back(Instant::now() - CHAT_RATE_WINDOW - Duration::from_secs(1));
            old
        };
        assert!(entry.allow_chat());
    }

    #[test]
    fn system_nick_messages_carry_kind_and_ip() {
        let hub = Hub::new(30, 80, true, true);
        // First-time set: actor labeled by the IP, no separate ip field.
        let m = hub.push_system("nick_set", "192.168.0.9".into(), None, "bob".into());
        let j = serde_json::to_value(&m).unwrap();
        assert_eq!(j["role"], "system");
        assert_eq!(j["kind"], "nick_set");
        assert_eq!(j["from"], "192.168.0.9");
        assert_eq!(j["text"], "bob");
        assert!(j.get("ip").is_none());
        // Change: actor is the old nick, the address rides the ip field.
        let m = hub.push_system(
            "nick_change",
            "bob".into(),
            Some("192.168.0.9".into()),
            "bobby".into(),
        );
        let j = serde_json::to_value(&m).unwrap();
        assert_eq!(j["kind"], "nick_change");
        assert_eq!(j["from"], "bob");
        assert_eq!(j["ip"], "192.168.0.9");
        assert_eq!(j["text"], "bobby");
        // Both are visible through the incremental poll like any chat line.
        assert_eq!(hub.chat_since(0).len(), 2);
    }

    /// Client-supplied OS / browser labels are cut to MAX_AGENT_LEN
    /// characters (never bytes, so multi-byte text cannot be split), and
    /// short labels pass through untouched.
    #[test]
    fn agent_labels_are_clipped_on_char_boundaries() {
        assert_eq!(clip_agent("Chrome"), "Chrome");
        assert_eq!(clip_agent(""), "");
        let long: String = std::iter::repeat('x').take(MAX_AGENT_LEN + 40).collect();
        assert_eq!(clip_agent(&long).chars().count(), MAX_AGENT_LEN);
        // "中文" is 3 bytes per char; the cut must not land inside one.
        let cjk: String = std::iter::repeat('中').take(MAX_AGENT_LEN + 5).collect();
        let clipped = clip_agent(&cjk);
        assert_eq!(clipped.chars().count(), MAX_AGENT_LEN);
        assert!(clipped.chars().all(|c| c == '中'));
    }
}
