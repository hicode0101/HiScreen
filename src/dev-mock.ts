/**
 * Dev-only Tauri bridge mock for browser testing. Imported from main.ts
 * before the app boots when `?tauri-mock=1` is set and vite runs in dev
 * mode (import.meta.env.DEV), so production builds never include it.
 *
 * Simulates enough of the IPC surface for the share view, the audience
 * panel and the text chat: config, status with fake viewers, logs, chat
 * history/send, and stubbed window commands (window geometry calls are
 * best-effort in the browser and fail silently in the chat store).
 */
const NOW = Date.now();

const viewers = [
  { id: 1, nick: "张三", os: "Windows", browser: "Chrome", addr: "192.168.1.23", audioOn: true, latencyMs: 3, connectedForS: 125 },
  { id: 2, nick: "Tom_R-01", os: "macOS", browser: "Safari", addr: "192.168.1.45", audioOn: false, latencyMs: 8, connectedForS: 42 },
  { id: 3, nick: "", os: "Linux", browser: "Firefox", addr: "192.168.1.77", audioOn: true, latencyMs: 12, connectedForS: 7 },
];

type MockChatMsg = {
  ts: number;
  role: string;
  from: string;
  text: string;
  kind?: string;
  ip?: string;
};

const chatLog: MockChatMsg[] = [
  { ts: NOW - 95000, role: "system", from: "192.168.1.23", text: "张三", kind: "nick_set" },
  { ts: NOW - 90000, role: "system", from: "张三", text: "" },
  { ts: NOW - 60000, role: "host", from: "host", text: "欢迎各位，会议马上开始 🎉" },
  { ts: NOW - 40000, role: "viewer", from: "张三", text: "主讲人好！声音很清楚 👍" },
  { ts: NOW - 20000, role: "viewer", from: "Tom_R-01", text: "画面有点卡，不过还能看 😅" },
  { ts: NOW - 10000, role: "system", from: "Tom_R-01", ip: "192.168.1.45", text: "Tom", kind: "nick_change" },
];

const sent: string[] = [];

function mockStatus() {
  return {
    running: true,
    port: 7870,
    url: "https://192.168.1.10:7870",
    addresses: ["https://192.168.1.10:7870"],
    qr: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 23 23"><rect width="23" height="23" fill="#fff"/><path fill="#1b1b1b" d="M2 2h5v5H2zM16 2h5v5h-5zM2 16h5v5H2zM4 4h1v1H4zM18 4h1v1h-1zM4 18h1v1H4zM9 9h5v5H9z"/></svg>',
    viewers,
    sharing: false,
    display: null,
    fpsTarget: 30,
    audioOn: true,
  };
}

async function invoke(cmd: string, args?: Record<string, unknown>): Promise<unknown> {
  switch (cmd) {
    case "get_config":
      return { language: "zh-CN", theme: "dark", port: 7870, quality: 80, fps: 30, audio: true, showCursor: true, micDevice: "", micVolume: 100, autoStart: false, serverAutoStart: true };
    case "save_config":
      return null;
    case "app_version":
      return "1.0.0-test";
    case "server_status":
      return mockStatus();
    case "server_start":
      return null;
    case "get_logs":
      return [
        { ts: NOW - 90000, level: "success", msg: "网络服务已启动: 192.168.1.10:7870" },
        { ts: NOW - 60000, level: "info", msg: "观众加入: 192.168.1.23 (Windows · Chrome)" },
        { ts: NOW - 30000, level: "info", msg: "广播通知(10s): 会议将在 5 分钟后开始" },
      ];
    case "list_displays":
      return [{ id: 0, name: "Display 1", width: 1920, height: 1080, primary: true }];
    case "capture_preview":
      return "";
    case "list_mics":
      return [];
    case "get_mic_level":
      return -600;
    case "chat_send":
      sent.push(String(args?.text ?? ""));
      chatLog.push({ ts: Date.now(), role: "host", from: "host", text: String(args?.text ?? "") });
      return null;
    case "chat_since": {
      const ts = Number(args?.ts ?? 0);
      return chatLog.filter((m) => m.ts > ts);
    }
    case "get_password_state":
      return { enabled: false, password: "" };
    default:
      // Unlisten ids, window/event plugin commands, share params… all no-ops.
      return 0;
  }
}

Object.defineProperty(window, "__TAURI_INTERNALS__", {
  value: {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: (cb: unknown) => cb,
    invoke,
  },
  writable: false,
});

// Expose state for tests to assert on.
(window as unknown as Record<string, unknown>).__MOCK_STATE__ = { sent, chatLog };

// Make this file a module (its globals must not leak).
export {};
