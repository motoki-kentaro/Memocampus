// The Chrome profile this extension runs in, as the Native Host knows it (Issue #105, Slice 1).
//
// Chrome gives an extension no identifier of its profile, so the extension makes one: a random
// UUID (version 4), kept in this profile's chrome.storage.local under `profileScope`. It is never
// synced (storage.local, not storage.sync), needs no Google account, and is gone with the
// extension's data (uninstalling). Every request to the host carries it, wrapped:
//
//   { type: "scoped_request", profileScope: "<uuid>", request: { type, ... } }
//
// and the host keeps each profile's active vault and start of recording apart. A host from before
// #105 does not know the wrapper and answers it as an unknown event: it can do nothing with it, so
// a new extension can never write into the vault of an old host (`host_update_required`).
//
// The scope is a routing identifier, not a credential: it keeps the profiles of one person apart
// in normal use, and nothing more. A copy of a Chrome profile's folder copies it too.
//
// Rules:
// - Only the service worker makes the scope (`createProfileScopeOwner`); every other page asks it
//   (`requestProfileScope`). One making at a time, and a scope is used only once it is stored.
// - A stored value that is not a scope is never replaced: replacing it would silently move the
//   profile to a new, empty state. Everything stops instead (`profile_scope_invalid`).
// - No scope, no request: nothing is sent to the host without one.

import { SearchError } from "./search-client.js";

export const PROFILE_SCOPE_KEY = "profileScope";
export const SCOPED_REQUEST = "scoped_request";
/** A host from before #105 (or one that does not name `profile_scope_v1`). */
export const HOST_UPDATE_REQUIRED = "host_update_required";
/** The host's refusal of a request for its scope (`profile_scope_result`). */
export const PROFILE_SCOPE_RESULT = "profile_scope_result";
/**
 * The codes of this file and of the host's scope refusals: each has its own text
 * (`describeErrorCode`), which every UI shows instead of a generic error.
 */
export const PROFILE_ERROR_CODES = new Set([
  HOST_UPDATE_REQUIRED,
  "profile_scope_unavailable",
  "profile_scope_invalid",
  "profile_scope_required",
  "profile_scope_mismatch",
]);

const SCOPE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/** A scope exactly as this extension makes it: a version 4 UUID, lower case, hyphenated. */
export const isProfileScope = (value) => typeof value === "string" && SCOPE.test(value);

/**
 * A failure about the profile scope. A SearchError, so every page shows its own text for it (its
 * message is the localized one) and every caller reads its `code` as for any host error.
 */
export class ProfileScopeError extends SearchError {
  constructor(code) {
    super(code);
    this.name = "ProfileScopeError";
  }
}

/** The code of the host's scope refusal, or null if `response` is none. */
const scopeRefusalCode = (response) =>
  response?.ok === false && response.type === PROFILE_SCOPE_RESULT
    ? PROFILE_ERROR_CODES.has(response.error) ? response.error : "profile_scope_invalid"
    : null;

/**
 * The service worker's owner of the scope. `ensure()` resolves to the stored scope, making and
 * storing one first if there is none; it rejects with a ProfileScopeError:
 *   profile_scope_unavailable  storage could not be read or written, or did not keep the scope
 *   profile_scope_invalid      something that is not a scope is stored (never replaced)
 * Concurrent calls share one attempt; a failed attempt is tried again by the next call.
 * `current()` is the scope once known, else null (for code that cannot wait, such as a port).
 */
export function createProfileScopeOwner({ storage, randomUUID = () => crypto.randomUUID() }) {
  let known = null;
  let attempt = null;

  async function read() {
    try {
      return (await storage.get(PROFILE_SCOPE_KEY))?.[PROFILE_SCOPE_KEY];
    } catch {
      throw new ProfileScopeError("profile_scope_unavailable");
    }
  }

  async function establish() {
    const stored = await read();
    if (stored !== undefined) {
      if (!isProfileScope(stored)) throw new ProfileScopeError("profile_scope_invalid");
      return stored;
    }
    const made = randomUUID();
    if (!isProfileScope(made)) throw new ProfileScopeError("profile_scope_unavailable");
    try {
      await storage.set({ [PROFILE_SCOPE_KEY]: made });
    } catch {
      throw new ProfileScopeError("profile_scope_unavailable");
    }
    // Used only as storage gives it back: a scope that was not kept would change on the next start.
    const kept = await read();
    if (kept === made) return made;
    throw new ProfileScopeError(kept === undefined || isProfileScope(kept) ? "profile_scope_unavailable" : "profile_scope_invalid");
  }

  function ensure() {
    if (known) return Promise.resolve(known);
    attempt ??= establish().then(
      (scope) => {
        known = scope;
        return scope;
      },
      (error) => {
        attempt = null;
        throw error;
      },
    );
    return attempt;
  }

  return { ensure, current: () => known };
}

/**
 * For every page but the service worker: the scope, as the service worker has it (it makes one if
 * needed). Rejects with a ProfileScopeError; never makes a scope itself.
 */
