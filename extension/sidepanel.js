import { HOST_NAME } from "./host-config.js";
import { PAGE_SIZE, MAX_QUERY_CHARS, SearchError, VAULT_UNAVAILABLE_CODES, chromeNativeTransport, createLatestGate, isWebUrl, searchPages } from "./search-client.js";
import { displayUrl, formatFullDate, formatShortDate } from "./format.js";
import { createVaultPanel } from "./vault-panel.js";
import { describePolicyStatus, describeQueueStatus, describeRecordResult } from "./queue-text.js";
import { createTabs } from "./tabs.js";
import { createImageGallery } from "./image-gallery.js";
import { mountPageFailures } from "./page-failures.js";
import { createPagePanel } from "./page-panel.js";
import { vaultNeedsAttention } from "./vault-client.js";
import { checkHostCapabilities } from "./host-capabilities.js";
import { ACTION_LABEL, DECISION_LABEL, SAME_STATE, createItemDialog, sameState } from "./item-dialog.js";
import { evaluateUrls } from "./vault-items-client.js";
import { createDeleteClient } from "./delete-client.js";
import { DELETE_TEXT, UNKNOWN_CODE, createDeleteDialog, createStatusNotice, deleteErrorText, setDangerLabel } from "./delete-ui.js";
import { createUrlHistory } from "./url-history.js";
import { createVisitCalendar, formatDate, localDayBounds } from "./visit-calendar.js";
import { t } from "./i18n.js";
import { connectScopedPort, createScopeSource, scopedTransport } from "./profile-scope.js";

const DEBOUNCE_MS = 200;

const input = document.querySelector("#query");
const summary = document.querySelector("#summary");
const results = document.querySelector("#results");
const empty = document.querySelector("#empty");
const errorBox = document.querySelector("#error");
const errorMessage = document.querySelector("#error-message");
const retryButton = document.querySelector("#retry");
const loadMoreButton = document.querySelector("#load-more");
const recordButton = document.querySelector("#record-tabs");
const recordStatus = document.querySelector("#record-status");
const openVaultSettings = document.querySelector("#open-vault-settings");
const queueStatus = document.querySelector("#queue-status");
const policyStatus = document.querySelector("#policy-status");
const policyMessage = document.querySelector("#policy-message");
const policyInitialize = document.querySelector("#policy-initialize");
const policyRecheck = document.querySelector("#policy-recheck");
const urlScroll = document.querySelector("#url-scroll");
const settingsAttention = document.querySelector("#settings-attention");
const settingsTab = document.querySelector("#tab-settings");
const itemStatus = document.querySelector("#url-item-status");
const calendarButton = document.querySelector("#visit-calendar-open");
const dateChip = document.querySelector("#visit-date-chip");
const dateChipText = document.querySelector("#visit-date-chip-text");
const dateClear = document.querySelector("#visit-date-clear");
const urlDeleteAll = document.querySelector("#url-delete-all");

// Issue #105: every request names this Chrome profile (asked of the service worker, which makes
// it); only the capability question goes unwrapped.
const scope = createScopeSource(chrome.runtime);
const sendUnscoped = chromeNativeTransport(chrome.runtime);
const send = scopedTransport(sendUnscoped, scope.get);
/** A lasting port for this profile: the scope is known by the time a person acts. */
const connectScoped = () => connectScopedPort(() => chrome.runtime.connectNative(HOST_NAME), scope.current());
void scope.get().catch(() => {});
const gate = createLatestGate();
const openPrivacySettings = () => {
  chrome.runtime.openOptionsPage().catch(() => {});
};

