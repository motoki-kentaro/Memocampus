// The options page's model of the privacy policy: the active policy as the host returns it, the
// draft the person edits, and the messages that check, test and apply a draft. Nothing here judges a
// URL or a rule: the host alone does, and only `policy_apply` writes. The draft lives in this page's
// memory only: it is never stored, so closing the page loses it.

import { SearchError, callHost } from "./search-client.js";
import { PROFILE_ERROR_CODES } from "./profile-scope.js";

export const CATEGORY_KEYS = ["authentication", "credentials", "government", "webmail", "aiChats"];
export const LAYER_KEYS = ["neverSave", "saveButNoMcp"];
/** The layer whose builtins each category adds to (see docs/issue-010-privacy-policy.md). */
export const LAYER_OF_CATEGORY = {
  authentication: "neverSave",
  credentials: "neverSave",
  government: "saveButNoMcp",
  webmail: "saveButNoMcp",
  aiChats: "saveButNoMcp",
};
export const RULE_KINDS = ["pattern", "regex", "domainWildcard", "exact"];
export const DECISIONS = ["never_save", "save_but_no_mcp", "allow"];

// The host's `policy_status` states; any other value is not an answer.
const HOST_STATES = new Set(["ready", "uninitialized", "invalid", "unsupported", "busy", "unavailable"]);
const STATE_OF_CODE = {
  policy_not_initialized: "uninitialized",
  policy_invalid: "invalid",
  policy_unsupported: "unsupported",
  policy_busy: "busy",
  policy_unavailable: "unavailable",
};
// No answer from a host that runs this protocol; or (Issue #105) none this profile can use: a host
// to update, or a profile scope that is missing or damaged. Each keeps its code, so the page shows
// its own text (`describeErrorCode`), never a generic failure.
const NO_HOST_CODES = new Set(["host_unavailable", "timeout", "unknown_type", ...PROFILE_ERROR_CODES]);

const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const isCount = (value) => Number.isSafeInteger(value) && value >= 1;
const codeOf = (error) => (error instanceof SearchError ? error.code : "host_unavailable");

function failure(error) {
  const code = codeOf(error);
  if (Object.hasOwn(STATE_OF_CODE, code)) return { state: STATE_OF_CODE[code], code };
  if (NO_HOST_CODES.has(code)) return { state: "host_unavailable", code };
  if (code === "invalid_response") return { state: "invalid_response", code };
  return { state: "unavailable", code };
}

function isRule(rule, version) {
  if (version === 1) return typeof rule === "string";
  return isObject(rule) && RULE_KINDS.includes(rule.kind) && typeof rule.pattern === "string";
}

/** Whether `policy` has every part this page shows, in the form of its version. */
function isPolicyDocument(policy, version) {
  if (!isObject(policy) || !isObject(policy.categories) || !isObject(policy.layers)) return false;
  if (CATEGORY_KEYS.some((key) => typeof policy.categories[key] !== "boolean")) return false;
  return LAYER_KEYS.every((key) => {
    const layer = policy.layers[key];
    return isObject(layer) && typeof layer.enabled === "boolean" && Array.isArray(layer.rules) && layer.rules.every((rule) => isRule(rule, version));
  });
}

function deepFreeze(value) {
  if (value !== null && typeof value === "object") {
    for (const inner of Object.values(value)) deepFreeze(inner);
    Object.freeze(value);
  }
  return value;
}

/** The active policy of a `policy_get` reply, or null unless the reply is complete and consistent. */
export function readActive(reply) {
  const { etag, revision, schemaVersion, engineVersion, policy } = reply ?? {};
  if (typeof etag !== "string" || etag === "" || !isCount(revision) || !isCount(schemaVersion) || !isCount(engineVersion)) return null;
  if (!isObject(policy) || policy.revision !== revision || policy.schemaVersion !== schemaVersion || policy.engineVersion !== engineVersion) return null;
  if (!((schemaVersion === 1 && engineVersion === 1) || (schemaVersion === 2 && engineVersion === 2))) return null;
  if (!isPolicyDocument(policy, schemaVersion)) return null;
  // A copy of its own, frozen: nothing the page does can change what the host said is active.
  return deepFreeze({ etag, revision, schemaVersion, engineVersion, policy: structuredClone(policy) });
}

/**
 * Reads the active policy: `policy_status`, then `policy_get` only if it is ready. Resolves to
 * `{ state: "ready", active, editable }` or `{ state, code }`; it never rejects and never writes.
 */
