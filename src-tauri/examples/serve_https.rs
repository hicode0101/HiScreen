//! Boots the real viewer server (HTTPS) without the Tauri shell, for E2E
//! testing of the TLS + capture pipeline:
//! `cargo run --example serve_https -- [port] [codec] [cert.pem] [key.pem]`
//! Starts a REAL capture/sharing session (JPEG or H.264) on the primary
//! display, so the served viewer page exercises the full production path.
//! With cert/key paths, the server presents that domain certificate instead
//! of a self-signed one (not persisted here, unlike the app). Runs for 10
//! minutes.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use HiScreen_lib::capture;
use HiScreen_lib::hub::{Hub, CODEC_H264, CODEC_JPEG};
use HiScreen_lib::server::{self, TlsSource};

fn main() {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().and_then(|s| s.parse().ok()).unwrap_or(7870);
    let h264 = args.next().as_deref() == Some("h264");
    let cert_path = args.next();
    let key_path = args.next();
    let tls = match (cert_path, key_path) {
        (Some(cert), Some(key)) => TlsSource::Pem { cert_path: cert, key_path: key },
        _ => TlsSource::SelfSigned { store: None },
    };
    let hub = Arc::new(Hub::new(30, 85, false, false));
    hub.codec.store(
        if h264 { CODEC_H264 } else { CODEC_JPEG },
        Ordering::Relaxed,
    );
    let handle = server::start(hub.clone(), port, tls).expect("start TLS server");
    println!("TLS server on https://127.0.0.1:{} (also LAN IPs)", handle.port);

    let cap = capture::start(hub.clone(), 0).expect("start capture");
    let meta = cap.display.clone();
    {
        let mut share = hub.share.lock().unwrap();
        share.sharing = true;
        share.display = Some(meta.clone());
    }
    hub.broadcast_meta();
    println!(
        "sharing display {} ({codec}) — open the viewer page",
        meta.name,
        codec = if h264 { "H.264" } else { "JPEG" }
    );
    std::thread::sleep(Duration::from_secs(600));
}
