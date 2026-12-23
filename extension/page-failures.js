import { t } from "./i18n.js";
import { formatFullDate } from "./format.js";
import { describePageSaveResult } from "./page-save.js";

export function mountPageFailures(root, { storage, runtime }) {
  if (!root || !storage?.local) return;
  const summary = root.querySelector("summary");
  const list = root.querySelector("ol");
  const error = root.querySelector("div");
  const showError = () => {
    root.hidden = false;
    root.open = true;
    error.textContent = t("pageFailureStorage");
  };
  function render(rows) {
    root.hidden = !rows.length;
    error.textContent = "";
    summary.textContent = t("pageFailures") + " · " + t("pageFailureUnread") + " " + rows.filter((r) => !r.read).length;
    list.replaceChildren();
    for (const row of rows) {
      const item = document.createElement("li");
      const meta = document.createElement("strong");
      meta.textContent = [row.read ? t("pageFailureRead") : t("pageFailureUnread"), formatFullDate(row.at),
        t("pageFailureVault") + " " + (row.vaultHint || t("pageFailureUnknown"))].filter(Boolean).join(" · ");
      const reason = document.createElement("p");
      reason.textContent = describePageSaveResult({ ok: false, code: row.code }).message;
      item.append(meta, reason);
      function action(label, type) {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "secondary";
        button.textContent = label;
        button.addEventListener("click", async () => {
          try {
            const result = await runtime.sendMessage({ type, id: row.id });
            if (!result?.ok) showError();
          } catch { showError(); }
        });
        item.append(button);
      }
      if (!row.read) action(t("pageFailureMark"), "page-failure-read");
      action(t("pageFailureDelete"), "page-failure-delete");
      list.append(item);
    }
  }
  let changed = false;
  storage.onChanged.addListener((changes, area) => {
    if (area !== "local" || !changes.pageSaveFailures) return;
    changed = true;
    render(changes.pageSaveFailures.newValue ?? []);
  });
  storage.local.get("pageSaveFailures").then((data) => {
    if (!changed) render(data.pageSaveFailures ?? []);
  }).catch(showError);
}
