// Issue #105, Slice 1: the extension's side of one Vault per Chrome profile. The scope is made once by
// the service worker and kept in storage.local; every request to the host is wrapped with it; nothing
// is sent without it, nothing to a host that cannot keep profiles apart, and nothing is recorded or
// queued in a profile that has not started recording or selected a vault.
import { test } from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { pathToFileURL } from "node:url";
import {
  PROFILE_SCOPE_KEY,
  ProfileScopeError,
  createProfileScopeOwner,
  createScopeSource,
  isProfileScope,
  isOldHostAnswer,
  requestProfileScope,
  scopedMessage,
  connectScopedPort,
  scopedPort,
  scopedTransport,
} from "../../extension/profile-scope.js";
import { createPolicyGate } from "../../extension/policy-gate.js";
import { QUEUE_KEY } from "../../extension/event-queue.js";
import { checkHostCapabilities } from "../../extension/host-capabilities.js";
import { evaluatePolicy } from "../../extension/policy.js";
import defaults from "../../extension/policy-defaults.json" with { type: "json" };
import { extensionDir } from "./fake-dom.js";
import { chromeI18n } from "./i18n-mock.js";
import { TEST_SCOPE, TEST_SELECTION, asScopedHost } from "./profile-fixtures.js";
import { DEAD_LETTER_KEY, HELD_KEY } from "../../extension/event-queue.js";
import { SearchError, describeErrorCode } from "../../extension/search-client.js";
import { deleteErrorText } from "../../extension/delete-ui.js";
import { pageErrorText } from "../../extension/page-text.js";
import { describePageSaveResult } from "../../extension/page-save.js";
import { createDeleteClient } from "../../extension/delete-client.js";
import { t } from "../../extension/i18n.js";
import { fakeHost as optionsHost, openPage, v2, validateAnswer, click, flush } from "./options-fixtures.js";

const clone = (value) => structuredClone(value);
const settle = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms));

/** chrome.storage.local stand-in with optional delays and failures. */
function fakeStorage({ data = new Map(), failSet = false, dropSet = false, failGet = false, delay = 0 } = {}) {
  const storage = {
    data,
    gets: 0,
    sets: 0,
    async get(keys) {
      storage.gets += 1;
      if (delay) await settle(delay);
      if (failGet) throw new Error("storage unavailable");
      const out = {};
      for (const key of Array.isArray(keys) ? keys : [keys]) if (data.has(key)) out[key] = clone(data.get(key));
      return out;
    },
    async set(items) {
      storage.sets += 1;
      if (delay) await settle(delay);
      if (failSet) throw new Error("QUOTA_BYTES quota exceeded");
      if (dropSet) return;
      for (const [key, value] of Object.entries(items)) data.set(key, clone(value));
    },
  };
  return storage;
}

// --- The scope ------------------------------------------------------------------------------------

test("only the canonical form of a version 4 UUID is a scope", () => {
  assert.ok(isProfileScope(TEST_SCOPE));
  for (const bad of [undefined, null, 7, "", TEST_SCOPE.toUpperCase(), `{${TEST_SCOPE}}`, TEST_SCOPE.replaceAll("-", ""), "3f2504e0-4f89-11d3-9a0c-0305e82c3301", "00000000-0000-0000-0000-000000000000", `../${TEST_SCOPE}`, `${TEST_SCOPE} `]) {
    assert.equal(isProfileScope(bad), false, String(bad));
  }
});

