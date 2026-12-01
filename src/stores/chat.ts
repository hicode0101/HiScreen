import { reactive } from "vue";
import {
  currentMonitor,
  getCurrentWindow,
  LogicalSize,
  PhysicalPosition,
  PhysicalSize,
} from "@tauri-apps/api/window";
import { api, isTauri, type ChatMsg } from "@/lib/tauri";

/**
 * Text chat state: the incremental message list (polled from the hub's ring
 * buffer — one small IPC call every 700 ms) and the floating overlay mode in
 * which the whole app window collapses to a translucent chat-only panel.
 */
export const chat = reactive({
  messages: [] as ChatMsg[],
  overlay: false,
});

let pollTimer: number | null = null;
let lastTs = 0;

/** Floating chat window: logical size and screen-edge offsets (logical px). */
const OVERLAY_SIZE = { width: 250, height: 350 };
const OVERLAY_MARGIN_RIGHT = 24;
/** Top offset sits 50px lower than the plain edge margin. */
const OVERLAY_MARGIN_TOP = 74;

/** Window geometry saved before entering the overlay, restored on exit. */
let savedSize: { width: number; height: number } | null = null;
let savedPos: { x: number; y: number } | null = null;
let savedMax = false;

async function poll(): Promise<void> {
  if (!isTauri()) return;
  try {
    const items = await api.chatSince(lastTs);
    if (items.length) {
      chat.messages.push(...items);
      if (chat.messages.length > 400) {
        chat.messages.splice(0, chat.messages.length - 400);
      }
      lastTs = items[items.length - 1].ts;
    }
  } catch {
    // Transient IPC hiccup — the next poll catches up.
  }
}

/** Start the chat poller once for the whole app lifetime. */
export function initChat(): void {
  if (!isTauri() || pollTimer !== null) return;
  void poll();
  pollTimer = window.setInterval(() => void poll(), 700);
}

export function disposeChat(): void {
  if (pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

/** Send one host chat message; the echo comes back through the poll. */
export async function sendChat(text: string): Promise<void> {
  await api.chatSend(text);
}

/**
 * Switch the app to the floating chat-only window (250×350 translucent
 * panel anchored top-right, always on top, dragged by its title bar) and
 * back. UI state flips first so the layout always follows; the window
 * geometry moves are best-effort and the pre-overlay size/position is
 * restored on exit.
 */
export async function setOverlay(on: boolean): Promise<void> {
  if (chat.overlay === on) return;
  chat.overlay = on;
  document.body.classList.toggle("overlay-chat", on);
  if (!isTauri()) return;
  try {
    const w = getCurrentWindow();
    if (on) {
      savedMax = await w.isMaximized();
      if (savedMax) await w.unmaximize();
      const size = await w.innerSize();
      const pos = await w.outerPosition();
      savedSize = { width: size.width, height: size.height };
      savedPos = { x: pos.x, y: pos.y };
      // Lower the min size first so the small window is not clamped.
      await w.setMinSize(new LogicalSize(200, 160));
      await w.setSize(new LogicalSize(OVERLAY_SIZE.width, OVERLAY_SIZE.height));
      // Anchor the panel to the top-right corner of the monitor the window
      // currently sits on (best-effort — keep the in-place spot otherwise).
      try {
        const mon = await currentMonitor();
        if (mon) {
          const scale = mon.scaleFactor > 0 ? mon.scaleFactor : 1;
          const width = Math.round(OVERLAY_SIZE.width * scale);
          await w.setPosition(
            new PhysicalPosition(
              mon.position.x +
                mon.size.width -
                width -
                Math.round(OVERLAY_MARGIN_RIGHT * scale),
              mon.position.y + Math.round(OVERLAY_MARGIN_TOP * scale),
            ),
          );
        }
      } catch {
        // Monitor info unavailable (e.g. minimized) — keep the spot.
      }
      await w.setAlwaysOnTop(true);
    } else {
      await w.setAlwaysOnTop(false);
      await w.setMinSize(new LogicalSize(800, 560));
      if (savedSize) {
        await w.setSize(new PhysicalSize(savedSize.width, savedSize.height));
      }
      if (savedPos) {
        await w.setPosition(new PhysicalPosition(savedPos.x, savedPos.y));
      }
      if (savedMax) await w.maximize();
    }
  } catch (e) {
    console.warn("chat overlay window switch failed", e);
  }
}
