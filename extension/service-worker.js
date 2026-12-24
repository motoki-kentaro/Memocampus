import { HOST_NAME } from "./host-config.js";
import { describeErrorCode } from "./search-client.js";
import { QueueError, createEventQueue } from "./event-queue.js";
import { createPolicyGate } from "./policy-gate.js";
import { chromeNativeTransport } from "./search-client.js";
import { bytesToBase64 } from "./image-format.js";
import { capturePageMetadata } from "./page-metadata.js";
import { createNavigationTracker } from "./navigation-tracker.js";
import { createNavigationStarts } from "./navigation-start.js";
import { checkHostCapabilities } from "./host-capabilities.js";
import { t } from "./i18n.js";
import { SAVE_IMAGE_MENU_ID, describeImageSaveResult, registerImageMenu, saveImageFromClick } from "./image-save.js";
import { SAVE_PAGE_MENU_ID, createPageSaver, pageSaveExclusion, pageFailureCode, validPageFailures, describePageSaveResult, registerPageMenu } from "./page-save.js";
import { HOST_UPDATE_REQUIRED, ProfileScopeError, connectScopedPort, createProfileScopeOwner, scopedTransport } from "./profile-scope.js";

const EXCLUDED_SCHEMES = new Set(["chrome:", "edge:", "about:", "chrome-extension:", "file:", "devtools:"]);

function isRecordableUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

/** One message to the host as it is: only the capability question goes so (Issue #105). */
function sendNativeUnscoped(message) {
  return new Promise((resolve, reject) => {
    chrome.runtime.sendNativeMessage(HOST_NAME, message, (response) => {
      if (chrome.runtime.lastError) return reject(new QueueError("host_unavailable"));
      resolve(response);
    });
  });
}

// Issue #105: this Chrome profile's scope. Only the service worker makes it; every request to the
// host carries it, and without it nothing is sent.
const profileScope = createProfileScopeOwner({ storage: chrome.storage.local });
const sendNative = scopedTransport(sendNativeUnscoped, () => profileScope.ensure());

/** A lasting port for this profile; the scope must be known (`profileScope.ensure()` first). */
function connectScoped() {
  return connectScopedPort(() => chrome.runtime.connectNative(HOST_NAME), profileScope.current());
}

/**
 * Before a manual save (a lasting port): this profile's scope, and a host that takes it. A host from
 * before #105 would not answer a wrapped request in a way the save could read; it is named instead.
 */
async function readyForPort() {
  try {
    await profileScope.ensure();
  } catch (error) {
    return error?.code ?? "profile_scope_unavailable";
  }
  const answer = await checkHostCapabilities({ send: sendNativeUnscoped });
  if (!answer.ok) return answer.code;
  return answer.profileScope ? null : HOST_UPDATE_REQUIRED;
}

// Quarantined or dropped events are surfaced on the toolbar icon, never discarded silently.
const IMAGE_FAILURE_KEY = "imageSaveFailure";
const PAGE_FAILURE_KEY = "pageSaveFailures";

// Only this worker writes the list. Serialize the entire read/modify/write, including
// badge refresh, so a slower snapshot cannot overwrite a newer toolbar state.
let pending = Promise.resolve();
function serializeBadgeWork(work) {
  const next = pending.then(work);
  pending = next.catch(() => {});
  return next;
}

async function pageFailures() {
  return validPageFailures((await chrome.storage.local.get(PAGE_FAILURE_KEY))[PAGE_FAILURE_KEY]);
}

// Worker-local only. A successful list write clears the storage incident;
// it does not recover a lost notification or replay the failed request.
let missedPageFailure = false;
let lastUnreadCode = null;
function changePageFailures(change, adding = false) {
  return serializeBadgeWork(async () => {
    let rows;
    try {
      rows = change(await pageFailures());
      await chrome.storage.local.set({ [PAGE_FAILURE_KEY]: rows });
      missedPageFailure = false;
    } catch (error) {
      if (adding) missedPageFailure = true;
      await renderBadge();
      throw error;
    }
    await renderBadge(rows);
  });
}

