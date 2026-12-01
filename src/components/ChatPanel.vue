<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, watch } from "vue";
import { NButton, useMessage } from "naive-ui";
import { useI18n } from "vue-i18n";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isTauri, type ChatMsg } from "@/lib/tauri";
import { chat, sendChat, setOverlay } from "@/stores/chat";
import { share } from "@/stores/share";
import { switchView } from "@/stores/ui";
import Icon from "./Icon.vue";

/**
 * Text chat panel: reads the shared `chat` store (fed by one incremental
 * poller for the whole app) so the share-page card and the floating overlay
 * window always render the same list. The header shows the live audience
 * count (click = open the audience page) and the pin button toggles the
 * overlay mode — the app window collapses to this panel only, translucent
 * and draggable by the header.
 */
const { t } = useI18n();
const message = useMessage();

const draft = ref("");
const inputEl = ref<HTMLInputElement | null>(null);
const listEl = ref<HTMLElement | null>(null);
const sending = ref(false);

/** Same cap the backend enforces (Unicode chars; emoji count as one). */
const MAX_LEN = 300;

/** Shared with the viewer page's picker (哭/笑/鲜花 etc.). */
const EMOJIS = ["😀","😂","🤣","😊","😍","😭","😢","😡","😮","🤔","😎","🥳","🙏","👍","👌","👏","💪","🎉","❤️","🌹","☕"];

const showEmoji = ref(false);

/** One pick per open: insert, then close the picker and refocus the input. */
function insertEmoji(e: string): void {
  draft.value += e;
  showEmoji.value = false;
  inputEl.value?.focus();
}

// Close the picker on any click outside of it (button clicks toggle it and
// picker picks close it themselves, so they are not affected).
function onDocDown(e: MouseEvent): void {
  const el = e.target as Element | null;
  if (!el?.closest?.(".emoji-wrap")) showEmoji.value = false;
}

watch(showEmoji, (on) => {
  if (on) {
    document.addEventListener("mousedown", onDocDown, true);
  } else {
    document.removeEventListener("mousedown", onDocDown, true);
  }
});

onBeforeUnmount(() => {
  document.removeEventListener("mousedown", onDocDown, true);
});

function displayName(m: ChatMsg): string {
  return m.role === "host" ? t("chat.hostName") : m.from;
}

/** Spoken messages render as “xxx 说：msg”; system events skip the format. */
function speaker(m: ChatMsg): string {
  return `${displayName(m)} ${t("chat.says")}`;
}

/** System events render as localized lines (join welcome, nicknames). */
function systemText(m: ChatMsg): string {
  if (m.kind === "nick_set") {
    return t("chat.nickSet", { ip: m.from, nick: m.text });
  }
  if (m.kind === "nick_change") {
    return t("chat.nickChange", { old: m.from, ip: m.ip ?? "—", nick: m.text });
  }
  return t("chat.welcome", { name: m.from });
}

/** Audience badge → the dedicated viewer list (leaves the overlay first). */
function openAudience(): void {
  if (chat.overlay) {
    void setOverlay(false).then(() => switchView("audience"));
  } else {
    switchView("audience");
  }
}

// Follow new messages while the list is scrolled to the bottom; a user
// reading history further up is not yanked back down.
let stick = true;

function onScroll(): void {
  const el = listEl.value;
  if (!el) return;
  stick = el.scrollTop + el.clientHeight >= el.scrollHeight - 48;
}

function scrollBottom(): void {
  const el = listEl.value;
  if (el) el.scrollTop = el.scrollHeight;
}

watch(
  () => chat.messages.length,
  () => {
    void nextTick(() => {
      if (stick) scrollBottom();
    });
  },
);

// Entering/leaving the overlay re-renders the panel; land on the newest.
watch(
  () => chat.overlay,
  () => {
    stick = true;
    void nextTick(scrollBottom);
  },
);

async function send(): Promise<void> {
  const text = draft.value.trim();
  if (!text) return;
  if (!isTauri()) {
    message.info(t("chat.browserHint"));
    return;
  }
  if ([...text].length > MAX_LEN) {
    message.error(t("chat.tooLong", { n: MAX_LEN }));
    return;
  }
  sending.value = true;
  try {
    await sendChat(text);
    draft.value = "";
    showEmoji.value = false;
    stick = true;
    await nextTick(scrollBottom);
  } catch (e) {
    message.error(String(e));
  } finally {
    sending.value = false;
  }
}

/** In overlay mode the header drags the whole window (Tauri native drag). */
function onHeadDown(e: MouseEvent): void {
  if (!chat.overlay || !isTauri()) return;
  if ((e.target as HTMLElement).closest("button")) return;
  void getCurrentWindow()
    .startDragging()
    .catch(() => {});
}

