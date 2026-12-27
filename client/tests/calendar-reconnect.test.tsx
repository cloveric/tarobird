import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { AccountList } from "../src/CalendarAccounts.js";
import type { Accounts } from "../src/calendar-accounts.js";
import { t } from "../src/i18n.js";

it("keeps existing Microsoft calendars manageable and only offers a working reconnection", () => {
  for (const status of [undefined, "missing", "config", "ready"]) {
    const state: Accounts = {
      accounts: [{ id: "existing", provider: "microsoft", label: "Work", calendars: [{ id: "team", name: "Team", selected: true }] }],
      clients: status ? { microsoft: status, google: "missing" } : undefined,
      local: true, mac: true, busy: false, events: [], issues: [], error: "", warning: undefined,
      run: async () => true, cancel: () => {}, clear: () => {},
    };
    const html = renderToStaticMarkup(<AccountList state={state} reconnect={() => {}}/>);
    for (const text of ["Work", "Team", t("刷新"), t("断开")]) expect(html).toContain(text);
    expect(html.includes(t("重新连接"))).toBe(status === "ready");
  }
});
