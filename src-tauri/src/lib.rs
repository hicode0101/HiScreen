// The lib name follows the template convention `<ProjectName>_lib`, which is
// intentionally PascalCase to match the product name.
#![allow(non_snake_case)]

pub mod adpcm;
pub mod audio;
pub mod capture;
pub mod commands;
pub mod config;
pub mod cursor;
pub mod hub;
pub mod mic;
pub mod mic_perm;
pub mod server;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use config::AppConfig;
use hub::{Hub, LogLevel};
use server::ServerHandle;
use tauri::Manager;

use crate::config::AppState;

/// Runtime handles for the sharing subsystem: the shared hub, the HTTP/WS
/// server, the capture / audio threads (None while not sharing) and the
/// long-lived preview grabber (dropped while sharing so the stream owns the
/// display duplication).
pub struct MediaState {
    pub hub: Arc<Hub>,
    pub server: Mutex<ServerHandle>,
    pub capture: Mutex<Option<capture::CaptureHandle>>,
    pub audio: Mutex<Option<audio::AudioHandle>>,
    /// Mic capture thread; independent of the share session (also runs while
    /// idle so the host can watch the live level meter).
    pub mic: Mutex<Option<mic::MicHandle>>,
    pub preview: Mutex<Option<capture::PreviewGrabber>>,
    /// Last timestamp a preview failure was logged (rate limit: one per min).
    pub preview_warn_ms: AtomicU64,
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Load persisted settings once and share them via managed state.
            // A damaged config.json is replaced by the defaults instead of
            // failing the launch; the hub logs it as soon as it exists.
            let (cfg, cfg_warning) = AppConfig::load(app.handle())?;
            app.manage(AppState {
                config: std::sync::Mutex::new(cfg.clone()),
            });

            let hub = Arc::new(Hub::new(cfg.fps, cfg.quality, cfg.audio, cfg.showCursor));
            hub.mic_gain_pct.store(cfg.micVolume, Ordering::Relaxed);
            // Codec mode is session-level like the mic switch: every launch
            // starts on H.264 (better quality per bit; the always-on HTTPS
            // distribution makes WebCodecs available to viewers). The user
            // may switch to JPEG at runtime; the choice is not persisted.
            hub.codec.store(hub::CODEC_H264, Ordering::Relaxed);
            if let Some(warning) = cfg_warning {
                hub.log(LogLevel::Warn, warning);
            }
            app.manage(MediaState {
                hub: hub.clone(),
                server: std::sync::Mutex::new(ServerHandle::offline()),
                capture: std::sync::Mutex::new(None),
                audio: std::sync::Mutex::new(None),
                mic: std::sync::Mutex::new(None),
                preview: std::sync::Mutex::new(None),
                preview_warn_ms: AtomicU64::new(0),
            });
            // The mixer pacer idles until mic mixing (mic_on) is enabled; it
            // owns the audio broadcast so system + mic never double-send.
            audio::start_mixer(hub.clone());
            // The ABR ladder controller runs for the whole app lifetime and
            // reacts to the viewers' per-second stats reports.
            tauri::async_runtime::spawn(server::abr_controller(hub.clone()));
            // The mic always starts OFF: enabling it is a session-only choice
            // (update_mic_params), never restored from the config file.
            hub.log(LogLevel::Info, "HiScreen 已启动");

            // Bring the HTTP/WS server up before the window shows so the
            // viewer URL works right away (bind failure is non-fatal). A
            // misconfigured custom certificate skips the start entirely —
            // the server never half-starts on a bad TLS pair; the log tells
            // the user to fix the paths and apply in network settings.
            if cfg.serverAutoStart {
                let started = AppConfig::data_dir(app.handle())
                    .and_then(|dir| cfg.tls_source(&dir))
                    .and_then(|tls| server::start(hub.clone(), cfg.port, tls));
                match started {
                    Ok(handle) => {
                        let addr = handle
                            .addr
                            .map(|a| a.to_string())
                            .unwrap_or_else(|| format!("0.0.0.0:{}", cfg.port));
                        *app.state::<MediaState>().server.lock().unwrap() = handle;
                        hub.log(LogLevel::Success, format!("网络服务已启动: {addr}"));
                    }
                    Err(e) => hub.log(LogLevel::Error, format!("网络服务未启动: {e}")),
                }
            }

            // Hide the WebView2 default (browser) context menu globally.
            // Disabling it at the engine level also suppresses native menus
            // such as spellcheck suggestions.
            #[cfg(target_os = "windows")]
            {
                let main = app
                    .get_webview_window("main")
                    .expect("main window must exist");
                main.with_webview(|webview| unsafe {
                    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings6;
                    use windows::core::Interface;

                    let Ok(core) = webview.controller().CoreWebView2() else {
                        return;
                    };
                    let Ok(settings) = core.Settings() else {
                        return;
                    };
                    let Ok(settings6) = settings.cast::<ICoreWebView2Settings6>() else {
                        return;
                    };
                    let _ = settings6.SetAreDefaultContextMenusEnabled(false);
                })
                .expect("failed to disable WebView2 default context menu");
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::app_version,
            commands::list_displays,
            commands::capture_preview,
            commands::server_status,
            commands::server_start,
            commands::server_stop,
            commands::update_share_params,
            commands::set_video_codec,
            commands::list_mics,
            commands::get_mic_level,
            commands::update_mic_params,
            commands::set_password,
            commands::get_password_state,
            commands::share_start,
            commands::share_stop,
            commands::broadcast_notice,
            commands::kick_viewer,
            commands::chat_send,
            commands::chat_since,
            commands::get_logs,
            commands::clear_logs,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