// Item actions (Issue #43) are offered only by a host that names `vault_items_v1`: null until known.
let itemsSupported = null;
// The calendar (Issue #5) only with a host that names `visit_calendar_v1`: an older host would ignore a
// date range and answer the unfiltered list. null until known.
let calendarSupported = null;
// Reviewed deletion (Issue #7) needs a lasting port and a host that names `item_delete_v1`: null until known.
let deleteSupported = null;
const itemDialog = createItemDialog({ send, openPrivacySettings, onVaultUnavailable: () => void vaultPanel.refresh() });
const deleteClient = createDeleteClient({
  connect: connectScoped,
  runtime: chrome.runtime,
  // The port ended or the Vault selection changed: everything shown from the old one is withdrawn.
  onInvalidated: (code) => {
    urlHistory.invalidate();
    gallery.deleteInvalidated();
    // A DELETE that was on its way has its own, lasting notice (the tab that asked says so): this line must not
    // claim anything about it.
    if (code === UNKNOWN_CODE) return;
    showItemStatus(code === "vault_switched" ? t("panelDeleteWithdrawnVaultChanged") : deleteErrorText(code));
  },
});
// The full-page History opens in a new tab; the side panel stays. A second click while the tab is being made does nothing.
const openHistoryButton = document.querySelector("#open-history");
let openingHistory = false;
openHistoryButton.addEventListener("click", () => {
  if (openingHistory) return;
  openingHistory = true;
  chrome.tabs
    .create({ url: chrome.runtime.getURL("history.html") })
    .catch(() => showItemStatus(t("panelHistoryOpenFailed")))
    .finally(() => setTimeout(() => { openingHistory = false; }, 600));
});
const deleteDialog = createDeleteDialog({ client: deleteClient });
deleteDialog.onStatus((text) => showItemStatus(text));
const tabs = createTabs(
  [
    { id: "url", tab: document.querySelector("#tab-url"), panel: document.querySelector("#panel-url"), scroller: urlScroll },
    { id: "image", tab: document.querySelector("#tab-image"), panel: document.querySelector("#panel-image") },
    { id: "page", tab: document.querySelector("#tab-page"), panel: document.querySelector("#panel-page") },
    { id: "settings", tab: settingsTab, panel: document.querySelector("#panel-settings") },
  ],
  {
    onChange: (id, previous) => {
      if (id !== "url") calendar.close({ restoreFocus: false });
      if (id === "settings" && previous !== null) void vaultPanel.refresh();
      if (id === "image") gallery.activate();
      if (id === "page") pagePanel.activate();
    },
  },
);

function showVaultAttention(needed) {
  settingsAttention.hidden = !needed;
  // The dot is decorative (aria-hidden); the accessible name and tooltip carry the same message.
  const label = t(needed ? "panelSettingsAttention" : "panelSettings");
  settingsTab.setAttribute("aria-label", label);
  settingsTab.title = label;
}

// Set once the user presses a key or a pointer, so the startup redirect never takes over their input.
let userActed = false;
for (const type of ["keydown", "pointerdown"]) {
  document.addEventListener(type, () => { userActed = true; }, { capture: true });
}

const gallery = createImageGallery({
  send,
  isActive: () => tabs.current === "image",
  openUrl: (url) => {
    if (isWebUrl(url)) chrome.tabs.create({ url }).catch(() => {});
  },
  openSettings: () => tabs.select("settings", { focus: true }),
  onVaultUnavailable: () => void vaultPanel.refresh(),
  itemDialog,
  itemsSupported: () => itemsSupported,
  onPolicyChanged: () => void evaluateRows(rows()),
  deleteDialog,
  deleteSupported: () => deleteSupported,
});

// Saves finish in the service worker; refresh the Image tab only when that does not disturb the user.
mountPageFailures(document.querySelector("#page-failures"), chrome);
const pagePanel = createPagePanel({
  connect: connectScoped, runtime: chrome.runtime,
  isActive: () => tabs.current === "page",
  openUrl: (url) => { if (isWebUrl(url)) chrome.tabs.create({ url }).catch(() => {}); },
});
chrome.runtime.onMessage.addListener((message) => {
  if (message?.type === "image-save-result" && message.ok === true) gallery.imageSaved();
  if (message?.type === "page-save-result") pagePanel.saved(message);
  if (message?.type === "page-vault-changed") pagePanel.vaultChanged();
});

