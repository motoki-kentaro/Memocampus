import { test } from "node:test";
import assert from "node:assert/strict";
import { createDocument, settle } from "./fake-dom.js";
import { mountPageFailures } from "../../extension/page-failures.js";
import { pageFailureCode } from "../../extension/page-save.js";

test("Page opens without acknowledgement, renders text only and keeps read rows until deletion", async () => {
  globalThis.document = createDocument();
  const root = document.createElement("details");
  const list = document.createElement("ol");
  root.append(document.createElement("summary"), document.createElement("div"), list);
  const messages = [];
  let change;
  const row = { id: "a", read: false, code: "vault_locked", vaultHint: "<img onerror=SECRET>", at: "2026-01-01T00:00:00Z" };
  mountPageFailures(root, {
    storage: {
      local: { get: async () => ({ pageSaveFailures: [row] }) },
      onChanged: { addListener(fn) { change = (newValue) => fn({ pageSaveFailures: { newValue } }, "local"); } },
    },
    runtime: { sendMessage: async (message) => { messages.push(message); return { ok: true }; } },
  });
  await settle();
  root.open = true;
  assert.equal(root.hidden, false);
  assert.deepEqual(messages, []);
  assert.match(list.querySelector("strong").textContent, /<img onerror=SECRET>/);
  assert.equal(list.querySelector("img"), null);
  assert.match(list.querySelector("p").textContent, /ロック/);
  list.querySelector("button").dispatch("click");
  change([{ ...row, read: true }]);
  assert.equal(list.children.length, 1);
  assert.match(list.querySelector("strong").textContent, /既読/);
  list.querySelector("button").dispatch("click");
  assert.deepEqual(messages, [{ type: "page-failure-read", id: "a" }, { type: "page-failure-delete", id: "a" }]);
  change([]);
  assert.equal(root.hidden, true);
  assert.equal(list.children.length, 0);
});

test("policy exclusions are ignored and unrecognized host codes cannot carry arbitrary text", () => {
  for (const code of ["never_save", "policy_denied", "incognito_not_allowed", "unsupported_url"]) assert.equal(pageFailureCode(code), null);
  for (const code of ["secret_token", "C:/private", "<script>", "constructor"]) assert.equal(pageFailureCode(code), "unknown");
});
