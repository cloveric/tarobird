import { execFile } from "node:child_process";
import { generateKeyPairSync, randomBytes, sign } from "node:crypto";
import { chmod, mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { WebSocket } from "ws";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { isProject, mergeProjects, PROJECT_FOLDERS_CAPABILITY, PROJECT_WORK_CAPABILITY, PROJECTS_CAPABILITY, PROJECTS_LIMIT, type Project, type ProjectRecord } from "../src/client-protocol/projects.js";
import { MAX_FRAME_BYTES } from "../src/client-protocol/index.js";
import { deviceProof } from "../src/hub/auth.js";
import { GithubCli } from "../src/hub/github-cli.js";
import { canOpenFolder, openFolder, openFolderCommand } from "../src/hub/open-folder.js";
import { githubRepository, WorkspaceRepositories } from "../src/hub/projects.js";
import { HubServer } from "../src/hub/server.js";

const git = promisify(execFile);
const project = (id: string, updatedAt: number, fields: Partial<Project> = {}): Project => ({ id, name: id, repositories: ["octo/demo"], pinned: false, items: [], excluded: [], updatedAt, ...fields });

describe("project versions", () => {
  it("ends up equal on every Host, whatever order the versions arrive in", () => {
    const versions: ProjectRecord[] = [project("a", 1), project("a", 3, { name: "newest" }), { id: "b", removed: true, updatedAt: 5 }, project("b", 4), project("c", 2, { name: "x" }), project("c", 2, { name: "y" })];
    const sorted = (records: readonly ProjectRecord[]) => [...records].sort((a, b) => a.id.localeCompare(b.id));
    const forward = versions.reduce<ProjectRecord[]>((state, record) => mergeProjects(state, [record]).projects, []);
    const backward = [...versions].reverse().reduce<ProjectRecord[]>((state, record) => mergeProjects(state, [record]).projects, []);
    expect(sorted(forward)).toEqual(sorted(backward));
    expect(sorted(forward)).toEqual([project("a", 3, { name: "newest" }), { id: "b", removed: true, updatedAt: 5 }, project("c", 2, { name: "y" })]);
    expect(mergeProjects(forward, versions).changed).toBe(false);
  });

  it("does not restore a removed project on a late rename, even with a fast clock", () => {
    const gone = { id: "old", removed: true, updatedAt: 20 } as const;
    for (const updatedAt of [19, 20, 500]) {
      const edit = project("old", updatedAt, { name: "offline" });
      expect(mergeProjects([gone], [edit])).toEqual({ projects: [gone], changed: false });
      expect(mergeProjects([edit], [gone])).toEqual({ projects: [gone], changed: true });
    }
    // Re-adding the same repository creates a distinct project.
    const added = project("new", 1);
    expect(mergeProjects([gone], [added]).projects).toEqual([gone, added]);
  });

  it("keeps every removal alongside a full list of live projects", () => {
    const living = Array.from({ length: PROJECTS_LIMIT }, (_, index) => project(`p${index}`, 1));
    const removals = Array.from({ length: PROJECTS_LIMIT + 5 }, (_, index): ProjectRecord => ({ id: `r${index}`, removed: true, updatedAt: 10 + index }));
    const { projects } = mergeProjects(living, removals);
    expect(projects.filter(isProject)).toHaveLength(PROJECTS_LIMIT);
    expect(projects.filter(record => !isProject(record))).toEqual(removals);
    expect(mergeProjects(projects, [project("r0", 9000)])).toEqual({ projects, changed: false });
  });
});

describe("repositories of a workspace", () => {
  it("keeps only owner and name of a GitHub remote", () => {
    for (const remote of ["https://github.com/octo/demo.git", "https://github.com/octo/demo", "https://someone:secret-token@github.com/octo/demo.git", "git@github.com:octo/demo.git", "ssh://git@ssh.github.com:443/octo/demo.git", "https://www.github.com/octo/demo/"])
      expect(githubRepository(remote)).toBe("octo/demo");
    for (const remote of ["https://example.com/octo/demo.git", "https://github.com.example.com/octo/demo", "https://example.com/github.com/octo/demo", "/opt/github.com/octo/demo", "git@example.com:octo/demo.git", "https://github.com/octo", "https://github.com/octo/..", ""])
      expect(githubRepository(remote)).toBeUndefined();
  });

  it("reads the remotes of each checkout and leaves out other folders", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "hub-projects-git-"));
    try {
      const [checkout, plain] = [path.join(root, "checkout"), path.join(root, "plain")];
      await mkdir(plain); await git("git", ["init", "-q", checkout]);
      await git("git", ["-C", checkout, "remote", "add", "origin", "https://someone:secret-token@github.com/octo/demo.git"]);
      await git("git", ["-C", checkout, "remote", "add", "upstream", "git@github.com:upstream/demo.git"]);
      const chat = (id: string, fields: object) => ({ id, title: id, createdAt: 1, ownerId: "owner", type: "direct" as const, botIds: ["bot"], archived: false, ...fields });
      const found = await new WorkspaceRepositories().conversations([chat("own", { workspacePath: checkout }), chat("default", {}), chat("extra", { workspacePath: plain, extraWorkspacePaths: [checkout] }),
        chat("plain", { workspacePath: plain }), chat("gone", { workspacePath: path.join(root, "gone") }), chat("archived", { workspacePath: checkout, archived: true }), chat("group", { type: "group" })], async () => checkout);
      expect(found).toEqual({ own: ["octo/demo", "upstream/demo"], default: ["octo/demo", "upstream/demo"], extra: ["octo/demo", "upstream/demo"] });
      expect(JSON.stringify(found)).not.toContain("secret-token");
    } finally { await rm(root, { recursive: true, force: true }); }
  });
});

