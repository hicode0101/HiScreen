<div align="center">

# HiScreen

**A LAN screen-sharing tool built with Rust + Tauri 2 + Vue 3**

[简体中文](README.md) | [English](README_EN.md)

Host picks any display to share · Viewers watch from a browser via QR code · System audio / microphone sync · Live text chat · Adaptive quality · Audience management · Connection password · Cross-platform (Windows / macOS / Linux)

![Rust](https://img.shields.io/badge/Rust-stable-DEA584?logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/2.x-24C8D8?logo=tauri&logoColor=white)
![Vue](https://img.shields.io/badge/Vue-3.x-4FC08D?logo=vue.js&logoColor=white)
![TypeScript](https://img.shields.io/badge/TypeScript-5.x-3178C6?logo=typescript&logoColor=white)
![Vite](https://img.shields.io/badge/Vite-7.x-646CFF?logo=vite&logoColor=white)
![Naive UI](https://img.shields.io/badge/Naive_UI-2.x-18A058)

</div>

<div align="center">

## Screenshots

**Host app** (pick a display · live preview · address / QR code)

![Host interface](docs/screenshots/HiScreen-1.png)

**Viewer page** (open `https://host-ip:7870` in a browser — no client install needed; on the first visit, skip the self-signed certificate warning via "Advanced, then Proceed")

![Viewer interface](docs/screenshots/HiScreen-2.png)

</div>

---

## Introduction

HiScreen is a LAN screen-sharing application: the host runs the program, selects a display and clicks "Start Sharing", then any device on the same LAN (phone / tablet / computer) can watch the screen and listen to the audio (system sound / microphone) in real time by opening `https://host-ip:7870` in a browser — no client installation required (the server uses a self-signed HTTPS certificate; on the first visit, confirm the browser warning via "Advanced, then Proceed").

## ✨ Features

**Screen sharing**

- 🖥️ **Multi-display selection**: enumerates all physical displays (resolution / primary flag); pick any one to share and switch live during a session
- 🌐 **Watch in a browser**: the viewer page is fully self-contained (HTTPS + WebSocket), streaming JPEG video frames + PCM audio, with automatic reconnect
- 🎚️ **Adaptive quality (ABR)**: a 5-step quality ladder on the server (fps / JPEG quality / resolution cap) that degrades in perceptual-cost order — JPEG quality first, then a gentle fps drop, and only last the resolution; it automatically shifts up and down based on each viewer's actual arrival and paint rates (with hysteresis to prevent flip-flopping). Level changes apply instantly and are broadcast to viewer pages — no restart needed
- 🎬 **Dual encoding modes**: the "Video & Quality" page selects **JPEG** (dirty-tile pipeline, watchable in any browser) or **H.264** (OpenH264 software encoding + WebCodecs hardware decoding on viewers — better quality per bit); the codec mode is a session-level choice, **defaulting to H.264 on every launch**; switching takes effect immediately and tells every live viewer to swap pipelines in place, and a static desktop costs zero bandwidth in both modes. H.264 requires WebCodecs in the viewer browser (Chrome / Edge 102+, Firefox 130+); viewers without it see a clear banner
- 🔊 **System audio sharing**: Windows captures loopback audio via WASAPI; macOS / Linux prefer the PulseAudio/PipeWire monitor source (falls back to the microphone)
- 🎙️ **Microphone sharing**: enable the mic on the "Video & Quality" page (off by default, session-level — always off on startup), pick a device (dropdown + refresh), adjust volume (0–200%), monitor with a live green→yellow→red level bar; when enabled it is mixed with system audio into one stream
- 🎛️ **Adjustable quality**: JPEG quality (10–100%) and target frame rate (10–60 FPS) take effect in real time — no share restart
- 🖱️ **Cursor sharing**: toggleable mouse-cursor overlay (composited into video frames during Windows capture, so viewers see the cursor)
- 🖼️ **Host preview**: refreshed every 2 seconds, only while the window is in the foreground (pauses automatically when minimized / unfocused, resumes on return); also refreshes live during sharing (thumbnails come straight from the streaming session and never conflict with capture)
- 📱 **Scan to watch**: a QR code embedded in the host UI links straight to the viewer page

**Live text chat**

- 💬 **Two-way group chat**: the host-side chat panel and the viewer-page chat box share one message stream, rendered as "xxx says: msg"; a "Welcome xxx to the meeting!" system message is broadcast when a viewer connects
- 📌 **Floating chat window**: the host can collapse the app window into a 250×350 translucent always-on-top chat window (top-right of the screen, draggable by its header); leaving overlay mode restores the original window size and position — chat keeps flowing and both UIs share the same live list
- 😊 **Emoji picker**: both host and viewer message inputs have an emoji button; each open of the picker inserts exactly one emoji, then closes automatically
- 🎨 **Role colors**: the host is shown as "Host" with an amber highlight while viewers keep the theme blue — easy to tell who is who; system messages render centered in gray
- 🏷️ **Viewer nicknames**: viewers can set a nickname on the web page (only committed on Enter or blur — typing alone does not apply it); the audience list gains a nickname column; first-time setting broadcasts "IP set their nickname to xxx", changes broadcast "xxx (IP) changed their nickname to xxx"

**Viewer experience**

- 📐 **Locked layout**: the viewer page's display area is always sized to the host display's full resolution; on a slow network the resolution drops and upscales proportionally — only sharpness degrades, the layout never jumps around
- 🐢 **Slow-network banner**: driven directly by the server's ABR level; when the network degrades, a blue banner appears at the top — "Network is slow — video quality lowered automatically"
- ⛔ **Disconnect banner**: if the server suddenly goes away, connected viewer pages show a red banner (icon + text) at the top and the video area turns gray and dimmed; both recover automatically on reconnect
- 🔆 **Keep awake**: while the viewer page is in the foreground the device is kept awake (Wake Lock API — the HTTPS distribution makes it broadly available, with a silent-video fallback where it is unsupported and automatic retries on failure); switching to another tab releases the lock, switching back re-acquires it — no more screensavers mid-meeting
- 🔄 **View rotation**: viewers can rotate the picture in 90° steps (auto-rescaled to fill after rotation) for portrait-oriented viewing
- ✨ **Sharp / smooth toggle**: viewers can switch the upscale interpolation with one click — smooth interpolation reads clean, nearest-neighbor keeps small text crisp near integer scales (the choice is persisted)

**Audience management**

- 👥 **Live audience list**: nickname / OS / browser / latency (RTT) / connection duration / audio state; click the "IP" column header to sort ascending / descending (numeric comparison, click again to restore join order)
- 📢 **Broadcast notices**: the host sends text notices to every viewer page as a banner, with a configurable duration (5 seconds ~ 60 minutes)
- 📊 **Audio level bar**: when audio is received, viewer pages show a green→yellow→red dB level bar (numeric value included); can be toggled with one click
- ⛔ **Disconnect a viewer**: kick any single viewer connection; that IP cannot reconnect for 10 minutes (the viewer page shows the remaining wait time and recovers automatically once it expires)

**Network & operations**

- 🛡️ **HTTPS distribution**: the viewer page and the WebSocket run over TLS end to end (by default a self-signed certificate covering the LAN IP, generated on first launch and kept in the app data directory so it stays the same across restarts — viewers can trust it once; it is reissued only when the host's LAN IP changes); a real domain certificate (PEM chain + private key paths, with a native file-picker dialog) can be set in Network Settings, which removes the certificate warning for viewers entirely. With the self-signed default, browsers show a "not secure" warning on the first visit — "Advanced, then Proceed" is all it takes. HTTPS exists to satisfy the WebCodecs secure-context requirement: viewer-side H.264 hardware decoding is only exposed on HTTPS / localhost pages. A custom certificate is validated before any port is touched (a certificate that does not match its key is refused outright and the running service is left alone), and the WebSocket only accepts connections from pages this server itself served (Origin check), so no other web page on the LAN can tap into the stream
- 🧱 **Manual firewall config**: the app never touches the system firewall; the network-settings page provides guidance to open the port manually if viewers cannot connect
- 🔒 **Connection password**: enabled on the "Network Settings" page (session-level, off by default — must be re-enabled each launch); enabling it auto-generates a 6-character random password (letters + digits, ambiguous characters excluded); it can be edited (4–6 letters / digits), regenerated, or copied with one click; when enabled, viewers must enter the correct password to connect — 5 wrong attempts lock that IP for 5 minutes, a correct entry resets the counter immediately
- 📝 **Event log**: service start / viewer join-leave / share state changes are all recorded; clearable
- ⚙️ **Persistent settings**: port / quality / fps / audio / mic device & volume / auto-start sharing / TLS certificate paths are all saved in `config.json` (written through a temp file + atomic rename; a damaged file falls back to the defaults and is kept as `config.json.corrupt`, never blocking the launch) (the connection password and the codec mode are session state, never written to disk — the codec always starts on H.264)

**UI (inherited from the scaffold base)**

- 🪟 Frameless Fluent window (custom title bar / sidebar navigation / status bar), light & dark themes, Simplified Chinese / English i18n
- 💬 Fluent toasts in the bottom-right corner; dialogs share one `DialogCard` base (draggable / resizable)

## 🛠️ Tech stack & implementation

| Layer | Technology |
|---|---|
| Desktop shell | Rust, Tauri 2, tauri-plugin-opener |
| Frontend | Vue 3 `<script setup>`, TypeScript strict, Vite 7, Naive UI 2.x, vue-i18n 11 |
| Screen capture | scrap 0.5 (Windows DXGI / macOS CoreGraphics / Linux X11) |
| Video encoding | JPEG: jpeg-encoder (BGRA → JPEG, 4:4:4 no chroma subsampling); H.264: OpenH264 software encoder (fixed-point BT.601 BGRA→I420, screen-content tuning, bitrate coupled to the quality slider through the ABR ladder) |
| Audio capture | Windows WASAPI loopback (direct `windows` crate calls); microphone via cpal (all platforms), mixed with system audio in 20 ms slices when enabled |
| Distribution server | tokio + axum + rustls (HTTPS with a self-signed certificate + bidirectional WebSocket) |

Streaming protocol: WebSocket binary frames with a type byte (`1` = full-frame JPEG, `3` = dirty-tile batch, `4` = H.264 Annex-B access unit (`[4][1=IDR|2=delta][au]`), `2` = i16 48 kHz mono PCM audio ADPCM in 20 ms slices); the control plane uses JSON text frames (meta / quality / codec / notice / ping-pong / stats / chat / resend) plus an auth handshake (need_auth / auth / auth_ok / auth_fail / auth_banned — `auth_banned` carries both the password-failure lockout and the kicked-viewer IP ban, with the remaining seconds). `meta` carries display info, the audio flag, the current codec (`codec`) and ABR level (`abr`); ladder shifts broadcast `{"type":"quality","level":n}` and codec switches broadcast `{"type":"codec","codec":...}`. The viewer's WebCodecs decoder derives its config from the SPS embedded in each IDR (avc1.PPCCLL) and reconfigures automatically when the SPS changes (an ABR resolution shift). `resend` lets a viewer whose canvas backing store was recreated (fullscreen toggle / window resize) request a keyframe: the capture loop then emits a keyframe of its most recent frame — for H.264 a *fresh* IDR, which the deltas that follow descend from (re-sending an older IDR would corrupt them until the next keyframe) — and broadcasts it to every viewer, so a static desktop restores sharpness immediately. Chat uses incremental fetching (`chat_since` polling plus server pushes of `chat` / `chat_history` / `chat_err`); system messages are structured `{role:"system", kind, from, ip, text}` and localized client-side.

## 📦 Requirements

| Dependency | Version |
|---|---|
| Node.js | ≥ 20.19 (22+ recommended) |
| Rust | stable (MSVC toolchain required on Windows; the H.264 encoder builds OpenH264 from source, so a C compiler is needed) |
| WebView2 | usually preinstalled on Windows 10/11 |
| Viewer browser (H.264 mode) | WebCodecs required (Chrome / Edge 102+, Firefox 130+); no requirement in JPEG mode |
| Linux runtime | desktop session required (X11; Wayland via XWayland), PulseAudio/PipeWire for audio |

## 🚀 Quick start

```bash
# 1. Install frontend dependencies
npm install

# 2. Development mode (first Rust build takes a few minutes; the window opens automatically)
npm run tauri:dev

# 3. Build installers (NSIS / MSI etc.)
npm run tauri:build
```

**Workflow**: start HiScreen → the server listens on `:7870` automatically (port changeable in "Network Settings") → on "Start Sharing", pick a display and click start (auto-share is off by default; edit `autoStart` in `config.json` if wanted) → viewers open the address shown in the UI or scan the QR code (the first visit shows a self-signed certificate warning — "Advanced, then Proceed"; entering the connection password comes first, if enabled) → chat with the audience from the chat panel (or the floating chat window) as needed.

**Browser-only debugging** (no Tauri window; backend-dependent features degrade automatically):

```bash
npm run dev        # open http://localhost:1530 in a browser
```

In dev mode, open `http://localhost:1530/?tauri-mock=1` to inject a mock Tauri environment (`src/dev-mock.ts`) so UI logic such as chat / status can be debugged in a plain browser.

### Windows local build script

Alternatively use `build.bat` for one-click builds (see the comment at the top of the script):

| Command | Description |
|---|---|
| `build.bat` | Release installers (NSIS / MSI) |
| `build.bat dev` | Development mode (hot reload) |
| `build.bat debug` | Debug build (compiles faster) |
| `build.bat exe` | Debug exe only (fastest) |
| `build.bat check` | Frontend typecheck + cargo check quality gate |

### GitHub Actions release automation

Configured in `.github/workflows/release.yml`, triggered two ways:

```bash
# Option 1: push a v* tag to build all four platforms and publish a Release
git tag v1.0.0 && git push origin v1.0.0

# Option 2: trigger manually from the Actions page (workflow_dispatch) with a version number
```

- **Windows x64**: NSIS + MSI installers, plus a single-exe portable zip (unzip and run)
- **Linux x64**: AppImage + deb (CI installs libasound2-dev and xcb dev libraries for audio / screen-capture linking)
- **macOS arm64** (Apple Silicon) and **macOS Intel** (cross-compiled on an arm64 runner)
- The tag defines the version; it is synced into Cargo.toml / package.json before each build

## 📁 Project layout

```
HiScreen/
├─ index.html                     # Vite entry HTML
├─ vite.config.ts                 # Vite config (@ alias, fixed port 1530, locale hot-reload plugin)
├─ scripts/
│  ├─ gen-icon.mjs                # pure-JS 1024x1024 source icon generator (display+play, no image assets)
│  └─ sync-version.mjs            # mirrors Cargo.toml version into package.json (predev/prebuild)
├─ public/
│  ├─ favicon.svg
│  └─ locales/                    # locale packs, one JSON per language
│     ├─ zh-CN.json
│     └─ en-US.json
├─ src/
│  ├─ main.ts                     # bootstrap: load settings → apply theme → load locale → mount
│  ├─ App.vue                     # NConfigProvider wiring + title bar / sidebar / six views / status bar skeleton
│  ├─ components/
│  │  ├─ TitleBar.vue             # custom title bar
│  │  ├─ Sidebar.vue              # left navigation (Share / Audience / Network / Video & Quality / Log / About)
│  │  ├─ ShareView.vue            # main share view (preview / source / address / QR / chat panel / event feed)
│  │  ├─ ChatPanel.vue            # chat panel (overlay mode / emoji picker / audience badge / system messages)
│  │  ├─ AudienceView.vue         # full audience-management page (incl. kick)
│  │  ├─ AudiencePanel.vue        # audience table (nickname column) + broadcast notices (shared by share & audience pages)
│  │  ├─ NetworkView.vue          # network settings (port / address list / connection password / firewall guidance)
│  │  ├─ QualityView.vue          # full video & quality page
│  │  ├─ QualityControls.vue      # quality / fps / audio / cursor / mic controls (video & quality page)
│  │  ├─ LogView.vue              # event log
│  │  ├─ StatusBar.vue            # status bar (service state / audience count / version)
│  │  ├─ AboutView.vue            # about page (version info + theme / language switch, via sidebar "About")
│  │  ├─ DialogCard.vue           # unified dialog base component (inherited from the scaffold)
│  │  └─ Icon.vue                 # inline SVG icon component
│  ├─ lib/
│  │  ├─ tauri.ts                 # invoke wrapper (api object: displays/server/share/chat/logs commands)
│  │  ├─ i18n.ts / theme.ts / dialogDrag.ts / appInfo.ts / icons.ts
│  ├─ stores/
│  │  ├─ settings.ts              # persisted settings (port/quality/fps/audio/mic device & volume/auto-share)
│  │  ├─ share.ts                 # runtime state: display list / thumbnails / service polling / logs
│  │  ├─ chat.ts                  # shared chat state: messages / incremental fetch / send / overlay geometry (250×350)
│  │  └─ ui.ts                    # transient UI state (current view / dialog flags)
│  ├─ dev-mock.ts                 # injects a mock Tauri environment for ?tauri-mock=1 (browser-only debugging)
│  ├─ theme/fluent.ts             # Naive UI light/dark GlobalThemeOverrides
│  └─ styles/global.css           # Fluent design tokens (CSS variables) & base styles
└─ src-tauri/
   ├─ tauri.conf.json             # productName=HiScreen, devUrl :1530
   ├─ capabilities/default.json   # Tauri 2 permission list (window size/position/always-on-top etc. for the overlay)
   ├─ Cargo.toml                  # single source of truth for the version; lib name = HiScreen_lib
   ├─ examples/gen_h264.rs        # generates an H.264 test stream file (replayed by the mock host for viewer E2E tests)
   ├─ examples/serve_https.rs     # starts the HTTPS server without the Tauri shell (TLS-path E2E tests)
   └─ src/
      ├─ main.rs                  # HiScreen_lib::run()
      ├─ lib.rs                   # Builder: MediaState ownership + command registration + mixer + service autostart
      ├─ config.rs                # AppConfig: theme/language/port/quality/fps/audio/mic device & volume/auto-share
      ├─ hub.rs                   # shared hub: broadcast channels / audience registry / chat log ring / log ring / share state / ABR level / password & IP bans
      ├─ capture.rs               # display enumeration / capture thread / dual codec pipelines (JPEG dirty-tile + H.264 full-frame) / BGRA→I420 conversion / preview thumbnails
      ├─ cursor.rs                # mouse-cursor GDI compositing (Windows, overlaid on streamed frames)
      ├─ audio.rs                 # audio capture (WASAPI loopback / cpal) + resampling/slicing + system/mic mixing
      ├─ mic.rs                   # microphone capture (cpal, all platforms): device enumeration / volume / level meter
      ├─ commands/mod.rs          # all Tauri commands (displays/server/share/chat/notice/password/logs)
      └─ server/
         ├─ mod.rs                # axum + rustls HTTPS server (self-signed cert / viewer sessions / password auth / IP bans / heartbeat / kick / ABR ladder / chat room)
         ├─ tls.rs                # self-signed HTTPS certificate (generated once, persisted in the app data directory) plus custom PEM certificate loading / validation (WebCodecs requires a secure context)
         └─ viewer.html           # self-contained viewer page (video/audio/level bar/stats/chat/nickname/rotate/sharp toggle/fullscreen/notices/disconnect & slow-net banners/keep-awake/WebCodecs H.264 decoding)
```

## 📖 Common development guides

**Adding a language**: ① add a JSON under `public/locales/` (copy the structure from `zh-CN.json`) → ② append the locale to `LANGUAGE_PREFERENCES` in `src/lib/i18n.ts` → ③ append an option to `languageOptions` in `AboutView.vue`.

**Adding a Tauri command (IPC)**: ① write `#[tauri::command]` in `src-tauri/src/commands/mod.rs` → ② register it in `lib.rs`'s `invoke_handler!` → ③ wrap it in the `api` object in `src/lib/tauri.ts` and call it from components.

**Tuning stream parameters**: capture fps / JPEG quality take effect live via atomics on `Hub` (the `update_share_params` command); the ABR ladder lives in the `LADDER` constant in `server/mod.rs` (each step is an fps / JPEG quality / max-width triple; `L0` is the user's own setting with the `STREAM_MAX_WIDTH` resolution cap, and the controller returns to `L0` as soon as the last viewer leaves); the viewer-page protocol is documented in the header comment of `server/viewer.html` and `handle_control` in `server/mod.rs`.

**macOS microphone permission**: mic capture is gated by macOS TCC; `NSMicrophoneUsageDescription` must exist in `src-tauri/Info.plist` (Tauri merges it automatically at package time). When permission is denied, CoreAudio does not error — it just delivers all-zero samples (the level bar stays at -90 dB); `src/mic_perm.rs` detects this and resumes capture automatically once authorized. Test with the packaged .app (the bare binary run by `tauri dev` belongs to the terminal app for permission purposes); after changing authorization state, reset with `tccutil reset Microphone com.hicode.hiscreen` to trigger the prompt again.

**Note**: `server/viewer.html` is embedded into the binary at compile time via `include_str!`, so changes require a rebuild (restart `npm run tauri:dev`) to take effect; the viewer-page route already sends a `no-store` cache header so browsers never serve a stale page.

## 📄 Related docs

- [README.md](README.md) — 简体中文文档
- [build.bat](build.bat) — Windows local build script usage
