import { captureAndUploadPage, PageSaveError } from "./page-upload.js";
import { t } from "./i18n.js";
import { describeErrorCode } from "./search-client.js";
import { PROFILE_ERROR_CODES } from "./profile-scope.js";
import { registerMenuItem } from "./menu-item.js";

export const SAVE_PAGE_MENU_ID = "memocampus-save-page";
/** Creates the menu item, or only updates its title to the UI language if it already exists. */
export function registerPageMenu(contextMenus, runtime) {
  return registerMenuItem(contextMenus, runtime, { id: SAVE_PAGE_MENU_ID, title: t("menuSavePage"), contexts: ["page", "frame", "link", "selection", "image", "video", "audio"] });
}
const web = (raw) => { try { return ["http:", "https:"].includes(new URL(raw).protocol); } catch { return false; } };

// Only explicit manual saves use this check. Unknown tab state is not proof of exclusion.
export function pageSaveExclusion(tab) {
  if (tab?.incognito === true) return { info: true, code: "incognito_not_allowed" };
  if (tab?.url && !web(tab.url)) return { info: true, code: "unsupported_url" };
  return null;
}

const excluded = (code) => code === "unsupported_url" || code === "incognito_not_allowed";

/** Observes synchronously from click until COMMIT; documentId plus navigation generation catches
 * reloads and same-document A→B→A. No state or MHTML is persisted across worker restarts. */
export function createPageSaver(deps) {
  let active = null;
  const invalidate = (tabId, code = "navigation_changed") => {
    if (active?.tabId === tabId) { active.generation += 1; active.controller.abort(new PageSaveError(code)); }
  };
  const navigation = (details) => { if (details.frameId === 0) invalidate(details.tabId); };
  for (const event of [deps.webNavigation?.onBeforeNavigate, deps.webNavigation?.onCommitted, deps.webNavigation?.onHistoryStateUpdated, deps.webNavigation?.onReferenceFragmentUpdated, deps.webNavigation?.onErrorOccurred]) event?.addListener(navigation);
  deps.tabs?.onRemoved?.addListener((id) => invalidate(id));
  deps.tabs?.onReplaced?.addListener((added, removed) => { invalidate(removed); invalidate(added); });
  deps.tabs?.onUpdated?.addListener((id, change) => { if (change.status === "loading" || change.url !== undefined) invalidate(id); });
  return {
    cancel() { if (active) invalidate(active.tabId, "vault_switched"); },
    async save(_info, tab) {
      const exclusion = pageSaveExclusion(tab);
      if (exclusion) return exclusion;
      if (active) return { ok: false, code: "page_upload_busy" };
      if (!Number.isInteger(tab?.id) || tab.id < 0 || !tab.url || tab.incognito !== false) return { ok: false, code: "unknown" };
      if (tab.status === "loading") return { ok: false, code: "navigation_changed" };
      // Never select activeTab/linkUrl/frameUrl. Freeze primitives before the first await.
      const operation = { tabId: tab.id, url: tab.url, title: tab.title ?? "", generation: 0, controller: new AbortController() };
      active = operation;
      let vaultHint = null;
      const check = () => { if (operation.generation !== 0 || operation.controller.signal.aborted) throw new PageSaveError(operation.controller.signal.reason?.code ?? "navigation_changed"); };
      try {
        const initial = await deps.webNavigation.getFrame({ tabId: operation.tabId, frameId: 0 });
        check();
        if (!initial?.documentId || initial.url !== operation.url || initial.errorOccurred || initial.documentLifecycle !== "active") throw new PageSaveError("navigation_changed");
        const verify = async () => {
          check();
          const current = await deps.tabs.get(operation.tabId);
          const frame = await deps.webNavigation.getFrame({ tabId: operation.tabId, frameId: 0 });
          check();
          if (current?.incognito !== false || current.url !== operation.url || current.status === "loading" || frame?.documentId !== initial.documentId || frame.url !== operation.url || frame.errorOccurred || frame.documentLifecycle !== "active") throw new PageSaveError("navigation_changed");
        };
        const saved = await captureAndUploadPage({
          onOpened: (token) => { vaultHint = token.slice(0, 12); },
          saveId: deps.randomUUID(),
          metadata: { url: operation.url, title: operation.title, capturedAt: deps.now(), incognito: false },
          capture: () => deps.capture({ tabId: operation.tabId }), verify,
          connect: deps.connect, signal: operation.controller.signal, timeoutMs: deps.timeoutMs,
        });
        return { ok: true, saved };
      } catch (error) { return { ok: false, vaultHint, code: error instanceof PageSaveError ? error.code : "capture_failed" }; }
      finally { if (active === operation) active = null; }
    },
  };
}