describe("folders of a repository", () => {
  it("lists each checkout once, with the conversations whose own folder it is", async () => {
    const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "hub-projects-folders-")));
    try {
      const [checkout, second, plain, link] = ["checkout", "second", "plain", "link"].map(name => path.join(root, name)) as [string, string, string, string];
      await mkdir(plain);
      for (const folder of [checkout, second]) { await git("git", ["init", "-q", folder]); await git("git", ["-C", folder, "remote", "add", "origin", "git@github.com:octo/demo.git"]); }
      await symlink(checkout, link, "junction");
      const chat = (id: string, fields: object) => ({ id, title: id, createdAt: 1, ownerId: "owner", type: "direct" as const, botIds: ["bot"], archived: false, ...fields });
      const repositories = new WorkspaceRepositories();
      const chats = [chat("own", { workspacePath: checkout }), chat("default", { botIds: ["other"] }), chat("linked", { workspacePath: link }), chat("tree", { workspacePath: second, type: "group", botIds: ["a", "b"] }),
        chat("beside", { workspacePath: plain, extraWorkspacePaths: [checkout] }), chat("archived", { workspacePath: checkout, archived: true }), chat("empty", { workspacePath: checkout, botIds: [] })];
      const folders = await repositories.folders("Octo/Demo", chats, async () => checkout);
      expect(folders.map(folder => [folder.name, folder.conversations])).toEqual([
        ["checkout", [{ id: "own", botId: "bot" }, { id: "default", botId: "other" }, { id: "linked", botId: "bot" }]],
        ["second", [{ id: "tree", botId: "a" }]],
      ]);
      expect(folders[0]!.path.endsWith("/checkout")).toBe(true);
      expect(await repositories.folders("octo/other", chats, async () => checkout)).toEqual([]);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  it("opens a folder without launching one that is an App", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "hub-open-folder-"));
    try {
      const [plain, dotted, app] = ["demo", "demo.noindex", "Demo.app"].map(name => path.join(root, name)) as [string, string, string];
      await mkdir(plain); await mkdir(dotted); await mkdir(path.join(app, "Contents"), { recursive: true });
      expect(await openFolderCommand(plain, "darwin")).toEqual(["/usr/bin/open", [plain]]);
      expect(await openFolderCommand(dotted, "darwin")).toEqual(["/usr/bin/open", [dotted]]);
      expect(await openFolderCommand(app, "darwin")).toEqual(["/usr/bin/open", ["-R", app]]);
      expect(await openFolderCommand("C:\\code\\demo", "win32")).toEqual(["explorer.exe", ["C:\\code\\demo"]]);
      expect([canOpenFolder("darwin"), canOpenFolder("win32"), canOpenFolder("linux")]).toEqual([true, true, false]);
      expect(await openFolder("demo")).toBe(false);
    } finally { await rm(root, { recursive: true, force: true }); }
  });
});