function toggleOverlay(): void {
  void setOverlay(!chat.overlay);
}
</script>

<template>
  <div class="chat-panel" :class="{ floating: chat.overlay }">
    <div
      class="chat-head"
      :class="{ draggable: chat.overlay }"
      @mousedown="onHeadDown"
    >
      <Icon name="chat" :size="16" class="head-icon" />
      <h3 class="chat-title">{{ t("chat.title") }}</h3>
      <button
        class="audience-count"
        :title="t('chat.viewAudience')"
        @click="openAudience"
        @mousedown.stop
      >
        <Icon name="users" :size="13" />
        <span>{{ share.status.viewers.length }}</span>
      </button>
      <button
        v-if="isTauri()"
        class="pin-btn"
        :class="{ active: chat.overlay }"
        :title="chat.overlay ? t('chat.unpin') : t('chat.pin')"
        @click="toggleOverlay"
        @mousedown.stop
      >
        <Icon name="pin" :size="15" />
      </button>
    </div>

    <div ref="listEl" class="chat-msgs" @scroll="onScroll">
      <div v-if="chat.messages.length === 0" class="chat-empty">
        {{ t("chat.empty") }}
      </div>
      <div
        v-for="(m, i) in chat.messages"
        :key="`${m.ts}-${i}`"
        class="chat-msg"
        :class="{ host: m.role === 'host', system: m.role === 'system' }"
      >
        <template v-if="m.role === 'system'">
          {{ systemText(m) }}
        </template>
        <template v-else>
          <span class="c-name">{{ speaker(m) }}</span>
          <span class="c-text">{{ m.text }}</span>
        </template>
      </div>
    </div>

    <div class="chat-input-row">
      <input
        ref="inputEl"
        v-model="draft"
        class="chat-input"
        type="text"
        :maxlength="MAX_LEN"
        :placeholder="t('chat.placeholder')"
        @keydown.enter="void send()"
      />
      <div class="emoji-wrap">
        <button
          class="emoji-btn"
          :class="{ open: showEmoji }"
          type="button"
          :title="t('chat.emoji')"
          @click="showEmoji = !showEmoji"
          @mousedown.stop
        >
          <Icon name="smile" :size="16" />
        </button>
        <div v-if="showEmoji" class="emoji-pop">
          <button
            v-for="e in EMOJIS"
            :key="e"
            class="emoji-item"
            type="button"
            @click="insertEmoji(e)"
          >
            {{ e }}
          </button>
        </div>
      </div>
      <NButton type="primary" size="small" :loading="sending" @click="void send()">
        {{ t("chat.send") }}
      </NButton>
    </div>
  </div>
</template>

<style scoped>
.chat-panel {
  display: flex;
  flex-direction: column;
  gap: 10px;
  height: 100%;
  min-height: 0;
}

.chat-head {
  display: flex;
  align-items: center;
  gap: 7px;
  flex-shrink: 0;
}

.chat-head.draggable {
  cursor: move;
  user-select: none;
}

.head-icon {
  color: var(--text-secondary);
}

.chat-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
  flex: 1;
}

.pin-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border: 1px solid var(--stroke);
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}

.pin-btn:hover {
  background: var(--bg-hover);
  color: var(--text-primary);
}

/* Pinned state: the floating window is active. */
.pin-btn.active {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}

/* Live audience count: prominent pill, click opens the viewer list. */
.audience-count {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 24px;
  padding: 0 10px;
  border: none;
  border-radius: 999px;
  background: var(--accent);
  color: #fff;
  font-family: inherit;
  font-size: 12.5px;
  font-weight: 650;
  cursor: pointer;
  flex-shrink: 0;
  font-variant-numeric: tabular-nums;
}

.audience-count:hover {
  filter: brightness(1.12);
}

.chat-msg.system {
  text-align: center;
  color: var(--text-tertiary);
  font-style: italic;
  font-size: 12px;
  user-select: none;
}

.chat-msgs {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  border: 1px solid var(--stroke);
  border-radius: var(--radius-sm);
  padding: 8px 10px;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.chat-empty {
  margin: auto;
  color: var(--text-tertiary);
  font-size: 12.5px;
}

.chat-msg {
  font-size: 12.5px;
  line-height: 1.5;
  word-break: break-word;
  user-select: text;
  color: var(--text-secondary);
}

.c-name {
  font-weight: 600;
  color: var(--accent);
  margin-right: 7px;
  flex-shrink: 0;
}

/* Host messages stand out (amber) and viewers keep the accent blue. */
.chat-msg.host .c-name {
  color: var(--warning);
}

.chat-msg.host .c-text {
  color: var(--text-primary);
}

.c-text {
  color: var(--text-primary);
}

.chat-input-row {
  display: flex;
  gap: 8px;
  flex-shrink: 0;
}

/* ---------- emoji picker ---------- */

.emoji-wrap {
  position: relative;
  display: flex;
  flex-shrink: 0;
}

.emoji-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  border: 1px solid var(--stroke);
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}