export async function loadActivePolicy({ send }) {
  try {
    const status = await callHost({ type: "policy_status" }, { send, resultType: "policy_result" });
    if (!HOST_STATES.has(status.state)) return { state: "invalid_response", code: "invalid_response" };
    if (status.state !== "ready") return { state: status.state, code: null };
    const reply = await callHost({ type: "policy_get" }, { send, resultType: "policy_get_result" });
    const active = readActive(reply);
    if (!active) return { state: "invalid_response", code: "invalid_response" };
    // Version 1 is shown but not edited: changing it to 2 is an explicit migration (Slice 3).
    // Issue #105: the policy is shared, but starting to record is this profile's own step.
    return { state: "ready", active, editable: active.schemaVersion === 2, profileRecording: typeof status.profileRecording === "string" ? status.profileRecording : null };
  } catch (error) {
    return failure(error);
  }
}

/** Equal JSON values: the same keys (in any order), arrays in the same order. */
export function sameValue(a, b) {
  if (a === b) return true;
  if (Array.isArray(a) || Array.isArray(b)) {
    return Array.isArray(a) && Array.isArray(b) && a.length === b.length && a.every((item, index) => sameValue(item, b[index]));
  }
  if (!isObject(a) || !isObject(b)) return false;
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((key) => Object.hasOwn(b, key) && sameValue(a[key], b[key]));
}

/**
 * The identity of a rule: its kind and its text, compared exactly (case, spaces and Unicode form
 * all count). Two rules that mean the same but are written differently are two rules.
 */
export const sameRule = (a, b) => isObject(a) && isObject(b) && a.kind === b.kind && a.pattern === b.pattern;
/** A version 2 rule the person may add: a known kind and a text that is not empty. */
const isNewRule = (rule) => isRule(rule, 2) && rule.pattern !== "";

const ruleKey = (rule) => (typeof rule === "string" ? `pattern\n${rule}` : `${rule.kind}\n${rule.pattern}`);

/**
 * The changes from `active` to `draft` that may protect less: a category turned off, a layer
 * disabled, or a rule of the active policy that the draft no longer has as it was (removed, its
 * text or its kind changed). A plain comparison: it says "may", never that protection is lost, and
 * it never looks at what a rule means.
 */
export function relaxations(active, draft) {
  const found = [];
  for (const key of CATEGORY_KEYS) {
    if (active.categories[key] && !draft.categories[key]) found.push({ type: "category", key });
  }
  for (const key of LAYER_KEYS) {
    if (active.layers[key].enabled && !draft.layers[key].enabled) found.push({ type: "layer", key });
  }
  for (const key of LAYER_KEYS) {
    const left = new Map();
    for (const rule of draft.layers[key].rules) left.set(ruleKey(rule), (left.get(ruleKey(rule)) ?? 0) + 1);
    let count = 0;
    for (const rule of active.layers[key].rules) {
      const kept = left.get(ruleKey(rule)) ?? 0;
      if (kept > 0) left.set(ruleKey(rule), kept - 1);
      else count += 1;
    }
    if (count > 0) found.push({ type: "rules", key, count });
  }
  return found;
}

/**
 * The person's draft of `active`: a deep copy, so editing it never touches the active policy. It is
 * dirty exactly while it differs from the active policy, so undoing an edit makes it clean again.
 * Fields this page does not show are kept as they came. `version` counts the changes, so an answer
 * about an earlier draft can be told from one about this draft.
 */
