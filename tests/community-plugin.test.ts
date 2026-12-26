import { createHash } from "node:crypto";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DEVICE_PLUGIN_SCOPE, PLUGIN_STORE_KEY, PluginRegistry, type PluginBundleStore } from "../client/src/plugin-registry.js";
import { createPluginBotBridge } from "../client/src/plugin-bot-bridge.js";
import type { HubConnection } from "../client/src/connection.js";
import { communityRequest } from "../client/src/community-plugin-runtime.js";
import { createPluginSensitiveActionGate } from "../client/src/plugin-sensitive-action.js";
import { PLUGIN_HOST_PROTOCOL } from "../src/client-protocol/plugins.js";

const scopeId = DEVICE_PLUGIN_SCOPE;
const key = PLUGIN_STORE_KEY + "." + scopeId;
const bundleHtml = "<button>Test</button>";
const manifest = {
  schemaVersion: 1, id: "community.example.counter", version: "1.0.0", name: "Counter", description: "Count",
  source: { repository: "sample/counter", commit: "abcdef1" }, attribution: { author: "Sample", license: "MIT" },
  platforms: ["desktop"], contributions: [{ id: "counter", title: "Count", kind: "side-panel" }], official: false,
  entry: "index.html", capabilities: ["storage.device", "theme.read", "network.domains", "clipboard.write", "files.export"],
  domains: ["api.example.com", "example.org"],
  artifact: { sizeBytes: Buffer.byteLength(bundleHtml), sha256: createHash("sha256").update(bundleHtml).digest("hex") },
};
function file(changes = {}, html = bundleHtml, extra = {}) {
  return new File([JSON.stringify({ schemaVersion: 1, manifest: { ...manifest, ...changes }, bundleHtml: html, ...extra })], "counter.tarobird-plugin");
}
function fixture() {
  const data = new Map<string, string>();
  const storage = { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => data.set(k, v), removeItem: (k: string) => data.delete(k) };
  const bundles = new Map<string, string>();
  const bundleStore: PluginBundleStore = {
    kv: { clear: async () => {}, get: async () => null, set: async () => {}, remove: async () => {}, list: async () => ({}) },
    async getBundle(scope, id, hash) { return bundles.get(JSON.stringify([scope, id, hash])) ?? null; },
    async putBundle(scope, id, html, hash) { bundles.set(JSON.stringify([scope, id, hash]), html); return true; },
    async deleteArtifact(scope, id, hash) { bundles.delete(JSON.stringify([scope, id, hash])); },
    async deleteBundle(scope, id) {
      for (const k of bundles.keys()) {
        const [owner, plugin] = JSON.parse(k);
        if (owner === scope && plugin === id) bundles.delete(k);
      }
    },
  };
  const open = () => new PluginRegistry({ scopeId, storage, bundleStore });
  return { data, open, bundles, bundleStore };
}

const request = (method: string, fields = {}) => ({ method, protocol: PLUGIN_HOST_PROTOCOL, id: "one", ...fields });
function session() {
  return { active: () => true, signal: new AbortController().signal,
    network: vi.fn(async () => "text"), gate: createPluginSensitiveActionGate(() => ({ result: Promise.resolve(false), cancel() {} })) };
}

