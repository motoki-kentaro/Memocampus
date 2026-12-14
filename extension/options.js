import { chromeNativeTransport } from "./search-client.js";
import { startOptionsPage } from "./options-page.js";
import { createScopeSource, scopedTransport } from "./profile-scope.js";

// Issue #105: every request names this Chrome profile.
const scope = createScopeSource(chrome.runtime);
startOptionsPage({ document, window, send: scopedTransport(chromeNativeTransport(chrome.runtime), scope.get) });
