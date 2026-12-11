// Issue #51, F-01: an MCP server that cannot start, stops or never answers ends a test with a
// clear reason instead of hanging it. The first tests use small Node stand-ins and always run; the
// last runs the real host and MCP server (opt-in, as the other end-to-end tests) to show that an
// unpublished vault is refused at once and a confirmed one is served.

import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { activeMcpArgs, activeSelectionGeneration, ProcessFailure, confirmPublication, revokeMcpInstance, scopedForHost, startMcp, seedLegacyPolicy, startRecordingFor } from "./real-processes.js";

const NODE = process.execPath;
const stub = (source) => [NODE, ["-e", source]];

async function failure(promise) {
  try {
    await promise;
  } catch (error) {
    assert.ok(error instanceof ProcessFailure, String(error));
    return error;
  }
  assert.fail("expected a failure");
}

test("a server that exits at start rejects every request with its exit code and stderr", async () => {
  const [bin, args] = stub("process.stderr.write('memocampus-mcp: vault refused: vault_publication_pending\\n'); process.exit(2)");
  const mcp = startMcp(bin, args, { timeoutMs: 10_000 });
  const started = Date.now();
  const error = await failure(mcp.initialize("exit-test"));
  assert.equal(error.kind, "exited");
  assert.equal(error.code, 2);
  assert.match(error.stderr, /vault_publication_pending/);
  assert.match(error.message, /exited \(code 2/);
  assert.ok(Date.now() - started < 5_000, "reported when the process ends, not at the time limit");
  // Later requests fail at once with the same reason.
  assert.equal((await failure(mcp.rpc("tools/list", {}))).kind, "exited");
  await mcp.close();
  await mcp.close();
});

test("a server that crashes while a request is waiting rejects that request", async () => {
  const [bin, args] = stub("process.stdin.once('data', () => process.exit(7))");
  const mcp = startMcp(bin, args, { timeoutMs: 10_000 });
  const error = await failure(mcp.rpc("tools/list", {}));
  assert.equal(error.kind, "exited");
  assert.equal(error.code, 7);
  await mcp.close();
});

test("a server that never answers is reported as a timeout and still stopped", async () => {
  const [bin, args] = stub("process.stdin.resume(); setInterval(() => {}, 1000)");
  const mcp = startMcp(bin, args, { timeoutMs: 200 });
  const error = await failure(mcp.rpc("initialize", {}));
  assert.equal(error.kind, "timeout");
  assert.match(error.message, /did not answer initialize within 200 ms/);
  await mcp.close();
  assert.notEqual(mcp.child.exitCode ?? mcp.child.signalCode, null, "the process is gone");
});

test("a JSON-RPC error answer is distinguished from a dead or silent server", async () => {
  const [bin, args] = stub(
    "let b='';process.stdin.on('data',c=>{b+=c;let i;while((i=b.indexOf('\\n'))>=0){const m=JSON.parse(b.slice(0,i));b=b.slice(i+1);" +
      "process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:m.id,error:{code:-32601,message:'Method not found'}})+'\\n')}})",
  );
  const mcp = startMcp(bin, args, { timeoutMs: 10_000 });
  // `rpc` hands the raw answer to tests that inspect errors themselves.
  assert.equal((await mcp.rpc("nope", {})).error.code, -32601);
  const error = await failure(mcp.request("nope", {}));
  assert.equal(error.kind, "response_error");
  assert.equal(error.error.code, -32601);
  await mcp.close();
});

test("a server that cannot be started is reported as such", async () => {
  const mcp = startMcp(path.join(process.cwd(), "no-such-memocampus-mcp.exe"), [], { timeoutMs: 10_000 });
  const error = await failure(mcp.initialize("spawn-test"));
  assert.equal(error.kind, "spawn_failed");
  await mcp.close();
});

const HOST_BIN = process.env.MEMOCAMPUS_TEST_HOST;
const MCP_BIN = process.env.MEMOCAMPUS_TEST_MCP;

test("end to end with the real host and MCP: a new vault is refused until confirmed, and again after revocation", { skip: HOST_BIN && MCP_BIN ? false : "set MEMOCAMPUS_TEST_HOST and MEMOCAMPUS_TEST_MCP to run" }, async () => {
  const { spawn } = await import("node:child_process");
  const { mkdtempSync, rmSync } = await import("node:fs");
  const os = await import("node:os");
  const appDir = mkdtempSync(path.join(os.tmpdir(), "memocampus-mcp-gate-e2e-"));
  const env = { ...process.env, MEMOCAMPUS_APP_DIR: appDir, LOCALAPPDATA: path.join(appDir, "localappdata") };
  delete env.MEMOCAMPUS_DB;
  const call = (message) =>
    new Promise((resolve, reject) => {
      const child = spawn(HOST_BIN, [], { env, cwd: appDir, stdio: ["pipe", "pipe", "pipe"] });
      const chunks = [];
      child.stdout.on("data", (chunk) => chunks.push(chunk));
      child.on("error", reject);
      child.on("close", () => {
        const out = Buffer.concat(chunks);
        if (out.length < 4) return reject(new Error("no answer"));
        resolve(JSON.parse(out.subarray(4, 4 + out.readUInt32LE(0)).toString("utf8")));
      });
      const body = Buffer.from(JSON.stringify(scopedForHost(message)), "utf8");
      const length = Buffer.alloc(4);
      length.writeUInt32LE(body.length);
      child.stdin.end(Buffer.concat([length, body]));
    });
  const vault = path.join(appDir, "profiles", "7d444840-9dc0-41f1-8f2a-1c4a3d5b6e7f", "memocampus.sqlite3");
  const servers = [];
  const start = (args) => {
    const mcp = startMcp(MCP_BIN, args, { env, timeoutMs: 15_000 });
    servers.push(mcp);
    return mcp;
  };
  try {
    seedLegacyPolicy(appDir);
    const created = await call({ type: "vault_create", requestId: "c", useDefault: true });
    assert.equal(created.status.publication, "pending");
    const args = await activeMcpArgs(call);

    // Pending: the fixed Instance/Vault pair is refused until that Instance is approved.
    const error = await failure(start(args).initialize("gate-e2e"));
    assert.equal(error.kind, "exited", String(error));
    assert.equal(error.code, 2);
    assert.match(error.stderr, /vault refused: vault_publication_pending/);

    // Confirmed: served.
    const approvedArgs = await confirmPublication(call, HOST_BIN, env);
    const mcp = start(approvedArgs);
    await mcp.initialize("gate-e2e");
    const listed = await mcp.request("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } });
    assert.notEqual(listed.isError, true, JSON.stringify(listed));

    // Revoked in the side panel: the running server refuses the next call.
    assert.equal((await revokeMcpInstance(HOST_BIN, env)).outcome, "ok");
    const refused = await mcp.rpc("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } });
    assert.match(JSON.stringify(refused), /vault_publication_pending/);
  } finally {
    for (const mcp of servers) await mcp.close();
    rmSync(appDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});

test("end to end with the real host and MCP: an encrypted vault written by the host is read by MCP only once confirmed", { skip: HOST_BIN && MCP_BIN ? false : "set MEMOCAMPUS_TEST_HOST and MEMOCAMPUS_TEST_MCP to run" }, async () => {
  const { spawn } = await import("node:child_process");
  const { mkdtempSync, readFileSync, readdirSync, rmSync, statSync } = await import("node:fs");
  const os = await import("node:os");
  const appDir = mkdtempSync(path.join(os.tmpdir(), "memocampus-mcp-enc-e2e-"));
  const env = { ...process.env, MEMOCAMPUS_APP_DIR: appDir, LOCALAPPDATA: path.join(appDir, "localappdata") };
  delete env.MEMOCAMPUS_DB;
  const call = (message) =>
    new Promise((resolve, reject) => {
      const child = spawn(HOST_BIN, [], { env, cwd: appDir, stdio: ["pipe", "pipe", "pipe"] });
      const chunks = [];
      child.stdout.on("data", (chunk) => chunks.push(chunk));
      child.on("error", reject);
      child.on("close", () => {
        const out = Buffer.concat(chunks);
        if (out.length < 4) return reject(new Error("no answer"));
        resolve(JSON.parse(out.subarray(4, 4 + out.readUInt32LE(0)).toString("utf8")));
      });
      const body = Buffer.from(JSON.stringify(scopedForHost({ requestId: "r", ...message })), "utf8");
      const length = Buffer.alloc(4);
      length.writeUInt32LE(body.length);
      child.stdin.end(Buffer.concat([length, body]));
    });
  const vault = path.join(appDir, "encrypted.sqlite3");
  const servers = [];
  try {
    seedLegacyPolicy(appDir);
    startRecordingFor(appDir);
    const begun = await call({ type: "vault_create_encrypted", path: vault });
    assert.equal(begun.ok, true, JSON.stringify(begun));
    assert.match(begun.recoverySpell, /^[A-Za-z0-9_-]{43}$/);
    assert.equal(begun.recoveryPhrase, undefined);
    const spell = begun.recoverySpell;
    const created = await call({ type: "vault_create_encrypted_commit", recoverySpell: spell });
    assert.equal(created.ok, true, JSON.stringify(created));
    assert.equal(created.status.mode, "encrypted");
    assert.equal(created.status.publication, "pending");
    const selectionGeneration = await activeSelectionGeneration(call);
    for (const [id, url, title] of [
      ["v1", "https://public.test/encrypted-row", "Public encrypted row"],
      ["v2", "https://accounts.google.com/CANARY", "CANARY private title"],
    ]) {
      const occurredAt = new Date().toISOString();
      const ack = await call({ type: "visit", id, url, title, incognito: false, selectionGeneration, recordingOccurredAt: occurredAt, visitedAt: occurredAt });
      assert.equal(ack.ok, true, JSON.stringify(ack));
      assert.equal(ack.dropped, id === "v1" ? undefined : "policy", JSON.stringify(ack));
    }
    // At rest: neither the rows nor the spell are readable in any file of the app directory.
    for (const name of readdirSync(appDir, { recursive: true })) {
      const file = path.join(appDir, String(name));
      if (!statSync(file).isFile()) continue;
      const bytes = readFileSync(file);
      assert.equal(bytes.includes("encrypted-row"), false, file);
      assert.equal(bytes.includes(spell), false, file);
    }

    const pending = await failure((await startMcpServer(servers, env, call)).initialize("enc-e2e"));
    assert.match(pending.stderr, /vault refused: vault_publication_pending/);
    await confirmPublication(call, HOST_BIN, env);
    const mcp = await startMcpServer(servers, env, call);
    await mcp.initialize("enc-e2e");
    const found = await mcp.request("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } });
    const text = JSON.stringify(found);
    assert.match(text, /encrypted-row/);
    assert.doesNotMatch(text, /CANARY/, "the privacy gate applies to encrypted vaults too");
    assert.equal(text.includes(spell), false);
  } finally {
    for (const server of servers) await server.close();
    rmSync(appDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});

async function startMcpServer(servers, env, argsOrCall) {
  const args = typeof argsOrCall === "function" ? await activeMcpArgs(argsOrCall) : argsOrCall;
  const mcp = startMcp(MCP_BIN, args, { env, timeoutMs: 15_000 });
  servers.push(mcp);
  return mcp;
}

test("end to end with the real host and MCP: a password backup of an encrypted vault restores on another PC as a new vault that MCP reads only once confirmed", { skip: HOST_BIN && MCP_BIN ? false : "set MEMOCAMPUS_TEST_HOST and MEMOCAMPUS_TEST_MCP to run" }, async () => {
  const { spawn } = await import("node:child_process");
  const { mkdtempSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync } = await import("node:fs");
  const os = await import("node:os");
  const root = mkdtempSync(path.join(os.tmpdir(), "memocampus-restore-e2e-"));
  // Two app directories: this PC and a new PC (no config, no key store entry of the first).
  const caller = (appDir) => {
    const env = { ...process.env, MEMOCAMPUS_APP_DIR: appDir, LOCALAPPDATA: path.join(appDir, "localappdata") };
    delete env.MEMOCAMPUS_DB;
    const call = (message) =>
      new Promise((resolve, reject) => {
        const child = spawn(HOST_BIN, [], { env, cwd: root, stdio: ["pipe", "pipe", "pipe"] });
        const chunks = [];
        child.stdout.on("data", (chunk) => chunks.push(chunk));
        child.on("error", reject);
        child.on("close", () => {
          const out = Buffer.concat(chunks);
          if (out.length < 4) return reject(new Error("no answer"));
          resolve(JSON.parse(out.subarray(4, 4 + out.readUInt32LE(0)).toString("utf8")));
        });
        const body = Buffer.from(JSON.stringify(scopedForHost({ requestId: "r", ...message })), "utf8");
        const length = Buffer.alloc(4);
        length.writeUInt32LE(body.length);
        child.stdin.end(Buffer.concat([length, body]));
      });
    return { env, call };
  };
  const first = caller(path.join(root, "app"));
  const second = caller(path.join(root, "app2"));
  const backups = path.join(root, "backups");
  mkdirSync(backups);
  const servers = [];
  try {
    seedLegacyPolicy(first.env.MEMOCAMPUS_APP_DIR);
    startRecordingFor(first.env.MEMOCAMPUS_APP_DIR);
    const begun = await first.call({ type: "vault_create_encrypted", path: path.join(root, "enc.sqlite3") });
    const spell = begun.recoverySpell;
    assert.equal((await first.call({ type: "vault_create_encrypted_commit", recoverySpell: spell })).ok, true);
    const selectionGeneration = await activeSelectionGeneration(first.call);
    const occurredAt = new Date().toISOString();
    const ack = await first.call({ type: "visit", id: "v1", url: "https://public.test/restored-row", title: "Restored row", incognito: false, selectionGeneration, recordingOccurredAt: occurredAt, visitedAt: occurredAt });
    assert.equal(ack.ok, true, JSON.stringify(ack));
    assert.equal(ack.dropped, undefined, JSON.stringify(ack));
    const shown = await first.call({ type: "vault_status" });
    const backedUp = await first.call({ type: "vault_backup", expectedVaultToken: shown.status.vaultToken, directory: backups, protection: "password", password: "e2e password", recoverySpell: spell });
    assert.equal(backedUp.ok, true, JSON.stringify(backedUp));
    assert.equal(backedUp.format, "D");
    const bytes = readFileSync(backedUp.backupPath);
    for (const secret of ["restored-row", "e2e password", spell, "SQLite format 3"]) assert.equal(bytes.includes(secret), false, secret);

    // The new PC: a policy of its own is ready, which must not publish the restored vault.
    seedLegacyPolicy(second.env.MEMOCAMPUS_APP_DIR);
    startRecordingFor(second.env.MEMOCAMPUS_APP_DIR);
    const inspected = await second.call({ type: "vault_restore_inspect", path: backedUp.backupPath });
    assert.deepEqual([inspected.format, inspected.needsPassword, inspected.needsSpell], ["D", true, true]);
    const target = path.join(root, "restored.sqlite3");
    const restored = await second.call({ type: "vault_restore", backupPath: backedUp.backupPath, path: target, password: "e2e password", recoverySpell: spell });
    assert.equal(restored.ok, true, JSON.stringify(restored));
    assert.equal(restored.policyCopy.state, "valid");
    assert.equal(restored.status.state, "not_configured", "restored, not active yet");
    const activated = await second.call({ type: "vault_restore_activate", expectedVaultToken: restored.vaultToken });
    assert.equal(activated.status.publication, "pending");
    const pending = await failure(startMcpServer(servers, second.env, ["--instance", "0f8fad5b-d9cb-469f-a165-70867728950e", "--vault", target]).then((mcp) => mcp.initialize("restore-e2e")));
    assert.match(pending.stderr, /vault refused: vault_publication_pending/);
    await confirmPublication(second.call, HOST_BIN, second.env);
    const mcp = await startMcpServer(servers, second.env, second.call);
    await mcp.initialize("restore-e2e");
    const found = JSON.stringify(await mcp.request("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } }));
    assert.match(found, /restored-row/);
    for (const secret of ["e2e password", spell]) assert.equal(found.includes(secret), false);
    // Nothing of the restore is readable at rest on the new PC.
    for (const name of readdirSync(path.join(root, "app2"), { recursive: true })) {
      const file = path.join(root, "app2", String(name));
      if (statSync(file).isFile()) assert.equal(readFileSync(file).includes("restored-row"), false, file);
    }
    assert.equal(readFileSync(target).includes("restored-row"), false);
  } finally {
    for (const server of servers) await server.close();
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});

test("end to end with the real host and MCP: a plain vault converted to encrypted (and back) is read by MCP only once confirmed, and the source is kept", { skip: HOST_BIN && MCP_BIN ? false : "set MEMOCAMPUS_TEST_HOST and MEMOCAMPUS_TEST_MCP to run" }, async () => {
  const { spawn } = await import("node:child_process");
  const { existsSync, mkdtempSync, readFileSync, rmSync } = await import("node:fs");
  const os = await import("node:os");
  const root = mkdtempSync(path.join(os.tmpdir(), "memocampus-convert-e2e-"));
    const env = { ...process.env, MEMOCAMPUS_APP_DIR: path.join(root, "app"), LOCALAPPDATA: path.join(root, "app", "localappdata") };
  delete env.MEMOCAMPUS_DB;
  const call = (message) =>
    new Promise((resolve, reject) => {
      const child = spawn(HOST_BIN, [], { env, cwd: root, stdio: ["pipe", "pipe", "pipe"] });
      const chunks = [];
      child.stdout.on("data", (chunk) => chunks.push(chunk));
      child.on("error", reject);
      child.on("close", () => {
        const out = Buffer.concat(chunks);
        if (out.length < 4) return reject(new Error("no answer"));
        resolve(JSON.parse(out.subarray(4, 4 + out.readUInt32LE(0)).toString("utf8")));
      });
      const body = Buffer.from(JSON.stringify(scopedForHost({ requestId: "r", ...message })), "utf8");
      const length = Buffer.alloc(4);
      length.writeUInt32LE(body.length);
      child.stdin.end(Buffer.concat([length, body]));
    });
  const visit = async (id, url) => {
    const selectionGeneration = await activeSelectionGeneration(call);
    const occurredAt = new Date().toISOString();
    const ack = await call({ type: "visit", id, url, title: `title ${id}`, incognito: false, selectionGeneration, recordingOccurredAt: occurredAt, visitedAt: occurredAt });
    assert.equal(ack.ok, true, JSON.stringify(ack));
    assert.equal(ack.dropped, url === "https://accounts.google.com/CANARY" ? "policy" : undefined, JSON.stringify(ack));
  };
  const servers = [];
  try {
    seedLegacyPolicy(env.MEMOCAMPUS_APP_DIR);
    startRecordingFor(env.MEMOCAMPUS_APP_DIR);
    const plain = path.join(root, "plain.sqlite3");
    assert.equal((await call({ type: "vault_create", path: plain })).ok, true);
    await visit("v1", "https://public.test/converted-row");
    await visit("v2", "https://accounts.google.com/CANARY");
    await confirmPublication(call, HOST_BIN, env);
    const shown = await call({ type: "vault_status" });
    assert.equal(shown.status.state, "ready");

    const encrypted = path.join(root, "encrypted.sqlite3");
    const started = await call({ type: "vault_convert_start", direction: "encrypt", expectedVaultToken: shown.status.vaultToken, path: encrypted });
    assert.equal(started.ok, true, JSON.stringify(started));
    const spell = started.recoverySpell;
    assert.match(spell, /^[A-Za-z0-9_-]{43}$/);
    await visit("v3", "https://public.test/during-conversion");
    assert.equal((await call({ type: "vault_convert_confirm", recoverySpell: spell })).ok, true);
    const activated = await call({ type: "vault_convert_activate", expectedVaultToken: started.vaultToken });
    assert.equal(activated.ok, true, JSON.stringify(activated));
    assert.equal(activated.status.mode, "encrypted");
    assert.equal(activated.status.publication, "pending", "the source's publication is not inherited");
    // MCP refuses the new vault until the user confirms it.
    const pending = await failure((await startMcpServer(servers, env, call)).initialize("convert-e2e"));
    assert.match(pending.stderr, /vault refused: vault_publication_pending/);
    await confirmPublication(call, HOST_BIN, env);
    const mcp = await startMcpServer(servers, env, call);
    await mcp.initialize("convert-e2e");
    const found = JSON.stringify(await mcp.request("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } }));
    assert.match(found, /converted-row/);
    assert.match(found, /during-conversion/, "writes made while converting are in the new vault");
    assert.doesNotMatch(found, /CANARY/, "the privacy gate still applies");
    assert.equal(found.includes(spell), false);
    await mcp.close();
    // At rest: the new vault is ciphertext; the source plain vault is kept as it was.
    assert.equal(readFileSync(encrypted).includes("converted-row"), false);
    assert.equal(readFileSync(plain).includes("converted-row"), true);

    // Slice E: re-issuing the spell makes a new encrypted vault, publication pending again; the
    // old vault is kept and the new spell is in no answer but the start's.
    const before = await call({ type: "vault_status" });
    const reissuedPath = path.join(root, "reissued.sqlite3");
    const reissued = await call({ type: "vault_convert_start", direction: "reissue", expectedVaultToken: before.status.vaultToken, path: reissuedPath });
    assert.equal(reissued.ok, true, JSON.stringify(reissued));
    const newSpell = reissued.recoverySpell;
    assert.match(newSpell, /^[A-Za-z0-9_-]{43}$/);
    assert.notEqual(newSpell, spell);
    assert.equal((await call({ type: "vault_convert_confirm", recoverySpell: spell })).error, "recovery_spell_rejected", "the old spell is not the new one");
    await visit("v4", "https://public.test/during-reissue");
    assert.equal((await call({ type: "vault_convert_confirm", recoverySpell: newSpell })).ok, true);
    const switched = await call({ type: "vault_convert_activate", expectedVaultToken: reissued.vaultToken });
    assert.equal(switched.ok, true, JSON.stringify(switched));
    assert.equal(switched.status.mode, "encrypted");
    assert.equal(switched.status.publication, "pending", "never inherited by a re-issued vault");
    const refusedAgain = await failure(startMcpServer(servers, env, ["--instance", "0f8fad5b-d9cb-469f-a165-70867728950e", "--vault", reissuedPath]).then((mcp) => mcp.initialize("reissue-e2e")));
    assert.match(refusedAgain.stderr, /vault refused: vault_publication_pending/);
    await confirmPublication(call, HOST_BIN, env);
    const mcpReissued = await startMcpServer(servers, env, call);
    await mcpReissued.initialize("reissue-e2e");
    const foundReissued = JSON.stringify(await mcpReissued.request("tools/call", { name: "memocampus_search_visits", arguments: { query: "" } }));
    assert.match(foundReissued, /during-reissue/);
    assert.match(foundReissued, /during-conversion/);
    assert.doesNotMatch(foundReissued, /CANARY/);
    assert.equal(foundReissued.includes(newSpell), false);
    await mcpReissued.close();
    assert.equal(readFileSync(reissuedPath).includes("during-reissue"), false, "ciphertext at rest");

    // And back to plain: acknowledged, a new file, publication pending again.
    const current = await call({ type: "vault_status" });
    const back = path.join(root, "back.sqlite3");
    const refused = await call({ type: "vault_convert_start", direction: "decrypt", expectedVaultToken: current.status.vaultToken, path: back });
    assert.equal(refused.error, "vault_convert_plaintext_unacknowledged");
    assert.equal(existsSync(back), false);
    const decrypted = await call({ type: "vault_convert_start", direction: "decrypt", acknowledgePlaintext: true, expectedVaultToken: current.status.vaultToken, path: back });
    assert.equal(decrypted.ok, true, JSON.stringify(decrypted));
    const done = await call({ type: "vault_convert_activate", expectedVaultToken: decrypted.vaultToken });
    assert.equal(done.status.mode, "plain");
    assert.equal(done.status.publication, "pending");
    const again = await failure(startMcpServer(servers, env, ["--instance", "0f8fad5b-d9cb-469f-a165-70867728950e", "--vault", back]).then((mcp) => mcp.initialize("convert-e2e-2")));
    assert.match(again.stderr, /vault refused: vault_publication_pending/);
    assert.equal(existsSync(encrypted) && existsSync(reissuedPath), true, "the encrypted sources are kept");
    assert.equal(existsSync(`${encrypted}.mckey`) || existsSync(`${reissuedPath}.mckey`), false, "no sidecar (Slice E)");
  } finally {
    for (const server of servers) await server.close();
    rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  }
});
