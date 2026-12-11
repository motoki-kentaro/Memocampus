// Shared by the opt-in end-to-end tests that run the real host and MCP server (Issue #51, F-01).
//
// Nothing here waits forever: every MCP request ends in its answer or in a `ProcessFailure` whose
// `kind` says why —
//   "spawn_failed"   the process could not be started,
//   "exited"         it ended (or closed its output) before answering; `code`, `signal`, `stderr`,
//   "timeout"        no answer within the limit; the process is still running,
//   "response_error" `request` only: the server answered with a JSON-RPC error (`error`),
//   "protocol_error" it wrote a line that is not JSON.
// Only test code imports this file; it is not a test itself.

import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import os from "node:os";
import defaults from "../../extension/policy-defaults.json" with { type: "json" };
import { TEST_SCOPE } from "./profile-fixtures.js";

/** Existing-user regression fixture, deliberately using the pre-onboarding marker and dates.
 * Only isolated temp app directories; fresh onboarding tests use the real policy_start instead. */
export function seedLegacyPolicy(appDir) {
  const relative = path.relative(os.tmpdir(), appDir);
  assert.ok(relative && !relative.startsWith("..") && !path.isAbsolute(relative));
  mkdirSync(appDir, { recursive: true });
  for (const [name, value] of [["policy.json", JSON.stringify(defaults)], ["policy.initialized", "Memocampus policy initialization v1\n"], ["policy.lock", ""]]) {
    writeFileSync(path.join(appDir, name), value, { flag: "wx" });
  }
}

// Issue #105: the host serves one Chrome profile per process. The opt-in tests talk to it as the
// extension of one profile does (`REAL_SCOPE`), whose own files are in `profileDir(appDir)`.
// The same scope the fake service worker gives the pages (`profile-fixtures.js`), so a page's own
// wrapped requests and the test's reach the same profile.
export const REAL_SCOPE = TEST_SCOPE;
export const TEST_MCP_INSTANCE = "0f8fad5b-d9cb-469f-a165-70867728950e";

/** `message` as the extension sends it: wrapped with the profile (but the capability question, or one wrapped already). */
export function scopedForHost(message) {
  if (message?.type === "host_capabilities" || message?.type === "scoped_request") return message;
  return { type: "scoped_request", profileScope: REAL_SCOPE, request: message };
}

/** Where the host keeps the test profile's config, work files and default vault. */
export const profileDir = (appDir) => path.join(appDir, "profiles", REAL_SCOPE);

/**
 * Records that recording was started in the test profile (as its first-run step does), at 1970 +
 * 1 ms, before every test timestamp. Only isolated temp app directories.
 */
export function startRecordingFor(appDir) {
  const relative = path.relative(os.tmpdir(), appDir);
  assert.ok(relative && !relative.startsWith("..") && !path.isAbsolute(relative));
  mkdirSync(profileDir(appDir), { recursive: true });
  writeFileSync(path.join(profileDir(appDir), "recording.json"), JSON.stringify({ version: 1, startedAt: 1 }));
}

export class ProcessFailure extends Error {
  constructor(kind, message, details = {}) {
    super(message);
    this.name = "ProcessFailure";
    this.kind = kind;
    Object.assign(this, details);
  }
}

const MAX_STDERR = 64 * 1024;

/**
 * Starts an MCP server speaking newline-delimited JSON-RPC on stdio.
 * `rpc` resolves with the raw message (result or error), as the tests always read it;
 * `request` also rejects a JSON-RPC error as `response_error`.
 */