const vaultPanel = createVaultPanel({
  send,
  reveal: () => tabs.select("settings"),
  onStatus: (status) => { showVaultAttention(vaultNeedsAttention(status)); pagePanel.vaultStatus(status); },
  onVaultChanged: () => {
    // Drop the previous vault's results at once so they are never shown as the new vault's.
    deleteClient.close();
    clearResults();
    // The chosen day, the open calendar and its counts were the old vault's (PO decision: cleared).
    dropDate();
    calendar.vaultChanged();
    gallery.vaultChanged();
    pagePanel.vaultChanged();
    chrome.runtime.sendMessage({ type: "page-vault-changed" }).catch(() => {});
    void runSearch();
    // Visits queued while no vault was usable can now be delivered.
    chrome.runtime
      .sendMessage({ type: "flush-queue" })
      .catch(() => {})
      .finally(() => void refreshQueueStatus());
  },
});

async function refreshQueueStatus() {
  try {
    const text = describeQueueStatus(await chrome.runtime.sendMessage({ type: "queue-status" }));
    queueStatus.textContent = text;
    queueStatus.hidden = text === "";
  } catch {
    queueStatus.hidden = true;
  }
}

function showPolicyStatus(status) {
  const text = describePolicyStatus(status);
  policyMessage.textContent = text;
  policyStatus.hidden = text === "";
  // Only first use can be initialized; a damaged or lost policy is never offered a reset. Issue #105:
  // a profile that has not started recording is sent to the same settings page to start it.
  policyInitialize.hidden = !(status?.ok === true && (status.state === "uninitialized" || status.state === "not_started"));
}

async function requestPolicy(type) {
  policyInitialize.disabled = true;
  policyRecheck.disabled = true;
  try {
    showPolicyStatus(await chrome.runtime.sendMessage({ type }));
  } catch {
    showPolicyStatus(null);
  } finally {
    policyInitialize.disabled = false;
    policyRecheck.disabled = false;
    void refreshQueueStatus();
  }
}

policyInitialize.addEventListener("click", () => void chrome.runtime.openOptionsPage());
policyRecheck.addEventListener("click", () => void requestPolicy("policy-status"));

const state = {
  token: 0,
  vaultToken: null, // the vault the shown results came from (null: a host that does not say)
  query: "",
  // The chosen local day (Issue #5), apart from the query: { year, monthIndex, day, label, visitedFrom,
  // visitedTo, vaultToken } or null. `vaultToken` is the vault whose calendar offered it.
  date: null,
  visited: null, // the range the shown list was searched with ({ visitedFrom, visitedTo }) or null
  offset: 0,
  seenUrls: new Set(),
  count: 0,
  hasMore: false,
  loadingMore: false,
  lastFailedAppend: false,
};

let debounceTimer;

function currentQuery() {
  return input.value.trim().slice(0, MAX_QUERY_CHARS);
}

function showError(error) {
  const vaultUnavailable = error instanceof SearchError && VAULT_UNAVAILABLE_CODES.has(error.code);
  showErrorText(error instanceof SearchError ? error.message : t("searchFailed"), vaultUnavailable);
  // Point at the settings tab (badge + button) without pulling the user away from the search box.
  if (vaultUnavailable) void vaultPanel.refresh();
}

function showErrorText(text, offerVaultSettings = false) {
  errorMessage.textContent = text;
  openVaultSettings.hidden = !offerVaultSettings;
  errorBox.hidden = false;
}

function updateSummary(loading) {
  if (loading) {
    summary.textContent = t("searchInProgress");
    return;
  }
  if (state.visited && state.date) {
    // A day filter is always named, also with no result.
    summary.textContent = t(state.hasMore ? "searchSummaryDayMore" : "searchSummaryDay", state.count, state.date.label);
    return;
  }
  const key = state.hasMore ? "searchSummaryMore" : state.query ? "searchSummary" : "searchSummaryRecent";
  summary.textContent = state.count === 0 ? "" : t(key, state.count);
}

