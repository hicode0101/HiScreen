//! Embedded HTTPS + WebSocket server that web viewers connect to.
//!
//! Served over TLS. The default certificate is self-signed and persisted in
//! the app data directory (generated on first use): WebCodecs (the viewer's
//! H.264 hard decode) is a secure-context-only API, and a plain
//! `http://<lan-ip>` page never gets it. Browsers show their one-click
//! "certificate not trusted" override on the first visit; a CA-signed pair
//! can be configured instead (see `TlsSource::Pem`).
//!
//! Routes:
//! - `GET /`     — the self-contained viewer page (embedded below).
//! - `GET /ws`   — WebSocket carrying JSON control messages (text) and
//!                 media frames (binary, first byte = payload type).
//! - `GET /health` — trivial liveness probe.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use axum::Router;
use bytes::Bytes;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as HttpBuilder;
use hyper_util::service::TowerToHyperService;
use serde_json::json;
use tokio::sync::{broadcast, mpsc, oneshot};
use tower::ServiceExt;

mod tls;

use crate::hub::{
    clip_agent, now_ms, valid_nick, Hub, LogLevel, PwFail, ViewerEntry, MAX_CHAT_LEN,
    PW_BAN_DURATION, PW_MAX_FAILS, STREAM_MAX_WIDTH,
};

const VIEWER_HTML: &str = include_str!("viewer.html");

/// How long an unauthenticated viewer may sit on the password prompt before
/// its socket is closed (the viewer page reconnects on its own).
const AUTH_TIMEOUT: Duration = Duration::from_secs(120);
/// Grace period for draining frames after a rejected connection closes, so
/// the close completes as a FIN instead of a reset (see `close_gracefully`).
const CLOSE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Pause after a failed `accept()` before retrying: a persistent error
/// (socket exhaustion) must not turn into a hot loop.
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(200);

/// Handle to a running server instance (port + graceful shutdown trigger).
pub struct ServerHandle {
    pub port: u16,
    pub addr: Option<SocketAddr>,
    /// The TLS material this instance was started with, so `server_start`
    /// can tell a mere same-port re-apply from a certificate change.
    pub tls: TlsSource,
    shutdown: Option<oneshot::Sender<()>>,
    /// Signalled by the listener task once it has dropped its listener, so
    /// a same-port restart can bind the moment `stop` returns.
    released: Option<oneshot::Receiver<()>>,
}

impl ServerHandle {
    pub fn offline() -> Self {
        Self {
            port: 0,
            addr: None,
            tls: TlsSource::SelfSigned { store: None },
            shutdown: None,
            released: None,
        }
    }

    pub fn running(&self) -> bool {
        self.addr.is_some()
    }

    /// Trigger graceful shutdown and wait for the port to be released. The
    /// stop is logged here rather than from the listener task, so the entry
    /// always precedes the "started" line of a replacement server instead
    /// of racing it.
    pub fn stop(&mut self, hub: &Hub) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
            // A vanished task (panic) drops the sender: also "released".
            if let Some(rx) = self.released.take() {
                let _ = rx.blocking_recv();
            }
            hub.log(LogLevel::Info, "网络服务已停止");
        }
        self.addr = None;
    }
}

/// TLS material the server should present. `Pem` lets the user plug in a
/// real domain certificate (CA-signed, no browser warning on viewers);
/// `SelfSigned` is the zero-config default (one-click browser override),
/// persisted at `store` when a path is given.
#[derive(Debug, Clone, PartialEq)]
pub enum TlsSource {
    SelfSigned {
        store: Option<PathBuf>,
    },
    /// `(certificate chain PEM path, private key PEM path)`
    Pem { cert_path: String, key_path: String },
}

impl TlsSource {
    /// The app's own self-signed certificate, kept in the data directory
    /// so it survives restarts.
    pub fn self_signed_persisted(data_dir: &Path) -> Self {
        TlsSource::SelfSigned {
            store: Some(data_dir.join(tls::SELF_SIGNED_STORE)),
        }
    }
}

/// Everything `spawn` needs: the validated TLS configuration plus the
/// source it came from (kept for the handle). Building this is where bad
/// material is refused — before a running server is ever stopped.
pub struct PreparedServer {
    config: rustls::ServerConfig,
    tls: TlsSource,
}

impl PreparedServer {
    /// The material this server was prepared from (for the restart guard
    /// that tells a re-apply from a real certificate change).
    pub fn source(&self) -> &TlsSource {
        &self.tls
    }
}

/// Load the TLS material for `source` and validate it (readable files,
/// parsable PEM, certificate matching its private key). Errors carry the
/// user-facing reason.
pub fn prepare(source: TlsSource) -> Result<PreparedServer, String> {
    let (certs, key) = tls::load_material(&source)?;
    let config = tls::server_config(certs, key)?;
    Ok(PreparedServer { config, tls: source })
}