test("the worker makes one scope, stores it, and uses it only once it reads it back", async () => {
  const storage = fakeStorage({ delay: 5 });
  let made = 0;
  const owner = createProfileScopeOwner({ storage, randomUUID: () => (made += 1, made === 1 ? TEST_SCOPE : crypto.randomUUID()) });
  assert.equal(owner.current(), null);
  // Many requests at once (a worker start with events and pages waiting): one scope, one write.
  const scopes = await Promise.all(Array.from({ length: 10 }, () => owner.ensure()));
  assert.deepEqual(new Set(scopes), new Set([TEST_SCOPE]));
  assert.equal(made, 1);
  assert.equal(storage.sets, 1);
  assert.equal(storage.data.get(PROFILE_SCOPE_KEY), TEST_SCOPE);
  assert.equal(owner.current(), TEST_SCOPE);
  // A restarted worker reads the same scope and makes none.
  const restarted = createProfileScopeOwner({ storage, randomUUID: () => assert.fail("never made again") });
  assert.equal(await restarted.ensure(), TEST_SCOPE);
});

test("a scope that could not be stored is never used, and a later request tries again", async () => {
  for (const options of [{ failSet: true }, { dropSet: true }, { failGet: true }]) {
    const storage = fakeStorage(options);
    const owner = createProfileScopeOwner({ storage, randomUUID: () => TEST_SCOPE });
    await assert.rejects(owner.ensure(), (error) => error instanceof ProfileScopeError && error.code === "profile_scope_unavailable", JSON.stringify(options));
    assert.equal(owner.current(), null);
  }
  const storage = fakeStorage({ failSet: true });
  const owner = createProfileScopeOwner({ storage, randomUUID: () => TEST_SCOPE });
  await assert.rejects(owner.ensure());
  storage.data.clear();
  const working = fakeStorage({ data: storage.data });
  storage.set = working.set;
  assert.equal(await owner.ensure(), TEST_SCOPE, "tried again, not stuck on the failure");
});

test("a stored value that is not a scope is never replaced: everything stops instead", async () => {
  for (const stored of ["not-a-scope", TEST_SCOPE.toUpperCase(), 42, null, { scope: TEST_SCOPE }]) {
    const storage = fakeStorage({ data: new Map([[PROFILE_SCOPE_KEY, stored]]) });
    const owner = createProfileScopeOwner({ storage, randomUUID: () => assert.fail("never made over a stored value") });
    await assert.rejects(owner.ensure(), (error) => error.code === "profile_scope_invalid", JSON.stringify(stored));
    assert.equal(storage.sets, 0);
    assert.deepEqual(storage.data.get(PROFILE_SCOPE_KEY), stored);
  }
});

test("pages never make a scope: they ask the worker, and keep asking after a failure", async () => {
  const asked = [];
  let answer = { ok: false, code: "profile_scope_invalid" };
  const runtime = { sendMessage: async (message) => (asked.push(message), answer) };
  await assert.rejects(requestProfileScope(runtime), (error) => error.code === "profile_scope_invalid");
  const source = createScopeSource(runtime);
  await assert.rejects(source.get());
  answer = { ok: true, scope: TEST_SCOPE };
  assert.equal(await source.get(), TEST_SCOPE);
  assert.equal(await source.get(), TEST_SCOPE);
  assert.equal(asked.length, 3, "kept once known");
  assert.ok(asked.every((message) => message.type === "profile-scope"));
  for (const bad of [{ ok: true, scope: "x" }, { ok: true }, undefined, { ok: false, code: "anything_else" }]) {
    await assert.rejects(requestProfileScope({ sendMessage: async () => bad }), (error) => error.code === "profile_scope_unavailable");
  }
  await assert.rejects(requestProfileScope({ sendMessage: async () => { throw new Error("no worker"); } }), (error) => error.code === "profile_scope_unavailable");
});

// --- The wrapper ----------------------------------------------------------------------------------

test("every request goes wrapped with the scope; without a scope nothing is sent", async () => {
  const sent = [];
  const send = async (message) => (sent.push(message), { ok: true, type: "x_result", requestId: message.request?.requestId });
  const transport = scopedTransport(send, async () => TEST_SCOPE);
  await transport({ type: "vault_status", requestId: "r" });
  assert.deepEqual(sent, [{ type: "scoped_request", profileScope: TEST_SCOPE, request: { type: "vault_status", requestId: "r" } }]);
  const none = scopedTransport(send, async () => { throw new ProfileScopeError("profile_scope_unavailable"); });
  await assert.rejects(none({ type: "vault_status" }), (error) => error.code === "profile_scope_unavailable");
  assert.equal(sent.length, 1);
  assert.throws(() => scopedMessage("not-a-scope", {}), (error) => error.code === "profile_scope_unavailable");
});