// --- The day filter (Issue #5) ------------------------------------------------------------------------

const calendar = createVisitCalendar({
  launcher: calendarButton,
  popover: document.querySelector("#visit-calendar"),
  send,
  getVaultToken: () => state.vaultToken,
  getSelected: () => state.date,
  onSelect: ({ year, monthIndex, day, vaultToken }) => {
    state.date = { year, monthIndex, day, label: formatDate(year, monthIndex, day), ...localDayBounds(year, monthIndex, day), vaultToken };
    renderDateChip();
    void runSearch();
  },
  onVaultMismatch: () => {
    // The host counted in another vault than the list's: another window switched it.
    vaultMismatch();
  },
  onVaultUnavailable: () => void vaultPanel.refresh(),
  fallbackFocus: () => input.focus(),
});

function renderDateChip() {
  dateChip.hidden = state.date === null;
  dateChipText.textContent = state.date?.label ?? "";
  const label = state.date ? t("dateFilterClearWith", state.date.label) : t("dateFilterClear");
  dateClear.setAttribute("aria-label", label);
  dateClear.title = label;
}

/** Forgets the chosen day (the caller searches again if needed). */
function dropDate() {
  state.date = null;
  renderDateChip();
}

/** The list or the counts came from another vault than expected: start over in the active one. */
function vaultMismatch() {
  calendar.close({ restoreFocus: false });
  if (state.date) {
    dropDate();
    showItemStatus(t("dateFilterDroppedVaultSwitched"));
  }
  void runSearch();
}

/** The calendar can be opened with a host that offers it and a list read from a known vault. */
function updateCalendarAvailability() {
  if (calendarSupported === false) calendar.setAvailable(false, t("calendarUnsupported"));
  else if (calendarSupported === null) calendar.setAvailable(false, t("calendarCheckingHost"));
  else if (state.vaultToken === null) calendar.setAvailable(false, t("calendarNoVaultList"));
  else calendar.setAvailable(true);
}

dateClear.addEventListener("click", () => {
  if (!state.date) return;
  dropDate();
  (calendarButton.disabled ? input : calendarButton).focus();
  void runSearch();
});

function timeLabel(prefix, iso) {
  const time = document.createElement("time");
  time.dateTime = iso;
  time.title = `${prefix}: ${formatFullDate(iso)}`;
  time.textContent = `${prefix} ${formatShortDate(iso)}`;
  return time;
}

// --- Item actions on a result (Issue #43) -----------------------------------------------------------

const ROW_ACTIONS = ["never_save", "save_but_no_mcp", "publish"];
let rowCounter = 0;
let decisionStamp = 0;

const rows = () => [...results.children];

function actionsOf(li) {
  const box = li.children[1];
  return { box, badge: box.children[0], select: box.children[1] };
}

/** Shows the host's decision for a row, and disables what would not change it. */
function applyDecision(li, decision, stamp) {
  if (Number(li.dataset.decisionStamp ?? 0) > stamp) return;
  li.dataset.decisionStamp = String(stamp);
  const { badge, select } = actionsOf(li);
  badge.dataset.decision = decision ?? "";
  badge.textContent = decision ? DECISION_LABEL[decision] : t("rowStateUnknown");
  for (const option of select.children) {
    if (!option.value) continue;
    const same = decision ? sameState(option.value, decision) : false;
    option.disabled = same;
    option.textContent = same ? t("rowActionRemark", ACTION_LABEL[option.value], SAME_STATE[option.value]) : ACTION_LABEL[option.value];
  }
}

/** Asks the host how it judges the URLs of `lis`, in one batch; a later answer wins. */
async function evaluateRows(lis) {
  if (itemsSupported !== true || lis.length === 0) return;
  const stamp = ++decisionStamp;
  try {
    const decisions = await evaluateUrls(lis.map((li) => li.dataset.url), { send });
    for (const li of lis) if (results.contains(li)) applyDecision(li, decisions.get(li.dataset.url) ?? null, stamp);
  } catch {
    for (const li of lis) if (results.contains(li)) applyDecision(li, null, stamp);
  }
}