// The message key for each page-save failure code; the codes themselves are never translated.
const PAGE_ERROR_KEYS = Object.freeze({
  navigation_changed: "pageSaveErrorNavigationChanged",
  vault_switched: "pageSaveErrorVaultSwitched",
  invalid_page_size: "pageSaveErrorInvalidPageSize",
  page_upload_busy: "pageSaveErrorPageUploadBusy",
  vault_not_configured: "pageSaveErrorVaultNotConfigured",
  vault_schema_mismatch: "pageSaveErrorVaultSchemaMismatch",
  save_state_unknown: "pageSaveErrorSaveStateUnknown",
  timeout: "pageSaveErrorTimeout",
  transfer_interrupted: "pageSaveErrorTransferInterrupted",
  host_unavailable: "pageSaveErrorHostUnavailable",
  capture_failed: "pageSaveErrorCaptureFailed",
  vault_locked: "pageSaveErrorVaultLocked",
  key_unavailable: "pageSaveErrorKeyUnavailable",
  vault_reselect_required: "pageSaveErrorVaultReselectRequired",
  save_id_conflict: "pageSaveErrorSaveIdConflict",
  db_error: "pageSaveErrorDbError",
});

// Never copy arbitrary host errors, page metadata or the full Vault binding to local storage.
export function pageFailureCode(code) {
  if (typeof code !== "string" || code === "never_save" || code.startsWith("policy_") ||
      excluded(code)) return null;
  return PROFILE_ERROR_CODES.has(code) || Object.hasOwn(PAGE_ERROR_KEYS, code) ? code : "unknown";
}

// Both the panel and the worker consume untrusted local storage. Rebuild only
// the fields we write, so a later edit cannot copy unexpected metadata.
export function validPageFailures(value) {
  if (!Array.isArray(value)) return [];
  const rows = [];
  const seen = new Set();
  for (const row of value) {
    if (!row || typeof row !== "object") continue;
    const { id, at, code, read, vaultHint } = row;
    if (typeof id !== "string" || seen.has(id) || typeof read !== "boolean") continue;
    if (id === "legacy") {
      if (at !== null) continue;
    } else {
      if (!/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(id)) continue;
      if (typeof at !== "string" || !Number.isFinite(Date.parse(at)) || new Date(at).toISOString() !== at) continue;
    }
    const safeCode = pageFailureCode(code);
    if (!safeCode) continue;
    const hint = typeof vaultHint === "string" && /^[a-f0-9]{12}$/.test(vaultHint) ? vaultHint : null;
    rows.push({ id, at, code: safeCode, read, vaultHint: hint });
    seen.add(id);
  }
  return rows;
}

export function describePageSaveResult(result) {
  if (excluded(result.code)) return { title: "Memocampus", message: t("pageSaveNotEligible"), info: true };
  if (result.ok) return { title: t("pageSavedTitle"), message: t("pageSavedMessage") };
  // Issue #105: a profile scope failure (an outdated host, a damaged scope) has its own text.
  if (PROFILE_ERROR_CODES.has(result.code)) return { title: t("pageSaveFailedTitle"), message: describeErrorCode(result.code) };
  const key = typeof result.code === "string" && Object.hasOwn(PAGE_ERROR_KEYS, result.code) ? PAGE_ERROR_KEYS[result.code] : "pageSaveErrorGeneric";
  return { title: t("pageSaveFailedTitle"), message: t(key) };
}
