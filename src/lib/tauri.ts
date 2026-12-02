import { invoke } from "@tauri-apps/api/core";

export interface AppConfig {
  language: string;
  theme: string;
  port: number;
  quality: number;
  fps: number;
  audio: boolean;
  showCursor: boolean;
  micDevice: string;
  micVolume: number;
  autoStart: boolean;
  serverAutoStart: boolean;
  /** Custom TLS pair (PEM paths); empty strings = built-in self-signed. */
  tlsCert: string;
  tlsKey: string;
}

export interface DisplayMeta {
  id: number;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}

export interface ViewerInfo {
  id: number;
  nick: string;
  os: string;
  browser: string;
  addr: string;
  audioOn: boolean;
  latencyMs: number;
  connectedForS: number;
}

export interface ServerStatus {
  running: boolean;
  port: number;
  url: string;
  addresses: string[];
  qr: string;
  viewers: ViewerInfo[];
  sharing: boolean;
  display: DisplayMeta | null;
  fpsTarget: number;
  audioOn: boolean;
}

export interface LogEntry {
  ts: number;
  level: "info" | "success" | "warn" | "error";
  msg: string;
}

/** One chat message (host/viewer/system); `from` is a nickname or an IP. */
export interface ChatMsg {
  ts: number;
  role: "host" | "viewer" | "system";
  from: string;
  text: string;
  /** System events: how to render the line (welcome / nickname changes). */
  kind?: "nick_set" | "nick_change";
  /** Actor's IP for the nickname-change wording. */
  ip?: string;
}

/** Session-only connection-password state (never stored in config.json). */
export interface PasswordState {
  enabled: boolean;
  password: string;
}

/** True when running inside the Tauri webview (vs. a plain browser). */
export function isTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Open an external URL with the system browser (window.open in plain browsers). */
export async function openExternal(url: string): Promise<void> {
  if (isTauri()) {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } else {
    window.open(url, "_blank", "noopener");
  }
}

export const api = {
  getConfig: () => invoke<AppConfig>("get_config"),
  saveConfig: (config: AppConfig) => invoke<void>("save_config", { config }),
  appVersion: () => invoke<string>("app_version"),
  listDisplays: () => invoke<DisplayMeta[]>("list_displays"),
  capturePreview: (displayId: number) =>
    invoke<string>("capture_preview", { displayId }),
  serverStatus: () => invoke<ServerStatus>("server_status"),
  serverStart: (port: number) => invoke<void>("server_start", { port }),
  serverStop: () => invoke<void>("server_stop"),
  updateShareParams: (quality: number, fps: number, audio: boolean, showCursor: boolean) =>
    invoke<void>("update_share_params", { quality, fps, audio, showCursor }),
  setVideoCodec: (codec: string) => invoke<void>("set_video_codec", { codec }),
  listMics: () => invoke<string[]>("list_mics"),
  getMicLevel: () => invoke<number>("get_mic_level"),
  updateMicParams: (enabled: boolean, device: string, volume: number) =>
    invoke<void>("update_mic_params", { enabled, device, volume }),
  setPassword: (enabled: boolean, password: string) =>
    invoke<void>("set_password", { enabled, password }),
  getPasswordState: () => invoke<PasswordState>("get_password_state"),
  shareStart: (displayId: number) =>
    invoke<void>("share_start", { displayId }),
  shareStop: () => invoke<void>("share_stop"),
  broadcastNotice: (text: string, durationSecs: number) =>
    invoke<void>("broadcast_notice", { text, durationSecs }),
  kickViewer: (id: number) => invoke<void>("kick_viewer", { id }),
  chatSend: (text: string) => invoke<void>("chat_send", { text }),
  chatSince: (ts: number) => invoke<ChatMsg[]>("chat_since", { ts }),
  getLogs: () => invoke<LogEntry[]>("get_logs"),
  clearLogs: () => invoke<void>("clear_logs"),
};