export function startMcp(bin, args, { env, timeoutMs = 15_000 } = {}) {
  const child = spawn(bin, args, { env, stdio: ["pipe", "pipe", "pipe"] });
  const waiting = new Map();
  let next = 0;
  let buffer = "";
  let stderr = "";
  let ended = null;
  let closed = false;
  const whenClosed = new Promise((resolve) => child.once("close", resolve));

  const failAll = (failure) => {
    ended ??= failure;
    for (const entry of waiting.values()) {
      clearTimeout(entry.timer);
      entry.reject(failure);
    }
    waiting.clear();
  };

  child.stdin.on("error", () => {}); // EPIPE after an early exit; reported by "close" below.
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    if (stderr.length < MAX_STDERR) stderr += chunk;
  });
  child.stdout.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      if (!line.trim()) continue;
      let message;
      try {
        message = JSON.parse(line);
      } catch {
        failAll(new ProcessFailure("protocol_error", `MCP wrote a line that is not JSON: ${line.slice(0, 200)}`));
        continue;
      }
      const entry = waiting.get(message.id);
      if (entry) {
        waiting.delete(message.id);
        clearTimeout(entry.timer);
        entry.resolve(message);
      }
    }
  });
  child.once("error", (error) => {
    failAll(new ProcessFailure("spawn_failed", `MCP could not be started (${bin}): ${error.message}`, { cause: error }));
  });
  // After stdout and stderr are closed, so stderr is complete.
  child.once("close", (code, signal) => {
    closed = true;
    const details = { code, signal, stderr: stderr.trim() };
    failAll(new ProcessFailure("exited", `MCP exited (code ${code}, signal ${signal}) before answering${details.stderr ? `: ${details.stderr}` : ""}`, details));
  });

  const rpc = (method, params) => {
    if (ended) return Promise.reject(ended);
    const id = ++next;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        waiting.delete(id);
        reject(new ProcessFailure("timeout", `MCP did not answer ${method} within ${timeoutMs} ms${stderr ? `; stderr: ${stderr.trim()}` : ""}`, { method }));
      }, timeoutMs);
      waiting.set(id, { resolve, reject, timer });
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });
  };

  const request = async (method, params) => {
    const message = await rpc(method, params);
    if (message.error) {
      throw new ProcessFailure("response_error", `MCP answered ${method} with error ${message.error.code}: ${message.error.message}`, { error: message.error });
    }
    return message.result;
  };

  const notify = (method, params) => {
    if (!ended) child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method, ...(params ? { params } : {}) })}\n`);
  };

  /** The 2025-06-18 handshake every test starts with. */
  const initialize = async (name) => {
    const result = await request("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name, version: "0" } });
    notify("notifications/initialized");
    return result;
  };

  /** Stops the server (if it still runs) and waits until it is gone. Safe to call twice. */
  const close = async () => {
    if (!closed && child.exitCode === null && child.signalCode === null) child.kill();
    if (child.pid !== undefined) await whenClosed;
  };

  return { child, rpc, request, notify, initialize, close, stderr: () => stderr };
}

/**
 * Confirms MCP publication of the active vault through the real host, as the side panel does:
 * the token is the one `vault_status` shows. `call` sends one Native Messaging message.
 */
export async function activeMcpArgs(call, instanceId = TEST_MCP_INSTANCE) {
  const shown = await call({ type: "vault_status", requestId: "mcp-target" });
  assert.equal(shown.ok, true, JSON.stringify(shown));
  assert.equal(shown.status?.state, "ready", JSON.stringify(shown));
  assert.equal(typeof shown.status?.vaultPath, "string", JSON.stringify(shown));
  return ["--instance", instanceId, "--vault", shown.status.vaultPath];
}

export async function activeSelectionGeneration(call) {
  const answer = await call({
    type: "policy_evaluate_batch",
    requestId: "selection-probe",
    purpose: "record",
    items: [{ id: "selection-probe", url: "https://synthetic.test/" }],
  });
  assert.equal(answer.ok, true, JSON.stringify(answer));
  assert.equal(typeof answer.selectionGeneration, "string", JSON.stringify(answer));
  return answer.selectionGeneration;
}

/** The current publication boundary is Instance-scoped Native Host administration. */
export async function runMcpAdmin(hostBin, env, request) {
  const child = spawn(hostBin, ["--mcp-admin"], {
    env,
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  const chunks = [];
  const errors = [];
  child.stdout.on("data", (chunk) => chunks.push(chunk));
  child.stderr.on("data", (chunk) => errors.push(chunk));
  child.stdin.end(JSON.stringify(request));
  const [code] = await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("close", (status, signal) => resolve([status, signal]));
  });
  const stderr = Buffer.concat(errors).toString("utf8");
  assert.equal(stderr, "", "management IPC does not write diagnostics to stderr");
  const response = JSON.parse(Buffer.concat(chunks).toString("utf8"));
  assert.equal(code, 0, JSON.stringify(response));
  return response;
}

export async function grantActiveMcpInstance(hostBin, env, call, instanceId = TEST_MCP_INSTANCE) {
  const args = await activeMcpArgs(call, instanceId);
  const response = await runMcpAdmin(hostBin, env, {
    version: 1,
    requestId: randomUUID(),
    op: "grant",
    instanceId,
    vaultPath: args[3],
  });
  assert.equal(response.outcome, "ok", JSON.stringify(response));
  return args;
}

export async function revokeMcpInstance(hostBin, env, instanceId = TEST_MCP_INSTANCE) {
  const response = await runMcpAdmin(hostBin, env, {
    version: 1,
    requestId: randomUUID(),
    op: "revoke",
    instanceId,
  });
  assert.equal(response.outcome, "ok", JSON.stringify(response));
  return response;
}

/** Kept as a test helper name: this now explicitly approves one synthetic MCP Instance. */
export async function confirmPublication(call, hostBin, env, instanceId = TEST_MCP_INSTANCE) {
  return grantActiveMcpInstance(hostBin, env, call, instanceId);
}