it("keeps the last answer while a folder cannot be read", async () => {
  let now = 0, reachable = true, runs = 0;
  const repositories = new WorkspaceRepositories({ now: () => now, runGit: async () => {
    runs++;
    if (!reachable) throw new Error("disk is asleep");
    return { code: 0, stdout: Buffer.from("remote.origin.url\nhttps://github.com/octo/demo\0"), limited: false } as never;
  } });
  const folder = path.resolve("/opt/demo");
  expect([...await repositories.find([folder])]).toEqual([[folder, ["octo/demo"]]]);
  await repositories.find([folder]);
  expect(runs).toBe(1);
  now = 120_000; reachable = false;
  expect([...await repositories.find([folder])]).toEqual([[folder, ["octo/demo"]]]);
  expect(runs).toBe(2);
});

describe.skipIf(process.platform === "win32")("the Host's GitHub CLI", () => {
  let root: string, calls: string;
  const fake = async (body: string) => {
    const file = path.join(root, "gh");
    await writeFile(file, `#!/bin/sh\necho "$@" >> '${calls}'\n${body}\n`); await chmod(file, 0o755);
    return new GithubCli({ env: { PATH: "/usr/bin:/bin" }, find: async () => file });
  };
  beforeEach(async () => { root = await mkdtemp(path.join(os.tmpdir(), "hub-projects-gh-")); calls = path.join(root, "calls"); });
  afterEach(async () => { await rm(root, { recursive: true, force: true }); });

  it("lists repositories page by page and only ever calls `gh api`", async () => {
    const rows = (from: number, count: number) => JSON.stringify(Array.from({ length: count }, (_, index) => ({ name: `octo/repo-${from + index}`, fork: false, archived: false, private: true, pushedAt: "2026-01-02T00:00:00Z" })));
    const cli = await fake(`case "$*" in *"page=1&"*) echo '${rows(0, 100)}';; *"page=2&"*) echo '${rows(100, 3)}';; *) echo '{"login":"octo"}';; esac`);
    const found = await cli.repositories();
    expect(found).toMatchObject({ login: "octo", truncated: false });
    expect(found.repositories).toHaveLength(103);
    expect(found.repositories[0]).toEqual({ name: "octo/repo-0", fork: false, archived: false, private: true, pushedAt: Date.parse("2026-01-02T00:00:00Z") });
    const lines = (await readFile(calls, "utf8")).trim().split("\n");
    expect(lines).toHaveLength(3);
    for (const line of lines) expect(line).toMatch(/^api --hostname github\.com --method GET (user|user\/repos\?\S+) --jq /);
  });

  it("says why it cannot read without passing on what `gh` printed", async () => {
    const signedOut = await fake("echo 'To get started, run: gh auth login (token gho_example)' >&2; exit 4");
    const error = await signedOut.repositories().catch((reason: unknown) => reason as Error);
    expect(error).toMatchObject({ message: "github_cli_signed_out", status: 409 });
    expect(JSON.stringify(error)).not.toContain("gho_example");
    await expect((await fake("echo boom >&2; exit 1")).repositories()).rejects.toMatchObject({ message: "github_cli_failed" });
    await expect(new GithubCli({ find: async () => undefined }).repositories()).rejects.toMatchObject({ message: "github_cli_missing", status: 409 });
  });
});