function renderActions(item) {
  rowCounter += 1;
  const box = document.createElement("div");
  box.className = "hit-actions";
  box.hidden = itemsSupported !== true;
  const badge = document.createElement("span");
  badge.className = "hit-state";
  badge.id = `hit-state-${rowCounter}`;
  badge.textContent = t("rowStateChecking");
  const select = document.createElement("select");
  select.className = "item-action";
  select.setAttribute("aria-label", t("rowActionsLabel", item.title || displayUrl(item.url)));
  select.setAttribute("aria-describedby", badge.id);
  const placeholder = document.createElement("option");
  placeholder.value = "";
  placeholder.textContent = t("rowChooseAction");
  select.append(placeholder);
  for (const action of ROW_ACTIONS) {
    const option = document.createElement("option");
    option.value = action;
    option.textContent = ACTION_LABEL[action];
    select.append(option);
  }
  select.value = "";
  box.append(badge, select);
  return box;
}

// The URL tab's status line; an unknown deletion (Issue #7) stays above every later message.
const itemNotice = createStatusNotice({
  paint: (text) => {
    itemStatus.textContent = text;
    itemStatus.hidden = text === "";
  },
  vault: () => state.vaultToken,
});
function showItemStatus(text) {
  itemNotice.show(text);
}

// --- Deleting visits (Issue #7) ---------------------------------------------------------------------------------
// A row is a URL group. Its history lists the visits of that URL; the delete buttons name what they delete.

let reopenUrl = null;
const urlHistory = createUrlHistory({
  client: deleteClient,
  dialog: deleteDialog,
  context: () => ({ query: state.query, visited: state.visited, vaultToken: state.vaultToken }),
  onVisitDeleted: (url, deleted) => {
    showItemStatus(t("panelVisitDeleted", deleted.visits));
    // The group's latest visit, title and presence in the list may have changed: list again, history reopened.
    reopenUrl = url;
    void runSearch();
  },
  onUrlDeleted: removeRow,
  onVaultMismatch: () => {
    showItemStatus(t("panelDeleteVaultSwitched"));
    void runSearch();
  },
  onFailure: (code) => showItemStatus(deleteErrorText(code)),
  onUnknown: (code, info) => itemNotice.unknown(info.vaultToken),
});

/** The range button names what it deletes: the visits matching the list's filter, or every visit. */
function updateDeleteAll() {
  const filtered = state.query !== "" || state.visited !== null;
  setDangerLabel(urlDeleteAll, filtered ? DELETE_TEXT.visitsFiltered : DELETE_TEXT.visitsAll);
  urlDeleteAll.hidden = deleteSupported !== true;
  urlDeleteAll.disabled = state.vaultToken === null;
  const label = filtered ? t("panelDeleteVisitsFilteredLabel", DELETE_TEXT.visitsFiltered) : t("panelDeleteVisitsAllLabel", DELETE_TEXT.visitsAll);
  urlDeleteAll.title = label;
  urlDeleteAll.setAttribute("aria-label", label);
}

function filterText() {
  const search = state.query ? t("filterSearch", state.query) : null;
  const date = state.visited && state.date ? t("filterDate", state.date.label) : null;
  return search && date ? t("filterBoth", search, date) : search ?? date ?? "";
}

urlDeleteAll.addEventListener("click", () => {
  if (deleteSupported !== true || state.vaultToken === null) return;
  const visited = state.visited;
  void deleteDialog.open({
    target: { scope: "visits", query: state.query, visitedFrom: visited?.visitedFrom ?? null, visitedTo: visited?.visitedTo ?? null },
    vaultToken: state.vaultToken,
    condition: filterText(),
    opener: urlDeleteAll,
    onDeleted: (deleted) => {
      showItemStatus(t("panelVisitsDeleted", deleted.visits));
      void runSearch();
    },
    onVaultMismatch: () => {
      showItemStatus(t("panelDeleteVaultSwitched"));
      void runSearch();
    },
    onStale: () => void runSearch(),
    onError: (code) => showItemStatus(deleteErrorText(code)),
    onUnknown: (code, info) => itemNotice.unknown(info.vaultToken),
  });
});

