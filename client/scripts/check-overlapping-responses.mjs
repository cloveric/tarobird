// Run from the repository root. Only synthetic, intercepted requests.
import assert from "node:assert/strict";
import { build } from "esbuild";
import { chromium } from "playwright";
import { test, before, after } from "node:test";

const origin = "https://overlap.invalid";
let browser;
before(async () => {
  browser = await chromium.launch();
  console.log("Chromium", browser.version());
});
after(async () => { await browser?.close(); });

async function mount(page, entry, api) {
  const { outputFiles } = await build({
    ...entry, bundle: true, jsx: "automatic", write: false, outdir: "out",
    define: { "process.env.NODE_ENV": '"production"' },
  });
  const code = outputFiles.find(file => file.path.endsWith(".js")).text;
  const css = outputFiles.find(file => file.path.endsWith(".css"))?.text ?? "";
  await page.route("**/*", route => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort();
    if (url.pathname === "/") return route.fulfill({
      contentType: "text/html", body: '<!doctype html><style>' + css + '</style><div id="root"></div>',
    });
    return api ? api(route, url.pathname) : route.abort();
  });
  page.setDefaultTimeout(5000);
  await page.goto(origin);
  await page.addScriptTag({ content: code });
}

for (const scope of ["shared", "selection"]) test("a retried project hook ignores the first response in " + scope, async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  await mount(page, { stdin: { resolveDir: process.cwd() + "/client", loader: "tsx", contents: `
    import { createRoot } from "react-dom/client";
    import { useProjectWork } from "./src/project-work.ts";
    window.pending = [];
    const hosts = [{ publicKey: "one", name: "one", connection: {
      projectWorkAvailable: true, subscribe: () => () => {},
      projectWork: () => new Promise(resolve => pending.push(number => resolve({ pulls: [], issues: [{number}] }))),
      projectLinks: async (_, { issues }) => ({ pulls: [], issues: [{ conversation: "chat" + issues[0] }] }),
    }}];
    function Panel() {
      const { snapshot, retry } = useProjectWork(["team/demo"], hosts, "${scope}");
      const row = snapshot["team/demo"];
      return <button onClick={retry}>{row?.work?.issues[0]?.number} {row?.links.one?.issues[0]?.conversation}</button>;
    }
    createRoot(document.getElementById("root")).render(<Panel/>);
  ` } });
  await page.waitForFunction(() => window.pending.length === 1);
  await page.locator("button").click();
  await page.waitForFunction(() => window.pending.length === 2);
  await page.evaluate(() => window.pending[1](2));
  await page.getByText("2 chat2").waitFor();
  await page.evaluate(async () => {
    window.pending[0](1);
    await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
  });
  assert.equal(await page.locator("button").innerText(), "2 chat2");
});

for (const success of [true, false]) test("web save with newer edits, success=" + success, async t => {
  const page = await browser.newPage();
  t.after(() => page.close());
  const config = { engine: "codex", model: "A", locale: "en", verbosity: 0, effort: "low", budgetUsd: 9 };
  const posts = [];
  const gate = Promise.withResolvers();
  await mount(page, { entryPoints: ["web/src/main.tsx"] }, async (route, path) => {
    if (path === "/api/instances") return route.fulfill({ json: { instances: [{ name: "demo", ...config }] } });
    if (path !== "/api/instances/demo/config") return route.abort();
    if (route.request().method() === "POST") {
      const body = route.request().postDataJSON();
      posts.push(body);
      await gate.promise;
      if (!success) return route.fulfill({ status: 409, json: { error: "Save refused" } });
      Object.assign(config, body);
    }
    return route.fulfill({ json: { config: { ...config } } });
  });
  const model = page.getByPlaceholder("engine default"), budget = page.getByPlaceholder("none");
  const save = page.getByRole("button", { name: "Save", exact: true });
  const locale = page.getByLabel(/Locale/);
  const request = page.waitForRequest(req => req.method() === "POST");
  await model.fill("B");
  await budget.fill("12");
  await save.click();
  await request;
  await model.fill("C");
  await budget.fill("");
  await locale.selectOption("zh");
  assert.equal(await model.inputValue(), "C");
  gate.resolve();
  await page.getByText(success ? /Saved demo/ : "Save refused").waitFor();
  assert.deepEqual(posts, [{ model: "B", budgetUsd: 12 }]);
  assert.equal(await model.inputValue(), "C");
  assert.equal(await budget.inputValue(), "");
  assert.equal(await locale.inputValue(), "zh");
  assert.equal(await save.isEnabled(), true);
  assert.match(await page.locator(".dirty-note").innerText(), /3 changes: model, locale, budgetUsd/);
  await page.getByRole("button", { name: "Reset", exact: true }).click();
  assert.equal(await model.inputValue(), success ? "B" : "A");
  assert.equal(await budget.inputValue(), success ? "12" : "9");
  assert.equal(await locale.inputValue(), "en");
  assert.equal(await save.isDisabled(), true);
});