describe.skipIf(process.platform === "win32")("what is open in a repository", () => {
  let root: string, calls: string, now = 0;
  const fake = async (body: string) => {
    const file = path.join(root, "gh");
    await writeFile(file, `#!/bin/sh\necho "$@" >> '${calls}'\n${body}\n`); await chmod(file, 0o755);
    return new GithubCli({ env: { PATH: "/usr/bin:/bin" }, find: async () => file, now: () => now });
  };
  const count = async () => (await readFile(calls, "utf8")).trim().split("\n").length;
  beforeEach(async () => { now = 0; root = await mkdtemp(path.join(os.tmpdir(), "hub-projects-work-")); calls = path.join(root, "calls"); });
  afterEach(async () => { await rm(root, { recursive: true, force: true }); });
  const pull = (number: number, mergeable: string, mergeStateStatus: string, isDraft = false) => ({ number, title: `Pull ${number}`, isDraft, mergeable, mergeStateStatus, updatedAt: "2026-01-02T00:00:00Z" });

  it("reads pull requests with their merge state, and Issues, with the two list commands only", async () => {
    const pulls = [pull(1, "MERGEABLE", "CLEAN"), pull(2, "CONFLICTING", "DIRTY"), pull(3, "MERGEABLE", "BLOCKED"), pull(4, "MERGEABLE", "UNSTABLE"), pull(5, "MERGEABLE", "CLEAN", true), pull(6, "CONFLICTING", "DIRTY", true), { number: "7" }];
    const cli = await fake(`case "$1" in pr) echo '${JSON.stringify(pulls)}';; *) echo '[{"number":9,"title":"Broken link","updatedAt":"2026-01-03T00:00:00Z"}]';; esac`);
    const work = await cli.work("Octo/demo");
    expect(work.pulls.map(item => [item.number, item.state])).toEqual([[1, "ready"], [2, "conflict"], [3, "blocked"], [4, "ready"], [5, "draft"], [6, "conflict"]]);
    expect(work.issues).toEqual([{ number: 9, title: "Broken link", updatedAt: Date.parse("2026-01-03T00:00:00Z") }]);
    for (const line of (await readFile(calls, "utf8")).trim().split("\n")) expect(line).toMatch(/^(pr|issue) list --repo github\.com\/Octo\/demo --state open --limit 100 --json [a-zA-Z,]+$/);
    // Another device asking for the same repository does not ask GitHub again, for a while.
    await Promise.all([cli.work("octo/demo"), cli.work("octo/demo")]);
    expect(await count()).toBe(2);
    now = 60_000; await cli.work("octo/demo");
    expect(await count()).toBe(4);
    expect(() => cli.work("--repo=x/y")).toThrow();
  });

  it("looks again soon while GitHub is working out the merge state", async () => {
    const cli = await fake(`case "$1" in pr) echo '${JSON.stringify([pull(1, "UNKNOWN", "UNKNOWN")])}';; *) echo '[]';; esac`);
    expect((await cli.work("octo/demo")).pulls[0]!.state).toBe("checking");
    now = 4_000; await cli.work("octo/demo");
    expect(await count()).toBe(4);
  });

  it("shows pull requests of a repository without Issues, and keeps no failed answer", async () => {
    const without = await fake(`case "$1" in pr) echo '${JSON.stringify([pull(1, "MERGEABLE", "CLEAN")])}';; *) echo "the 'octo/demo' repository has disabled issues" >&2; exit 1;; esac`);
    expect(await without.work("octo/demo")).toMatchObject({ pulls: [{ number: 1 }], issues: [] });
    const failing = await fake("echo boom >&2; exit 1");
    await expect(failing.work("octo/demo")).rejects.toMatchObject({ message: "github_cli_failed" });
    const after = await count();
    await expect(failing.work("octo/demo")).rejects.toMatchObject({ message: "github_cli_failed" });
    expect(await count()).toBeGreaterThan(after);
    await expect((await fake("exit 4")).work("octo/demo")).rejects.toMatchObject({ message: "github_cli_signed_out" });
  });
});