/** The host deleted `url`: its row goes, and the next page starts one row earlier. */
function removeRow(li, deleted) {
  const index = rows().indexOf(li);
  for (const row of urlHistory.rows) if (row.li === li) urlHistory.rows.delete(row);
  li.remove();
  state.seenUrls.delete(li.dataset.url);
  state.count = Math.max(0, state.count - 1);
  state.offset = Math.max(0, state.offset - 1);
  renderEmpty();
  updateSummary(false);
  showItemStatus(t("panelUrlDeleted", deleted.visits, deleted.tabSnapshots));
  updateDeleteAll();
  const next = rows()[index] ?? rows()[index - 1];
  (next?.querySelector("a.hit") ?? input).focus();
}

function chooseAction(select) {
  const li = select.closest("li");
  const action = select.value;
  if (!li || !results.contains(li) || !ROW_ACTIONS.includes(action) || itemsSupported !== true) {
    select.value = "";
    return;
  }
  showItemStatus("");
  const url = li.dataset.url;
  const label = li.dataset.title || displayUrl(url);
  const onClose = () => {
    select.value = "";
  };
  itemDialog.openPolicy({
    owner: "url",
    action,
    targets: [{ url, label: t("policyThisPage") }],
    targetText: t("policyTargetText", label, url),
    opener: select,
    onClose,
    onApplied: (result) => {
      showItemStatus(t("panelPolicyApplied", ACTION_LABEL[action], DECISION_LABEL[result.decision]));
      void evaluateRows(rows());
      gallery.policyChanged();
    },
  });
}

/** Learns once whether the host offers item actions; asked again after a failure. */
async function checkItems() {
  if (itemsSupported !== null) return;
  const answer = await checkHostCapabilities({ send: sendUnscoped });
  if (!answer.ok || itemsSupported !== null) return;
  // Issue #105: a host that cannot keep profiles apart is offered nothing that would talk to it (it
  // could only refuse); the panel's status says to update it.
  itemsSupported = answer.vaultItems && answer.profileScope;
  calendarSupported = answer.visitCalendar && answer.profileScope;
  deleteSupported = answer.itemDelete && answer.profileScope;
  urlHistory.setSupported(deleteSupported);
  updateDeleteAll();
  updateCalendarAvailability();
  for (const li of rows()) actionsOf(li).box.hidden = !itemsSupported;
  gallery.itemsChanged();
  void evaluateRows(rows());
}

function renderItem(item) {
  const link = document.createElement("a");
  link.className = "hit";
  link.href = item.url;
  link.title = item.url;
  link.dataset.source = item.source;

  const title = document.createElement("span");
  title.className = "hit-title";
  title.textContent = item.title || displayUrl(item.url);

  const url = document.createElement("span");
  url.className = "hit-url";
  url.textContent = displayUrl(item.url);

  const meta = document.createElement("span");
  meta.className = "hit-meta";
  if (item.lastVisitedAt) meta.append(timeLabel(t("resultVisited"), item.lastVisitedAt));
  if (item.lastCapturedAt) meta.append(timeLabel(t("resultSnapshot"), item.lastCapturedAt));

  link.append(title, url, meta);
  const li = document.createElement("li");
  li.dataset.url = item.url;
  li.dataset.title = item.title;
  li.append(link, renderActions(item));
  urlHistory.decorate(li, item);
  return li;
}

function appendItems(items) {
  const fragment = document.createDocumentFragment();
  const added = [];
  for (const item of items) {
    // Offsets can shift while new pages are recorded; never show a URL twice.
    if (state.seenUrls.has(item.url)) continue;
    state.seenUrls.add(item.url);
    const li = renderItem(item);
    added.push(li);
    fragment.append(li);
    state.count += 1;
  }
  results.append(fragment);
  void evaluateRows(added);
}

