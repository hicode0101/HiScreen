use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tauri::Manager;

/// Application settings persisted to `{app_data_dir}/config.json`.
/// Field values mirror what the frontend stores, so both sides agree.
/// JSON uses camelCase (what the frontend sends); snake_case aliases keep
/// older config files written before the rename readable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppConfig {
    /// system | zh-CN | en-US
    pub language: String,
    /// light | dark
    pub theme: String,
    /// HTTP/WebSocket server listen port
    pub port: u16,
    /// JPEG video quality (1..=100)
    pub quality: u32,
    /// Target capture/encode frame rate
    pub fps: u32,
    /// Whether system audio is captured and streamed
    pub audio: bool,
    /// Whether the mouse cursor is composited into the shared video
    #[serde(alias = "show_cursor")]
    pub showCursor: bool,
    /// Microphone device name; empty = system default. The mic on/off state
    /// is session-only (always off at launch) and is not persisted.
    #[serde(alias = "mic_device")]
    pub micDevice: String,
    /// Mic volume in percent (0..=200)
    #[serde(alias = "mic_volume")]
    pub micVolume: u32,
    /// Start sharing the primary display when the app launches
    #[serde(alias = "auto_start")]
    pub autoStart: bool,
    /// Start the HTTP/WS server when the app launches
    #[serde(alias = "server_auto_start")]
    pub serverAutoStart: bool,
    /// Custom TLS certificate chain (PEM, leaf first) file path; empty =
    /// the persisted self-signed certificate. Persisted: users set it once
    /// for a CA-signed domain certificate and viewers stop seeing the
    /// browser warning.
    #[serde(default, alias = "tls_cert")]
    pub tlsCert: String,
    /// Matching TLS private key (PEM: PKCS#8 / PKCS#1 / SEC1) file path.
    #[serde(default, alias = "tls_key")]
    pub tlsKey: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: "system".into(),
            theme: "light".into(),
            port: 7870,
            quality: 80,
            fps: 30,
            audio: true,
            // Viewers normally expect to see the host mouse pointer.
            showCursor: true,
            micDevice: String::new(),
            micVolume: 100,
            // Sharing spawns the capture/encode threads; keep it opt-in so
            // the first launch stays instant.
            autoStart: false,
            serverAutoStart: true,
            tlsCert: String::new(),
            tlsKey: String::new(),
        }
    }
}

impl AppConfig {
    /// Clamp user-editable numeric fields into safe ranges.
    pub fn sanitized(mut self) -> Self {
        self.port = self.port.clamp(1024, 65535);
        self.quality = self.quality.clamp(1, 100);
        self.fps = self.fps.clamp(5, 60);
        self.micVolume = self.micVolume.clamp(0, 200);
        // Trim stray whitespace typed around file paths.
        self.tlsCert = self.tlsCert.trim().to_string();
        self.tlsKey = self.tlsKey.trim().to_string();
        self
    }

    /// Resolve the TLS material for the server. With no custom pair the
    /// self-signed certificate lives in `data_dir` (created on first use,
    /// reused afterwards so viewers can trust it once). Exactly one custom
    /// path set is a configuration error (both belong together), surfaced
    /// to the UI instead of silently ignored.
    pub fn tls_source(&self, data_dir: &Path) -> Result<crate::server::TlsSource, String> {
        match (self.tlsCert.is_empty(), self.tlsKey.is_empty()) {
            (true, true) => Ok(crate::server::TlsSource::self_signed_persisted(data_dir)),
            (false, false) => Ok(crate::server::TlsSource::Pem {
                cert_path: self.tlsCert.clone(),
                key_path: self.tlsKey.clone(),
            }),
            (false, true) => Err("已填写证书路径，但缺少私钥路径——两者必须同时提供".into()),
            (true, false) => Err("已填写私钥路径，但缺少证书路径——两者必须同时提供".into()),
        }
    }

    /// App data directory, created on first use; `config.json` and the
    /// self-signed certificate both live here.
    pub fn data_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
        let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(dir)
    }

    fn config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
        Ok(Self::data_dir(app)?.join("config.json"))
    }

    /// Load the persisted settings; the second item is a warning for the
    /// event log when the file had to be replaced by the defaults.
    pub fn load(app: &tauri::AppHandle) -> Result<(Self, Option<String>), String> {
        Self::load_from(&Self::config_path(app)?)
    }

    /// Read the settings from `path`; a missing file yields the defaults.
    /// A file that cannot be read or parsed (hand-edited, or truncated by a
    /// crash mid-write) must not make the app unlaunchable: it is set aside
    /// as `config.json.corrupt` and the defaults are returned with a
    /// warning. Only a directory that cannot exist at all is an error.
    pub fn load_from(path: &Path) -> Result<(Self, Option<String>), String> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Self::default(), None)),
            // Present but unreadable: nothing to back up, start over.
            Err(e) => {
                let warn = format!("配置文件无法读取，已使用默认设置: {e}");
                return Ok((Self::default(), Some(warn)));
            }
        };
        match serde_json::from_str::<AppConfig>(&raw) {
            Ok(cfg) => Ok((cfg.sanitized(), None)),
            Err(e) => {
                // Keep the broken file next to the new one so nothing the
                // user typed is lost; the next save writes a fresh config.
                let backup = path.with_extension("json.corrupt");
                let kept = fs::rename(path, &backup)
                    .or_else(|_| fs::copy(path, &backup).map(|_| ()))
                    .is_ok();
                let where_to = if kept {
                    format!("原文件已备份为 {}", backup.display())
                } else {
                    "原文件未能备份".to_string()
                };
                let warn = format!("配置文件损坏，已恢复默认设置（{where_to}）: {e}");
                Ok((Self::default(), Some(warn)))
            }
        }
    }

    pub fn save(&self, app: &tauri::AppHandle) -> Result<(), String> {
        self.save_to(&Self::config_path(app)?)
    }

    /// Serialize to `path` through a temp file + rename, so a crash while
    /// writing can never leave a half-written config behind.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(path, json.as_bytes()).map_err(|e| e.to_string())
    }
}