export function createDraft(active, { editable }) {
  let draft = structuredClone(active.policy);
  let version = 0;
  const layout = { neverSave: 0, saveButNoMcp: 0 };
  const changed = () => {
    version += 1;
    return true;
  };
  const rulesOf = (layerKey) => (LAYER_KEYS.includes(layerKey) ? draft.layers[layerKey].rules : null);
  const isIndex = (rules, index) => Number.isInteger(index) && index >= 0 && index < rules.length;
  return {
    editable,
    get version() {
      return version;
    },
    /** A copy of the draft, for display and for sending. */
    get policy() {
      return structuredClone(draft);
    },
    category: (key) => draft.categories[key],
    layer: (key) => structuredClone(draft.layers[key]),
    layerEnabled: (key) => draft.layers[key].enabled,
    /** A copy of one rule of an editable draft, or null if there is none at `index`. */
    rule(layerKey, index) {
      const rules = rulesOf(layerKey);
      return editable && rules && isIndex(rules, index) ? { kind: rules[index].kind, pattern: rules[index].pattern } : null;
    },
    /** Each change below changes the draft only; false (or -1) if this draft cannot take it. */
    setCategory(key, value) {
      if (!editable || !CATEGORY_KEYS.includes(key) || typeof value !== "boolean") return false;
      draft.categories[key] = value;
      return changed();
    },
    setLayerEnabled(layerKey, enabled) {
      if (!editable || !rulesOf(layerKey) || typeof enabled !== "boolean") return false;
      // The rules stay: a disabled layer keeps them, and the host still checks them.
      draft.layers[layerKey].enabled = enabled;
      return changed();
    },
    /**
     * Adds `rule` at the end of the layer; returns its index, or -1 if the draft cannot take it: not a
     * rule, an empty text, or a rule the layer already has (the same kind and the very same text).
     * The page adds only a rule the host has just matched (see options-page.js).
     */
    appendRule(layerKey, rule) {
      const rules = rulesOf(layerKey);
      if (!editable || !rules || !isNewRule(rule) || rules.some((other) => sameRule(other, rule))) return -1;
      rules.push({ kind: rule.kind, pattern: rule.pattern });
      layout[layerKey] += 1;
      changed();
      return rules.length - 1;
    },
    /**
     * One atomic append of a whole Host-validated batch. Unlike the single-rule checker, this
     * preserves duplicates (the Host accepts them). Nothing changes for a stale version or bad
     * structure. Caller must validate the candidate and recheck the page/Active identity first.
     */
    appendRulesAtomically(layerKey, rules, { expectedVersion }) {
      const current = rulesOf(layerKey);
      if (!editable || !current || version !== expectedVersion || !Array.isArray(rules) ||
        !Array.from(rules).every((rule) => isRule(rule, 2) && Object.hasOwn(rule, "kind") &&
          Object.hasOwn(rule, "pattern") && Object.keys(rule).length === 2)) return false;
      if (rules.length === 0) return true;
      const next = [...current, ...structuredClone(rules)];
      draft = { ...draft, layers: { ...draft.layers, [layerKey]: { ...draft.layers[layerKey], rules: next } } };
      layout[layerKey] += 1;
      changed();
      return true;
    },
    /**
     * Replaces the rule at `index` with `next`, only if that place still holds `expected` and the
     * layer has not been rearranged since `layoutSeen` (see `layout`). Resolves to "replaced",
     * "unchanged" (`next` is `expected`), "missing" (the place holds another rule now), "duplicate"
     * (another rule of the layer is `next`) or "refused".
     */
    replaceRule(layerKey, index, { expected, next, layoutSeen }) {
      const rules = rulesOf(layerKey);
      if (!editable || !rules || !isNewRule(next) || !isRule(expected, 2)) return "refused";
      if (layout[layerKey] !== layoutSeen || !isIndex(rules, index) || !sameRule(rules[index], expected)) return "missing";
      if (sameRule(next, expected)) return "unchanged";
      if (rules.some((other, at) => at !== index && sameRule(other, next))) return "duplicate";
      rules[index] = { kind: next.kind, pattern: next.pattern };
      layout[layerKey] += 1;
      changed();
      return "replaced";
    },
    /** Whether the layer has this rule: the same kind and the very same text. */
    hasRule: (layerKey, rule) => Boolean(rulesOf(layerKey)?.some((other) => sameRule(other, rule))),
    /** Counts the changes of which rule is where in a layer: an edit started before one is stale. */
    layout: (layerKey) => layout[layerKey],
    deleteRule(layerKey, index) {
      const rules = rulesOf(layerKey);
      if (!editable || !rules || !isIndex(rules, index)) return false;
      rules.splice(index, 1);
      layout[layerKey] += 1;
      return changed();
    },
    dirty: () => !sameValue(draft, active.policy),
    /** Categories the draft turns off that the active policy has on. */
    weakened: () => CATEGORY_KEYS.filter((key) => active.policy.categories[key] && !draft.categories[key]),
    relaxations: () => relaxations(active.policy, draft),
    discard() {
      draft = structuredClone(active.policy);
      for (const key of LAYER_KEYS) layout[key] += 1;
      changed();
    },
  };
}

// --- Checking, testing and applying a draft -------------------------------------------------------

/** The `errors` of a refused draft, each `{ layer, ruleIndex, code }` with only what is well formed. */
function problemsOf(error) {
  const errors = error instanceof SearchError ? error.response?.errors : null;
  if (!Array.isArray(errors)) return [];
  return errors.filter(isObject).map((problem) => ({
    layer: LAYER_KEYS.includes(problem.layer) ? problem.layer : null,
    ruleIndex: Number.isSafeInteger(problem.ruleIndex) && problem.ruleIndex >= 0 ? problem.ruleIndex : null,
    code: typeof problem.code === "string" ? problem.code : "invalid_policy",
  }));
}

