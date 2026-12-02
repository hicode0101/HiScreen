//! Tauri IPC commands. Components never `invoke()` directly — the frontend
//! wraps these in `src/lib/tauri.ts`.

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use base64::Engine as _;
use serde::Serialize;
use tauri::{AppHandle, State};

use crate::audio;
use crate::capture;
use crate::config::{AppConfig, AppState};
use crate::hub::{
    codec_name, now_ms, ChatMsg, DisplayMeta, KICK_BAN_DURATION, LogEntry, LogLevel, MAX_CHAT_LEN,
    ViewerEntry, CODEC_H264, CODEC_JPEG,
};
use crate::mic;
use crate::server;
use crate::MediaState;

#[tauri::command]
pub fn get_config(state: State<AppState>) -> AppConfig {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
pub fn save_config(
    app: AppHandle,
    state: State<AppState>,
    config: AppConfig,
) -> Result<(), String> {
    let config = config.sanitized();
    *state.config.lock().unwrap() = config.clone();
    config.save(&app)
}

/// App version from Cargo.toml, shown in the status bar and About row.
#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

// ------------------------------------------------------------- displays

#[tauri::command]
pub fn list_displays() -> Result<Vec<DisplayMeta>, String> {
    capture::list_displays().map_err(|e| e.to_string())
}

/// One downscaled JPEG frame (base64 data URL) for display thumbnails.
#[tauri::command]
pub fn capture_preview(state: State<MediaState>, display_id: usize) -> Result<String, String> {
    // While a capture session runs on this display it owns the duplication:
    // the preview is served from the session's own published thumbnails
    // instead of a second duplication (which would conflict with the live
    // capture). Previews for other displays still use the grabber —
    // duplications on distinct outputs coexist.
    if let Some(handle) = state.capture.lock().unwrap().as_ref() {
        if handle.display.id == display_id {
            let slot = handle.preview.lock().unwrap();
            return match slot.as_ref() {
                Some(jpeg) => Ok(format!(
                    "data:image/jpeg;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(jpeg)
                )),
                None => Err("capture session warming up".into()),
            };
        }
    }
    let mut slot = state.preview.lock().unwrap();
    match capture::preview_frame(&mut slot, display_id, capture::PREVIEW_MAX_WIDTH) {
        Ok(jpeg) => Ok(format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(jpeg)
        )),
        // "No frame within the deadline" means the desktop is frozen; the
        // frontend keeps showing the last thumbnail, so don't spam the log.
        Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => Err(e.to_string()),
        Err(e) => {
            // A lost desktop (locked screen, driver reset) fails every
            // attempt until it recovers — log one entry per minute at most.
            const WARN_INTERVAL_MS: u64 = 60_000;
            let now = now_ms();
            if now.saturating_sub(state.preview_warn_ms.load(Ordering::Relaxed)) > WARN_INTERVAL_MS
            {
                state.preview_warn_ms.store(now, Ordering::Relaxed);
                state.hub.log(LogLevel::Warn, format!("预览采集失败: {e}"));
            }
            Err(e.to_string())
        }
    }
}

// --------------------------------------------------------------- server

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerInfo {
    pub id: usize,
    pub nick: String,
    pub os: String,
    pub browser: String,
    pub addr: String,
    pub audio_on: bool,
    pub latency_ms: u32,
    pub connected_for_s: u64,
}