/// Bind `port` and spawn the accept loop; blocks briefly for the bind
/// result, so a taken port is reported here instead of asynchronously.
pub fn spawn(hub: Arc<Hub>, port: u16, prepared: PreparedServer) -> Result<ServerHandle, String> {
    let PreparedServer { config, tls } = prepared;
    let config = Arc::new(config);
    let (bound_tx, bound_rx) = oneshot::channel::<Result<SocketAddr, String>>();
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let (released_tx, released_rx) = oneshot::channel::<()>();
    let hub2 = hub.clone();

    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => {
                let addr = listener.local_addr().ok();
                let _ = bound_tx.send(Ok(addr.expect("bound listener has an addr")));
                listener
            }
            Err(e) => {
                let _ = bound_tx.send(Err(format!("端口 {port} 绑定失败: {e}")));
                let _ = released_tx.send(());
                return;
            }
        };
        let app = Router::new()
            .route(
                "/",
                // no-store: the page is tiny and is rebuilt into the
                // binary on every release — a cached stale viewer
                // page (missing newer features) is far worse than
                // re-fetching a few tens of KB.
                get(|| async { ([("cache-control", "no-store")], Html(VIEWER_HTML)) }),
            )
            .route("/health", get(|| async { "ok" }))
            .route("/ws", get(ws_route))
            .with_state(hub2.clone());

        let acceptor = tokio_rustls::TlsAcceptor::from(config);
        let make_service = app.into_make_service_with_connect_info::<SocketAddr>();

        let mut stop_rx = stop_rx;
        // Accept errors are routinely transient (a client resetting
        // mid-handshake, a brief socket shortage): logging one and
        // retrying is right; giving up here used to leave a server
        // that still reported "running" while accepting nothing.
        let mut last_accept_err: Option<Instant> = None;
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => match accepted {
                    Ok((tcp, remote_addr)) => {
                        last_accept_err = None;
                        // TCP_NODELAY on every connection: media frames
                        // must not sit in Nagle-sized batches (20 ms
                        // audio chunks and tile updates are latency-
                        // critical; TLS records make it worse).
                        let _ = tcp.set_nodelay(true);
                        let tls = acceptor.clone();
                        let make_service = make_service.clone();
                        tauri::async_runtime::spawn(async move {
                            // Handshake failures here are normal: a
                            // scanner, a stray plain-HTTP client, or a
                            // viewer tab that closed mid-negotiation.
                            let tls_stream = match tls.accept(tcp).await {
                                Ok(s) => s,
                                Err(_) => return,
                            };
                            let tower_service = make_service
                                .oneshot(remote_addr)
                                .await
                                .expect("infallible make service");
                            let service = TowerToHyperService::new(tower_service);
                            let _ = HttpBuilder::new(TokioExecutor::new())
                                .serve_connection_with_upgrades(
                                    TokioIo::new(tls_stream),
                                    service,
                                )
                                .await;
                        });
                    }
                    Err(e) => {
                        // One line per five seconds at most: a stuck
                        // condition retries every 200 ms.
                        let now = Instant::now();
                        let due = last_accept_err
                            .map_or(true, |t| now.duration_since(t) >= Duration::from_secs(5));
                        if due {
                            last_accept_err = Some(now);
                            hub2.log(LogLevel::Warn, format!("接受连接出错（将重试）: {e}"));
                        }
                        tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                    }
                }
            }
        }
        // The listener is closed here, before the release signal goes out:
        // a same-port restart may bind the moment `stop` returns.
        drop(listener);
        let _ = released_tx.send(());
    });

    match bound_rx.blocking_recv() {
        Ok(Ok(addr)) => Ok(ServerHandle {
            port,
            addr: Some(addr),
            tls,
            shutdown: Some(stop_tx),
            released: Some(released_rx),
        }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("服务任务意外退出".into()),
    }
}

/// Convenience for callers that have no running server to protect: prepare
/// the material, then spawn.
pub fn start(hub: Arc<Hub>, port: u16, source: TlsSource) -> Result<ServerHandle, String> {
    spawn(hub, port, prepare(source)?)
}

/// ABR quality-ladder table: `(fps, quality, max_width)` ceilings per level.
/// L0 is "the user's own settings" — the hub starts there (60 fps / 100 %
/// ceilings, `Hub::new`) and the UI sliders show exactly those, so stepping
/// back up to L0 must restore them; an L0 below the user's settings would
/// silently cap a 60 fps / 100 % session after a single ABR round trip.
/// Ordered by perceptual cost: JPEG quality drops first (a gradual softness,
/// the cheapest trade), then fps (mild jerkiness), and only last the
/// resolution (an upscale blur). Resolution stays at the display cap through
/// L2 so a network wobble costs sharpness, never layout size.
const LADDER: [(u32, u32, u32); 5] = [
    (60, 100, STREAM_MAX_WIDTH),
    (30, 70, STREAM_MAX_WIDTH),
    (20, 55, STREAM_MAX_WIDTH),
    (15, 45, 1280),
    (10, 35, 960),
];

/// Window (seconds) between ABR evaluations; a downgrade needs this many
/// consecutive bad windows, an upgrade more (hysteresis against flapping).
const ABR_TICK: u64 = 2;
const ABR_DOWN_AFTER: u32 = 3;
const ABR_UP_AFTER: u32 = 4;