.emoji-btn:hover,
.emoji-btn.open {
  border-color: var(--accent);
  color: var(--accent);
}

.emoji-pop {
  position: absolute;
  bottom: calc(100% + 8px);
  right: 0;
  display: grid;
  grid-template-columns: repeat(7, 1fr);
  gap: 2px;
  padding: 8px;
  background: var(--bg-card);
  border: 1px solid var(--stroke);
  border-radius: var(--radius-sm);
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.35);
  z-index: 40;
}

.emoji-item {
  width: 30px;
  height: 28px;
  border: none;
  border-radius: 5px;
  background: transparent;
  font-size: 17px;
  line-height: 1;
  cursor: pointer;
  padding: 0;
}

.emoji-item:hover {
  background: var(--bg-hover);
}

.chat-input {
  flex: 1;
  min-width: 0;
  height: 32px;
  padding: 0 10px;
  border: 1px solid var(--stroke-control);
  border-radius: var(--radius-sm);
  background: var(--bg-card);
  color: var(--text-primary);
  font-family: inherit;
  font-size: 13px;
  outline: none;
}

.chat-input:focus {
  border-color: var(--accent);
}

.chat-input::placeholder {
  color: var(--text-tertiary);
}

/* ---------- floating overlay mode ---------- */

/* Fills the whole (transparent) window with a translucent dark backdrop so
   the chat stays readable over whatever is underneath. */
.chat-panel.floating {
  position: fixed;
  inset: 0;
  gap: 0;
  padding: 10px 12px 12px;
  background: rgba(18, 18, 18, 0.72);
  backdrop-filter: blur(16px);
  border: 1px solid rgba(255, 255, 255, 0.1);
}

.chat-panel.floating .chat-head {
  padding-bottom: 8px;
}

.chat-panel.floating .chat-title,
.chat-panel.floating .head-icon {
  color: rgba(255, 255, 255, 0.9);
}

.chat-panel.floating .chat-msgs {
  border: none;
  background: transparent;
}

.chat-panel.floating .c-text {
  color: rgba(255, 255, 255, 0.92);
}

.chat-panel.floating .c-name {
  color: #4cc2ff;
}

/* The generic floating override above would flatten the host name to
   blue as well — keep the amber distinction in the overlay. */
.chat-panel.floating .chat-msg.host .c-name {
  color: var(--warning);
}

.chat-panel.floating .chat-empty {
  color: rgba(255, 255, 255, 0.5);
}

.chat-panel.floating .chat-input {
  background: rgba(255, 255, 255, 0.08);
  border-color: rgba(255, 255, 255, 0.14);
  color: #fff;
}

.chat-panel.floating .chat-input:focus {
  border-color: var(--accent);
}

.chat-panel.floating .chat-input::placeholder {
  color: rgba(255, 255, 255, 0.45);
}

.chat-panel.floating .pin-btn {
  border-color: rgba(255, 255, 255, 0.16);
  color: rgba(255, 255, 255, 0.75);
}

.chat-panel.floating .pin-btn:hover {
  background: rgba(255, 255, 255, 0.1);
  color: #fff;
}

.chat-panel.floating .pin-btn.active {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}

.chat-panel.floating .chat-msg.system {
  color: rgba(255, 255, 255, 0.45);
}

.chat-panel.floating .emoji-btn {
  border-color: rgba(255, 255, 255, 0.16);
  color: rgba(255, 255, 255, 0.78);
}

.chat-panel.floating .emoji-btn:hover,
.chat-panel.floating .emoji-btn.open {
  border-color: var(--accent);
  color: var(--accent);
}

.chat-panel.floating .emoji-pop {
  background: rgba(28, 28, 28, 0.92);
  border-color: rgba(255, 255, 255, 0.14);
}

.chat-panel.floating .emoji-item:hover {
  background: rgba(255, 255, 255, 0.1);
}

/* The 7-column picker (234px) would clip past the small floating window's
   left edge — drop to 5 columns there. */
.chat-panel.floating .emoji-pop {
  width: 176px;
  grid-template-columns: repeat(5, 1fr);
}

.chat-panel.floating .emoji-item {
  width: auto;
}
</style>
