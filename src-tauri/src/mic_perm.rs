//! macOS microphone permission (TCC) gate shared by both capture paths —
//! the mic thread ([`crate::mic`]) and the system-audio fallback that also
//! opens an input device ([`crate::audio`]).
//!
//! CoreAudio never reports an error when the OS denies mic access: the
//! stream opens and the callbacks just deliver all-zero samples, which
//! shows up in the UI as a stuck -90 dB meter. So the capture threads check
//! `AVCaptureDevice.authorizationStatus` themselves, wait out a denial, and
//! reconnect automatically once permission is granted. Opening the stream
//! while status is `notDetermined` raises the system prompt; no packets
//! arrive until it is answered. Every other platform grants capture
//! implicitly, so everything here is a no-op.

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use std::thread;
    use std::time::Duration;

    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    use crate::hub::{Hub, LogLevel};

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {}

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> *const AnyObject;
    }

    /// kCFStringEncodingUTF8.
    const UTF8: u32 = 0x0800_0100;
    /// AVMediaTypeAudio ("soun") as a NUL-terminated C string.
    const AV_MEDIA_TYPE_AUDIO: &[u8] = b"soun\0";
    const DENIED_MSG: &str =
        "麦克风权限被拒绝：请到 系统设置 → 隐私与安全性 → 麦克风 中允许 HiScreen，开启后会自动恢复";

    /// AVAuthorizationStatus: 0 notDetermined, 1 restricted, 2 denied, 3 authorized.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum AuthState {
        Authorized,
        NotDetermined,
        Denied,
    }

    /// An immutable CFString ("soun") created once and shared for the
    /// process lifetime; CFString reads are thread-safe, which the raw
    /// pointer type alone can't express.
    #[derive(Clone, Copy)]
    struct MediaType(*const AnyObject);
    unsafe impl Send for MediaType {}
    unsafe impl Sync for MediaType {}

    fn audio_media_type() -> *const AnyObject {
        static MEDIA_TYPE: OnceLock<MediaType> = OnceLock::new();
        MEDIA_TYPE
            .get_or_init(|| {
                MediaType(unsafe {
                    CFStringCreateWithCString(
                        std::ptr::null(),
                        AV_MEDIA_TYPE_AUDIO.as_ptr().cast(),
                        UTF8,
                    )
                })
            })
            .0
    }

    pub(crate) fn state() -> AuthState {
        unsafe {
            let cls = class!(AVCaptureDevice);
            let raw: i64 = msg_send![cls, authorizationStatusForMediaType: audio_media_type()];
            match raw {
                3 => AuthState::Authorized,
                0 => AuthState::NotDetermined,
                // 1 restricted and 2 denied both need user action in Settings.
                _ => AuthState::Denied,
            }
        }
    }

    pub(crate) fn warn_denied_once(hub: &Hub, warned: &mut bool) {
        if !*warned {
            *warned = true;
            hub.log(LogLevel::Warn, DENIED_MSG);
        }
    }

    /// Log the denial advice once if permission is currently denied.
    pub(crate) fn warn_if_denied(hub: &Hub, warned: &mut bool) {
        if state() == AuthState::Denied {
            warn_denied_once(hub, warned);
        }
    }

    /// Block until capture may start (`Authorized`, or `NotDetermined` —
    /// opening the stream then raises the system prompt). Returns false when
    /// stopped while waiting. Logs the denial advice once per episode.
    pub(crate) fn wait_authorized(hub: &Hub, stop: &AtomicBool, warned: &mut bool) -> bool {
        loop {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            match state() {
                AuthState::Authorized | AuthState::NotDetermined => return true,
                AuthState::Denied => {
                    warn_denied_once(hub, warned);
                    for _ in 0..5 {
                        if stop.load(Ordering::Relaxed) {
                            return false;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::sync::atomic::AtomicBool;

    use crate::hub::Hub;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum AuthState {
        Authorized,
        NotDetermined,
        Denied,
    }

    pub(crate) fn state() -> AuthState {
        AuthState::Authorized
    }

    pub(crate) fn warn_denied_once(_hub: &Hub, _warned: &mut bool) {}

    pub(crate) fn warn_if_denied(_hub: &Hub, _warned: &mut bool) {}

    pub(crate) fn wait_authorized(_hub: &Hub, _stop: &AtomicBool, _warned: &mut bool) -> bool {
        true
    }
}

pub(crate) use imp::{state, wait_authorized, warn_denied_once, warn_if_denied, AuthState};