const refused = (error) => ({ ok: false, code: codeOf(error), problems: problemsOf(error) });

/** Whether the host could apply `policy` as it is. Resolves to `{ ok }` or `{ ok: false, code, problems }`. */
export async function validateDraft({ send, policy, requireMatchingVersion = false }) {
  try {
    const reply = await callHost({ type: "policy_validate", policy }, { send, resultType: "policy_validate_result" });
    if (!isCount(reply.schemaVersion) || !isCount(reply.engineVersion)) return { ok: false, code: "invalid_response", problems: [] };
    if (requireMatchingVersion && (reply.schemaVersion !== policy.schemaVersion || reply.engineVersion !== policy.engineVersion)) {
      return { ok: false, code: "invalid_response", problems: [] };
    }
    return { ok: true };
  } catch (error) {
    return refused(error);
  }
}

// What `policy_test_rule` may refuse, by what the person should look at.
const RULE_CODES = new Set(["invalid_rule", "invalid_pattern", "invalid_regex", "unsupported_regex", "regex_limit", "invalid_domain_wildcard", "invalid_exact_url"]);
const URL_CODES = new Set(["invalid_url"]);

/**
 * The state of a URL checker answer: "match", "no_match", "rule_error" (check the rule),
 * "url_error" (check the URL), "approval_needed" (a domain wildcard the Public Suffix List restricts, for
 * a domain not approved) or "failed" (no usable answer). Only "match" lets a rule be added.
 */
export function matchState(answer) {
  if (answer?.ok === true && answer.matched === true) return "match";
  if (answer?.ok === true && answer.matched === false) return "no_match";
  if (answer?.code === "domain_wildcard_not_approved") return "approval_needed";
  if (RULE_CODES.has(answer?.code)) return "rule_error";
  if (URL_CODES.has(answer?.code)) return "url_error";
  return "failed";
}

/** Whether one rule alone matches `url`, as the host judges it. A match, never a decision. */
export async function testRule({ send, rule, url }) {
  try {
    const reply = await callHost({ type: "policy_test_rule", rule, url }, { send, resultType: "policy_test_rule_result" });
    if (typeof reply.matched !== "boolean") return { ok: false, code: "invalid_response" };
    return { ok: true, matched: reply.matched };
  } catch (error) {
    return { ok: false, code: codeOf(error) };
  }
}

/** The decision the draft `policy` would give `url`, as the host judges it. It permits nothing. */
export async function testUrl({ send, policy, url }) {
  try {
    const reply = await callHost({ type: "policy_test_url", policy, url }, { send, resultType: "policy_test_url_result" });
    if (!DECISIONS.includes(reply.decision)) return { ok: false, code: "invalid_response", problems: [] };
    return { ok: true, decision: reply.decision };
  } catch (error) {
    return refused(error);
  }
}

// Answers after which the host has written nothing: it refused before replacing the file. Any other
// failure (no answer, a lost answer, a malformed one, or an error that may follow the write) leaves
// the outcome unknown until the active policy is read again.
const REFUSED_BEFORE_WRITE = new Set([
  "policy_conflict",
  "invalid_etag",
  "policy_version_mismatch",
  "invalid_policy_draft",
  "policy_draft_too_large",
  "policy_not_initialized",
  "unknown_type",
  "invalid_request_id",
]);

/**
 * Sends `policy_apply` once; never again by itself. Resolves to
 * - `{ outcome: "applied", etag, revision }`: the host replaced the policy;
 * - `{ outcome: "refused", code, problems }`: the host answered and wrote nothing;
 * - `{ outcome: "unknown", code }`: the policy may or may not have been replaced.
 */
export async function applyDraft({ send, expectedEtag, policy }) {
  try {
    const reply = await callHost({ type: "policy_apply", expectedEtag, policy }, { send, resultType: "policy_apply_result" });
    if (reply.state !== "ready" || typeof reply.etag !== "string" || reply.etag === "" || !isCount(reply.revision)) {
      return { outcome: "unknown", code: "invalid_response" };
    }
    return { outcome: "applied", etag: reply.etag, revision: reply.revision };
  } catch (error) {
    const code = codeOf(error);
    const problems = problemsOf(error);
    // A draft the host found invalid, with where, was refused before anything was written.
    if (REFUSED_BEFORE_WRITE.has(code) || problems.length > 0) return { outcome: "refused", code, problems };
    return { outcome: "unknown", code };
  }
}

