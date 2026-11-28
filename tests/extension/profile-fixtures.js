// Issue #105: the fakes of the Native Host speak the protocol of a host that keeps Chrome profiles
// apart. Every request but `host_capabilities` arrives wrapped with the profile's scope:
//
//   { type: "scoped_request", profileScope: "<uuid v4>", request: { ... } }
//
// `unwrapScoped` takes the request out (as the host does) or refuses it as the host does, so the fakes
// keep answering the requests the tests were written for, and a page that forgot to wrap one is seen.
// `asScopedHost` also adds to a fake's answers what a host of #105 says besides: the profile's
// recording state in `policy_status`, the selection in a recording `policy_evaluate_batch`, and
// `profile_scope_v1` among the capabilities. Only test code imports this file.

const SCOPE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/** The scope the side panel, settings page and History are given by the (fake) service worker. */
export const TEST_SCOPE = "7d444840-9dc0-41f1-8f2a-1c4a3d5b6e7f";
/** The selection of the profile's vault a fake host names. */
export const TEST_SELECTION = "2c9a8f1e-3b4d-4e5f-8a6b-7c8d9e0f1a2b";

/** How the host of #105 refuses a request for its scope. */
export function scopeRefusal(message, error) {
  const inner = message?.request && typeof message.request === "object" ? message.request : message;
  const text = (value) => (typeof value === "string" ? value : null);
  return { ok: false, type: "profile_scope_result", requestId: text(inner?.requestId), eventId: text(inner?.id), error };
}

/**
 * `{ request }` as the host takes it out of `message` (the capability question as it is), or
 * `{ refusal }` as the host answers instead. `expected`: the only scope accepted (any valid one if
 * not given). `seen`, if given, collects every scope that arrived.
 */
export function unwrapScoped(message, { expected = null, seen = null } = {}) {
  if (message?.type === "host_capabilities") return { request: message };
  if (message?.type !== "scoped_request") return { refusal: scopeRefusal(message, "profile_scope_required") };
  if (!SCOPE.test(message.profileScope ?? "")) return { refusal: scopeRefusal(message, "profile_scope_invalid") };
  if (expected !== null && message.profileScope !== expected) return { refusal: scopeRefusal(message, "profile_scope_mismatch") };
  seen?.push(message.profileScope);
  return { request: message.request };
}

function decorate(request, answer, { selection, recording, vaultSelected, addCapability }) {
  if (!answer || typeof answer !== "object") return answer;
  if (request?.type === "policy_status" && answer.ok === true && answer.profileRecording === undefined) {
    return { ...answer, profileRecording: recording, vaultSelected };
  }
  if (request?.type === "policy_evaluate_batch" && request.purpose === "record" && answer.ok === true && answer.selectionGeneration === undefined) {
    return { ...answer, selectionGeneration: selection };
  }
  if (addCapability && request?.type === "host_capabilities" && answer.ok === true && Array.isArray(answer.capabilities) && !answer.capabilities.includes("profile_scope_v1")) {
    return { ...answer, capabilities: [...answer.capabilities, "profile_scope_v1"] };
  }
  return answer;
}

/**
 * `respond` (a fake host's answer to one request, or a promise of it) as a host of #105: takes the
 * request out of its wrapper (or refuses it), and adds the profile's fields to the answers that
 * carry them unless the fake set them itself. `options.selection` / `recording` / `vaultSelected`
 * may be functions, read at each answer.
 */
export function asScopedHost(respond, options = {}) {
  const value = (option, fallback) => (typeof options[option] === "function" ? options[option]() : options[option] ?? fallback);
  return (message) => {
    const { request, refusal } = unwrapScoped(message, { expected: options.expected ?? null, seen: options.seen ?? null });
    if (refusal) return refusal;
    const fields = { selection: value("selection", TEST_SELECTION), recording: value("recording", "started"), vaultSelected: value("vaultSelected", true), addCapability: options.addCapability !== false };
    // For a fake written before the queue asked every host: the capability question is answered
    // here, as a current host answers it, and never reaches the fake.
    if (options.answerCapabilities && request?.type === "host_capabilities") {
      return { ok: true, type: "host_capabilities_result", requestId: request.requestId, capabilities: ["navigation_v1", "profile_scope_v1"] };
    }
    const answer = respond(request);
    return answer && typeof answer.then === "function" ? answer.then((resolved) => decorate(request, resolved, fields)) : decorate(request, answer, fields);
  };
}

/** A fake port whose `postMessage` takes each request out of its wrapper before `port` sees it. */
export function unwrappingPort(port, options = {}) {
  const post = port.postMessage.bind(port);
  port.postMessage = (message) => {
    const { request, refusal } = unwrapScoped(message, options);
    if (refusal) {
      (options.refused ?? []).push(refusal);
      throw new Error(`unscoped port message: ${JSON.stringify(refusal)}`);
    }
    return post(request);
  };
  return port;
}