export async function requestProfileScope(runtime) {
  let answer;
  try {
    answer = await runtime.sendMessage({ type: "profile-scope" });
  } catch {
    throw new ProfileScopeError("profile_scope_unavailable");
  }
  if (answer?.ok === true && isProfileScope(answer.scope)) return answer.scope;
  throw new ProfileScopeError(typeof answer?.code === "string" && answer.code.startsWith("profile_scope_") ? answer.code : "profile_scope_unavailable");
}

/** A page's scope, asked once and kept; asked again after a failure. */
export function createScopeSource(runtime) {
  let known = null;
  let asking = null;
  const get = () => {
    if (known) return Promise.resolve(known);
    asking ??= requestProfileScope(runtime).then(
      (scope) => {
        known = scope;
        return scope;
      },
      (error) => {
        asking = null;
        throw error;
      },
    );
    return asking;
  };
  return { get, current: () => known };
}

/** `message` as the host of #105 takes it, for the profile `scope`. */
export function scopedMessage(scope, message) {
  if (!isProfileScope(scope)) throw new ProfileScopeError("profile_scope_unavailable");
  return { type: SCOPED_REQUEST, profileScope: scope, request: message };
}

/**
 * How a host from before #105 answers the wrapper: as an event of unknown type with no id. A host
 * of #105 never answers a wrapped request so (its refusals name `profile_scope_result`).
 */
export const isOldHostAnswer = (response) =>
  response?.ok === false && response.error === "unknown_type" && response.eventId === null && response.type === undefined;

/**
 * `send` (one request, one answer: sendNativeMessage) for the profile whose scope `getScope`
 * gives. Rejects with a ProfileScopeError when there is no scope (nothing is sent) or when the host
 * is from before #105 (`host_update_required`).
 */
export function scopedTransport(send, getScope) {
  return async (message) => {
    const scope = await getScope();
    const response = await send(scopedMessage(scope, message));
    if (isOldHostAnswer(response)) throw new ProfileScopeError(HOST_UPDATE_REQUIRED);
    const refused = scopeRefusalCode(response);
    if (refused) throw new ProfileScopeError(refused);
    return response;
  };
}

/**
 * `scopedPort(connect(), scope)`, with the scope checked before anything is connected: without a
 * scope no host process is started at all.
 */
export function connectScopedPort(connect, scope) {
  if (!isProfileScope(scope)) throw new ProfileScopeError("profile_scope_unavailable");
  return scopedPort(connect(), scope);
}

/**
 * A lasting port (connectNative) for the profile `scope`: every message it posts is wrapped; what
 * it receives is the host's own answer. `scope` must be known already (a port is made at once).
 *
 * A host from before #105 answers a wrapped request without its `requestId` (an unknown event), and
 * a host of #105 refuses one it cannot take with `profile_scope_result`. Either answer is given to
 * the request it is about (the host answers in order: the oldest one not answered yet) as that
 * request's own failure, `{ ok: false, type: "<type>_result", requestId, error }`, so the client ends
 * it at once with a code the UI shows (`host_update_required`, `profile_scope_*`) instead of waiting
 * for its timeout. Every other message is passed on as the host sent it.
 */
export function scopedPort(port, scope) {
  if (!isProfileScope(scope)) {
    try { port.disconnect(); } catch {}
    throw new ProfileScopeError("profile_scope_unavailable");
  }
  // The requests posted and not answered yet, oldest first.
  const asked = [];
  const listeners = new Map();
  // One translation per message, whatever the number of listeners.
  const translated = new WeakMap();
  const translate = (message) => {
    if (message === null || typeof message !== "object") return message;
    if (!translated.has(message)) translated.set(message, translateOnce(message));
    return translated.get(message);
  };
  const translateOnce = (message) => {
    const code = isOldHostAnswer(message) ? HOST_UPDATE_REQUIRED : scopeRefusalCode(message);
    if (code === null) {
      const index = asked.findIndex((entry) => entry.requestId !== undefined && entry.requestId === message?.requestId);
      if (index >= 0) asked.splice(index, 1);
      return message;
    }
    const index = typeof message?.requestId === "string" ? asked.findIndex((entry) => entry.requestId === message.requestId) : -1;
    const [entry] = asked.splice(index >= 0 ? index : 0, 1);
    return { ok: false, type: `${entry?.type ?? "unknown"}_result`, requestId: entry?.requestId ?? null, error: code };
  };
  return {
    postMessage: (message) => {
      asked.push({ requestId: message?.requestId, type: message?.type });
      port.postMessage(scopedMessage(scope, message));
    },
    disconnect: () => port.disconnect(),
    onMessage: {
      addListener: (listener) => {
        const wrapped = (message, ...rest) => listener(translate(message), ...rest);
        listeners.set(listener, wrapped);
        port.onMessage.addListener(wrapped);
      },
      removeListener: (listener) => {
        const wrapped = listeners.get(listener);
        if (wrapped) port.onMessage.removeListener?.(wrapped);
        listeners.delete(listener);
      },
      hasListener: (listener) => listeners.has(listener),
    },
    onDisconnect: port.onDisconnect,
    get name() {
      return port.name;
    },
  };
}