function recordPageFailure(result, tab) {
  if (result.ok || tab?.incognito !== false || !isRecordableUrl(tab.url)) return;
  const code = pageFailureCode(result.code);
  if (!code) return;
  const row = { id: crypto.randomUUID(), at: new Date().toISOString(), code, read: false, vaultHint: result.vaultHint ?? null };
  return changePageFailures((rows) => [row, ...rows], true);
}

/**
 * The last failed save, as kept in storage.session: `{ code, status? }` (language-independent, turned
 * into text when shown). A string is the display text an earlier version of this worker kept in the
 * same browser session; it is shown as it is. Anything else shows nothing.
 */
function failureText(stored, describe) {
  if (typeof stored === "string") return stored;
  if (typeof stored?.code !== "string") return "";
  return describe({ ok: false, code: stored.code, details: Number.isInteger(stored.status) ? { status: stored.status } : {} }).message;
}
const imageFailureRecord = (result) => ({ code: result.code, ...(Number.isInteger(result.details?.status) ? { status: result.details.status } : {}) });

function updateBadge() {
  return serializeBadgeWork(renderBadge);
}

async function renderBadge(rows) {
  try {
    const status = await queue.status().catch(() => null);
    const problems = status ? status.deadLetters + status.dropped : 0;
    // The last failed image save stays visible until an image is saved successfully.
    const images = await chrome.storage.session.get(IMAGE_FAILURE_KEY).catch(() => null);
    const imageFailure = failureText(images?.[IMAGE_FAILURE_KEY], describeImageSaveResult);
    const titles = [];
    const policyProblem = policy.problem();
    if (policyProblem) titles.push(describeErrorCode(policyProblem));
    if (problems > 0) titles.push(t("badgeEventsNotRecorded", status.deadLetters, status.dropped));
    if (status?.held > 0) titles.push(t("badgeEventsHeld", status.held));
    const navigationLost = status ? status.navigationInvalid + status.navigationNotStored : 0;
    if (navigationLost > 0) titles.push(t("badgeNavigationLost", navigationLost));
    if (imageFailure) titles.push(t("badgeImageFailure", imageFailure));
    const current = rows ?? await pageFailures().catch(() => null);
    if (current) lastUnreadCode = current.find((row) => !row.read)?.code ?? null;
    if (!current || !status || !images) titles.push(t("badgeStorageUnavailable"));
    if (missedPageFailure) titles.push(t("badgePageFailureLost"));
    const pageFailure = failureText({ code: lastUnreadCode }, describePageSaveResult);
    if (pageFailure) titles.push(t("badgePageFailure", pageFailure));
    await chrome.action.setBadgeText({ text: titles.length > 0 ? "!" : "" });
    await chrome.action.setTitle({ title: titles.length > 0 ? `Memocampus — ${titles.join(" / ")}` : "Memocampus" });
  } catch {
    // Badge updates are best effort.
  }
}

const policy = createPolicyGate({ send: scopedTransport(chromeNativeTransport(chrome.runtime), () => profileScope.ensure()), onChange: () => void updateBadge() });
const queue = createEventQueue({
  storage: chrome.storage.local,
  send: sendNative,
  policy,
  capabilities: () => checkHostCapabilities({ send: sendNativeUnscoped }),
  onChange: () => void updateBadge(),
});

// Observed navigation facts (Issue #41), documents only. The tracker keeps its state in memory and
// decides no privacy: every visit below is judged by the policy first, as before, and only then
// carries its navigation.
const tracker = createNavigationTracker({
  isNormalTab: async (tabId) => (await chrome.tabs.get(tabId))?.incognito === false,
});
const navigationStarts = createNavigationStarts();

/** A policy failure the host reported while delivering also stops collection at once. */
async function flushQueue() {
  const blockedBy = await queue.flush();
  if (typeof blockedBy === "string" && blockedBy.startsWith("policy_")) policy.reportFailure(blockedBy);
  return blockedBy;
}