test("a host from before #105 is recognised by its answer to the wrapper and named, never used", async () => {
  const oldHost = { ok: false, eventId: null, error: "unknown_type" };
  assert.equal(isOldHostAnswer(oldHost), true);
  // A host of #105 refuses with its own type, an event refusal names its event: neither is an old host.
  assert.equal(isOldHostAnswer({ ok: false, type: "profile_scope_result", requestId: null, eventId: null, error: "unknown_type" }), false);
  assert.equal(isOldHostAnswer({ ok: false, eventId: "e1", error: "unknown_type" }), false);
  const transport = scopedTransport(async () => oldHost, async () => TEST_SCOPE);
  await assert.rejects(transport({ type: "policy_status", requestId: "r" }), (error) => error.code === "host_update_required");
  // The capability question is the one asked as it is, so that an old host can answer it.
  assert.deepEqual(await checkHostCapabilities({ send: async () => oldHost }), { ok: true, navigation: false, vaultItems: false, visitCalendar: false, itemDelete: false, profileScope: false });
  assert.equal((await checkHostCapabilities({ send: async (m) => ({ ok: true, type: "host_capabilities_result", requestId: m.requestId, capabilities: ["profile_scope_v1"] }) })).profileScope, true);
});

test("a lasting port wraps what it posts, keeps its scope, and is not opened without one", () => {
  const posted = [];
  let disconnected = 0;
  const raw = { postMessage: (m) => posted.push(m), disconnect: () => (disconnected += 1), onMessage: {}, onDisconnect: {}, name: "" };
  const port = scopedPort(raw, TEST_SCOPE);
  port.postMessage({ type: "item_state", requestId: "s" });
  assert.deepEqual(posted, [{ type: "scoped_request", profileScope: TEST_SCOPE, request: { type: "item_state", requestId: "s" } }]);
  assert.equal(port.onDisconnect, raw.onDisconnect);
  assert.throws(() => scopedPort(raw, null), (error) => error.code === "profile_scope_unavailable");
  assert.equal(disconnected, 1, "the port that cannot be scoped is closed at once");
});

// --- The policy gate: recording needs this profile's start and vault ---------------------------------

function gateFor(host, options = {}) {
  const scoped = asScopedHost((request) => host(request), options);
  return createPolicyGate({ send: async (message) => clone(scoped({ type: "scoped_request", profileScope: TEST_SCOPE, request: message })) });
}

const status = (request) => ({ ok: true, type: "policy_result", requestId: request.requestId, state: "ready", revision: 1, etag: "e" });
const batch = (request, extra = {}) => ({ ok: true, type: "policy_evaluate_batch_result", requestId: request.requestId, etag: "e", revision: 1, items: request.items.map((item) => ({ id: item.id, decision: "allow" })), ...extra });

test("the policy is usable only in a profile that started recording and selected a vault", async () => {
  const host = (request) => (request.type === "policy_status" ? status(request) : batch(request));
  assert.deepEqual(await gateFor(host).current(), { ok: true, version: "e", revision: 1 });
  assert.deepEqual(await gateFor(host, { recording: "not_started" }).current(), { ok: false, code: "recording_not_started", policyVersion: "e", policyRevision: 1 });
  assert.deepEqual(await gateFor(host, { vaultSelected: false }).current(), { ok: false, code: "vault_not_configured", policyVersion: "e", policyRevision: 1 });
  assert.deepEqual(await gateFor(host, { recording: "recording_state_invalid" }).current(), { ok: false, code: "recording_state_invalid", policyVersion: "e", policyRevision: 1 });
  // A status that says nothing about the profile is no answer.
  const silent = createPolicyGate({ send: async (message) => status(message) });
  assert.deepEqual(await silent.current(), { ok: false, code: "invalid_response" });
  // The side panel shows these as states of their own, never as a fault of the policy.
  const gate = gateFor(host, { recording: "not_started" });
  assert.equal(gate.view(await gate.current()).state, "not_started");
  assert.equal(gate.view({ ok: false, code: "vault_not_configured" }).state, "no_vault");
  assert.equal(gate.view({ ok: false, code: "host_update_required" }).state, "host_update_required");
});