impl ViewerInfo {
    fn from_entry(e: &Arc<ViewerEntry>) -> Self {
        Self {
            id: e.id,
            nick: e.nick_ref(),
            os: e.os.lock().unwrap().clone(),
            browser: e.browser_ref(),
            addr: e.addr.clone(),
            audio_on: e.audio_on.load(Ordering::Relaxed),
            latency_ms: e.latency_ms.load(Ordering::Relaxed),
            connected_for_s: now_ms().saturating_sub(e.since_ms) / 1000,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    pub running: bool,
    pub port: u16,
    /// Primary LAN URL, e.g. `https://192.168.1.10:7870`.
    pub url: String,
    /// All reachable LAN addresses (primary first).
    pub addresses: Vec<String>,
    /// QR code of `url`, rendered as an inline SVG string.
    pub qr: String,
    pub viewers: Vec<ViewerInfo>,
    pub sharing: bool,
    pub display: Option<DisplayMeta>,
    pub fps_target: u32,
    pub audio_on: bool,
}

#[tauri::command]
pub fn server_status(state: State<MediaState>, cfg: State<AppState>) -> ServerStatus {
    let hub = &state.hub;
    let server = state.server.lock().unwrap();
    let running = server.running();
    let port = if running {
        server.port
    } else {
        cfg.config.lock().unwrap().port
    };
    let addresses = lan_addresses(port);
    let url = addresses
        .first()
        .cloned()
        .unwrap_or_else(|| format!("https://127.0.0.1:{port}"));
    let viewers = hub
        .viewers
        .lock()
        .unwrap()
        .iter()
        .map(ViewerInfo::from_entry)
        .collect();
    let share = hub.share.lock().unwrap();
    ServerStatus {
        running,
        port,
        qr: if running { server::qr_svg(&url) } else { String::new() },
        url,
        addresses,
        viewers,
        sharing: share.sharing,
        display: share.display.clone(),
        fps_target: hub.fps.load(Ordering::Relaxed),
        audio_on: hub.audio_on.load(Ordering::Relaxed),
    }
}

/// Start (or restart on a new port / changed TLS material) the embedded
/// HTTPS/WS server. Ordered so a failure never costs a working server: the
/// new material is validated first (a broken certificate pair is refused
/// while the old server keeps running), and a port *change* binds the new
/// port before the old listener is stopped (a taken port is reported with
/// the service still up).
#[tauri::command]
pub fn server_start(
    state: State<MediaState>,
    cfg: State<AppState>,
    app: AppHandle,
    port: u16,
) -> Result<(), String> {
    let port = port.clamp(1024, 65535);
    let data_dir = AppConfig::data_dir(&app)?;
    let tls = cfg.config.lock().unwrap().tls_source(&data_dir)?;
    let prepared = server::prepare(tls)?;
    let hub = state.hub.clone();
    let mut handle = state.server.lock().unwrap();
    if handle.running() && handle.port == port && handle.tls == *prepared.source() {
        return Ok(());
    }
    // Same port: the old listener has to release it before the new one can
    // bind. Different port: bind first, stop afterwards.
    if handle.running() && handle.port == port {
        handle.stop(&hub);
    }
    let new_handle = server::spawn(hub.clone(), port, prepared)?;
    handle.stop(&hub); // already stopped on a same-port restart: no-op
    hub.log(
        LogLevel::Success,
        format!(
            "网络服务已启动: {}",
            new_handle.addr.map(|a| a.to_string()).unwrap_or_default()
        ),
    );
    *handle = new_handle;
    Ok(())
}

#[tauri::command]
pub fn server_stop(state: State<MediaState>) -> Result<(), String> {
    let mut handle = state.server.lock().unwrap();
    if !handle.running() {
        return Ok(());
    }
    handle.stop(&state.hub);
    Ok(())
}

/// Push live share parameters (quality / fps / audio / cursor) into the hub
/// and re-broadcast the meta object to viewers.
#[tauri::command]
pub fn update_share_params(
    state: State<MediaState>,
    quality: u32,
    fps: u32,
    audio: bool,
    show_cursor: bool,
) {
    let hub = &state.hub;
    hub.quality.store(quality.clamp(1, 100), Ordering::Relaxed);
    hub.fps.store(fps.clamp(5, 60), Ordering::Relaxed);
    let was_on = hub.audio_on.swap(audio, Ordering::Relaxed);
    if was_on != audio {
        state.hub.log(
            LogLevel::Info,
            if audio { "音频已开启" } else { "音频已关闭" },
        );
    }
    let cursor_was = hub.cursor_on.swap(show_cursor, Ordering::Relaxed);
    if cursor_was != show_cursor {
        state.hub.log(
            LogLevel::Info,
            if show_cursor { "已显示鼠标光标" } else { "已隐藏鼠标光标" },
        );
    }
    hub.broadcast_meta();
}

/// Switch the video codec at runtime ("jpeg" | "h264"). Applies to the
/// capture loop on its next frame, clears the cached keyframe (it belongs
/// to the other codec's wire format) and tells live viewers to swap
/// pipelines. The codec is session-level: every launch starts on H.264
/// (see lib.rs) and the choice is never written to config.json.
#[tauri::command]
pub fn set_video_codec(state: State<MediaState>, codec: String) {
    let hub = &state.hub;
    let want = if codec == "h264" { CODEC_H264 } else { CODEC_JPEG };
    let old = hub.codec.swap(want, Ordering::Relaxed);
    if old != want {
        hub.last_keyframe.lock().unwrap().take();
        state
            .hub
            .log(LogLevel::Info, format!("视频编码切换为 {}", codec_name(want)));
        hub.push_control(
            serde_json::json!({ "type": "codec", "codec": codec_name(want) }).to_string(),
        );
    }
}

// ------------------------------------------------------------ microphone

/// All capture (microphone) device names for the host UI dropdown.
#[tauri::command]
pub fn list_mics() -> Result<Vec<String>, String> {
    mic::list_devices().map_err(|e| e.to_string())
}

/// Latest mic input level in dBFS × 10 (-900..=0) for the live meter.
#[tauri::command]
pub fn get_mic_level(state: State<MediaState>) -> i32 {
    state.hub.mic_level_db10.load(Ordering::Relaxed)
}

/// Apply mic settings to the live capture thread. Persistence is handled
/// separately by the frontend via save_config (mirroring share params).
#[tauri::command]
pub fn update_mic_params(state: State<MediaState>, enabled: bool, device: String, volume: u32) {
    let hub = &state.hub;
    hub.mic_gain_pct
        .store(volume.clamp(0, 200), Ordering::Relaxed);

    let device = device.trim().to_string();
    let was_on = hub.mic_on.swap(enabled, Ordering::Relaxed);
    let mut slot = state.mic.lock().unwrap();

    if enabled {
        // (Re)open the device when the thread is missing or a different
        // device was picked; a pure volume change just uses the new gain.
        let needs_restart = slot.as_ref().map(|h| h.device != device).unwrap_or(true);
        if needs_restart {
            *slot = None; // dropping the handle stops the old thread
            *slot = Some(mic::start(hub.clone(), Some(device)));
        }
        if !was_on {
            hub.log(LogLevel::Info, "麦克风已开启");
        }
    } else if was_on || slot.is_some() {
        *slot = None;
        hub.mic_level_db10.store(-900, Ordering::Relaxed);
        hub.log(LogLevel::Info, "麦克风已停用");
    }
}

// ------------------------------------------------------- connection password

/// Current connection-password state for the host UI (session-only: never
/// restored from the config, so it is only non-empty after an explicit
/// enable in this session).
#[derive(Serialize)]
pub struct PasswordState {
    pub enabled: bool,
    pub password: String,
}

/// Turn the connection password on/off. Enabling requires a 4..=6 ASCII
/// letters/digits password; it is checked by the WS auth gate in
/// server/mod.rs and never persisted.
#[tauri::command]
pub fn set_password(state: State<MediaState>, enabled: bool, password: String) -> Result<(), String> {
    let hub = &state.hub;
    if enabled {
        let pw = password.trim().to_string();
        let valid = (4..=6).contains(&pw.chars().count())
            && pw.chars().all(|c| c.is_ascii_alphanumeric());
        if !valid {
            return Err("密码需为 4~6 位英文字母或数字".into());
        }
        *hub.password.lock().unwrap() = pw;
        // (Re)enabling starts a fresh round: lift lockouts from before, so
        // the host can rescue an IP that locked itself out earlier.
        hub.pw_guard.lock().unwrap().clear_all();
        // Changing the code while the gate is already on is an edit, not a
        // fresh enable — the event log says so.
        let was_on = hub.pw_on.swap(true, Ordering::Relaxed);
        hub.log(
            LogLevel::Info,
            if was_on {
                "连接密码已修改"
            } else {
                "连接密码已开启"
            },
        );
    } else if hub.pw_on.swap(false, Ordering::Relaxed) {
        hub.log(LogLevel::Info, "连接密码已关闭");
    }
    Ok(())
}

/// Password state so the UI stays in sync after a webview reload.
#[tauri::command]
pub fn get_password_state(state: State<MediaState>) -> PasswordState {
    let enabled = state.hub.pw_on.load(Ordering::Relaxed);
    let password = if enabled {
        state.hub.password.lock().unwrap().clone()
    } else {
        String::new()
    };
    PasswordState { enabled, password }
}

// ---------------------------------------------------------------- share

#[tauri::command]
pub fn share_start(state: State<MediaState>, display_id: usize) -> Result<(), String> {
    let hub = state.hub.clone();
    stop_threads(&state);

    let handle = capture::start(hub.clone(), display_id).map_err(|e| e.to_string())?;
    let meta = handle.display.clone();
    *state.capture.lock().unwrap() = Some(handle);

    // The audio thread keeps the device open and self-gates on audio_on.
    let mut audio_slot = state.audio.lock().unwrap();
    if audio_slot.is_none() {
        *audio_slot = Some(audio::start(hub.clone()));
    }
    drop(audio_slot);

    {
        let mut share = hub.share.lock().unwrap();
        share.sharing = true;
        share.display = Some(meta.clone());
    }
    hub.broadcast_meta();
    hub.log(
        LogLevel::Success,
        format!("屏幕分享已开始: {} ({}×{})", meta.name, meta.width, meta.height),
    );
    Ok(())
}

#[tauri::command]
pub fn share_stop(state: State<MediaState>) -> Result<(), String> {
    let hub = state.hub.clone();
    stop_threads(&state);
    {
        let mut share = hub.share.lock().unwrap();
        share.sharing = false;
        share.display = None;
    }
    hub.broadcast_meta();
    hub.log(LogLevel::Info, "屏幕分享已停止");
    Ok(())
}

/// Stop capture and audio threads (drops their handles, which signal stop).
/// The preview grabber is dropped too so the display duplication is free for
/// the capture session (share_start) and rebuilt on the next preview call
/// (share_stop).
fn stop_threads(state: &MediaState) {
    *state.capture.lock().unwrap() = None;
    *state.audio.lock().unwrap() = None;
    *state.preview.lock().unwrap() = None;
}

#[tauri::command]
pub fn broadcast_notice(state: State<MediaState>, text: String, duration_secs: u64) {
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    // Clamp to a sane banner lifetime (the UI offers 5s..60min).
    let duration = duration_secs.clamp(1, 3600);
    state.hub.broadcast_notice(&text, duration);
}

#[tauri::command]
pub fn kick_viewer(state: State<MediaState>, id: usize) -> Result<(), String> {
    let kicked_ip: Option<IpAddr> = {
        let viewers = state.hub.viewers.lock().unwrap();
        match viewers.iter().find(|v| v.id == id) {
            Some(entry) => {
                let _ = entry.kick.send(());
                entry.addr.parse().ok()
            }
            None => return Err("viewer not found".into()),
        }
    };
    if let Some(ip) = kicked_ip {
        // A kicked IP is locked out of reconnecting for a while, so the
        // viewer cannot simply ride the page's auto-reconnect back in.
        state.hub.kick_bans.lock().unwrap().ban(ip, KICK_BAN_DURATION);
        state.hub.log(
            LogLevel::Warn,
            format!(
                "观众已断开，IP {ip} 在 {} 分钟内无法重连",
                KICK_BAN_DURATION.as_secs() / 60
            ),
        );
    }
    Ok(())
}

// ----------------------------------------------------------------- chat

/// Send a chat message as the host: it joins the shared ring buffer and is
/// broadcast to every viewer, and the host UI shows it via its own poll.
#[tauri::command]
pub fn chat_send(state: State<MediaState>, text: String) -> Result<(), String> {
    // Same sanitation as the viewer path (server/mod.rs): drop control
    // characters, trim, cap the length.
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(());
    }
    if text.chars().count() > MAX_CHAT_LEN {
        return Err(format!("消息过长（最多 {MAX_CHAT_LEN} 字）"));
    }
    state.hub.push_chat("host", "host".into(), text);
    Ok(())
}

/// Chat messages newer than `ts` for the host UI's incremental poll.
#[tauri::command]
pub fn chat_since(state: State<MediaState>, ts: u64) -> Vec<ChatMsg> {
    state.hub.chat_since(ts)
}

// ----------------------------------------------------------------- logs

#[tauri::command]
pub fn get_logs(state: State<MediaState>) -> Vec<LogEntry> {
    state.hub.logs.lock().unwrap().iter().cloned().collect()
}

#[tauri::command]
pub fn clear_logs(state: State<MediaState>) {
    state.hub.logs.lock().unwrap().clear();
}

/// LAN addresses the viewer URL can use; the default-route address first.
fn lan_addresses(port: u16) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ip) = server::primary_ip() {
        out.push(format!("https://{ip}:{port}"));
    }
    out
}