/** Queues a visit; true if it is now in the queue (with or without its page metadata). */
async function enqueueVisit(event) {
  try {
    await queue.enqueue(event);
  } catch (error) {
    // The visit comes first: if storage could not take it with its metadata, it is kept without.
    let kept = false;
    if (event.page !== undefined && error?.code === "storage_write_failed") {
      const { page: _page, ...visit } = event;
      kept = await queue.enqueue(visit).then(
        () => true,
        () => false,
      );
    }
    // Full queue or storage failure: nowhere durable to keep it, so count it visibly.
    if (!kept) {
      await queue.recordDropped().catch(() => {});
      return false;
    }
  }
  return true;
}

/**
 * Queues a visit, then lets the tracker name it as the source of what follows in its tab. Only a
 * queued visit becomes a source, so a source is always queued before the visit that names it.
 */
async function recordVisit(event, tabId, token) {
  const kept = await enqueueVisit(event);
  if (kept && token) await tracker.recorded(tabId, token, event.id).catch(() => {});
  await flushQueue();
}

function snapshotEvent(tab, recordedAt) {
  return {
    type: "tab_snapshot",
    id: crypto.randomUUID(),
    windowId: tab.windowId,
    tabIndex: tab.index,
    url: tab.url,
    title: typeof tab.title === "string" ? tab.title : "",
    pinned: tab.pinned === true,
    incognito: tab.incognito,
    recordedAt,
  };
}

/**
 * Queues a snapshot of every tab (all or none), then delivers. The result separates
 * "queued" from "stored in SQLite" so the UI never reports unsaved snapshots as saved.
 */
async function recordAllTabs() {
  // Only tabs known to be normal are shown to the host, and only those it allows are kept: the others
  // leave no trace, not even a count. Without a complete answer nothing is recorded at all.
  const tabs = (await chrome.tabs.query({})).filter((tab) => tab.incognito === false && isRecordableUrl(tab.url || ""));
  // Issue #105: only in a profile that started recording and selected a vault; the snapshots go to
  // that selection only.
  const judged = await policy.evaluate(tabs.map((tab) => tab.url), { record: true });
  if (!judged.ok) throw new QueueError(judged.code);
  const recordedAt = new Date().toISOString();
  const events = tabs
    .filter((tab) => judged.decisions.get(tab.url) === "allow")
    .map((tab) => ({ ...snapshotEvent(tab, recordedAt), selectionGeneration: judged.selection }));
  if (events.length === 0) return { ok: true, queued: 0, stored: 0, pending: 0, deadLettered: 0 };
  await queue.enqueueAll(events);
  const blockedBy = await flushQueue();
  const { refused = 0, ...where } = await queue.locate(events.map((event) => event.id));
  return {
    ok: true,
    queued: events.length - refused,
    ...where,
    reason: where.pending > 0 && blockedBy ? describeErrorCode(blockedBy) : null,
  };
}