pub struct AppState {
    pub config: std::sync::Mutex<AppConfig>,
}

/// Write `bytes` to `path` through a sibling `.tmp` file and a rename that
/// replaces the destination. Everything persisted in the app data directory
/// goes through here, so a crash mid-write never leaves a truncated file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes)?;
    // On Windows the rename replaces the destination; a leftover temp file
    // (rename refused, e.g. destination locked) is removed again.
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh temp directory per test (unique per process, removed at the end).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hiscreen-config-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("tmpdir");
        dir
    }

    #[test]
    fn missing_file_gives_defaults_without_warning() {
        let dir = scratch("missing");
        let (cfg, warn) = AppConfig::load_from(&dir.join("config.json")).expect("load");
        assert_eq!(cfg.port, 7870);
        assert!(warn.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    /// A truncated / hand-broken config must not block the launch: defaults
    /// are returned, a warning names the backup, and the broken file is
    /// kept besides for the user to inspect.
    #[test]
    fn corrupt_file_falls_back_to_defaults_and_is_backed_up() {
        let dir = scratch("corrupt");
        let path = dir.join("config.json");
        fs::write(&path, "{\"port\": 7870, \"fps\": \"sixty\"").expect("write broken");
        let (cfg, warn) = AppConfig::load_from(&path).expect("load never fails on content");
        assert_eq!(cfg.fps, 30, "defaults after a broken file");
        let warn = warn.expect("a warning is due");
        assert!(warn.contains("config.json.corrupt"), "{warn}");
        assert!(!path.exists(), "the broken file was moved away");
        let backup = dir.join("config.json.corrupt");
        assert!(backup.exists(), "backup kept for inspection");
        assert!(fs::read_to_string(&backup).unwrap().contains("sixty"));
        // The next save starts a fresh, valid file.
        cfg.save_to(&path).expect("save");
        let (cfg2, warn2) = AppConfig::load_from(&path).expect("reload");
        assert!(warn2.is_none());
        assert_eq!(cfg2.port, cfg.port);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn valid_file_is_sanitized_and_aliases_work() {
        let dir = scratch("valid");
        let path = dir.join("config.json");
        // Out-of-range values + a snake_case alias from an older version.
        // (A port above 65535 does not even fit the field: that is a
        // corrupt file, covered by the test above.)
        fs::write(&path, "{\"port\": 80, \"quality\": 0, \"fps\": 500, \"show_cursor\": false, \"tlsCert\": \"  C:/c.pem  \"}")
            .expect("write");
        let (cfg, warn) = AppConfig::load_from(&path).expect("load");
        assert!(warn.is_none());
        assert_eq!(cfg.port, 1024, "clamped up to the first usable port");
        assert_eq!(cfg.quality, 1);
        assert_eq!(cfg.fps, 60);
        assert!(!cfg.showCursor, "alias must be honoured");
        assert_eq!(cfg.tlsCert, "C:/c.pem", "paths are trimmed");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Saving replaces an existing file atomically and leaves no `.tmp`
    /// behind; the file on disk is always complete JSON.
    #[test]
    fn save_replaces_existing_file_without_temp_leftovers() {
        let dir = scratch("save");
        let path = dir.join("config.json");
        let mut cfg = AppConfig::default();
        cfg.port = 7000;
        cfg.save_to(&path).expect("first save");
        cfg.port = 7001;
        cfg.save_to(&path).expect("second save replaces the first");
        assert_eq!(AppConfig::load_from(&path).unwrap().0.port, 7001);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// One custom TLS path without the other is a configuration error, not
    /// a silently ignored half; no pair means the persisted self-signed
    /// certificate inside the data directory.
    #[test]
    fn tls_source_validates_the_custom_pair() {
        let dir = Path::new("/data");
        let mut cfg = AppConfig::default();
        assert_eq!(
            cfg.tls_source(dir).unwrap(),
            crate::server::TlsSource::self_signed_persisted(dir)
        );
        cfg.tlsCert = "c.pem".into();
        assert!(cfg.tls_source(dir).is_err());
        cfg.tlsKey = "k.pem".into();
        assert!(matches!(
            cfg.tls_source(dir).unwrap(),
            crate::server::TlsSource::Pem { .. }
        ));
        cfg.tlsCert.clear();
        assert!(cfg.tls_source(dir).is_err());
    }
}
