// Run from the repository root. Use a fresh browser context per test, with two
// real IndexedDB connections and an opaque plugin frame in each document.
import assert from "node:assert/strict";
import { test, before, after } from "node:test";
import { chromium } from "playwright";
import { build } from "esbuild";

let browser, host, plugin;
const bundle = async (contents, plugins = []) => (await build({
  stdin: { contents, resolveDir: process.cwd() }, format: "esm", bundle: true, write: false, plugins,
})).outputFiles[0].text;

before(async () => {
  host = await bundle(`
    import { handlePluginHostMessage } from "./client/src/plugin-sandbox-runtime.ts";
    import { canvasDataStore as db, OFFICIAL_CANVAS_PLUGIN_ID as pluginId } from "./client/src/canvas-data-store.ts";
    const scopeId = "canvas-fixture";
    const context = { scopeId, pluginId, grantedCapabilities: ["storage.device"], officialBundledCanvas: true };
    window.dispatch = (raw, overrides) => handlePluginHostMessage(raw, { ...context, ...overrides });
    window.addEventListener("message", async event => {
      if (event.source !== document.querySelector("iframe").contentWindow) return;
      const response = await window.dispatch(event.data);
      event.source?.postMessage(response, "*");
    });
    window.keys = () => db.keys(scopeId, pluginId);
    window.seed = async (count, size = 1) => {
      const bytes = new Uint8Array(size);
      for (let i = 0; i < count; ++i) await db.put(scopeId, pluginId, "seed/" + i, bytes);
    };
    window.removeSeed = () => db.remove(scopeId, pluginId, "seed/0");
    window.usage = () => new Promise((resolve, reject) => {
      const open = indexedDB.open("tarobird.plugin.canvas-data.v1");
      open.onsuccess = () => {
        const db = open.result, all = db.transaction("usage").objectStore("usage").getAll();
        all.onsuccess = () => { db.close(); resolve(all.result.map(({ bytes, records }) => [bytes, records])); };
        all.onerror = () => reject(all.error);
      };
    });
  `);
  plugin = await bundle(`
    import { createEmbeddedStorage } from "./integrations/infinite-canvas/overlay/storage.ts";
    const storage = createEmbeddedStorage();
    window.create = (workId, title) => storage.works.create({ workId, title });
    window.work = id => storage.works.getItem(id);
    window.image = async key => (await storage.images.getItem(key))?.text();
    window.putImage = (key, text) => storage.images.setItem(key, new Blob([text]));
    window.install = (id, items) => storage.installArchive({
      target: { kind: "work", work: { workId: id, title: id } },
      files: items.map(([key, text]) => ({ resource: { collection: "images", key }, blob: new Blob([text]) })),
    });
  `, [{
    // Work archives do not use the upstream video, document or library APIs.
    name: "unavailable-editor",
    setup(b) {
      b.onResolve({ filter: /^@infinite-canvas\// }, ({ path }) => ({ path, namespace: "unused" }));
      b.onLoad({ filter: /.*/, namespace: "unused" }, () => ({
        contents: 'const unused = () => { throw Error("editor API reached"); }; export const sameCanvasVideoRun = unused, canvasDocumentSchema = {parse:unused}, applyAssetEdits = unused, assetLibraryKey = "";',
      }));
    },
  }]);
  browser = await chromium.launch();
  console.log("Chromium", browser.version());
});
after(async () => { await browser?.close(); });

async function setup(t) {
  const context = await browser.newContext();
  t.after(() => context.close());
  await context.route("**/*", route => route.fulfill({ contentType: "text/html", body: '<iframe sandbox="allow-scripts"></iframe>' }));
  async function open() {
    const page = await context.newPage();
    page.setDefaultTimeout(8000);
    await page.goto("https://canvas.invalid/");
    await page.addScriptTag({ type: "module", content: host });
    const frame = page.frames()[1];
    await frame.addScriptTag({ type: "module", content: plugin });
    await frame.waitForFunction(() => !!window.create);
    return { page, frame };
  }
  const a = await open(), b = await open();
  return { a, b };
}

test("one winner per work across independent pages", async t => {
  const { a, b } = await setup(t);
  const winners = [], titles = [];
  for (let i = 0; i < 10; i++) {
    const id = "same" + i;
    const results = await Promise.all([a, b].map(({ frame }, index) =>
      frame.evaluate(([id, title]) => window.create(id, title), [id, index ? "B" : "A"])));
    winners.push(results.filter(Boolean).length);
    titles.push((await a.frame.evaluate(id => window.work(id), id)).title === (results[0] ? "A" : "B"));
  }
  assert.deepEqual(winners, Array(10).fill(1));
  assert.deepEqual(titles, Array(10).fill(true));
  await a.page.close();
  assert.equal((await b.page.evaluate(() => window.keys())).length, 10);
  assert.equal(await b.frame.evaluate(() => window.create("same0", "late")), false);
});

for (const bytes of [false, true]) test("rolls back quota failure and retries by " + (bytes ? "bytes" : "count"), async t => {
  const { a, b } = await setup(t);
  await a.page.evaluate(async bytes => {
    if (bytes) await window.seed(8, 32 * 1024 * 1024 - 5);
    else await window.seed(511);
  }, bytes);
  const before = await b.page.evaluate(() => window.usage());
  const install = () => a.frame.evaluate(() => window.install("demo", [["sample", "12345"]]));
  await assert.rejects(install(), /canvas_data_quota_exceeded/);
  assert.equal(await b.frame.evaluate(() => window.work("demo")), null);
  assert.equal(await b.frame.evaluate(() => window.image("sample")), undefined);
  assert.deepEqual(await b.page.evaluate(() => window.usage()), before);
  await b.page.evaluate(() => window.removeSeed());
  await install();
  const after = await b.page.evaluate(() => window.usage());
  await install();
  assert.deepEqual(await b.page.evaluate(() => window.usage()), after);
  assert.equal(await b.frame.evaluate(() => window.image("sample")), "12345");
  assert.equal((await b.frame.evaluate(() => window.work("demo"))).title, "demo");
});

test("never replaces shared resources and only charges identical bytes once", async t => {
  const { a, b } = await setup(t);
  await a.frame.evaluate(() => window.putImage("shared", "keep"));
  const before = await a.page.evaluate(() => window.usage());
  await assert.rejects(b.frame.evaluate(() => window.install("one", [["new", "other"], ["shared", "lost"]])), /canvas_data_conflict/);
  assert.equal(await a.frame.evaluate(() => window.image("shared")), "keep");
  assert.deepEqual(await a.page.evaluate(() => window.usage()), before);
  await b.frame.evaluate(() => window.install("two", [["shared", "keep"]]));
  assert.deepEqual(await a.page.evaluate(() => window.keys()), ["images/shared", "works/two"]);
  assert.deepEqual(await a.page.evaluate(async () => (await window.usage()).map(row => row[1])), [2, 2]);
});

test("the losing archive cannot leave media in the winning window", async t => {
  const { a, b } = await setup(t);
  await Promise.all([a, b].map(({ frame }, i) => frame.evaluate(i => window.install("race", [["only" + i, "bytes"]]), i)));
  const keys = await a.page.evaluate(() => window.keys());
  assert.equal(keys.length, 2);
  assert.ok(keys.includes("works/race"));
  assert.ok(keys.includes("images/only0") || keys.includes("images/only1"));
});

test("aborts after the first successful add without leaving bytes or counters", async t => {
  const { a, b } = await setup(t);
  await b.frame.evaluate(() => window.putImage("safe", "keep"));
  const before = await b.page.evaluate(() => window.usage());
  await a.page.evaluate(() => {
    const add = IDBObjectStore.prototype.add;
    IDBObjectStore.prototype.add = function (...args) {
      const request = add.apply(this, args);
      if (this.name === "data" && !window.aborted) request.addEventListener("success", () => {
        window.aborted = true;
        this.transaction.abort();
      });
      return request;
    };
  });
  await assert.rejects(a.frame.evaluate(() => window.install("partial", [["extra", "bytes"]])), /canvas_data_unavailable/);
  assert.equal(await a.page.evaluate(() => window.aborted), true);
  await a.page.close();
  assert.deepEqual(await b.page.evaluate(() => window.keys()), ["images/safe"]);
  assert.deepEqual(await b.page.evaluate(() => window.usage()), before);
  await b.frame.evaluate(() => window.install("partial", [["extra", "bytes"]]));
  assert.equal(await b.frame.evaluate(() => window.image("safe")), "keep");
});

for (const close of [false, true]) test("protects concurrent same-size changes during comparison, close=" + close, async t => {
  const { a, b } = await setup(t);
  await b.frame.evaluate(() => window.putImage("shared", "keep"));
  await a.page.evaluate(() => {
    const read = Blob.prototype.arrayBuffer;
    const gate = Promise.withResolvers();
    window.release = gate.resolve;
    Blob.prototype.arrayBuffer = async function () {
      window.checking = true;
      await gate.promise;
      return read.call(this);
    };
  });
  const installing = a.frame.evaluate(() => window.install("other", [["shared", "keep"], ["extra", "bytes"]]))
    .then(() => "success", error => error.message);
  await a.page.waitForFunction(() => window.checking);
  await b.frame.evaluate(() => window.putImage("shared", "next"));
  const before = await b.page.evaluate(() => window.usage());
  if (close) {
    await a.page.close();
    assert.notEqual(await installing, "success");
  } else {
    await a.page.evaluate(() => window.release());
    assert.match(await installing, /canvas_data_busy/);
  }
  assert.equal(await b.frame.evaluate(() => window.image("shared")), "next");
  assert.deepEqual(await b.page.evaluate(() => window.keys()), ["images/shared"]);
  assert.deepEqual(await b.page.evaluate(() => window.usage()), before);
});

test("requires official storage permission, isolates scopes and rejects malformed batches", async t => {
  const { a, b } = await setup(t);
  const results = await a.page.evaluate(async () => {
    const value = new Blob(["value"]);
    const entry = { key: "works/one", value };
    const create = async (context, entries = [entry]) => {
      const reply = await window.dispatch({ id: "probe", method: "canvas.data.create", protocol: "tarobird.plugin.v1", entries }, context);
      return reply.ok ? reply.result : reply.error;
    };
    return [
      await create({ grantedCapabilities: [] }), await create({ officialBundledCanvas: false }),
      await create({ pluginId: "not.official" }), await create({ scopeId: "default" }),
      await create({}, [entry, entry]), await create({}, []), await create({}, [{ key: "x", value: "invalid" }]),
      await create({}, [{ ...entry, key: "k".repeat(257) }]), await create({}, Array(513).fill(entry)),
      await create({}, [{ ...entry, value: new Blob([new Uint8Array(32 * 1024 * 1024 + 1)]) }]),
      await create({ scopeId: "other-scope" }),
    ];
  });
  assert.deepEqual(results, [
    "capability_denied", "capability_denied", "capability_denied", "canvas_data_scope_invalid",
    "canvas_data_conflict", "method_not_allowed", "method_not_allowed", "method_not_allowed",
    "method_not_allowed", "method_not_allowed", true,
  ]);
  assert.deepEqual(await b.page.evaluate(() => window.keys()), []);
  assert.equal(await b.frame.evaluate(() => window.create("one", "local")), true);
});