chrome.webNavigation.onCompleted.addListener(async (details) => {
  if (details.frameId !== 0 || !isRecordableUrl(details.url)) return;
  // Read before any await, bound to this document. Completion/commit times cannot prove that a
  // navigation began after first start. Missing evidence (including worker restart) stays unknown.
  const occurredAt = navigationStarts.completed(details);
  // Taken first, in event order: the commit this document came from, if it was observed.
  const observed = await tracker.completed(details).catch(() => null);
  // webNavigation does not say whether the tab is incognito. A tab that is gone (closed meanwhile)
  // or of unknown state is treated like an incognito one: nothing is recorded.
  let tab;
  try {
    tab = await chrome.tabs.get(details.tabId);
  } catch {
    return;
  }
  if (tab?.incognito !== false) return;
  // Decided before anything is written: a refused or undecidable visit is not kept anywhere. Issue
  // #105: nor one in a profile that has not started recording or selected a vault.
  const judged = await policy.evaluate([details.url], { occurredAt, record: true });
  if (!judged.ok || judged.decisions.get(details.url) !== "allow") return;
  const event = {
    type: "visit",
    id: crypto.randomUUID(),
    url: details.url,
    // The tab's title is the tab's now, not the event's: kept only while the tab still shows this URL,
    // so a title of a later (possibly NeverSave) URL never lands on this one (audit F-1).
    title: typeof tab.title === "string" && tab.url === details.url ? tab.title : "",
    incognito: tab.incognito,
    visitedAt: new Date().toISOString(),
    // Navigation start time is distinct from the visit timestamp; retries keep it unchanged.
    recordingOccurredAt: occurredAt === null ? null : new Date(occurredAt).toISOString(),
    // Issue #105: the selection of the vault this visit was accepted for; stored there or nowhere.
    selectionGeneration: judged.selection,
  };
  // Only now, for an allowed URL in a normal tab, is the page read: once, in this very document.
  // Without an answer the visit is recorded as before, and a stored row is left as it is.
  const page = await capturePageMetadata({
    executeScript: (options) => chrome.scripting.executeScript(options),
    tabId: details.tabId,
    documentId: details.documentId,
    url: details.url,
  });
  // The title and page were read after the load, while the page could still change its URL and content
  // (pushState, even to a NeverSave URL and back). Kept only if no history update was seen in this
  // document, up to now; otherwise the visit is recorded without them.
  if (await tracker.pristine(details.tabId, details.documentId).catch(() => false)) {
    if (page) event.page = page;
  } else {
    event.title = "";
  }
  if (observed?.navigation) event.navigation = observed.navigation;
  void recordVisit(event, details.tabId, observed?.token);
});

chrome.webNavigation.onBeforeNavigate.addListener((details) => navigationStarts.before(details));
chrome.webNavigation.onCommitted.addListener((details) => {
  navigationStarts.committed(details);
  void tracker.committed(details).catch(() => {});
});
chrome.webNavigation.onErrorOccurred.addListener((details) => navigationStarts.failed(details));
chrome.webNavigation.onCreatedNavigationTarget.addListener((details) => void tracker.createdNavigationTarget(details).catch(() => {}));
chrome.tabs.onRemoved.addListener((tabId) => {
  navigationStarts.removed(tabId);
  void tracker.tabRemoved(tabId).catch(() => {});
});
chrome.tabs.onReplaced.addListener((addedTabId, removedTabId) => {
  navigationStarts.removed(addedTabId);
  navigationStarts.removed(removedTabId);
  void tracker.tabReplaced(addedTabId, removedTabId).catch(() => {});
});

// A URL change inside a document (pushState / replaceState) is never recorded: the application keeps
// its own state. It only makes the tracker forget what the tab showed (PO decision after the audit).
chrome.webNavigation.onHistoryStateUpdated.addListener((details) => void tracker.historyStateUpdated(details).catch(() => {}));

// Menu items persist in Chrome; registering them again on startup (after install or update as before)
// creates a missing item and otherwise only re-titles it, so a changed Chrome UI language shows up.
// A failure is written to the worker's console (chrome://extensions shows it as an error) with the menu
// id and Chrome's own messages only; it never stops the worker or the other item.
function registerMenus() {
  const report = (error) => console.error(`Memocampus: ${error?.message ?? error}`);
  return Promise.all([
    registerImageMenu(chrome.contextMenus, chrome.runtime).catch(report),
    registerPageMenu(chrome.contextMenus, chrome.runtime).catch(report),
  ]);
}
// Issue #105: the scope is made (or read) at every start of the worker; a failure is retried by the
// next request that needs it, and nothing is sent meanwhile.
void profileScope.ensure().catch(() => {});
chrome.runtime.onStartup.addListener(() => {
  void flushQueue();
  registerMenus();
});
chrome.runtime.onInstalled.addListener(() => {
  void flushQueue();
  registerMenus();
});

// --- Saving images from the context menu --------------------------------------------------------

