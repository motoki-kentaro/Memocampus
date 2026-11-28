// The full-page History (Slice 2) in a Chrome tab: wires the controller to the real page and Chrome.
import { chromeNativeTransport } from "./search-client.js";
import { createHistoryApp } from "./history-app.js";
import { createScopeSource, scopedTransport } from "./profile-scope.js";

// Issue #105: every request names this Chrome profile.
const scope = createScopeSource(chrome.runtime);
const app = createHistoryApp({
  document,
  win: window,
  send: scopedTransport(chromeNativeTransport(chrome.runtime), scope.get),
  tabs: chrome.tabs,
  openSettings: () => void chrome.runtime.openOptionsPage().catch(() => {}),
});
void app.start();