/**
 * What the active policy `loaded` says about an apply of `submitted` in place of `expectedEtag`
 * whose answer was lost:
 * - `"not_applied"`: the policy that was replaced is still the stored one;
 * - `"applied"`: the stored policy is exactly the draft, at the next revision;
 * - `"changed"`: the stored policy is another one, so someone else may have changed it.
 */
export function compareAfterApply({ expectedEtag, submitted, loaded }) {
  if (loaded.etag === expectedEtag && loaded.revision === submitted.revision) return "not_applied";
  if (loaded.revision === submitted.revision + 1 && sameValue({ ...loaded.policy, revision: submitted.revision }, submitted)) return "applied";
  return "changed";
}

// --- Domains approved for restricted domain wildcards (the host's PSL override) -------------------

const REASONS = ["public_suffix", "unknown_suffix", "delegated_boundary", "not_registrable"];
const isSnapshot = (psl) => isObject(psl) && typeof psl.snapshotDate === "string" && typeof psl.sourceCommit === "string" && typeof psl.source === "string";
const isDomain = (domain) => typeof domain === "string" && domain !== "";

/**
 * What the host says of a domain wildcard: `{ ok, status: "valid" | "restricted" | "invalid", reason?,
 * domain?, approved?, psl }`. Only the host judges; the page shows the answer and nothing else.
 */
export async function checkDomain({ send, rule }) {
  try {
    const reply = await callHost({ type: "policy_domain_check", rule }, { send, resultType: "policy_domain_check_result" });
    if (!isSnapshot(reply.psl)) return { ok: false, code: "invalid_response" };
    const psl = { snapshotDate: reply.psl.snapshotDate, sourceCommit: reply.psl.sourceCommit, source: reply.psl.source };
    if (reply.status === "invalid") return { ok: true, status: "invalid", psl };
    if (reply.status === "valid" && isDomain(reply.domain)) return { ok: true, status: "valid", domain: reply.domain, psl };
    if (reply.status === "restricted" && isDomain(reply.domain) && REASONS.includes(reply.reason) && typeof reply.approved === "boolean") {
      return { ok: true, status: "restricted", domain: reply.domain, reason: reply.reason, approved: reply.approved, psl };
    }
    return { ok: false, code: "invalid_response" };
  } catch (error) {
    return { ok: false, code: codeOf(error) };
  }
}

/**
 * Asks the host to approve the domain of a restricted rule. The host judges the rule again and stores
 * the approval only for the very domain named; only its answer says it was stored.
 */
export async function approveDomain({ send, rule, domain }) {
  try {
    const reply = await callHost({ type: "policy_domain_approve", rule, domain }, { send, resultType: "policy_domain_approve_result" });
    if (reply.domain !== domain || typeof reply.approvedAt !== "string") return { ok: false, code: "invalid_response" };
    return { ok: true, domain: reply.domain, approvedAt: reply.approvedAt };
  } catch (error) {
    return { ok: false, code: codeOf(error) };
  }
}

/** Every approved domain: `{ domain, approvedAt, inUse }`, `inUse` null where the host cannot tell. */
export async function listApprovals({ send }) {
  try {
    const reply = await callHost({ type: "policy_domain_approvals" }, { send, resultType: "policy_domain_approvals_result" });
    if (!Array.isArray(reply.approvals) || !isSnapshot(reply.psl)) return { ok: false, code: "invalid_response" };
    const approvals = [];
    for (const item of reply.approvals) {
      if (!isObject(item) || !isDomain(item.domain) || typeof item.approvedAt !== "string" || ![true, false, null].includes(item.inUse)) {
        return { ok: false, code: "invalid_response" };
      }
      approvals.push({ domain: item.domain, approvedAt: item.approvedAt, inUse: item.inUse });
    }
    return { ok: true, approvals, psl: { snapshotDate: reply.psl.snapshotDate } };
  } catch (error) {
    return { ok: false, code: codeOf(error) };
  }
}

/** Revokes an approval; the host refuses one the active policy uses (`domain_in_use`). */
export async function revokeDomain({ send, domain }) {
  try {
    const reply = await callHost({ type: "policy_domain_revoke", domain }, { send, resultType: "policy_domain_revoke_result" });
    if (reply.domain !== domain || typeof reply.revoked !== "boolean") return { ok: false, code: "invalid_response" };
    return { ok: true, revoked: reply.revoked };
  } catch (error) {
    return { ok: false, code: codeOf(error) };
  }
}