const FALLBACK_ICON = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/** A plain generated icon (no bundled asset): the saved thumbnail on success, a mark otherwise. */
async function notificationIcon(result) {
  if (result.ok && result.thumbnail) return `data:${result.thumbnail.mimeType};base64,${bytesToBase64(result.thumbnail.bytes)}`;
  try {
    const canvas = new OffscreenCanvas(64, 64);
    const context = canvas.getContext("2d");
    context.fillStyle = result.ok ? "#0b57d0" : "#a50e0e";
    context.fillRect(0, 0, 64, 64);
    context.fillStyle = "#ffffff";
    context.font = "bold 40px sans-serif";
    context.textAlign = "center";
    context.textBaseline = "middle";
    context.fillText(result.ok ? "M" : "!", 32, 34);
    const blob = await canvas.convertToBlob({ type: "image/png" });
    return `data:image/png;base64,${bytesToBase64(new Uint8Array(await blob.arrayBuffer()))}`;
  } catch {
    return FALLBACK_ICON;
  }
}

async function reportImageSave(result) {
  const { title, message } = describeImageSaveResult(result);
  try {
    if (result.ok) await chrome.storage.session.remove(IMAGE_FAILURE_KEY);
    else await chrome.storage.session.set({ [IMAGE_FAILURE_KEY]: imageFailureRecord(result) });
  } catch {
    // storage.session unavailable: the notification below still reports it
  }
  await updateBadge();
  try {
    await chrome.notifications.create(`memocampus-image-${Date.now()}`, {
      type: "basic",
      iconUrl: await notificationIcon(result),
      title,
      message,
      priority: result.ok ? 0 : 1,
    });
  } catch {
    // Notifications disabled or failing: a failure is still visible on the toolbar badge.
  }
  // Lets an open side panel react (used by the Image tab in a later slice).
  chrome.runtime.sendMessage({ type: "image-save-result", ok: result.ok, code: result.code ?? null }).catch(() => {});
}

const imageDeps = {
  fetchImpl: (...args) => fetch(...args),
  executeScript: (options) => chrome.scripting.executeScript(options),
  createImageBitmap: (...args) => createImageBitmap(...args),
  OffscreenCanvas: globalThis.OffscreenCanvas,
  subtle: crypto.subtle,
  randomUUID: () => crypto.randomUUID(),
  connect: connectScoped,
  runtime: chrome.runtime,
};

chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId !== SAVE_IMAGE_MENU_ID) return;
  // Issue #105: into this profile's vault only, through a host that keeps profiles apart.
  void readyForPort()
    .then((code) => (code === null ? saveImageFromClick(info, tab, imageDeps) : { ok: false, code }))
    .then(reportImageSave);
});

// Page captures are deliberately independent of automatic recording/policy and Image uploads.
const pageSaver = createPageSaver({
  tabs: chrome.tabs, webNavigation: chrome.webNavigation,
  capture: (options) => chrome.pageCapture.saveAsMHTML(options),
  randomUUID: () => crypto.randomUUID(), now: () => Date.now(),
  connect: () => {
    const port = connectScoped();
    port.onDisconnect.addListener(() => { void chrome.runtime.lastError; });
    return port;
  },
});
chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId !== SAVE_PAGE_MENU_ID) return;
  // Resolve explicit exclusions before probing the host or checking for an active upload.
  const exclusion = pageSaveExclusion(tab);
  const outcome = exclusion ? Promise.resolve(exclusion) : readyForPort().then((code) =>
    code === null ? pageSaver.save(info, tab) : { ok: false, code });
  void outcome.then(async (result) => {
    const { title, message, info: informational } = describePageSaveResult(result);
    if (!informational) {
      try {
        await recordPageFailure(result, tab);
      } catch {
        console.warn("Could not persist page save notification");
      }
    }
    try {
      await chrome.notifications.create(`memocampus-page-${Date.now()}`, { type: "basic", iconUrl: FALLBACK_ICON, title, message, priority: informational || result.ok ? 0 : 1 });
    } catch { /* A failed notification never turns an unconfirmed save into success. */ }
    if (informational) return;
    chrome.runtime.sendMessage({ type: "page-save-result", ok: result.ok, code: result.code ?? null, vaultToken: result.saved?.vaultToken ?? null, generation: result.saved?.generation ?? null, saveId: result.saved?.saveId ?? null }).catch(() => {});
  });
});