test("an evaluation that records names one selection, and every part must name the same", async () => {
  const asked = [];
  const host = (request) => (asked.push(request), batch(request));
  const gate = gateFor(host);
  const judged = await gate.evaluate(["https://a.test/"], { record: true });
  assert.equal(judged.ok, true);
  assert.equal(judged.selection, TEST_SELECTION);
  assert.equal(asked.at(-1).purpose, "record");
  // Judging what is already kept asks for no recording, and names no selection.
  const kept = await gate.evaluate(["https://a.test/"]);
  assert.equal(kept.selection, undefined);
  assert.equal(Object.hasOwn(asked.at(-1), "purpose"), false);
  // A recording answer without a selection, or two parts with two selections, is no answer.
  const without = createPolicyGate({ send: async (message) => batch(message.request ?? message) });
  assert.deepEqual(await without.evaluate(["https://a.test/"], { record: true }), { ok: false, code: "invalid_response" });
  let part = 0;
  const switching = createPolicyGate({ send: async (message) => batch(message, { selectionGeneration: (part += 1) === 1 ? TEST_SELECTION : crypto.randomUUID() }) });
  const urls = Array.from({ length: 1001 }, (_, n) => `https://a.test/${n}`);
  assert.deepEqual(await switching.evaluate(urls, { record: true }), { ok: false, code: "vault_selection_changed" });
});

// --- The service worker -------------------------------------------------------------------------------

function swHost() {
  const host = {
    recording: "started",
    vaultSelected: true,
    selection: TEST_SELECTION,
    capabilities: ["navigation_v1", "profile_scope_v1"],
    received: [],
    scopes: [],
    respond(request) {
      if (request.type === "host_capabilities") return { ok: true, type: "host_capabilities_result", requestId: request.requestId, capabilities: host.capabilities };
      if (request.type === "policy_status") return status(request);
      if (request.type === "policy_evaluate_batch") {
        if (request.purpose === "record" && host.recording !== "started") return { ok: false, type: "policy_evaluate_batch_result", requestId: request.requestId, error: "recording_not_started" };
        if (request.purpose === "record" && !host.vaultSelected) return { ok: false, type: "policy_evaluate_batch_result", requestId: request.requestId, error: "vault_not_configured" };
        const names = { none: "allow", saveButNoMcp: "save_but_no_mcp", neverSave: "never_save" };
        return { ok: true, type: "policy_evaluate_batch_result", requestId: request.requestId, etag: "e", revision: 1, items: request.items.map((item) => ({ id: item.id, decision: names[evaluatePolicy(defaults, item.url)] })) };
      }
      host.received.push(request);
      return { ok: true, eventId: request.id };
    },
  };
  return host;
}