function clearResults() {
  gate.next(); // responses still in flight belong to the previous vault
  itemDialog.cancel("url");
  urlHistory.invalidate();
  state.vaultToken = null;
  state.visited = null;
  updateCalendarAvailability();
  updateDeleteAll();
  results.replaceChildren();
  state.seenUrls = new Set();
  state.count = 0;
  state.offset = 0;
  state.hasMore = false;
  state.loadingMore = false;
  empty.hidden = true;
  errorBox.hidden = true;
  loadMoreButton.hidden = true;
  summary.textContent = "";
  tabs.setScroll("url", 0);
}

function renderEmpty() {
  empty.hidden = state.count !== 0;
  updateDeleteAll();
  const day = state.visited && state.date ? state.date.label : null;
  if (day) empty.textContent = state.query ? t("searchEmptyQueryDay", state.query, day) : t("searchEmptyDay", day);
  else empty.textContent = state.query ? t("searchEmptyQuery", state.query) : t("searchEmptyNone");
}

async function runSearch() {
  clearTimeout(debounceTimer);
  const token = gate.next();
  state.token = token;
  state.query = currentQuery();
  // The chosen day narrows the search (AND the query), and only with a host that offers it.
  const date = state.date;
  const visited = date && calendarSupported === true ? { visitedFrom: date.visitedFrom, visitedTo: date.visitedTo } : null;
  state.visited = visited;
  state.loadingMore = false;
  state.lastFailedAppend = false;
  state.hasMore = false; // the next page of the previous list must not be asked with the new terms
  errorBox.hidden = true;
  results.setAttribute("aria-busy", "true");
  loadMoreButton.hidden = true;
  updateSummary(true);
  try {
    const page = await searchPages({ query: state.query, offset: 0, limit: PAGE_SIZE, ...visited }, { send });
    if (!gate.isCurrent(token)) return;
    if (date && page.vaultToken !== date.vaultToken) {
      // The day was chosen in another vault's calendar: it is not applied to this one.
      vaultMismatch();
      return;
    }
    // The rows are replaced: a dialog about one of them would name a row that is gone.
    itemDialog.cancel("url");
    urlHistory.invalidate();
    state.vaultToken = page.vaultToken;
    updateCalendarAvailability();
    void checkItems();
    results.replaceChildren();
    state.seenUrls = new Set();
    state.count = 0;
    state.offset = page.received;
    state.hasMore = page.hasMore;
    appendItems(page.items);
    renderEmpty();
    tabs.setScroll("url", 0);
    if (reopenUrl !== null) {
      const url = reopenUrl;
      reopenUrl = null;
      urlHistory.reopen(url);
    }
  } catch (error) {
    if (!gate.isCurrent(token)) return;
    results.replaceChildren();
    state.count = 0;
    state.hasMore = false;
    // Which vault is active is not known now: the calendar waits for a list again.
    state.vaultToken = null;
    updateCalendarAvailability();
    empty.hidden = true;
    showError(error);
  } finally {
    if (gate.isCurrent(token)) {
      results.removeAttribute("aria-busy");
      loadMoreButton.hidden = !state.hasMore;
      updateSummary(false);
    }
  }
}

async function loadMore() {
  if (!state.hasMore || state.loadingMore) return;
  const token = state.token;
  state.loadingMore = true;
  loadMoreButton.disabled = true;
  loadMoreButton.textContent = t("searchLoadingMore");
  try {
    const page = await searchPages({ query: state.query, offset: state.offset, limit: PAGE_SIZE, ...state.visited }, { send });
    if (!gate.isCurrent(token)) return;
    if (page.vaultToken !== state.vaultToken) {
      // Another vault became active (another window): its rows never join this list.
      vaultMismatch();
      return;
    }
    state.offset += page.received;
    state.hasMore = page.hasMore;
    state.lastFailedAppend = false;
    errorBox.hidden = true;
    appendItems(page.items);
  } catch (error) {
    if (!gate.isCurrent(token)) return;
    state.lastFailedAppend = true;
    showError(error);
  } finally {
    if (gate.isCurrent(token)) {
      state.loadingMore = false;
      loadMoreButton.disabled = false;
      loadMoreButton.textContent = t("searchLoadMore");
      loadMoreButton.hidden = !state.hasMore;
      updateSummary(false);
    }
  }
}