describe("community file consent on the device", () => {
  beforeEach(() => {
    vi.stubGlobal("location", { protocol: "tarobot:", host: "app" });
    vi.stubGlobal("window", { tarobotDesktop: { version: 1, engine: "electron", platform: "darwin" } });
  });
  afterEach(() => { vi.unstubAllGlobals(); });

  it("ignores legacy opt-in, old cached HTML and grants", async () => {
    const { data, open } = fixture();
    data.set(key, JSON.stringify({ allowThirdParty: true, installed: { [manifest.id]: {
      manifest, bundleHtml, sourceKind: "third-party", grantedCapabilities: manifest.capabilities, grantedDomains: manifest.domains,
    } } }));
    const registry = open();
    expect(registry.getSnapshot().allowThirdParty).toBe(false);
    await expect(registry.prepareFilePackage(file())).rejects.toThrow("plugin_third_party_disabled");
    registry.setAllowThirdParty(true);
    expect(registry.enabledContributions("desktop", "side-panel")).toEqual([]);
    await expect(registry.prepareFilePackage(file())).rejects.toThrow("community_plugin_conflict");
    vi.stubGlobal("window", {});
    expect(open().getSnapshot().allowThirdParty).toBe(false);
    await expect(open().prepareFilePackage(file())).rejects.toThrow("community_plugin_unsupported");
  });

  it("never downgrades a signature, an official file or an unsafe declaration", async () => {
    const r = fixture().open();
    r.setAllowThirdParty(true);
    for (const changes of [
      { official: true }, { official: undefined }, { id: "tarobird.quick-scratchpad" }, { requiresHost: true },
      { platforms: ["desktop", "phone"] }, { attribution: undefined }, { entry: "main.cjs" },
      ...["plugin.agent", "credentials.device", "canvas.agent", "workbench.canvas", "chat.draft"]
        .map(cap => ({ capabilities: [cap], domains: [] })),
      ...["*.example.com", "10.0.0.1", "127.1", "localhost", "api.internal", "user@example.org", "http://example.org", "[::1]"].map(domain => ({ domains: [domain] })),
    ]) await expect(r.prepareFilePackage(file(changes))).rejects.toThrow();
    await expect(r.prepareFilePackage(file({ artifact: { ...manifest.artifact, sizeBytes: 2 * 1024 * 1024 + 1 } })))
      .rejects.toThrow("local_plugin_too_large");
    const signed = new File([JSON.stringify({ manifestJson: JSON.stringify(manifest), signature: "invalid", schemaVersion: 1, bundleHtml })], "file");
    await expect(r.prepareFilePackage(signed)).rejects.toThrow("local_plugin_untrusted");
    await expect(r.prepareFilePackage(file({}, bundleHtml + " "))).rejects.toThrow("plugin_size_mismatch");
    await expect(r.prepareFilePackage(file({}, bundleHtml.replace("Test", "Else")))).rejects.toThrow("plugin_hash_mismatch");
  });

  it("defaults to no grants, enforces selected methods and domains, supports re-review and isolates source data", async () => {
    const { open } = fixture();
    const r = open(), ctx = session();
    r.setAllowThirdParty(true);
    const first = await r.installFilePackage(await r.prepareFilePackage(file()));
    expect(first.grantedCapabilities).toEqual([]);
    expect(first.grantedDomains).toEqual([]);
    expect((await communityRequest(r, first, request("host.hello"), ctx))?.result).not.toHaveProperty("theme");
    for (const req of [request("theme.get"), request("storage.list"), request("credentials.get", { key: "key" }),
      request("clipboard.write", { text: "no" }), request("network.fetch", { url: "https://example.org/" })]) {
      expect(await communityRequest(r, first, req, ctx)).toMatchObject({ ok: false });
    }
    const changed = await r.installFilePackage(await r.prepareFilePackage(file()), {
      grantedCapabilities: ["storage.device", "network.domains", "clipboard.write", "files.export"], grantedDomains: ["example.org"],
    });
    expect(r.isCommunityActive(first)).toBe(false);
    expect(r.dataScopeFor(changed)).not.toBe(scopeId);
    expect(await communityRequest(r, changed, request("storage.set", { key: "value", value: "saved" }), ctx)).toMatchObject({ ok: true });
    expect(await communityRequest(r, changed, request("network.fetch", { url: "https://api.example.com/" }), ctx)).toMatchObject({ ok: false });
    expect(await communityRequest(r, changed, request("network.fetch", { url: "https://example.org/" }), ctx)).toMatchObject({ ok: true });
    expect(ctx.network).toHaveBeenCalledTimes(1);
    expect(r.grantDomain(manifest.id, "api.example.com")).toBeUndefined();
    for (const req of [request("clipboard.write", { text: "test" }), request("workspace.export", { filename: "a.txt", content: "test" })]) {
      expect(await communityRequest(r, changed, req, session())).toMatchObject(req.method === "workspace.export"
        ? { result: { saved: false } } : { ok: false, error: "user_consent_required" });
    }
    const second = open();
    await expect.poll(() => second.enabledContributions("desktop", "side-panel").length).toBe(1);
    const old = second.getPlugin(manifest.id)!;
    await r.installFilePackage(await r.prepareFilePackage(file({ id: "community.example.another" })));
    second.syncDeviceStore();
    expect(second.isCommunityActive(old)).toBe(true);
    const pending = await second.prepareFilePackage(file({ version: "2.0.0" }));
    r.setAllowThirdParty(false);
    expect(await communityRequest(second, old, request("storage.list"), ctx)).toBeNull();
    r.setAllowThirdParty(true);
    second.syncDeviceStore();
    expect(second.isCommunityActive(old)).toBe(false);
    await expect(second.installFilePackage(pending)).rejects.toThrow("plugin_install_cancelled");
    expect(await communityRequest(second, second.getPlugin(manifest.id)!, request("storage.get", { key: "value" }), ctx)).toMatchObject({ result: "saved" });
  });

  it("binds updates to the exact selection, package and review, including during the storage write", async () => {
    const { open, bundleStore, bundles } = fixture();
    const r = open();
    r.setAllowThirdParty(true);
    const first = await r.installFilePackage(await r.prepareFilePackage(file({ capabilities: [], domains: [] })));
    for (const changes of [{}, { version: "0.9.0" }, { version: "2.0.0", source: { ...manifest.source, repository: "other/tool" } }]) {
      await expect(r.prepareFilePackage(file(changes))).rejects.toThrow();
    }
    const upgrade = () => r.prepareFilePackage(file({ version: "1.1.0" }));
    const old = await upgrade();
    r.cancelFileReviews();
    await expect(r.installFilePackage(old)).rejects.toThrow("plugin_install_cancelled");
    const stale = await upgrade();
    const installed = await r.installFilePackage(await upgrade(), { grantedCapabilities: ["storage.device"] });
    expect(installed.grantedCapabilities).toEqual(["storage.device"]);
    expect(r.isCommunityActive(first)).toBe(false);
    await expect(r.installFilePackage(stale)).rejects.toThrow("plugin_install_cancelled");
    const before = new Map(bundles);
    const write = bundleStore.putBundle;
    bundleStore.putBundle = async (...args) => {
      const staged = await write(...args);
      r.setAllowThirdParty(false);
      return staged;
    };
    await expect(r.installFilePackage(await r.prepareFilePackage(file({ version: "2.0.0" })))).rejects.toThrow();
    expect(bundles).toEqual(before);
    expect(r.getPlugin(manifest.id)?.manifest.version).toBe("1.1.0");
    expect(r.enabledContributions("desktop", "side-panel")).toEqual([]);
  });

  it("keeps device data separate by ID and revokes even after rapidly enabling again", async () => {
    const r = fixture().open(), ctx = session();
    r.setAllowThirdParty(true);
    const grant = { grantedCapabilities: ["storage.device" as const, "theme.read" as const] };
    const a = await r.installFilePackage(await r.prepareFilePackage(file()), grant);
    const b = await r.installFilePackage(await r.prepareFilePackage(file({ id: "community.example.other" })), grant);
    const write = request("storage.set", { key: "count", value: "1" });
    const read = request("storage.get", { key: "count" });
    expect(await communityRequest(r, a, write, ctx)).toMatchObject({ ok: true });
    expect(await communityRequest(r, b, read, ctx)).toMatchObject({ result: null });
    r.setEnabled(a.manifest.id, false);
    expect(await communityRequest(r, a, read, ctx)).toBeNull();
    r.setEnabled(a.manifest.id, true);
    expect(await communityRequest(r, a, read, ctx)).toBeNull();
    expect(await communityRequest(r, r.getPlugin(a.manifest.id)!, read, ctx)).toMatchObject({ result: "1" });
    const denied = await r.installFilePackage(await r.prepareFilePackage(file()));
    expect(await communityRequest(r, denied, read, ctx)).toMatchObject({ error: "capability_denied" });
    await r.uninstall(a.manifest.id);
    const fresh = await r.installFilePackage(await r.prepareFilePackage(file()), grant);
    expect(await communityRequest(r, fresh, read, ctx)).toMatchObject({ result: null });
    expect(r.isCommunityActive(b)).toBe(true);
  });

  it("retires pending review and theme access across a scope change", async () => {
    vi.stubGlobal("document", { documentElement: { dataset: { theme: "dark" } } });
    const r = fixture().open(), ctx = session();
    r.setAllowThirdParty(true);
    const entry = await r.prepareFilePackage(file());
    const active = await r.installFilePackage(entry, { grantedCapabilities: ["theme.read"] });
    expect(await communityRequest(r, active, request("theme.get"), ctx)).toMatchObject({ result: { theme: "dark" } });
    const pending = await r.prepareFilePackage(file());
    r.setScope("another");
    expect(r.getSnapshot().allowThirdParty).toBe(false);
    expect(await communityRequest(r, active, request("theme.get"), ctx)).toBeNull();
    r.setScope(scopeId);
    await expect(r.installFilePackage(pending)).rejects.toThrow("plugin_install_cancelled");
    expect(r.isCommunityActive(active)).toBe(false);
  });

  it("manages only verified current bytes, without silently enabling the switch or disabled tools", async () => {
    const { open, bundles } = fixture(), r = open();
    r.setAllowThirdParty(true);
    const record = await r.installFilePackage(await r.prepareFilePackage(file()));
    const cancelled = await r.prepareCommunityPermissions(record);
    expect(r.isCommunityActive(record)).toBe(true);
    expect(record.grantedCapabilities).toEqual([]);
    r.setEnabled(manifest.id, false);
    await expect(r.installFilePackage(cancelled)).rejects.toThrow("plugin_install_cancelled");
    const managed = await r.installFilePackage(await r.prepareCommunityPermissions(r.getPlugin(manifest.id)!), {
      grantedCapabilities: ["storage.device"],
    });
    expect(managed.enabled).toBe(false);
    r.setAllowThirdParty(false);
    await expect(r.prepareCommunityPermissions(r.getPlugin(manifest.id)!)).rejects.toThrow("plugin_third_party_disabled");
    expect(r.getSnapshot().allowThirdParty).toBe(false);
    r.setAllowThirdParty(true);
    bundles.clear();
    await expect(r.prepareCommunityPermissions(r.getPlugin(manifest.id)!)).rejects.toThrow("community_package_damaged");
  });

  it("uses an isolated Bot inbox with per-send approval, pinned targets and reply-only tracking", async () => {
    const r = fixture().open();
    r.setAllowThirdParty(true);
    const entry = await r.prepareFilePackage(file({ capabilities: ["bot.bridge", "runtime.wasm"], domains: [] }));
    const before = await r.installFilePackage(entry);
    const chat = { ownerId: "me", id: "chat", type: "direct", title: "Inbox", botIds: ["bot"] };
    const inbox: Array<{ clientMsgId: string }> = [];
    const unsubscribe = vi.fn();
    const conversations = vi.fn(async () => [chat, { ...chat, id: "hidden", hidden: true },
      { ...chat, id: "foreign", ownerId: "other" }, { ...chat, id: "group", type: "group" }]);
    const messages = vi.fn(async () => [
      { id: "input", authorType: "user", authorId: "me", conversationId: "chat", clientMsgId: inbox[0]?.clientMsgId },
      ...[["other", "chat", "unrelated"], ["input", "elsewhere", "foreign"], ["input", "chat", "approved"]].map(([replyTo, conversationId, text]) => ({
        authorId: "bot", authorType: "bot", status: "complete", replyTo, conversationId,
        blocks: [{ type: "text", text }, { type: "run", phase: "done", tools: [{ name: "secret" }], todos: [] }],
      })),
    ]);
    const fake = { cache: { conversations, messages }, state: { user: { id: "me" }, status: "online", groupRecipientKeysAvailable: true,
      bots: [{ id: "bot", name: "Fixture", engine: "private", model: "private" }] },
      send: async (frame: typeof inbox[number]) => { inbox.push(frame); }, subscribeConversationHistory: () => unsubscribe };
    const connection = fake as unknown as HubConnection;
    const ctx = session();
    const send = (id: string) => ({ ...request("bot.turn.send", { conversationId: "chat", prompt: "abc".repeat(180) }), id });
    expect(await communityRequest(r, before, send("blocked"), ctx)).toMatchObject({ error: "capability_denied" });
    const active = await r.installFilePackage(await r.prepareCommunityPermissions(before), { grantedCapabilities: ["bot.bridge"] });
    const makeBridge = () => createPluginBotBridge({ connection, communitySignal: ctx.signal, isActive: () => r.isCommunityActive(active) });
    const botBridge = makeBridge();
    let approve = false, changeTarget = false;
    const gate = createPluginSensitiveActionGate((_plugin, action, run) => {
      expect(action).toMatchObject({ kind: "bot-turn", botId: "bot", conversationTitle: "Inbox", promptPreview: "abc".repeat(180) });
      if (changeTarget) chat.title = "Renamed";
      return { result: approve ? run() : Promise.resolve(false), cancel() {} };
    });
    const call = (req: unknown) => communityRequest(r, active, req, { ...ctx, botBridge, gate });
    const list = await call(request("bot.targets.list"));
    expect(JSON.stringify(list)).not.toMatch(/hidden|foreign|private/);
    expect(messages).not.toHaveBeenCalled();
    expect(await call({ ...send("group"), conversationId: "group" })).toMatchObject({ error: "bot_target_unavailable" });
    expect(await call(send("denied"))).toMatchObject({ error: "user_consent_required" });
    approve = true; changeTarget = true;
    expect(await call(send("changed"))).toMatchObject({ error: "bot_target_unavailable" });
    expect(inbox).toHaveLength(0);
    changeTarget = false; chat.title = "Inbox";
    const sent = await call(send("allowed"));
    expect(inbox).toMatchObject([{ text: "abc".repeat(180), mentions: ["bot"], previewUrl: null }]);
    const { turnId } = sent!.result as { turnId: string };
    const other = makeBridge();
    expect(await other.pollTurn(turnId)).toBeNull();
    expect(await other.cancelTurn(turnId)).toBe(false);
    expect(await call(request("bot.turn.poll", { turnId }))).toMatchObject({ result: { status: "complete", text: "approved", tools: [] } });
    expect(await call(request("bot.turn.cancel", { turnId }))).toMatchObject({ result: true });
    expect(await botBridge.pollTurn(turnId)).toBeNull();
    expect(unsubscribe).toHaveBeenCalledOnce();
    await call(send("allowed"));
    expect(inbox).toHaveLength(1);
    r.setAllowThirdParty(false);
    expect(await call(send("closed"))).toBeNull();
    expect(inbox).toHaveLength(1);
    other.dispose(); botBridge.dispose();
  });

  it("retires only the previous approval, even when HTML is unchanged, and rejects replay of revoked grants", async () => {
    const { open, data, bundles, bundleStore } = fixture(), r = open();
    r.setAllowThirdParty(true);
    const install = await r.installFilePackage(await r.prepareFilePackage(file()), { grantedCapabilities: ["theme.read"] });
    const other = await r.installFilePackage(await r.prepareFilePackage(file({ id: "community.sample.other" })));
    const scope = r.dataScopeFor(install);
    await bundleStore.putBundle(scopeId, "tarobird.quick-scratchpad", "official", manifest.artifact.sha256);
    await bundleStore.putBundle("another-scope", manifest.id, "unrelated", install.communityApproval!);
    const replay = data.get(key)!;
    const changed = await r.installFilePackage(await r.prepareCommunityPermissions(install));
    expect(await bundleStore.getBundle(scope, manifest.id, install.communityApproval)).toBeNull();
    const same = await r.installFilePackage(await r.prepareCommunityPermissions(changed));
    expect(same.communityApproval).toEqual(changed.communityApproval);
    expect(await bundleStore.getBundle(scope, manifest.id, same.communityApproval)).toBe(bundleHtml);
    const current = data.get(key)!;
    data.set(key, replay);
    const stale = open();
    await expect.poll(() => stale.getPlugin(other.manifest.id)?.bundleHtml).toBe(bundleHtml);
    expect(stale.isCommunityActive(stale.getPlugin(manifest.id)!)).toBe(false);
    data.set(key, current);
    const upgraded = await r.installFilePackage(await r.prepareFilePackage(file({ version: "1.1.0" })));
    expect(await bundleStore.getBundle(scope, manifest.id, changed.communityApproval)).toBeNull();
    expect(await bundleStore.getBundle(scope, manifest.id, upgraded.communityApproval)).toBe(bundleHtml);
    expect(await bundleStore.getBundle(scopeId, "tarobird.quick-scratchpad", manifest.artifact.sha256)).toBe("official");
    expect(await bundleStore.getBundle("another-scope", manifest.id, install.communityApproval)).toBe("unrelated");
    expect(await bundleStore.getBundle(scope, other.manifest.id, other.communityApproval)).toBe(bundleHtml);
    expect(bundles.size).toBe(4);
  });

  it("keeps the installed bytes and grants after a failed write, failed publication or failed same-key save", async () => {
    const { open, data, bundles, bundleStore } = fixture(), r = open();
    r.setAllowThirdParty(true);
    const grant = { grantedCapabilities: ["storage.device" as const] };
    const first = await r.installFilePackage(await r.prepareFilePackage(file()), grant);
    const before = new Map(bundles), raw = data.get(key);
    const upgrade = () => r.prepareFilePackage(file({ version: "1.1.0" }));
    vi.spyOn(bundleStore, "putBundle").mockResolvedValueOnce(false);
    await expect(r.installFilePackage(await upgrade())).rejects.toThrow("storage_unavailable");
    const fail = vi.spyOn(r.storage, "setItem").mockImplementation(() => { throw new Error("quota"); });
    await expect(r.installFilePackage(await upgrade())).rejects.toThrow("quota");
    await expect(r.installFilePackage(await r.prepareCommunityPermissions(first))).rejects.toThrow("quota");
    await expect(r.installFilePackage(await r.prepareCommunityPermissions(first), grant)).rejects.toThrow("quota");
    await expect(r.uninstall(manifest.id)).rejects.toThrow("quota");
    fail.mockRestore();
    expect(data.get(key)).toBe(raw);
    expect(bundles).toEqual(before);
    expect(r.isCommunityActive(first)).toBe(true);
    const reopened = open();
    await expect.poll(() => reopened.getPlugin(manifest.id)?.bundleHtml).toBe(bundleHtml);
    expect(reopened.getPlugin(manifest.id)?.grantedCapabilities).toEqual(grant.grantedCapabilities);
  });

  it("serializes competing windows and refuses stale removal while preserving the winning approval", async () => {
    const { open, bundles, bundleStore } = fixture(), a = open();
    a.setAllowThirdParty(true);
    const first = await a.installFilePackage(await a.prepareFilePackage(file()));
    const b = open();
    await expect.poll(() => b.getPlugin(manifest.id)?.bundleHtml).toBe(bundleHtml);
    const entryA = await a.prepareCommunityPermissions(first);
    const entryB = await b.prepareCommunityPermissions(b.getPlugin(manifest.id)!);
    const put = vi.spyOn(bundleStore, "putBundle");
    const results = await Promise.allSettled([a.installFilePackage(entryA, { grantedCapabilities: ["theme.read"] }),
      b.installFilePackage(entryB, { grantedCapabilities: ["storage.device"] })]);
    expect(results.filter(r => r.status === "fulfilled")).toHaveLength(1);
    expect(put).toHaveBeenCalledOnce();
    const loser = results[0].status === "fulfilled" ? b : a;
    await expect(loser.uninstall(manifest.id)).rejects.toThrow("plugin_install_cancelled");
    expect(bundles.size).toBe(1);
    const reopened = open();
    await expect.poll(() => reopened.getPlugin(manifest.id)?.bundleHtml).toBe(bundleHtml);
    expect(reopened.isCommunityActive(reopened.getPlugin(manifest.id)!)).toBe(true);
  });

  it("refuses tampered approvals or stored bytes on reload", async () => {
    const { data, open, bundles } = fixture();
    const r = open();
    r.setAllowThirdParty(true);
    await r.installFilePackage(await r.prepareFilePackage(file()));
    const raw = data.get(key)!;
    const saved = JSON.parse(raw);
    saved.installed[manifest.id].grantedCapabilities.push("storage.device");
    data.set(key, JSON.stringify(saved));
    const tampered = open();
    data.set(key, raw);
    for (const id of bundles.keys()) bundles.set(id, bundleHtml.replace("Test", "Else"));
    const damaged = open();
    await new Promise(resolve => setTimeout(resolve, 10));
    for (const registry of [tampered, damaged]) expect(registry.enabledContributions("desktop", "side-panel")).toEqual([]);
  });
});
