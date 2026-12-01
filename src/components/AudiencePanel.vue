<script setup lang="ts">
import { computed, ref } from "vue";
import { NButton, NSelect, NTooltip, useMessage } from "naive-ui";
import { useI18n } from "vue-i18n";
import { api, isTauri } from "@/lib/tauri";
import { share } from "@/stores/share";
import Icon from "./Icon.vue";

/**
 * Viewer table + broadcast input. `compact` renders without the browser and
 * kick columns (used on the share page); the dedicated audience page has them.
 */
const props = defineProps<{ compact?: boolean }>();

const { t } = useI18n();
const message = useMessage();

const notice = ref("");
const noticeDuration = ref(10);
const viewers = computed(() => share.status.viewers ?? []);

/** Sort state for the IP column: clicking the header cycles
    未排序 → 升序 → 降序 → 未排序（与 Naive UI 表格的三态一致）. */
const ipSort = ref<"none" | "asc" | "desc">("none");

function toggleIpSort(): void {
  ipSort.value =
    ipSort.value === "none"
      ? "asc"
      : ipSort.value === "asc"
        ? "desc"
        : "none";
}

/** Numeric compare for dotted IPv4 (9.x sorts before 10.x); anything else
    (IPv6, empty) falls back to plain string order. */
function cmpIp(a: string, b: string): number {
  const pa = a.split(".");
  const pb = b.split(".");
  if (
    pa.length === 4 &&
    pb.length === 4 &&
    pa.concat(pb).every((p) => /^\d{1,3}$/.test(p))
  ) {
    for (let i = 0; i < 4; i++) {
      const d = Number(pa[i]) - Number(pb[i]);
      if (d !== 0) return d;
    }
    return 0;
  }
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Rows in display order: sorted by IP while a direction is active. The
    source array stays join-ordered, and equal IPs keep their join order
    (sort is stable), so toggling never shuffles same-address rows. */
const shownViewers = computed(() => {
  if (ipSort.value === "none") return viewers.value;
  const sign = ipSort.value === "asc" ? 1 : -1;
  return [...viewers.value].sort(
    (x, y) => sign * cmpIp(x.addr || "", y.addr || ""),
  );
});

const durationOptions = [
  { label: () => t("audience.durSec", { n: 5 }), value: 5 },
  { label: () => t("audience.durSec", { n: 10 }), value: 10 },
  { label: () => t("audience.durMin", { n: 1 }), value: 60 },
  { label: () => t("audience.durMin", { n: 10 }), value: 600 },
  { label: () => t("audience.durMin", { n: 30 }), value: 1800 },
  { label: () => t("audience.durMin", { n: 60 }), value: 3600 },
];

function formatFor(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

/** OS detection names (viewer `hello`) → brand icon in the icon registry. */
function osIcon(os: string): string {
  const key = os.toLowerCase();
  if (key.includes("windows")) return "osWindows";
  if (key.includes("mac")) return "osApple"; // macOS and iOS share the glyph
  if (key.includes("ios") || key.includes("iphone") || key.includes("ipad"))
    return "osApple";
  if (key.includes("android")) return "osAndroid";
  if (key.includes("chromeos") || key.includes("cros")) return "brChrome";
  if (key.includes("linux")) return "osLinux";
  return "display"; // generic monitor for unknown agents
}

/** Browser detection names → brand icon in the icon registry. */
function browserIcon(browser: string): string {
  const key = browser.toLowerCase();
  if (key.includes("edge")) return "brEdge";
  if (key.includes("opera") || key.includes("opr")) return "brOpera";
  if (key.includes("firefox")) return "brFirefox";
  if (key.includes("safari")) return "brSafari";
  if (key.includes("chrome") || key.includes("crios")) return "brChrome";
  return "globe"; // generic web for unknown agents
}

async function sendNotice(): Promise<void> {
  const text = notice.value.trim();
  if (!text) return;
  if (!isTauri()) {
    message.info(t("audience.browserHint"));
    return;
  }
  try {
    await api.broadcastNotice(text, noticeDuration.value);
    message.success(t("audience.noticeSent"));
    notice.value = "";
  } catch {
    message.error(t("audience.noticeFailed"));
  }
}

async function kick(id: number): Promise<void> {
  if (!isTauri()) return;
  try {
    await api.kickViewer(id);
    message.success(t("audience.kicked"));
  } catch {
    message.error(t("audience.kickFailed"));
  }
}
</script>

<template>
  <div class="audience-panel" :class="{ compact: props.compact }">
    <div class="panel-head">
      <h3 class="panel-title">{{ t("audience.title") }}</h3>
      <span class="count">{{ viewers.length }}</span>
    </div>

    <div class="table-wrap">
      <table class="aud-table">
        <thead>
          <tr>
            <th>{{ t("audience.nick") }}</th>
            <th
              class="ip-col sortable"
              :title="t('audience.ipSortTip')"
              @click="toggleIpSort"
            >
              {{ t("audience.ip") }}
              <span v-if="ipSort !== 'none'" class="sort-mark">
                {{ ipSort === "asc" ? "▲" : "▼" }}
              </span>
            </th>
            <th>{{ t("audience.device") }}</th>
            <th>{{ t("audience.latency") }}</th>
            <th>{{ t("audience.connected") }}</th>
            <th>{{ t("audience.audio") }}</th>
            <th v-if="!props.compact" class="op-col"></th>
          </tr>
        </thead>
        <tbody>
          <tr v-if="viewers.length === 0">
            <td :colspan="props.compact ? 6 : 7" class="empty">
              {{ t("audience.empty") }}
            </td>
          </tr>
          <tr v-for="v in shownViewers" :key="v.id">
            <td class="nick-cell" :title="v.nick || ''">
              {{ v.nick || "—" }}
            </td>
            <td class="mono">{{ v.addr || "—" }}</td>
            <td>
              <div class="device-cell">
                <span
                  class="brand-badge"
                  :title="v.os || t('audience.unknown')"
                >
                  <Icon :name="osIcon(v.os)" :size="15" />
                </span>
                <span
                  class="brand-badge"
                  :title="v.browser || t('audience.unknown')"
                >
                  <Icon :name="browserIcon(v.browser)" :size="15" />
                </span>
              </div>
            </td>
            <td class="mono">{{ v.latencyMs }} ms</td>
            <td class="mono">{{ formatFor(v.connectedForS) }}</td>
            <td>
              <span class="audio-pill" :class="{ on: v.audioOn }">
                {{ v.audioOn ? t("audience.audioOn") : t("audience.audioOff") }}
              </span>
            </td>
            <td v-if="!props.compact" class="op-col">
              <button
                class="kick-btn"
                :title="t('audience.kick')"
                @click="void kick(v.id)"
              >
                <Icon name="dismiss" :size="14" />
              </button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <div class="notice-row">
      <input
        v-model="notice"
        class="notice-input"
        type="text"
        :placeholder="t('audience.noticePlaceholder')"
        @keydown.enter="void sendNotice()"
      />
      <NTooltip trigger="hover" placement="top">
        <template #trigger>
          <NSelect
            class="notice-duration"
            size="small"
            :value="noticeDuration"
            :options="durationOptions"
            @update:value="(v: number) => (noticeDuration = v)"
          />
        </template>
        {{ t("audience.durationTip") }}
      </NTooltip>
      <NButton type="primary" size="small" @click="void sendNotice()">
        {{ t("audience.send") }}
      </NButton>
    </div>
  </div>
</template>

<style scoped>
.audience-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
  height: 100%;
}

.panel-head {
  display: flex;
  align-items: center;
  gap: 8px;
}

.panel-title {
  margin: 0;
  font-size: 15px;
  font-weight: 650;
}

.count {
  min-width: 22px;
  height: 20px;
  padding: 0 6px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border-radius: 10px;
  background: var(--accent-subtle-bg);
  color: var(--accent);
  font-size: 12px;
  font-weight: 600;
}

.table-wrap {
  flex: 1;
  min-height: 0;
  overflow: auto;
  border: 1px solid var(--stroke);
  border-radius: var(--radius-sm);
}

.aud-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12.5px;
}