async function startWorker({ host = swHost(), local = new Map(), tabs = {} } = {}) {
  const listeners = {};
  const on = (name) => ({ addListener: (fn) => ((listeners[name] ??= []).push(fn)) });
  const badge = { text: "", title: "" };
  const unscoped = [];
  const scoped = asScopedHost((request) => host.respond(request), {
    addCapability: false,
    seen: host.scopes,
    recording: () => host.recording,
    vaultSelected: () => host.vaultSelected,
    selection: () => host.selection,
  });
  const runtime = {
    onStartup: on("startup"),
    onInstalled: on("installed"),
    onMessage: on("message"),
    sendMessage: async () => {},
    connectNative() {},
    lastError: undefined,
    sendNativeMessage(_name, message, reply) {
      if (message.type !== "scoped_request") unscoped.push(message.type);
      reply(clone(scoped(clone(message))));
    },
  };
  const storage = fakeStorage({ data: local });
  globalThis.chrome = {
    i18n: chromeI18n,
    runtime,
    webNavigation: { onBeforeNavigate: on("before"), onErrorOccurred: on("failed"), onCompleted: on("navigation"), onCommitted: on("committed"), onCreatedNavigationTarget: on("createdTarget"), onHistoryStateUpdated: on("historyState") },
    contextMenus: { create() {}, onClicked: on("menuClick") },
    notifications: { create: async () => {} },
    action: { setBadgeText: async ({ text }) => void (badge.text = text), setTitle: async ({ title }) => void (badge.title = title) },
    sidePanel: { setPanelBehavior: async () => {} },
    scripting: { executeScript: async () => [] },
    tabs: { onRemoved: on("tabRemoved"), onReplaced: on("tabReplaced"), get: async (id) => tabs[id], query: async () => Object.values(tabs) },
    storage: { local: storage, session: { get: async () => ({}), set: async () => {}, remove: async () => {} } },
  };
  await import(`${pathToFileURL(path.join(extensionDir, "service-worker.js")).href}?profile=${Math.random()}`);
  await settle(5);
  return {
    host,
    local,
    badge,
    unscoped,
    async navigate(url, id = 1) {
      tabs[id] = { id, windowId: 1, index: 0, url, title: "T", pinned: false, incognito: false };
      await Promise.all((listeners.navigation ?? []).map((fn) => fn({ frameId: 0, tabId: id, url, timeStamp: Date.now(), documentId: `doc-${id}-${url}` })));
      await settle(20);
    },
    message: (message) => new Promise((resolve) => listeners.message.forEach((fn) => fn(message, {}, resolve))),
  };
}

test("the worker makes this profile's scope at start, gives it to pages, and wraps every request with it", async () => {
  const worker = await startWorker();
  const scope = worker.local.get(PROFILE_SCOPE_KEY);
  assert.ok(isProfileScope(scope));
  assert.deepEqual(await worker.message({ type: "profile-scope" }), { ok: true, scope });
  await worker.navigate("https://normal.test/a");
  assert.equal(worker.host.received.length, 1);
  assert.equal(worker.host.received[0].selectionGeneration, TEST_SELECTION, "the visit names the selection it was accepted for");
  assert.ok(worker.host.scopes.length > 0 && worker.host.scopes.every((seen) => seen === scope));
  assert.deepEqual([...new Set(worker.unscoped)], ["host_capabilities"], "only the capability question goes unwrapped");
});

test("a profile that has not started recording, or has no vault, keeps nothing, not even in its queue", async () => {
  for (const [field, value, code] of [["recording", "not_started", "recording_not_started"], ["vaultSelected", false, "vault_not_configured"]]) {
    const host = swHost();
    host[field] = value;
    const worker = await startWorker({ host });
    await worker.navigate("https://normal.test/a");
    assert.deepEqual(worker.host.received, [], field);
    assert.deepEqual(worker.local.get(QUEUE_KEY) ?? [], [], `${field}: nothing queued for later`);
    assert.ok(!JSON.stringify([...worker.local]).includes("normal.test"), field);
    const shown = await worker.message({ type: "policy-status" });
    assert.equal(shown.code, code, field);
    assert.equal(worker.badge.text, "!");
    // A visit before the start is not recorded later either: starting does not bring it back.
    host[field] = field === "recording" ? "started" : true;
    await worker.message({ type: "flush-queue" });
    assert.deepEqual(worker.host.received, [], `${field}: nothing appears after the start`);
  }
});

