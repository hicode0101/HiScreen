//! Probe the macOS mic TCC permission path used by the capture threads.
//!
//! Run: cargo run --example mic_auth_probe
//!
//! Reads `AVCaptureDevice.authorizationStatusForMediaType:` with the same
//! objc2 technique as `src/mic_perm.rs` (standalone copy, since that module
//! is crate-private). Reading the status never triggers the system prompt;
//! the printed status is the one attributed to this process (from a
//! terminal, that is the terminal's own mic permission).

use std::ffi::{c_char, c_void};

use objc2::runtime::AnyObject;
use objc2::{class, msg_send};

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

const UTF8: u32 = 0x0800_0100;
const AV_MEDIA_TYPE_AUDIO: &[u8] = b"soun\0";

fn main() {
    unsafe {
        let media = CFStringCreateWithCString(
            std::ptr::null(),
            AV_MEDIA_TYPE_AUDIO.as_ptr().cast(),
            UTF8,
        );
        let cls = class!(AVCaptureDevice);
        let raw: i64 = msg_send![cls, authorizationStatusForMediaType: media];
        let name = match raw {
            0 => "notDetermined（系统弹窗未回答）",
            1 => "restricted",
            2 => "denied（已拒绝）",
            3 => "authorized（已授权）",
            _ => "unknown",
        };
        println!("AVAuthorizationStatus = {raw} ({name})");
    }
}
