// Instance publication is managed by Tray. The Extension must not present the obsolete
// Vault-scoped approval state or send its retired confirmation operation.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { loadSidePanel, pages, settle, tokenOf } from "./fake-dom.js";

async function openSettings($) {
  $("#tab-settings").dispatch("click");
  await settle(20);
}

test("Vault settings direct MCP approval to Tray without showing Vault-scoped status", async () => {
  const { $, host } = await loadSidePanel({ vaults: { A: pages("A", 2) }, active: "A" });
  await settle(30);
  await openSettings($);

  const note = $("#vault-mcp-approval-note").textContent;
  assert.match(note, /MCPサーバー設定…/);
  assert.equal(host.status().publication, "pending", "legacy status may still be returned by the Host");
  assert.equal(host.requests.some(({ type }) => type.startsWith("vault_publication_")), false);

  const [html, panel, worker] = await Promise.all([
    readFile(new URL("../../extension/sidepanel.html", import.meta.url), "utf8"),
    readFile(new URL("../../extension/vault-panel.js", import.meta.url), "utf8"),
    readFile(new URL("../../extension/service-worker.js", import.meta.url), "utf8"),
  ]);
  assert.doesNotMatch(html, /vault-publication|vaultPublication/);
  assert.doesNotMatch(panel, /vault_publication_(?:confirm|revoke)|vault-publication/);
  assert.doesNotMatch(worker, /vault_publication_(?:confirm|revoke)/, "service worker has no retired approval relay");
});

test("the fake Host rejects the retired Vault approval request without changing state", async () => {
  const { host } = await loadSidePanel({ vaults: { A: pages("A", 2) }, active: "A" });
  const answer = await host.handle({
    type: "vault_publication_confirm",
    requestId: "legacy-approval",
    expectedVaultToken: tokenOf("A"),
  });

  assert.equal(answer.ok, false);
  assert.equal(answer.error, "mcp_target_pending");
  assert.deepEqual([...host.published], []);
  assert.equal(host.status().publication, "pending");
});

test("tray guidance is localized and Native Host still refuses the retired approval request", async () => {
  const [ja, en, main] = await Promise.all([
    readFile(new URL("../../extension/_locales/ja/messages.json", import.meta.url), "utf8").then(JSON.parse),
    readFile(new URL("../../extension/_locales/en/messages.json", import.meta.url), "utf8").then(JSON.parse),
    readFile(new URL("../../native-host/src/main.rs", import.meta.url), "utf8"),
  ]);
  assert.match(ja.vaultMcpApprovalTrayNote.message, /タスクトレイ.*MCPサーバー設定/);
  assert.match(en.vaultMcpApprovalTrayNote.message, /Memocampus Tray.*MCP server settings/);
  assert.match(main, /Some\("vault_publication_confirm"\)\s*=>\s*write_message\(&publication_paused\(&value\)\)\?/);
  assert.match(main, /const MCP_TARGET_PENDING: &str = "mcp_target_pending"/);
});
