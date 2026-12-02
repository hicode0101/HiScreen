import { createApp } from "vue";
import App from "./App.vue";
import { i18n, setLanguage } from "@/lib/i18n";
import { applyTheme } from "@/lib/theme";
import { isTauri } from "@/lib/tauri";
import { loadSettings, settings } from "@/stores/settings";
import { applyCodec } from "@/stores/settings";
import "@/styles/global.css";

// Dev-only Tauri bridge mock (?tauri-mock=1): must land before the app
// boots so isTauri() sees it. Tree-shaken out of production builds.
if (import.meta.env.DEV && location.search.includes("tauri-mock")) {
  await import("./dev-mock");
}

async function bootstrap(): Promise<void> {
  if (!isTauri()) {
    // Plain-browser flag: opaque background fallback (no Mica available).
    document.documentElement.classList.add("browser-env");
  }
  await loadSettings();
  // Sync the persisted codec choice into the hub before the capture
  // pipeline (or an auto-started share) reads it.
  void applyCodec();
  applyTheme(settings.theme);
  await setLanguage(settings.language);
  createApp(App).use(i18n).mount("#app");
}

void bootstrap();
