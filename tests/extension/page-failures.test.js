import { test } from "node:test";
import assert from "node:assert/strict";
import { createDocument, loadSidePanel, settle } from "./fake-dom.js";
import { mountPageFailures } from "../../extension/page-failures.js";
import { pageFailureCode } from "../../extension/page-save.js";

test("Page opens without acknowledgement, renders text only and keeps read rows until deletion", async () => {
  globalThis.document = createDocument();
  const root = document.createElement("details");
  const list = document.createElement("ol");
  root.append(document.createElement("summary"), document.createElement("div"), list);
  const messages = [];
  let change;
  const row = { id: crypto.randomUUID(), read: false, code: "vault_locked", vaultHint: "<img onerror=SECRET>", at: "2026-01-01T00:00:00.000Z" };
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
  assert.doesNotMatch(list.querySelector("strong").textContent, /SECRET/);
  assert.equal(list.querySelector("img"), null);
  assert.match(list.querySelector("p").textContent, /ロック/);
  const mark = list.querySelector("button");
  assert.match(mark.getAttribute("aria-label"), /2026/);
  mark.focus();
  mark.dispatch("click");
  change([{ ...row, read: true }]);
  assert.equal(list.children.length, 1);
  assert.equal(document.activeElement, list.querySelector("button"));
  assert.match(list.querySelector("strong").textContent, /既読/);
  list.querySelector("button").dispatch("click");
  assert.deepEqual(messages, [{ type: "page-failure-read", id: row.id }, { type: "page-failure-delete", id: row.id }]);
  change([]);
  assert.equal(document.activeElement, document.querySelector("#page-query"));
  assert.equal(root.hidden, true);
  assert.equal(list.children.length, 0);
});

test("policy exclusions are ignored and unrecognized host codes cannot carry arbitrary text", () => {
  for (const code of ["never_save", "policy_denied", "incognito_not_allowed", "unsupported_url"]) assert.equal(pageFailureCode(code), null);
  for (const code of ["secret_token", "C:/private", "<script>", "constructor"]) assert.equal(pageFailureCode(code), "unknown");
});

test("sidepanel entry mounts failures and synchronizes updates without taking search focus", async () => {
  const a = { id: crypto.randomUUID(), read: false, code: "vault_locked", at: new Date().toISOString(), vaultHint: null };
  const b = { ...a, id: crypto.randomUUID() };
  let update;
  const { $, document } = await loadSidePanel({ active: "A" }, (doc, chrome) => {
    const root = doc.$("#page-failures");
    root.hidden = true;
    root.append(doc.createElement("summary"), doc.createElement("div"), doc.createElement("ol"));
    chrome.storage = {
      local: { get: async () => ({ pageSaveFailures: [null, a] }) },
      onChanged: { addListener(fn) { update = (newValue) => fn({ pageSaveFailures: { newValue } }, "local"); } },
    };
  });
  $("#tab-page").dispatch("click");
  const root = $("#page-failures");
  assert.equal(root.hidden, false, "Page notifications were not mounted");
  const list = root.querySelector("ol");
  assert.equal(list.children.length, 1);
  const search = $("#page-query");
  search.focus();
  update([b, null, a]);
  assert.equal(document.activeElement, search);
  assert.equal(list.children.length, 2);
  const first = list.children[0].children.at(-1);
  assert.notEqual(first.getAttribute("aria-label"), list.children[1].children.at(-1).getAttribute("aria-label"));
  first.focus();
  update([a]);
  assert.equal(document.activeElement, list.children[0].children.at(-1));
  update({ invalid: true });
  assert.equal(root.hidden, true);
  await settle(20);
});