.aud-table th {
  position: sticky;
  top: 0;
  padding: 8px 10px;
  text-align: left;
  font-weight: 600;
  color: var(--text-secondary);
  background: var(--bg-subtle);
  border-bottom: 1px solid var(--stroke);
  white-space: nowrap;
}

.sortable {
  cursor: pointer;
  user-select: none;
}

.sortable:hover {
  color: var(--text-primary);
}

.sort-mark {
  margin-left: 4px;
  font-size: 9px;
  color: var(--accent);
}

.aud-table td {
  padding: 9px 10px;
  border-bottom: 1px solid var(--stroke);
  white-space: nowrap;
}

.aud-table tbody tr:last-child td {
  border-bottom: none;
}

.aud-table tbody tr:hover {
  background: var(--bg-hover);
}

.mono {
  font-variant-numeric: tabular-nums;
}

/* The compact panel is ~330px wide; tighten cells so the columns fit. */
.compact .aud-table th,
.compact .aud-table td {
  padding-inline: 6px;
}

.empty {
  text-align: center;
  color: var(--text-tertiary);
  padding: 26px 10px !important;
}

.device-cell {
  display: flex;
  align-items: center;
  gap: 6px;
  color: var(--text-primary);
}

.brand-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  border-radius: 6px;
  background: var(--bg-subtle);
  color: var(--text-primary);
  cursor: default;
}

.nick-cell {
  max-width: 140px;
  overflow: hidden;
  text-overflow: ellipsis;
  font-weight: 600;
  color: var(--text-primary);
}

.audio-pill {
  display: inline-flex;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11.5px;
  background: var(--bg-hover);
  color: var(--text-secondary);
}

.audio-pill.on {
  background: rgba(15, 123, 15, 0.1);
  color: var(--success);
}

[data-theme="dark"] .audio-pill.on {
  background: rgba(108, 203, 95, 0.14);
}

.op-col {
  width: 34px;
  text-align: center;
}

.kick-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: var(--text-secondary);
  cursor: pointer;
}

.kick-btn:hover {
  background: rgba(196, 43, 28, 0.12);
  color: var(--danger);
}

.notice-row {
  display: flex;
  gap: 8px;
}

.notice-input {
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

.notice-input:focus {
  border-color: var(--accent);
}

.notice-input::placeholder {
  color: var(--text-tertiary);
}

.notice-duration {
  width: 108px;
  flex-shrink: 0;
}
</style>