describe("project routes", () => {
  let root: string, hub: HubServer;
  const repositories = vi.fn(async () => ({ login: "octo", repositories: [], truncated: false }));
  const work = vi.fn(async () => ({ pulls: [{ number: 12, title: "Fix login", state: "ready" as const, updatedAt: 1 }], issues: [] }));
  const openFolderStub = vi.fn(async (_folder: string) => true);
  async function session(userId: string, device: string) {
    const { publicKey, privateKey } = generateKeyPairSync("ed25519");
    await hub.store.db.run("INSERT INTO devices(id,user_id,name,platform,public_key,revoked,created_at,last_seen) VALUES(?,?,?,'web',?,0,?,?)", [device, userId, device, publicKey.export({ format: "der", type: "spki" }).toString("base64"), Date.now(), Date.now()]);
    const nonce = randomBytes(32).toString("base64url"), challenge = await hub.auth.challenge(device, device, nonce, "test");
    return (await hub.auth.authenticate(device, sign(null, deviceProof(device, challenge.nonce, nonce), privateKey).toString("base64"))).token;
  }
  const call = (token: string, route: string, body?: unknown) => fetch(`${hub.url}${route}`, { method: body ? "PATCH" : "GET", headers: { authorization: `Bearer ${token}`, "content-type": "application/json", origin: hub.url }, ...(body ? { body: JSON.stringify(body) } : {}) });

  beforeEach(async () => {
    root = await mkdtemp(path.join(os.tmpdir(), "hub-projects-"));
    openFolderStub.mockClear();
    hub = await HubServer.start({ stateDir: root, githubCli: { repositories, work }, openFolder: openFolderStub });
    await hub.store.db.run("INSERT INTO users(id,name,role) VALUES('guest','Guest','member')");
  });
  afterEach(async () => { await hub.close(); await rm(root, { recursive: true, force: true }); });

  it("keeps the newest version, tells the owner's other devices and survives a restart", async () => {
    const token = await session("owner", "desk"), keys = generateKeyPairSync("ed25519"), nonce = randomBytes(32).toString("base64url");
    const pair = await hub.auth.pair({ deviceId: "phone", name: "phone", platform: "web", publicKey: keys.publicKey.export({ type: "spki", format: "der" }).toString("base64") }, "phone");
    await hub.auth.approve(pair.code, "local-owner", "owner");
    const socket = new WebSocket(hub.url.replace("http", "ws") + "/ws"), frames: Record<string, any>[] = [];
    socket.on("message", data => frames.push(JSON.parse(String(data)) as Record<string, any>));
    await new Promise<void>((resolve, reject) => { socket.once("open", resolve); socket.once("error", reject); });
    const frame = (type: string) => vi.waitFor(() => { const found = frames.find(item => item.type === type); expect(found).toBeDefined(); return found!; });
    socket.send(JSON.stringify({ v: 1, type: "hello", deviceId: "phone", nonce, protocolVersions: [1], capabilities: [], cursors: {} }));
    socket.send(JSON.stringify({ v: 1, type: "auth", signature: sign(null, deviceProof("phone", (await frame("challenge")).nonce, nonce), keys.privateKey).toString("base64") }));
    for (const capability of [PROJECTS_CAPABILITY, PROJECT_WORK_CAPABILITY, PROJECT_FOLDERS_CAPABILITY]) expect(JSON.stringify(await frame("ready"))).toContain(capability);
    const saved = await call(token, "/api/projects", { projects: [project("a", 5)] });
    expect(saved.status).toBe(200);
    expect(await saved.json()).toEqual({ version: 1, projects: [project("a", 5)] });
    // An older copy from a device that was away changes nothing; the answer brings it up to date.
    expect(await (await call(token, "/api/projects", { projects: [project("a", 4, { name: "old" })] })).json()).toEqual({ version: 1, projects: [project("a", 5)] });
    expect((await call(token, "/api/projects", { projects: [{ ...project("a", 9), repositories: ["not a repository"] }] })).status).toBe(400);
    expect((await frame("projects.updated")).projects).toEqual({ version: 1, projects: [project("a", 5)] });
    expect(frames.filter(item => item.type === "projects.updated")).toHaveLength(1);
    const items = Array.from({ length: 1000 }, (_, index) => ({ host: "机".repeat(52), kind: "conversation" as const, id: String(index) }));
    const more = Array.from({ length: 6 }, (_, index) => project(`large${index}`, 30 + index, { items }));
    for (const projects of [more.slice(0, 3), more.slice(3)]) expect((await call(token, "/api/projects", { projects })).status).toBe(200);
    expect(await frame("projects.invalidated")).toEqual({ v: 1, type: "projects.invalidated" });
    expect(frames.every(message => Buffer.byteLength(JSON.stringify(message)) <= MAX_FRAME_BYTES)).toBe(true);
    socket.close();
    await hub.close();
    hub = await HubServer.start({ stateDir: root, githubCli: { repositories, work } });
    expect(await (await call(await session("owner", "again"), "/api/projects")).json()).toEqual({ version: 1, projects: [project("a", 5), ...more] });
  });

  it("belongs to the owner alone", async () => {
    const guest = await session("guest", "guest-phone"), owner = await session("owner", "desk");
    for (const route of ["/api/projects", "/api/projects/repositories", "/api/projects/workspaces", "/api/projects/work?repository=octo/demo", "/api/projects/links?repository=octo/demo&pulls=12"]) expect((await call(guest, route)).status).toBe(403);
    expect((await call(guest, "/api/projects", { projects: [project("a", 1)] })).status).toBe(403);
    expect(repositories).not.toHaveBeenCalled(); expect(work).not.toHaveBeenCalled();
    expect(await (await call(owner, "/api/projects")).json()).toEqual({ version: 1, projects: [] });
    expect(await (await call(owner, "/api/projects/repositories")).json()).toEqual({ login: "octo", repositories: [], truncated: false });
    expect(await (await call(owner, "/api/projects/workspaces")).json()).toEqual({ conversations: {} });
  });

  it("lists a repository's folders and opens one on this computer, for the owner alone", async () => {
    const guest = await session("guest", "guest-phone"), owner = await session("owner", "desk"), folder = path.join(root, "demo");
    await git("git", ["init", "-q", folder]); await git("git", ["-C", folder, "remote", "add", "origin", "git@github.com:octo/demo.git"]);
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
    (hub as unknown as { botManager: unknown }).botManager = { owns: async (id: string) => id === "writer", beginShutdown: () => {}, close: async () => {}, shutdownComplete: true };
    await mkdir(path.join(root, "bots", "writer"), { recursive: true });
    const chat = await hub.store.createConversation("owner", ["writer"], "Here", "here", { workspacePath: folder });
    const open = (token: string, body: unknown) => fetch(`${hub.url}/api/conversations/${chat.id}/workspace-files/open`, { method: "POST", headers: { authorization: `Bearer ${token}`, "content-type": "application/json", origin: hub.url }, body: JSON.stringify(body) });
    const listed = await call(owner, "/api/projects/folders?repository=Octo/Demo");
    expect(listed.status).toBe(200);
    expect(await listed.json()).toEqual({ folders: [{ name: "demo", path: expect.stringMatching(/demo$/), conversations: [{ id: chat.id, botId: "writer" }] }], canOpen: true });
    expect(await (await call(owner, "/api/projects/folders?repository=octo/other")).json()).toEqual({ folders: [], canOpen: true });
    expect((await call(owner, "/api/projects/folders?repository=--help")).status).toBe(400);
    expect((await open(owner, { botId: "writer" })).status).toBe(200);
    expect(openFolderStub.mock.calls).toEqual([[await realpath(folder)]]);
    for (const [body, status] of [[{ botId: "stranger" }, 410], [{ botId: "writer", path: "/" }, 400], [{}, 400]] as const) expect((await open(owner, body)).status).toBe(status);
    expect((await call(guest, "/api/projects/folders?repository=octo/demo")).status).toBe(403);
    expect((await open(guest, { botId: "writer" })).status).toBe(403);
    expect(openFolderStub).toHaveBeenCalledTimes(1);
    openFolderStub.mockResolvedValueOnce(false);
    const refused = await open(owner, { botId: "writer" });
    expect([refused.status, JSON.stringify(await refused.json())]).toEqual([409, expect.stringContaining("workspace_folder_open_failed")]);
  });

  it("finds the conversation a pull request was made in and the one an Issue was handed to", async () => {
    const token = await session("owner", "desk"), at = Date.now();
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
    const chats: Record<string, string> = {};
    for (const title of ["Made here", "Reviewed here", "Handed first", "Handed last"]) chats[title] = (await hub.store.createConversation("owner", ["writer"], title, title)).id;
    const say = async (chat: string, author: "bot" | "user", text: string, after: number) => {
      const message = await hub.store.publishBotMessage("writer", { conversationId: chats[chat]!, blocks: [{ type: "text", text }], status: "complete" });
      await hub.store.db.run("UPDATE messages SET created_at=?,author_type=?,author_id=? WHERE id=?", [at + after, author, author === "bot" ? "writer" : "owner", message.id]);
    };
    await say("Reviewed here", "user", "Please make https://github.com/octo/demo/pull/12 unnecessary", 0);
    await say("Made here", "bot", "Opened https://github.com/Octo/Demo/pull/12 and [another](https://github.com/octo/demo/pull/120).", 1);
    await say("Reviewed here", "bot", "Reviewed https://github.com/octo/demo/pull/12 and https://github.com/octo/demo-site/pull/13", 2);
    await say("Handed first", "user", "https://github.com/octo/demo/issues/7", 3);
    await say("Handed last", "user", "Please work on https://github.com/octo/demo/issues/7#issuecomment-1", 4);
    await say("Made here", "bot", "Related: https://github.com/octo/demo/issues/7", 5);
    const links = async (query: string) => (await call(token, `/api/projects/links?repository=octo/demo&${query}`)).json();
    expect(await links("pulls=12,13&issues=7,8")).toEqual({ pulls: [{ number: 12, conversation: chats["Made here"], at: at + 1 }], issues: [{ number: 7, conversation: chats["Handed last"], at: at + 4 }] });
    expect(await links("")).toEqual({ pulls: [], issues: [] });
    expect(await (await call(token, "/api/projects/work?repository=octo/demo")).json()).toMatchObject({ pulls: [{ number: 12, state: "ready" }], issues: [] });
    for (const query of ["repository=octo/demo&pulls=0", "repository=octo/demo&pulls=1,,2", "repository=--help&pulls=1", "pulls=1"]) expect((await call(token, `/api/projects/links?${query}`)).status).toBe(400);
  });
});