/// Adaptive bitrate controller: watches the viewers' reported counters
/// (arrived/painted/bytes) plus server-side broadcast lag, and steps the
/// quality ladder so a weak link keeps flowing instead of starving. Purely
/// reactive: screens that barely change never trigger a downgrade. Spawned
/// once at app start (not per server start) so restarts can't stack copies.
pub async fn abr_controller(hub: Arc<Hub>) {
    use std::collections::HashMap;

    #[derive(Default)]
    struct Sample {
        arrived: u32,
        painted: u32,
        bytes: u64,
        lagged: u32,
        frames: u32,
    }

    let mut prev: HashMap<usize, Sample> = HashMap::new();
    let mut level = 0usize;
    let mut good = 0u32;
    let mut bad = 0u32;
    let mut tick = tokio::time::interval(Duration::from_secs(ABR_TICK));

    loop {
        tick.tick().await;

        let frames_now = hub.frames_sent.load(Ordering::Relaxed);
        let viewers = hub.viewers.lock().unwrap().clone();
        // Nobody is watching: back to L0 right away. Otherwise the last
        // weak link's level lingers, and the next viewer to join starts on
        // a degraded stream that takes tens of seconds to climb back.
        if viewers.is_empty() {
            prev.clear();
            good = 0;
            bad = 0;
            if level != 0 {
                level = 0;
                apply_ladder(&hub, level, 0);
            }
            continue;
        }
        let mut unhealthy = false;
        let mut win_bytes = 0u64;
        for v in &viewers {
            let s = Sample {
                arrived: v.arrived_total.load(Ordering::Relaxed),
                painted: v.painted_total.load(Ordering::Relaxed),
                bytes: v.bytes_total.load(Ordering::Relaxed),
                lagged: v.lagged_total.load(Ordering::Relaxed),
                frames: frames_now,
            };
            let last = prev.entry(v.id).or_default();
            let d_arrived = s.arrived.saturating_sub(last.arrived);
            let d_painted = s.painted.saturating_sub(last.painted);
            let d_lagged = s.lagged.saturating_sub(last.lagged);
            let d_frames = s.frames.saturating_sub(last.frames);
            win_bytes += s.bytes.saturating_sub(last.bytes);
            *last = s;

            // Health checks only matter while content is actually flowing
            // (≥5 encoded video messages per second). The thresholds are
            // deliberately loose: short bursts (viewer joins, dense tile
            // batches, the viewer's intentional supersede-drops) must not
            // read as congestion — only sustained starvation may step the
            // ladder down, otherwise quality oscillates on any link.
            if d_frames >= ABR_TICK as u32 * 5 {
                let sent_fps = d_frames / ABR_TICK as u32;
                let arrived_fps = d_arrived / ABR_TICK as u32;
                let painted_fps = d_painted / ABR_TICK as u32;
                // Server skipped frames for this viewer (link saturated) —
                // a couple of overflow skips is noise, sustained skipping
                // is not.
                if d_lagged > 8 {
                    unhealthy = true;
                }
                // The link cannot carry what we produce (sustained).
                if arrived_fps * 2 < sent_fps {
                    unhealthy = true;
                }
                // The viewer cannot decode what it receives (sustained,
                // meaningful volume — supersede-drops during bursts are by
                // design and stay below this bar).
                if arrived_fps >= 10 && painted_fps * 2 < arrived_fps {
                    unhealthy = true;
                }
            }
        }
        let ids: std::collections::HashSet<usize> = viewers.iter().map(|v| v.id).collect();
        prev.retain(|id, _| ids.contains(id));

        if unhealthy {
            good = 0;
            bad += 1;
            if bad >= ABR_DOWN_AFTER {
                if level + 1 < LADDER.len() {
                    level += 1;
                    apply_ladder(&hub, level, win_bytes);
                }
                bad = 0;
            }
        } else {
            bad = 0;
            good += 1;
            if good >= ABR_UP_AFTER && level > 0 {
                level -= 1;
                good = 0;
                apply_ladder(&hub, level, win_bytes);
            }
        }
    }
}

/// Write the ladder level's ceilings into the hub (the capture loop reads
/// min(user, ladder) at the point of use) and log the change. `win_bytes`
/// is the bytes the viewers received during the last window, included in
/// the log line so the host can see the measured link throughput.
fn apply_ladder(hub: &Hub, level: usize, win_bytes: u64) {
    let (fps, quality, max_width) = LADDER[level];
    hub.ladder_fps.store(fps, Ordering::Relaxed);
    hub.ladder_quality.store(quality, Ordering::Relaxed);
    hub.ladder_max_width.store(max_width, Ordering::Relaxed);
    hub.ladder_level.store(level as u32, Ordering::Relaxed);
    // Tell every viewer about the actual downgrade: their "slow network"
    // hint must react to the ABR leaving level 0, never to the resolution
    // being capped (that also happens by design on a healthy link).
    hub.push_control(
        serde_json::json!({ "type": "quality", "level": level }).to_string(),
    );
    let mbps = (win_bytes as f64 / ABR_TICK as f64) * 8.0 / 1e6;
    hub.log(
        LogLevel::Info,
        format!(
            "自适应画质 L{level}: ≤{fps}fps, 质量≤{quality}, 宽≤{max_width}px (实测带宽 {mbps:.1} Mbps)"
        ),
    );
}

/// Best-effort local address discovery via the default route (no packets
/// are actually sent by a UDP "connect").
pub fn primary_ip() -> Option<IpAddr> {
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
        if s.connect("8.8.8.8:80").is_ok() {
            if let Ok(a) = s.local_addr() {
                if !a.ip().is_loopback() {
                    return Some(a.ip());
                }
            }
        }
    }
    None
}