test("without a scope nothing is sent and nothing is queued", async () => {
  const worker = await startWorker({ local: new Map([[PROFILE_SCOPE_KEY, "damaged"]]) });
  await worker.navigate("https://normal.test/a");
  assert.deepEqual(worker.host.received, []);
  assert.deepEqual(worker.host.scopes, []);
  assert.deepEqual(worker.local.get(QUEUE_KEY) ?? [], []);
  assert.equal(worker.local.get(PROFILE_SCOPE_KEY), "damaged", "never replaced");
  assert.deepEqual(await worker.message({ type: "profile-scope" }), { ok: false, code: "profile_scope_invalid" });
  assert.equal((await worker.message({ type: "policy-status" })).code, "profile_scope_invalid");
});

test("a host that does not name profile_scope_v1 is sent no event, even one already queued", async () => {
  const host = swHost();
  const queued = { type: "visit", id: "q1", url: "https://normal.test/q", title: "T", incognito: false, visitedAt: "2026-11-20T00:00:00.000Z", selectionGeneration: TEST_SELECTION };
  const worker = await startWorker({ host, local: new Map([[QUEUE_KEY, [queued]]]) });
  host.capabilities = ["navigation_v1"];
  assert.equal((await worker.message({ type: "flush-queue" })).blockedBy, "host_update_required");
  assert.deepEqual(host.received, []);
  assert.deepEqual(worker.local.get(QUEUE_KEY), [queued], "kept for a host that can take it");
  host.capabilities = ["navigation_v1", "profile_scope_v1"];
  assert.equal((await worker.message({ type: "flush-queue" })).blockedBy, null);
  assert.deepEqual(host.received.map((event) => event.id), ["q1"]);
});

// --- Review fixes (MEDIUM-1, MEDIUM-2, MEDIUM-4, MEDIUM-5) ---------------------------------------------

test("MEDIUM-1: a profile failure keeps its own text in every place a page shows an error", async () => {
  // The host's refusal of a request for its scope, and the extension's own failures, are SearchErrors.
  const refusal = { ok: false, type: "profile_scope_result", requestId: "r", eventId: null, error: "profile_scope_required" };
  const transport = scopedTransport(async () => refusal, async () => TEST_SCOPE);
  const error = await transport({ type: "vault_status", requestId: "r" }).then(() => null, (failure) => failure);
  assert.ok(error instanceof SearchError, "a SearchError, as every page expects");
  assert.equal(error.code, "profile_scope_required");
  assert.equal(error.message, describeErrorCode("profile_scope_required"));
  assert.notEqual(error.message, describeErrorCode("something_unknown"), "never the generic text");
  for (const code of ["host_update_required", "profile_scope_invalid", "profile_scope_unavailable", "profile_scope_required", "profile_scope_mismatch"]) {
    const own = describeErrorCode(code);
    assert.notEqual(own, describeErrorCode("something_unknown"), code);
    assert.equal(deleteErrorText(code), own, `delete: ${code}`);
    assert.equal(pageErrorText(code), own, `page: ${code}`);
    assert.equal(describePageSaveResult({ ok: false, code }).message, own, `page save: ${code}`);
  }
});

test("MEDIUM-2: an old host on a lasting port ends the request at once, never after its timeout", async () => {
  // A port to a host from before #105: it answers the wrapper as an unknown event, without the id.
  const listeners = [];
  const raw = {
    onMessage: { addListener: (fn) => listeners.push(fn), removeListener() {} },
    onDisconnect: { addListener() {} },
    disconnect() {},
    postMessage(message) {
      assert.equal(message.type, "scoped_request");
      setTimeout(() => listeners.forEach((fn) => fn({ ok: false, eventId: null, error: "unknown_type" })), 0);
    },
  };
  const client = createDeleteClient({ connect: () => scopedPort(raw, TEST_SCOPE), runtime: {}, timeoutMs: 30_000 });
  const started = Date.now();
  const failure = await client.state().then(() => null, (error) => error);
  assert.equal(failure?.code, "host_update_required");
  assert.ok(Date.now() - started < 1000, "no wait for the 30 s timeout");
  // A host of #105 that refuses the scope on a port is ended the same way, by its request id.
  const refusing = {
    ...raw,
    postMessage(message) {
      setTimeout(() => listeners.forEach((fn) => fn({ ok: false, type: "profile_scope_result", requestId: message.request.requestId, eventId: null, error: "profile_scope_mismatch" })), 0);
    },
  };
  listeners.length = 0;
  const other = createDeleteClient({ connect: () => scopedPort(refusing, TEST_SCOPE), runtime: {}, timeoutMs: 30_000 });
  assert.equal((await other.state().then(() => null, (error) => error))?.code, "profile_scope_mismatch");
  // Without a scope no host process is started at all.
  let connected = 0;
  assert.throws(() => connectScopedPort(() => (connected += 1, raw), null), (error) => error.code === "profile_scope_unavailable");
  assert.equal(connected, 0);
});