// Clicking the toolbar action opens the search side panel. Re-applied on every worker start.
chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {});
// Upgrade a previous worker's session code without inventing a time or Vault.
void serializeBadgeWork(async () => {
  const legacy = (await chrome.storage.session.get("pageSaveFailure")).pageSaveFailure;
  const code = pageFailureCode(legacy?.code);
  if (!code) return;
  const rows = await pageFailures();
  if (!rows.some((row) => row.id === "legacy")) {
    await chrome.storage.local.set({ [PAGE_FAILURE_KEY]: [...rows, { id: "legacy", at: null, code, read: false, vaultHint: null }] });
  }
  await chrome.storage.session.remove("pageSaveFailure");
}).catch(() => {});
void updateBadge();

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (message?.type === "page-failure-read" || message?.type === "page-failure-delete") {
    if (_sender.url?.split("#", 1)[0] !== chrome.runtime.getURL("sidepanel.html") || typeof message.id !== "string") return false;
    changePageFailures((rows) => message.type === "page-failure-delete"
      ? rows.filter((row) => row.id !== message.id)
      : rows.map((row) => row.id === message.id ? { ...row, read: true } : row)
    ).then(() => sendResponse({ ok: true }), () => sendResponse({ ok: false }));
    return true;
  }
  // Issue #105: every page of the extension asks for this profile's scope here (only this worker
  // makes one).
  if (message?.type === "profile-scope") {
    profileScope.ensure().then(
      (scope) => sendResponse({ ok: true, scope }),
      (error) => sendResponse({ ok: false, code: error instanceof ProfileScopeError ? error.code : "profile_scope_unavailable" }),
    );
    return true;
  }
  if (message?.type === "page-vault-changed") {
    pageSaver.cancel(); sendResponse({ ok: true }); return false;
  }
  if (message?.type === "policy-initialize") {
    sendResponse({ ok: false, code: "policy_start_required" });
    return false;
  }
  if (message?.type === "policy-status") {
    const request = policy.current({ maxAgeMs: 0 });
    request.then(
      async (verdict) => {
        const view = policy.view(verdict);
        // A policy that became usable releases what was held back while it was not. Issue #105: in a
        // profile that may not record (no start, no vault, an unreadable start), the run still
        // sweeps what the policy refuses (`policyVersion`: the policy itself is usable).
        if (verdict.ok || typeof verdict.policyVersion === "string") await flushQueue().catch(() => {});
        sendResponse({ ok: true, ...view, message: view.code ? describeErrorCode(view.code) : null });
      },
      () => sendResponse({ ok: false }),
    );
    return true;
  }
  if (message?.type === "flush-queue") {
    flushQueue().then(
      (blockedBy) => sendResponse({ ok: true, blockedBy }),
      () => sendResponse({ ok: false }),
    );
    return true;
  }
  if (message?.type === "queue-status") {
    queue.status().then(
      (status) => sendResponse({ ok: true, ...status, blockedReason: status.blockedBy ? describeErrorCode(status.blockedBy) : null }),
      () => sendResponse({ ok: false }),
    );
    return true;
  }
  if (message?.type !== "record-all-tabs") return false;
  recordAllTabs()
    .then((result) => sendResponse(result))
    .catch((error) => sendResponse({ ok: false, code: error?.code || null, error: queueErrorText(error) }));
  return true;
});

function queueErrorText(error) {
  if (error?.code === "queue_full") return t("queueErrorFull");
  if (error?.code === "storage_write_failed") return t("queueErrorStorage");
  if (typeof error?.code === "string") return t("queueErrorWithReason", describeErrorCode(error.code));
  return error?.message || t("queueErrorGeneric");
}