/// Render a QR code as an inline SVG string.
pub fn qr_svg(text: &str) -> String {
    use qrcode::render::svg;
    qrcode::QrCode::new(text)
        .map(|code| {
            code.render::<svg::Color>()
                .min_dimensions(200, 200)
                .dark_color(svg::Color("#1b1b1b"))
                .light_color(svg::Color("#ffffff"))
                .build()
        })
        .unwrap_or_default()
}

/// Cross-site WebSocket hijacking guard. Browsers send `Origin` with every
/// WebSocket handshake and enforce no same-origin policy on it, so without
/// this check any web page opened on the LAN (or on the host itself) could
/// connect to `/ws` and receive the screen. The viewer page is served from
/// this very server, so its origin's authority equals the request's host;
/// everything else is refused. Requests without an `Origin` header (curl
/// and other non-browser clients) are left alone.
fn ws_origin_allowed(origin: Option<&str>, host: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    // Browsers always send a serialised origin (scheme://host[:port]); a
    // bare "null" (sandboxed frame, file://) or anything unparsable is not
    // our page.
    let Ok(origin) = origin.parse::<axum::http::Uri>() else {
        return false;
    };
    let Some(origin) = origin.authority().map(|a| a.as_str().to_ascii_lowercase()) else {
        return false;
    };
    let Ok(host) = host.unwrap_or_default().parse::<Authority>() else {
        return false;
    };
    origin == host.as_str().to_ascii_lowercase()
}

async fn ws_route(
    ws: WebSocketUpgrade,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let origin = headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok());
    let host = headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok());
    if !ws_origin_allowed(origin, host) {
        // Rate-limited: a page that keeps retrying must not flood the log.
        static LAST_WARN_MS: AtomicU64 = AtomicU64::new(0);
        let now = now_ms();
        if now.saturating_sub(LAST_WARN_MS.load(Ordering::Relaxed)) >= 5_000 {
            LAST_WARN_MS.store(now, Ordering::Relaxed);
            hub.log(
                LogLevel::Warn,
                format!("已拒绝跨站 WebSocket 连接（来源 {}）: {}", origin.unwrap_or("-"), addr.ip()),
            );
        }
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    ws.on_upgrade(move |socket| viewer_socket(socket, hub, addr.ip()))
}