const AUTH_URL = "https://accounts.google.com/signin/secret-path";

test("MEDIUM-4: a profile that may not record still has what it kept swept by the policy, and records nothing new", async () => {
  assert.equal(evaluatePolicy(defaults, AUTH_URL), "neverSave");
  for (const [field, value] of [["recording", "not_started"], ["vaultSelected", false]]) {
    const host = swHost();
    host[field] = value;
    const bound = (id, url) => ({ type: "visit", id, url, title: "T", incognito: false, visitedAt: "2026-11-20T00:00:00.000Z", selectionGeneration: TEST_SELECTION });
    const local = new Map([
      [QUEUE_KEY, [bound("q-never", AUTH_URL), bound("q-keep", "https://normal.test/q")]],
      [DEAD_LETTER_KEY, [{ errorCode: "invalid_event", eventId: "d-never", failedAt: "x", event: bound("d-never", AUTH_URL) }]],
      [HELD_KEY, [{ heldCode: "vault_selection_required", eventId: "h-never", heldAt: "x", event: bound("h-never", AUTH_URL) }, { heldCode: "vault_selection_required", eventId: "h-keep", heldAt: "x", event: bound("h-keep", "https://normal.test/h") }]],
    ]);
    const worker = await startWorker({ host, local });
    await worker.message({ type: "policy-status" });
    assert.deepEqual(worker.local.get(QUEUE_KEY).map((event) => event.id), ["q-keep"], field);
    assert.deepEqual(worker.local.get(DEAD_LETTER_KEY), [], field);
    assert.deepEqual(worker.local.get(HELD_KEY).map((entry) => entry.eventId), ["h-keep"], field);
    assert.ok(!JSON.stringify([...worker.local]).includes("accounts.google.com"), `${field}: nothing refused is kept`);
    assert.deepEqual(host.received, [], `${field}: nothing delivered`);
    // A new visit is still not collected.
    await worker.navigate("https://normal.test/new");
    assert.deepEqual(worker.local.get(QUEUE_KEY).map((event) => event.id), ["q-keep"], field);
    assert.deepEqual(host.received, [], field);
  }
});

function firstRunHost({ startFails = null, recordingAfter = "started" } = {}) {
  const host = optionsHost({ policy: v2({}, { revision: 1 }) });
  host.state = "uninitialized";
  host.answers.policy_status = () => (host.state === "ready"
    ? { ok: true, state: "ready", etag: host.etag, revision: 1, schemaVersion: 2, engineVersion: 2, profileRecording: host.recording, vaultSelected: true }
    : { ok: true, state: host.state });
  host.answers.policy_get = () => ({ ok: true, state: "ready", etag: host.etag, revision: 1, schemaVersion: 2, engineVersion: 2, policy: { ...structuredClone(host.policy), revision: 1 } });
  host.answers.policy_preset = () => ({ ok: true, presetId: "default", schemaVersion: 2, engineVersion: 2, policy: v2({}, { revision: 1 }) });
  host.answers.vault_status = () => ({ ok: true, type: "vault_result", status: { state: "ready" } });
  host.answers.policy_start = (message) => {
    const checked = validateAnswer(message.policy);
    if (!checked.ok) return checked;
    // The policy is stored either way; the profile's own start may fail after it.
    host.state = "ready";
    host.recording = recordingAfter;
    return startFails ? { ok: false, error: startFails } : { ok: true, state: "ready", etag: host.etag, revision: 1 };
  };
  host.answers.profile_recording_start = () => ({ ok: false, error: "recording_state_unavailable" });
  return host;
}