function scheduleSearch() {
  clearTimeout(debounceTimer);
  debounceTimer = setTimeout(() => {
    if (currentQuery() !== state.query) void runSearch();
  }, DEBOUNCE_MS);
}

function openResult(event) {
  const link = event.target.closest("a.hit");
  if (!link || !results.contains(link)) return;
  if (event.type === "auxclick" && event.button !== 1) return;
  event.preventDefault();
  if (!isWebUrl(link.href)) return;
  const background = event.button === 1 || event.ctrlKey || event.metaKey;
  chrome.tabs.create({ url: link.href, active: !background }).catch(() => showErrorText(t("panelTabOpenFailed")));
}

input.addEventListener("input", (event) => {
  // Wait for IME composition to finish before searching on Japanese input.
  if (event.isComposing) return;
  scheduleSearch();
});
input.addEventListener("compositionend", scheduleSearch);
input.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.isComposing) {
    if (currentQuery() !== state.query) void runSearch();
    else results.querySelector("a.hit")?.focus();
  }
});

results.addEventListener("click", openResult);
results.addEventListener("change", (event) => {
  const select = event.target.closest?.("select.item-action");
  if (select && results.contains(select)) chooseAction(select);
});
results.addEventListener("auxclick", openResult);
retryButton.addEventListener("click", () => void (state.lastFailedAppend ? loadMore() : runSearch()));
loadMoreButton.addEventListener("click", () => void loadMore());
openVaultSettings.addEventListener("click", () => tabs.select("settings", { focus: true }));
// The options page opens in a tab of its own (or the open one is focused).
document.querySelector("#open-privacy-settings").addEventListener("click", openPrivacySettings);

// Load the next page automatically as the list end scrolls into view. The URL tab scrolls on its
// own, so it is the observer root; while the tab is hidden nothing intersects.
new IntersectionObserver((entries) => {
  if (entries.some((entry) => entry.isIntersecting)) void loadMore();
}, { root: urlScroll, rootMargin: "200px" }).observe(loadMoreButton);

// Pick up pages recorded while the panel stayed open but hidden, unless the user has scrolled away.
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState !== "visible") return;
  void requestPolicy("policy-status");
  if (!state.loadingMore && tabs.getScroll("url") === 0) void runSearch();
  // Visits recorded meanwhile: the open month is counted again (no polling, no cache).
  calendar.refresh();
});

recordButton.addEventListener("click", async () => {
  recordButton.disabled = true;
  recordStatus.hidden = false;
  recordStatus.textContent = t("panelRecording");
  try {
    const result = await chrome.runtime.sendMessage({ type: "record-all-tabs" });
    recordStatus.textContent = describeRecordResult(result);
    if (result?.stored > 0) void runSearch();
  } catch (error) {
    recordStatus.textContent = describeRecordResult({ ok: false, error: error.message });
  } finally {
    recordButton.disabled = false;
    void requestPolicy("policy-status");
  }
});

tabs.select(globalThis.location?.hash === "#settings" ? "settings" : "url");
input.focus();
void runSearch();
void checkItems();
void requestPolicy("policy-status");
void vaultPanel.refresh().then((status) => {
  // Redirect (and move focus) only if the user has not started using the panel meanwhile; otherwise
  // the dot on the settings tab and the search error point the way without hiding what they use.
  if (vaultNeedsAttention(status) && !userActed) tabs.select("settings", { focus: true });
});