async fn viewer_socket(socket: WebSocket, hub: Arc<Hub>, ip: IpAddr) {
    let (mut sink, mut stream) = socket.split();

    // An IP the host kicked is rejected outright for a while: the remaining
    // lockout is the only state consulted (the password gate never runs),
    // and the reply goes out before anything else happens.
    // (Bind first — a lock() temporary would otherwise be held across the
    // await below, making the future !Send.)
    let kick_secs = hub.kick_bans.lock().unwrap().ban_left_secs(&ip);
    if let Some(secs) = kick_secs {
        hub.log(
            LogLevel::Warn,
            format!("已被断开的观众尝试重连，拒绝: {ip}（剩 {secs} 秒）"),
        );
        let msg = json!({ "type": "auth_banned", "secs": secs, "reason": "kick" }).to_string();
        if sink.send(Message::text(msg)).await.is_ok() {
            close_gracefully(&mut sink, &mut stream).await;
        }
        return;
    }

    // Connection-password gate: viewers register (and appear in the host UI)
    // only after presenting the password, so unauthenticated sockets never
    // receive frames or count towards the audience list.
    if hub.pw_on.load(Ordering::Relaxed) {
        // An IP that exhausted its attempts is locked out: connections are
        // dropped outright without the password ever being consulted.
        // (Bind first — a lock() temporary would otherwise be held across
        // the await below, making the future !Send.)
        let ban_secs = hub.pw_guard.lock().unwrap().ban_left_secs(&ip);
        if let Some(secs) = ban_secs {
            hub.log(LogLevel::Warn, format!("IP 已被锁定，拒绝连接: {ip}"));
            let msg = json!({ "type": "auth_banned", "secs": secs }).to_string();
            if sink.send(Message::text(msg)).await.is_ok() {
                close_gracefully(&mut sink, &mut stream).await;
            }
            return;
        }
        let need = json!({ "type": "need_auth" }).to_string();
        if sink.send(Message::text(need)).await.is_err() {
            return;
        }
        if !auth_gate(&hub, &mut sink, &mut stream, ip).await {
            close_gracefully(&mut sink, &mut stream).await;
            return;
        }
    }

    let id = hub.next_viewer_id.fetch_add(1, Ordering::Relaxed);
    let (kick_tx, mut kick_rx) = mpsc::unbounded_channel::<()>();
    // Replies produced by the reader half (pongs) go through here so the
    // single writer loop stays the only socket writer.
    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<Message>();

    let entry = Arc::new(ViewerEntry {
        id,
        os: Mutex::new(String::new()),
        browser: Mutex::new(String::new()),
        addr: ip.to_string(),
        nick: Mutex::new(String::new()),
        chat_times: Mutex::new(std::collections::VecDeque::new()),
        nick_times: Mutex::new(std::collections::VecDeque::new()),
        hello_seen: AtomicBool::new(false),
        audio_on: AtomicBool::new(true),
        latency_ms: AtomicU32::new(0),
        since_ms: now_ms(),
        arrived_total: AtomicU32::new(0),
        painted_total: AtomicU32::new(0),
        dropped_total: AtomicU32::new(0),
        bytes_total: AtomicU64::new(0),
        lagged_total: AtomicU32::new(0),
        kick: kick_tx,
    });
    hub.viewers.lock().unwrap().push(entry.clone());
    hub.log(LogLevel::Info, format!("观众加入: {ip}"));

    let mut video = hub.video.subscribe();
    let mut audio = hub.audio.subscribe();
    let mut control = hub.control.subscribe();

    if sink
        .send(Message::text(hub.meta_json()))
        .await
        .is_err()
    {
        remove_viewer(&hub, &entry);
        return;
    }
    // Seed a mid-session joiner with the newest keyframe. The broadcast
    // subscription above already buffers every tile update from this moment,
    // and those reconstruct on top of the keyframe state — so the joiner's
    // picture is complete even if the desktop never changes again.
    if hub.share.lock().unwrap().sharing {
        let kf = hub.last_keyframe.lock().unwrap().clone();
        if let Some(kf) = kf {
            if sink.send(Message::Binary(Bytes::from_owner(kf))).await.is_err() {
                remove_viewer(&hub, &entry);
                return;
            }
        }
    }
    // Recent chat so a late joiner (or a reconnecting one) sees the
    // conversation so far; the page replaces its local list with this.
    let history = hub.chat_since(0);
    if !history.is_empty() {
        let msg = json!({ "type": "chat_history", "items": history }).to_string();
        if sink.send(Message::text(msg)).await.is_err() {
            remove_viewer(&hub, &entry);
            return;
        }
    }

    let mut ping = tokio::time::interval(Duration::from_secs(2));
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            maybe = stream.next() => {
                match maybe {
                    Some(Ok(Message::Text(txt))) => {
                        handle_control(&hub, &entry, txt.as_str(), &reply_tx);
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {} // protocol-level ping/pong handled by axum
                    Some(Err(_)) => break,
                }
            }
            reply = reply_rx.recv() => {
                match reply {
                    Some(m) => if sink.send(m).await.is_err() { break },
                    None => break,
                }
            }
            frame = video.recv() => {
                match frame {
                    Ok(f) => {
                        if sink.send(Message::Binary(Bytes::from_owner(f))).await.is_err() { break }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        entry.lagged_total.fetch_add(n.min(9_999) as u32, Ordering::Relaxed);
                        continue;
                    }
                    Err(_) => break,
                }
            }
            chunk = audio.recv() => {
                match chunk {
                    Ok(c) => {
                        if sink.send(Message::Binary(Bytes::from_owner(c))).await.is_err() { break }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        entry.lagged_total.fetch_add(n.min(9_999) as u32, Ordering::Relaxed);
                        continue;
                    }
                    Err(_) => break,
                }
            }
            ctl = control.recv() => {
                match ctl {
                    Ok(c) => {
                        if sink.send(Message::text(c)).await.is_err() { break }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            _ = ping.tick() => {
                let t = now_ms();
                let msg = json!({ "type": "ping", "t": t }).to_string();
                if sink.send(Message::text(msg)).await.is_err() { break }
            }
            _ = kick_rx.recv() => break,
        }
    }

    remove_viewer(&hub, &entry);
    let _ = sink.close().await;
}

/// Close the socket and briefly drain incoming frames. Dropping a socket
/// with unread client data makes the OS send a TCP reset instead of a FIN,
/// and resets wipe buffered received data on the peer — a rejection reply
/// sent right before closing would never reach the viewer (observed as
/// close code 1006 with no message). Draining lets the close handshake
/// complete normally.
async fn close_gracefully(
    sink: &mut SplitSink<WebSocket, Message>,
    stream: &mut SplitStream<WebSocket>,
) {
    let _ = sink.close().await;
    let _ = tokio::time::timeout(CLOSE_DRAIN_TIMEOUT, async {
        while stream.next().await.is_some() {}
    })
    .await;
}

/// Ask the viewer for the connection password and wait for a matching
/// `auth` message. Failure counts and bans are tracked per IP on the hub,
/// so they survive reconnects; a correct answer wipes the count. Returns
/// true once the viewer may proceed to registration; false means the
/// socket should be dropped unregistered.
async fn auth_gate(
    hub: &Hub,
    sink: &mut SplitSink<WebSocket, Message>,
    stream: &mut SplitStream<WebSocket>,
    ip: IpAddr,
) -> bool {
    loop {
        let msg = match tokio::time::timeout(AUTH_TIMEOUT, stream.next()).await {
            Ok(Some(m)) => m,
            Ok(None) => return false, // socket closed by the viewer
            Err(_) => {
                hub.log(LogLevel::Warn, format!("观众密码输入超时，已断开: {ip}"));
                return false;
            }
        };
        match msg {
            Ok(Message::Text(txt)) => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(txt.as_str()) else {
                    continue;
                };
                if v.get("type").and_then(|t| t.as_str()) != Some("auth") {
                    continue; // hello/ping before auth carry no privileges
                }
                let attempt = v.get("pw").and_then(|x| x.as_str()).unwrap_or("");
                let expected = hub.password.lock().unwrap().clone();
                if !expected.is_empty() && attempt == expected {
                    // Success wipes the IP's failure record.
                    hub.pw_guard.lock().unwrap().clear_fails(&ip);
                    let ok = json!({ "type": "auth_ok" }).to_string();
                    if sink.send(Message::text(ok)).await.is_err() {
                        return false;
                    }
                    hub.log(LogLevel::Info, format!("观众密码验证通过: {ip}"));
                    return true;
                }
                // Bind before matching: a lock() temporary in the scrutinee
                // would be held across the awaits in the arms (!Send).
                let outcome = hub.pw_guard.lock().unwrap().add_fail(&ip);
                match outcome {
                    PwFail::Banned(secs) => {
                        hub.log(
                            LogLevel::Warn,
                            format!(
                                "观众密码错误次数过多，IP 已锁定 {} 分钟: {ip}",
                                PW_BAN_DURATION.as_secs() / 60
                            ),
                        );
                        let reply = json!({ "type": "auth_banned", "secs": secs }).to_string();
                        let _ = sink.send(Message::text(reply)).await;
                        return false;
                    }
                    PwFail::Counted(fails) => {
                        hub.log(
                            LogLevel::Warn,
                            format!("观众密码错误（{fails}/{PW_MAX_FAILS}）: {ip}"),
                        );
                        let reply = json!({ "type": "auth_fail", "left": PW_MAX_FAILS - fails })
                            .to_string();
                        if sink.send(Message::text(reply)).await.is_err() {
                            return false;
                        }
                    }
                }
            }
            Ok(Message::Close(_)) | Err(_) => return false,
            Ok(_) => {} // binary frames / protocol pings before auth
        }
    }
}

fn remove_viewer(hub: &Hub, entry: &Arc<ViewerEntry>) {
    hub.viewers.lock().unwrap().retain(|v| v.id != entry.id);
    // Lead with the IP so join/leave entries line up in the log; the
    // OS · browser identity follows once the hello message has filled it in.
    let os = entry.os.lock().unwrap().clone();
    let browser = entry.browser_ref();
    let who = match (os.is_empty(), browser.is_empty()) {
        (false, false) => format!(" ({os} · {browser})"),
        (true, false) => format!(" ({browser})"),
        _ => String::new(),
    };
    hub.log(LogLevel::Info, format!("观众离开: {}{who}", entry.addr));
}

/// Validate and store a viewer nickname. Rejections are logged (the viewer
/// page filters live, so a rejection there means a hand-crafted message).
/// An empty nick is the legitimate "not set" state — every fresh viewer's
/// hello carries it — so it is a silent no-op, never a warning.
fn apply_nick(hub: &Hub, entry: &Arc<ViewerEntry>, nick: &str) {
    let nick = nick.trim();
    if nick.is_empty() {
        return;
    }
    if !valid_nick(nick) {
        hub.log(
            LogLevel::Warn,
            format!("昵称不合法（已拒绝）: {:?} ({})", nick, entry.addr),
        );
        return;
    }
    *entry.nick.lock().unwrap() = nick.to_string();
    hub.log(LogLevel::Info, format!("观众昵称: {nick} ({})", entry.addr));
}

/// Interpret one control message from a viewer.
fn handle_control(
    hub: &Hub,
    entry: &Arc<ViewerEntry>,
    text: &str,
    reply_tx: &mpsc::UnboundedSender<Message>,
) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return;
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("hello") => {
            // Honoured once per connection: every repeat would re-announce
            // the join to the whole chat room and re-log the identification.
            if entry.hello_seen.swap(true, Ordering::Relaxed) {
                return;
            }
            // Client-supplied labels: cut to a sane length before they reach
            // the host UI tooltips and the log.
            let os = clip_agent(v.get("os").and_then(|x| x.as_str()).unwrap_or("Unknown"));
            let browser = clip_agent(v.get("browser").and_then(|x| x.as_str()).unwrap_or("Browser"));
            // The viewer page restores a saved nickname on reconnect and
            // sends it with the hello — same rules as the mid-session change.
            if let Some(nick) = v.get("nick").and_then(|x| x.as_str()) {
                apply_nick(hub, entry, nick);
            }
            hub.log(LogLevel::Info, format!("观众识别: {os} · {browser} ({})", entry.addr));
            *entry.os.lock().unwrap() = os;
            *entry.browser.lock().unwrap() = browser;
            // Connection established: announce the join to the whole chat
            // room. The name follows the just-applied nickname, falling back
            // to the IP; clients render the localized welcome line.
            let who = {
                let nick = entry.nick_ref();
                if nick.is_empty() {
                    entry.addr.clone()
                } else {
                    nick
                }
            };
            hub.push_chat("system", who, String::new());
        }
        Some("nick") => {
            // Flood gate first: every accepted change is announced to the
            // whole room and logged, so a viewer must not spray them.
            if !entry.allow_nick() {
                return;
            }
            let nick = v.get("nick").and_then(|x| x.as_str()).unwrap_or("");
            let old = entry.nick_ref().to_string();
            apply_nick(hub, entry, nick);
            let new = entry.nick_ref();
            if new == old || new.is_empty() {
                // Unchanged (reconnect resend) or rejected — nothing to say.
                return;
            }
            // Announce nickname activity to the chat room; clients render
            // the localized line. First-time sets are labeled by the IP,
            // changes carry the previous nick plus the address.
            if old.is_empty() {
                hub.push_system("nick_set", entry.addr.clone(), None, new.to_string());
            } else {
                hub.push_system(
                    "nick_change",
                    old,
                    Some(entry.addr.clone()),
                    new.to_string(),
                );
            }
        }
        Some("chat") => {
            // Trim, strip control characters, cap the length; emoji are
            // plain text and pass through untouched.
            let raw = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
            let text: String = raw.chars().filter(|c| !c.is_control()).collect();
            let text = text.trim().to_string();
            if text.is_empty() || text.chars().count() > MAX_CHAT_LEN {
                return;
            }
            if !entry.allow_chat() {
                let msg = json!({ "type": "chat_err", "reason": "rate" }).to_string();
                let _ = reply_tx.send(Message::text(msg));
                return;
            }
            // The sender's nickname labels the message; fall back to the IP
            // while none is set.
            let from = {
                let nick = entry.nick_ref();
                if nick.is_empty() {
                    entry.addr.clone()
                } else {
                    nick
                }
            };
            hub.push_chat("viewer", from, text);
        }
        Some("resend") => {
            // The viewer recreated its canvas backing store (fullscreen
            // toggle, window resize) and needs a full frame. Ask the capture
            // loop for a keyframe of its most recent frame instead of
            // unicasting the cache: the cache predates every tile update
            // since the last keyframe (stale on a static desktop), and for
            // H.264 it is an *old* IDR — the deltas that follow it were
            // encoded against later pictures, so re-feeding it would
            // corrupt the picture until the next scheduled IDR. The capture
            // loop broadcasts a fresh keyframe at its next iteration.
            if hub.share.lock().unwrap().sharing {
                hub.keyframe_requested.store(true, Ordering::Relaxed);
            }
        }
        Some("ping") => {
            // Client-initiated latency probe: echo the timestamp back.
            let t = v.get("t").cloned().unwrap_or(serde_json::Value::Null);
            let msg = json!({ "type": "pong", "t": t }).to_string();
            let _ = reply_tx.send(Message::text(msg));
        }
        Some("pong") => {
            if let Some(t) = v.get("t").and_then(|x| x.as_u64()) {
                let rtt = now_ms().saturating_sub(t).min(99_999) as u32;
                entry.latency_ms.store(rtt, Ordering::Relaxed);
            }
        }
        Some("stats") => {
            if let Some(l) = v.get("latency").and_then(|x| x.as_u64()) {
                entry.latency_ms.store(l.min(99_999) as u32, Ordering::Relaxed);
            }
            if let Some(a) = v.get("audio").and_then(|x| x.as_bool()) {
                entry.audio_on.store(a, Ordering::Relaxed);
            }
            // Per-second viewer deltas accumulate into the ABR counters.
            if let Some(n) = v.get("arrived").and_then(|x| x.as_u64()) {
                entry.arrived_total.fetch_add(n.min(9_999) as u32, Ordering::Relaxed);
            }
            if let Some(n) = v.get("painted").and_then(|x| x.as_u64()) {
                entry.painted_total.fetch_add(n.min(9_999) as u32, Ordering::Relaxed);
            }
            if let Some(n) = v.get("dropped").and_then(|x| x.as_u64()) {
                entry.dropped_total.fetch_add(n.min(9_999) as u32, Ordering::Relaxed);
            }
            if let Some(n) = v.get("bytes").and_then(|x| x.as_u64()) {
                entry.bytes_total.fetch_add(n.min(9_999_999), Ordering::Relaxed);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod nick_tests {
    use super::*;
    use std::collections::VecDeque;

    /// Minimal ViewerEntry for the handler tests (only the fields the
    /// control handlers touch matter; the counters stay zeroed).
    fn test_entry() -> Arc<ViewerEntry> {
        Arc::new(ViewerEntry {
            id: 1,
            os: Mutex::new(String::new()),
            browser: Mutex::new(String::new()),
            addr: "192.168.1.10".into(),
            nick: Mutex::new(String::new()),
            chat_times: Mutex::new(VecDeque::new()),
            nick_times: Mutex::new(VecDeque::new()),
            hello_seen: AtomicBool::new(false),
            audio_on: AtomicBool::new(true),
            latency_ms: AtomicU32::new(0),
            since_ms: now_ms(),
            arrived_total: AtomicU32::new(0),
            painted_total: AtomicU32::new(0),
            dropped_total: AtomicU32::new(0),
            bytes_total: AtomicU64::new(0),
            lagged_total: AtomicU32::new(0),
            kick: tokio::sync::mpsc::unbounded_channel().0,
        })
    }

    /// Feed one control message through the real handler (the reply channel
    /// is drained by nobody, as a closed socket would).
    fn control(hub: &Hub, entry: &Arc<ViewerEntry>, msg: serde_json::Value) {
        let (reply_tx, _reply_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
        handle_control(hub, entry, &msg.to_string(), &reply_tx);
    }

    fn log_texts(hub: &Hub) -> Vec<String> {
        hub.logs.lock().unwrap().iter().map(|l| l.msg.clone()).collect()
    }

    /// The hello is honoured once: a repeat neither re-logs the
    /// identification nor re-announces the join to the chat room (a viewer
    /// spamming hello used to flood both).
    #[test]
    fn hello_is_honoured_once_per_connection() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        let hello = |os: &str| {
            serde_json::json!({ "type": "hello", "os": os, "browser": "Chrome", "nick": "" })
        };
        control(&hub, &entry, hello("Windows"));
        control(&hub, &entry, hello("macOS"));
        control(&hub, &entry, hello("Linux"));
        assert_eq!(entry.os.lock().unwrap().as_str(), "Windows", "first hello wins");
        assert_eq!(hub.chat_since(0).len(), 1, "exactly one welcome line");
        assert_eq!(
            log_texts(&hub).iter().filter(|m| m.starts_with("观众识别")).count(),
            1
        );
    }

    /// OS / browser labels are client-supplied: a huge value is cut to
    /// MAX_AGENT_LEN characters before it is stored or logged.
    #[test]
    fn hello_labels_are_clipped() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        let long: String = std::iter::repeat('A').take(5_000).collect();
        control(&hub, &entry, serde_json::json!({ "type": "hello", "os": long, "browser": "Chrome" }));
        assert_eq!(entry.os.lock().unwrap().chars().count(), crate::hub::MAX_AGENT_LEN);
        assert!(log_texts(&hub).iter().all(|m| m.len() < 200), "log must not carry the full label");
    }

    /// Nickname changes are rate-limited like chat: the flood gate stops the
    /// fourth change inside the window before anything is announced.
    #[test]
    fn nick_changes_are_rate_limited() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        for name in ["a1", "a2", "a3", "a4"] {
            control(&hub, &entry, serde_json::json!({ "type": "nick", "nick": name }));
        }
        assert_eq!(entry.nick.lock().unwrap().as_str(), "a3", "the fourth change is dropped");
        let announces = hub
            .chat_since(0)
            .iter()
            .filter(|m| m.role == "system" && m.kind.is_some())
            .count();
        assert_eq!(announces, 3);
    }

    /// A keyframe request from a viewer reaches the capture loop (and does
    /// nothing while nothing is shared).
    #[test]
    fn resend_requests_a_fresh_keyframe_only_while_sharing() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        control(&hub, &entry, serde_json::json!({ "type": "resend" }));
        assert!(!hub.keyframe_requested.load(Ordering::Relaxed));
        hub.share.lock().unwrap().sharing = true;
        control(&hub, &entry, serde_json::json!({ "type": "resend" }));
        assert!(hub.keyframe_requested.load(Ordering::Relaxed));
    }

    /// The WebSocket endpoint only accepts connections from pages this
    /// server itself served: any other origin (a site open on the LAN that
    /// guessed the host) is refused, non-browser clients without an Origin
    /// header pass.
    #[test]
    fn ws_origin_must_match_the_host() {
        // Same host, any case, with or without the default port notation.
        assert!(ws_origin_allowed(Some("https://192.168.1.9:7870"), Some("192.168.1.9:7870")));
        assert!(ws_origin_allowed(Some("https://Screen.Example.com:7870"), Some("screen.example.com:7870")));
        // Another site, another port on the same machine, or "null".
        assert!(!ws_origin_allowed(Some("https://evil.example"), Some("192.168.1.9:7870")));
        assert!(!ws_origin_allowed(Some("https://192.168.1.9:8080"), Some("192.168.1.9:7870")));
        assert!(!ws_origin_allowed(Some("null"), Some("192.168.1.9:7870")));
        assert!(!ws_origin_allowed(Some("https://192.168.1.9:7870"), None));
        // curl & friends send no Origin.
        assert!(ws_origin_allowed(None, Some("192.168.1.9:7870")));
        assert!(ws_origin_allowed(None, None));
    }

    fn log_levels(hub: &Hub) -> Vec<LogLevel> {
        hub.logs.lock().unwrap().iter().map(|l| l.level).collect()
    }

    /// A fresh viewer's hello carries `nick: ""` — the legitimate "not set"
    /// state. It must be a silent no-op, not a "invalid nick (rejected)"
    /// warning (which used to fire on every anonymous viewer's connect).
    #[test]
    fn empty_nick_is_a_silent_noop() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        apply_nick(&hub, &entry, "");
        apply_nick(&hub, &entry, "   ");
        assert_eq!(entry.nick.lock().unwrap().as_str(), "");
        assert!(
            log_levels(&hub).into_iter().all(|l| l != LogLevel::Warn),
            "empty nick must not log a warning"
        );
    }

    #[test]
    fn valid_nick_is_stored_with_info_log() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        apply_nick(&hub, &entry, "Tom_R-01");
        assert_eq!(entry.nick.lock().unwrap().as_str(), "Tom_R-01");
        assert!(log_levels(&hub).contains(&LogLevel::Info));
    }

    #[test]
    fn invalid_nick_warns_and_keeps_old_nick() {
        let hub = Arc::new(Hub::new(30, 85, false, false));
        let entry = test_entry();
        *entry.nick.lock().unwrap() = "old".into();
        apply_nick(&hub, &entry, "bad nickname!"); // space + '!' are invalid
        apply_nick(&hub, &entry, "way-too-long-nick");
        assert_eq!(entry.nick.lock().unwrap().as_str(), "old");
        assert_eq!(
            log_levels(&hub).into_iter().filter(|l| *l == LogLevel::Warn).count(),
            2
        );
    }
}