test("NEW-3: the options page shows a profile failure with its own text from its first load, and a missing host as before", async () => {
  const explained = async (send) => {
    const { $ } = await openPage({ send, ofType: () => [] });
    for (let i = 0; i < 10; i += 1) await flush();
    return $("policy-explanation").textContent;
  };
  const oldHost = { ok: false, eventId: null, error: "unknown_type" };
  const cases = [
    // A host from before #105: asked to update it.
    ["host_update_required", scopedTransport(async () => oldHost, async () => TEST_SCOPE)],
    // A damaged stored scope (the worker refuses it): the page never reaches a host.
    ["profile_scope_invalid", scopedTransport(async () => assert.fail("nothing is sent"), async () => { throw new ProfileScopeError("profile_scope_invalid"); })],
    ["profile_scope_unavailable", scopedTransport(async () => assert.fail("nothing is sent"), async () => { throw new ProfileScopeError("profile_scope_unavailable"); })],
    // The host's own refusal of the scope.
    ["profile_scope_mismatch", scopedTransport(async (m) => ({ ok: false, type: "profile_scope_result", requestId: m.request.requestId, error: "profile_scope_mismatch" }), async () => TEST_SCOPE)],
  ];
  for (const [code, send] of cases) {
    const text = await explained(send);
    assert.ok(text.startsWith(describeErrorCode(code)), `${code}: ${text}`);
    assert.notEqual(describeErrorCode(code), t("errorGeneric"), code);
  }
  // No host at all: the text it had before.
  const missing = await explained(async () => { throw new SearchError("host_unavailable"); });
  assert.ok(missing.startsWith(describeErrorCode("host_unavailable")), missing);
});

test("MEDIUM-5: a stored policy whose profile start failed is never shown as recording", async () => {
  const host = firstRunHost({ startFails: "recording_state_unavailable", recordingAfter: "not_started" });
  const { $ } = await openPage(host);
  click($("start-recording"));
  for (let i = 0; i < 20; i += 1) await flush();
  assert.notEqual($("apply-status").textContent, t("optionsStartConfirmed"));
  assert.equal($("profile-start").hidden, false, "the profile's own start is offered");
  assert.match($("profile-start-status").textContent, new RegExp(describeErrorCode("recording_state_unavailable").slice(0, 12)));
  // Starting it again and failing is said so, never "started".
  click($("profile-start-recording"));
  for (let i = 0; i < 20; i += 1) await flush();
  assert.notEqual($("profile-start-status").textContent, t("optionsProfileStarted"));
  assert.equal(host.ofType("profile_recording_start").length, 1);
});

test("MEDIUM-5: a damaged or unreadable start of this profile is shown as such, with no way to start over it", async () => {
  for (const code of ["recording_state_invalid", "recording_state_unavailable"]) {
    const host = firstRunHost();
    host.state = "ready";
    host.recording = code;
    const { $ } = await openPage(host);
    for (let i = 0; i < 10; i += 1) await flush();
    assert.equal($("profile-start").hidden, false, code);
    assert.equal($("profile-start-recording").hidden, true, code);
    assert.ok($("profile-start-status").textContent.includes(describeErrorCode(code)), code);
    assert.notEqual($("apply-status").textContent, t("optionsStartConfirmed"));
  }
  // And a profile that did start shows no such section.
  const started = firstRunHost();
  started.state = "ready";
  started.recording = "started";
  const { $ } = await openPage(started);
  assert.equal($("profile-start").hidden, true);
});
