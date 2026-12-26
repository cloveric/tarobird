import { beforeEach, expect, it, vi } from "vitest";
import type { Conversation } from "../../src/client-protocol/index.js";
import { mergeProjects, PROJECT_ITEMS_LIMIT, PROJECTS_LIMIT, projectsChangeSchema, projectsStateSchema, type Project, type ProjectRecord } from "../../src/client-protocol/projects.js";
import { addToProject, buildProjects, editProjectRepositories, filterProjects, INACTIVE_AFTER_MS, openWork, projectCandidates, projectFilterTotals, projectSections, takeFromProject, usedRepositories, type ProjectHost, type ProjectWorkflow } from "../src/project-model.js";
import { acceptProjects, changeProject, ProjectSync, readProjects, removeProject, resetProjects, saveProject, type ProjectConnection } from "../src/project-store.js";
import { readWork, refreshWork, resetWork, type WorkHost } from "../src/project-work.js";
import { HubHttpError } from "../src/http-error.js";

const now = Date.now();
function chat(id: string, fields: Partial<Conversation> = {}): Conversation {
  return { id, title: id, createdAt: now - 1000, ownerId: "owner", type: "direct", botIds: ["writer"], archived: false, ...fields };
}
function host(id: string, conversations: Conversation[]): ProjectHost {
  return {
    id, publicKey: `key-${id}`, name: id, conversations, activity: {}, pins: [],
    bots: [{ id: "writer", name: "Writer", online: 1 }] as ProjectHost["bots"],
    connection: { state: { status: "online" } } as ProjectHost["connection"],
  };
}
const project = (id: string, fields: Partial<Project> = {}): Project => ({ id, name: id, repositories: ["octo/demo"], pinned: false, items: [], excluded: [], updatedAt: now, ...fields });
const workflow = (hostId: string, id: string): ProjectWorkflow => ({
  source: { hostId, hostName: hostId } as ProjectWorkflow["source"], status: { kind: "pending", pendingCount: 1 } as ProjectWorkflow["status"],
  workflow: { id, name: `Flow ${id}`, updatedAt: now, nodes: [], edges: [] } as unknown as ProjectWorkflow["workflow"],
});

it("collects conversations from every Host by repository, groups through their topics, and what was added by hand", () => {
  const a = host("a", [chat("same"), chat("loose"), chat("room", { type: "group" }), chat("topic", { type: "group", parentId: "room" })]), b = host("b", [chat("same"), chat("other")]);
  const candidates = projectCandidates([a, b], [workflow("b", "w1"), workflow("gone", "w2")]);
  // Topics belong to their group, and a Teamwork needs a listed Host.
  expect(candidates.map(entry => `${entry.hostId}:${entry.item.id}`).sort()).toEqual(["a:loose", "a:room", "a:same", "b:other", "b:same", "b:w1"]);
  const workspaces = { "key-a": { same: ["Octo/Demo"], topic: ["octo/demo"] }, "key-b": { same: ["octo/other"], other: ["octo/demo"] } };
  const demo = project("demo", { items: [{ host: "key-b", kind: "teamwork", id: "w1" }, { host: "key-a", kind: "conversation", id: "missing" }], excluded: [{ host: "key-b", kind: "conversation", id: "other" }] });
  const [view] = buildProjects({ projects: [demo, { id: "old", removed: true, updatedAt: 1 }], workspaces }, candidates, [a, b]);
  expect(view!.entries.map(entry => `${entry.hostName}:${entry.item.id}:${entry.kind}`).sort()).toEqual(["a:room:group", "a:same:direct", "b:w1:teamwork"]);
  // What needs the owner comes first.
  expect(view!.entries[0]!.item.id).toBe("w1");
  expect([view!.asking, view!.working]).toEqual([1, 0]);
  expect([...usedRepositories({ projects: [], workspaces }, [a, b])].map(([name, use]) => [name, use.count])).toEqual([["octo/demo", 2], ["octo/other", 1]]);
});

it("counts project inbox messages and requests once across projects and folds pinned topics into their group", () => {
  const a = host("a", [
    chat("same"), chat("outside"), chat("room", { type: "group" }),
    chat("pinned", { type: "group", parentId: "room" }),
    chat("archived", { type: "group", parentId: "room", archived: true }),
  ]);
  a.globalPins = ["pinned"];
  const b = host("b", [chat("same")]);
  const read = { at: now, preview: "", lastContentSeq: 4, unread: {} };
  const unread = { ...read, unread: { first: 1, second: 2 } };
  a.activity = {
    same: unread, outside: unread, archived: unread,
    room: { ...read, attention: { ask: { kind: "question", at: 2 }, review: { kind: "approval", at: 1 } } },
    pinned: { ...read, unread: { latest: 3 }, unreadMessageTimes: { latest: now } },
  };
  b.activity = { same: { ...unread, workingReplies: { running: now } } };
  const snapshot = {
    projects: [project("alpha"), project("beta", { repositories: ["octo/site"] })],
    workspaces: { "key-a": { same: ["octo/demo", "octo/site"], pinned: ["octo/demo"] }, "key-b": { same: ["octo/demo"] } },
  };
  const collect = (hosts: ProjectHost[]) => buildProjects(snapshot, projectCandidates(hosts, []), hosts);
  const all = collect([a, b]);
  expect(projectFilterTotals(all)).toEqual({ unreadCount: 5, pendingCount: 2, workingCount: 2 });
  expect(projectFilterTotals(collect([b]))).toEqual({ unreadCount: 2, pendingCount: 0, workingCount: 1 });
  const room = filterProjects(all, "unread", "room");
  expect(room).toHaveLength(1);
  expect(room[0]!.entries.map(entry => entry.row?.unreadTarget)).toEqual(["pinned"]);
  expect(filterProjects(all, "pending", "")[0]!.entries.map(entry => entry.item.id)).toEqual(["room"]);
  expect(filterProjects(all, "working", "")[0]!.entries.map(entry => entry.hostId)).toEqual(["a", "b"]);
  a.activity.pinned = read;
  a.activity.same = read;
  const remaining = collect([a, b]);
  expect(projectFilterTotals(remaining)).toEqual({ unreadCount: 2, pendingCount: 2, workingCount: 2 });
  expect(filterProjects(remaining, "unread", "room")).toEqual([]);
  expect(filterProjects(remaining, "unread", "").map(view => view.name)).toEqual(["alpha"]);
});

it("adds, removes and adds again", () => {
  const item = { host: "key-a", kind: "conversation", id: "same" } as const;
  const taken = takeFromProject(project("demo", { items: [item] }), item)!;
  expect([taken.items, taken.excluded]).toEqual([[], [item]]);
  const again = addToProject(taken, [item])!;
  expect([again.items, again.excluded]).toEqual([[item], []]);
  expect(addToProject(again, [item])?.items).toEqual([item]);
});

it("keeps other devices' repository changes when saving the local selection", () => {
  const initial = ["octo/unchanged", "octo/remove-here", "octo/removed-remotely"];
  const current = ["Octo/Unchanged", "Octo/Remove-Here", "org/remote", "org/shared"];
  const chosen = ["octo/unchanged", "octo/removed-remotely", "Org/Shared", "org/local"];
  expect(editProjectRepositories(current, initial, chosen)).toEqual(["Octo/Unchanged", "org/remote", "org/shared", "org/local"]);
  expect(editProjectRepositories(current, initial, initial)).toEqual(current);
});

it("preserves valid projects when an addition or exclusion would exceed its limit", () => {
  const items = Array.from({ length: PROJECT_ITEMS_LIMIT }, (_, index) => ({ host: "key-a", kind: "conversation" as const, id: `chat-${index}` }));
  const added = { host: "key-a", kind: "teamwork" as const, id: "added" };
  const full = project("demo", { items, excluded: items });
  expect(addToProject(full, [added])).toBeUndefined();
  expect(takeFromProject(full, added)).toBeUndefined();
  expect(addToProject(full, [items[0]!, items[0]!])?.items).toHaveLength(PROJECT_ITEMS_LIMIT);
  expect(takeFromProject(full, items[0]!)?.excluded).toHaveLength(PROJECT_ITEMS_LIMIT);
  const withSpace = project("demo", { items: items.slice(1), excluded: items.slice(1) });
  expect(addToProject(withSpace, [added])?.items).toHaveLength(PROJECT_ITEMS_LIMIT);
  expect(takeFromProject(withSpace, added)?.excluded).toHaveLength(PROJECT_ITEMS_LIMIT);
});

it("filters by state and words, and moves projects that rest into their own section", () => {
  const a = host("a", [chat("Fix login"), chat("Docs", { createdAt: now - INACTIVE_AFTER_MS - 1000 })]);
  const candidates = projectCandidates([a], [workflow("a", "w1")]);
  const views = buildProjects({ projects: [
    project("site", { items: [{ host: "key-a", kind: "conversation", id: "Fix login" }, { host: "key-a", kind: "teamwork", id: "w1" }] }),
    project("docs", { repositories: ["octo/docs"], items: [{ host: "key-a", kind: "conversation", id: "Docs" }] }),
    project("new", { repositories: ["octo/new"] }), project("pinned", { repositories: ["octo/x"], pinned: true, updatedAt: 1 }),
  ], workspaces: {} }, candidates, [a]);
  const names = (list: typeof views) => list.map(view => view.name).sort();
  expect(projectFilterTotals(views)).toEqual({ unreadCount: 0, pendingCount: 1, workingCount: 1 });
  expect(names(filterProjects(views, "pending", ""))).toEqual(["site"]);
  expect(filterProjects(views, "pending", "")[0]!.entries.map(entry => entry.item.id)).toEqual(["w1"]);
  expect(filterProjects(views, undefined, "login")[0]!.entries.map(entry => entry.item.id)).toEqual(["Fix login"]);
  expect(names(filterProjects(views, undefined, "octo/docs"))).toEqual(["docs"]);
  const sections = projectSections(views, now);
  expect([names(sections.pinned), names(sections.recent), names(sections.inactive)]).toEqual([["pinned"], ["new", "site"], ["docs"]]);
});

class FakeHost {
  records: ProjectRecord[] = [];
  projectsAvailable = true; sessionEpoch = 1; saves = 0;
  identity = { hubPublicKey: "key" };
  private changed = new Set<() => void>(); private pushed = new Set<(state: { version: 1; projects: ProjectRecord[] } | undefined) => void>();
  projects = async () => { if (!this.projectsAvailable) throw new Error("offline"); return { version: 1 as const, projects: this.records }; };
  saveProjects = async (projects: readonly ProjectRecord[]) => {
    if (!this.projectsAvailable) throw new Error("offline");
    this.saves++;
    this.records = mergeProjects(this.records, projects).projects;
    return { version: 1 as const, projects: this.records };
  };
  projectWorkspaces = async () => ({});
  subscribe = (listener: () => void) => { this.changed.add(listener); return () => { this.changed.delete(listener); }; };
  subscribeProjects = (listener: (state: { version: 1; projects: ProjectRecord[] } | undefined) => void) => { this.pushed.add(listener); return () => { this.pushed.delete(listener); }; };
  online(value: boolean) { this.projectsAvailable = value; if (value) this.sessionEpoch++; for (const listener of this.changed) listener(); }
  invalidate() { for (const listener of this.pushed) listener(undefined); }
  push() { for (const listener of this.pushed) listener({ version: 1, projects: this.records }); }
}
beforeEach(() => { vi.stubGlobal("localStorage", undefined); resetProjects(); });
const names = (records: readonly ProjectRecord[]) => records.map(record => "removed" in record ? `-${record.id}` : record.name).sort();

it("brings every Host to the newest version, also one that was away", async () => {
  const a = new FakeHost(), b = new FakeHost();
  a.records = [project("one", { updatedAt: 10, name: "from a" })];
  b.records = [project("one", { updatedAt: 12, name: "from b" }), project("two", { updatedAt: 5 })];
  b.projectsAvailable = false;
  const sync = new ProjectSync([a, b] as unknown as ProjectConnection[]);
  await vi.waitFor(() => expect(names(readProjects().projects)).toEqual(["from a"]));
  saveProject({ id: "three", name: "made here", repositories: [], pinned: false, items: [], excluded: [] });
  await vi.waitFor(() => expect(names(a.records)).toEqual(["from a", "made here"]));
  b.online(true);
  await vi.waitFor(() => expect(names(b.records)).toEqual(["from b", "made here", "two"]));
  await vi.waitFor(() => expect(names(a.records)).toEqual(["from b", "made here", "two"]));
  // A device whose clock runs behind can still change and remove what another one saved.
  a.records = a.records.map(record => record.id === "two" ? { ...record, updatedAt: now + 60_000_000 } : record); a.push();
  changeProject("two", old => ({ ...old, name: "renamed" }));
  await vi.waitFor(() => expect(names(b.records)).toEqual(["from b", "made here", "renamed"]));
  removeProject("two");
  await vi.waitFor(() => expect(names(a.records)).toEqual(["-two", "from b", "made here"]));
  const saves = a.saves + b.saves;
  acceptProjects(a.records);
  await new Promise(resolve => setTimeout(resolve, 20));
  expect(a.saves + b.saves).toBe(saves);
  sync.close();
});

it("does not overwrite a newer copy when an edit is a no-op", () => {
  acceptProjects([project("unchanged", { updatedAt: 15 })]);
  changeProject("unchanged", old => old);
  expect(readProjects().projects[0]?.updatedAt).toBe(15);
});

it("catches up a new Host in batches within the wire limit, including UTF-8 bytes", async () => {
  const items = Array.from({ length: 1000 }, (_, index) => ({ host: "机".repeat(52), id: String(index), kind: "conversation" as const }));
  const records = Array.from({ length: 7 }, (_, i) => project("large" + i, { items }));
  const size = (projects: readonly ProjectRecord[]) => new TextEncoder().encode(JSON.stringify({ projects })).byteLength;
  expect(size(records)).toBeGreaterThan(1024 * 1024);
  const host = new FakeHost();
  const save = host.saveProjects;
  const writes: number[] = [];
  host.saveProjects = async batch => { writes.push(size(batch)); return save(batch); };
  acceptProjects(records);
  const sync = new ProjectSync([host] as unknown as ProjectConnection[]);
  try {
    await vi.waitFor(() => expect(host.records).toHaveLength(records.length));
    expect(Math.max(...writes)).toBeLessThanOrEqual(1024 * 1024);
    expect(writes.length).toBeGreaterThan(1);
  } finally { sync.close(); }
});

it("refreshes on invalidation and propagates a removal to a returning Host with a newer rename", async () => {
  const a = new FakeHost(), b = new FakeHost();
  a.records = [project("demo")];
  b.records = [project("demo", { name: "renamed", updatedAt: now + 60_000 })];
  b.online(false);
  const sync = new ProjectSync([a, b] as unknown as ProjectConnection[]);
  try {
    await vi.waitFor(() => expect(names(readProjects().projects)).toEqual(["demo"]));
    a.records = [{ id: "demo", removed: true, updatedAt: now + 1 }];
    a.invalidate();
    await vi.waitFor(() => expect(names(readProjects().projects)).toEqual(["-demo"]));
    b.online(true);
    await vi.waitFor(() => expect(b.records).toEqual(a.records));
    expect(names(readProjects().projects)).toEqual(["-demo"]);
    expect(b.saves).toBe(1);
    expect(a.saves).toBe(0);
  } finally { sync.close(); }
});

it("copies old removals in valid chunks and never re-creates an offline project", async () => {
  const host = new FakeHost();
  host.records = [project("r0")];
  const records = Array.from({ length: 2 * PROJECTS_LIMIT + 1 }, (_, i) => ({ id: "r" + i, removed: true as const, updatedAt: i }));
  const save = host.saveProjects;
  host.saveProjects = batch => save(projectsChangeSchema.parse({ projects: batch }).projects);
  acceptProjects(records);
  const sync = new ProjectSync([host] as unknown as ProjectConnection[]);
  try {
    await vi.waitFor(() => expect(host.records).toHaveLength(records.length));
    expect(host.saves).toBe(2);
    expect(projectsStateSchema.parse(await host.projects()).projects).toEqual(records);
  } finally { sync.close(); }
});

it("syncs removals even when the combined live projects would exceed Host capacity", async () => {
  const host = new FakeHost();
  host.records = Array.from({ length: PROJECTS_LIMIT }, (_, i) => project("p" + i));
  const save = host.saveProjects, batches: string[][] = [];
  host.saveProjects = async batch => {
    batches.push(names(batch));
    if (mergeProjects(host.records, batch).projects.filter(record => !("removed" in record)).length > PROJECTS_LIMIT) throw new Error("projects_limit");
    return save(batch);
  };
  acceptProjects([project("extra"), project("another"), { id: "p0", removed: true, updatedAt: 1 }]);
  const sync = new ProjectSync([host] as unknown as ProjectConnection[]);
  try {
    await vi.waitFor(() => expect(batches.length).toBeGreaterThan(1));
    expect(batches[0]).toEqual(["-p0"]);
    expect(names(host.records)).toContain("-p0");
    removeProject("extra");
    await vi.waitFor(() => expect(names(host.records)).toContain("another"));
    expect(names(host.records)).toContain("-extra");
    expect(names(host.records)).not.toContain("p0");
  } finally { sync.close(); }
});

const links = (pulls: [number, string, number][], issues: [number, string, number][] = []) => {
  const list = (rows: [number, string, number][]) => rows.map(([number, conversation, at]) => ({ number, conversation, at }));
  return { pulls: list(pulls), issues: list(issues) };
};
it("shows each pull request with the conversation that made it, on whichever Host, conflicts first", () => {
  const a = host("a", [chat("author"), chat("gone", { archived: true })]), b = host("b", [chat("room", { type: "group" }), chat("topic", { type: "group", parentId: "room" }), chat("reviewer")]);
  const pull = (number: number, state: "ready" | "conflict", updatedAt: number) => ({ number, title: `Pull ${number}`, state, updatedAt });
  const issue = { number: 9, title: "Issue 9", updatedAt: 1 };
  const work = openWork(["Octo/Demo", "octo/site", "octo/unread"], {
    "octo/demo": { at: 1, work: { pulls: [pull(1, "ready", 30), pull(2, "ready", 40), pull(3, "conflict", 10), pull(4, "ready", 5)], issues: [issue] },
      links: { "key-a": links([[1, "author", 10], [4, "gone", 1]], [[9, "author", 10]]), "key-b": links([[1, "reviewer", 20], [3, "topic", 5], [4, "reviewer", 9]], [[9, "reviewer", 20]]), "key-removed": links([[2, "author", 1]]) } },
    "octo/site": { at: 1, work: { pulls: [pull(1, "ready", 35)], issues: [] }, links: {} },
  }, [a, b]);
  expect(work.pulls.map(row => [row.key, row.owner?.title])).toEqual([["octo/demo#3", "topic"], ["octo/demo#2", undefined], ["octo/site#1", undefined], ["octo/demo#1", "author"], ["octo/demo#4", undefined]]);
  // A topic counts for its group's row in the project.
  expect(work.pulls[0]!.owner).toMatchObject({ id: "topic", picture: { id: "room" }, item: JSON.stringify(["key-b", "conversation", "room"]) });
  expect(work.pulls[0]!.url).toBe("https://github.com/Octo/Demo/pull/3");
  expect(work.issues).toMatchObject([{ url: "https://github.com/Octo/Demo/issues/9", owner: { title: "reviewer" } }]);
  expect([work.morePulls, work.moreIssues]).toEqual([false, false]);
});

it("reads from a Host that can, keeps the last lists on a failure, and says the most useful reason", async () => {
  resetWork();
  let answers: Record<string, () => unknown> = {}, asked: string[] = [];
  const fail = (code: string) => () => { throw new HubHttpError(409, code); };
  const hub = (name: string, projectLinks = async () => links([[1, `chat-${name}`, 1]])): WorkHost => ({ name, publicKey: `key-${name}`, connection: { projectWorkAvailable: true, subscribe: () => () => {}, projectWork: async () => { asked.push(name); return answers[name]!(); }, projectLinks } as unknown as WorkHost["connection"] });
  let quiet = false;
  const hosts = [hub("a"), hub("b"), hub("c", async () => { if (quiet) throw new Error("offline"); return links([[1, "chat-c", 1]]); })];
  const open = (state: string) => () => ({ pulls: [{ number: 1, title: "One", state, updatedAt: 1 }], issues: [] });
  answers = { a: fail("github_cli_missing"), b: fail("github_cli_signed_out"), c: fail("github_cli_missing") };
  await refreshWork(["Octo/Demo"], hosts);
  expect(readWork()["octo/demo"]).toMatchObject({ error: { code: "github_cli_signed_out", host: "b" } });
  answers.b = open("checking"); asked = [];
  expect(await refreshWork(["Octo/Demo"], hosts)).toBe(true);
  expect(asked).toEqual(["a", "b"]);
  expect(readWork()["octo/demo"]!.error).toBeUndefined();
  expect(Object.keys(readWork()["octo/demo"]!.links)).toEqual(["key-a", "key-b", "key-c"]);
  // The Host that answered is asked first; one that is away keeps its conversations.
  answers.b = open("ready"); asked = []; quiet = true;
  expect(await refreshWork(["octo/demo"], hosts)).toBe(false);
  expect(asked).toEqual(["b"]);
  expect(readWork()["octo/demo"]!.links["key-c"]!.pulls).toHaveLength(1);
  answers.b = fail("github_cli_failed");
  await refreshWork(["octo/demo"], hosts);
  expect(readWork()["octo/demo"]).toMatchObject({ error: { code: "github_cli_failed", host: "b" }, work: { pulls: [{ number: 1 }] } });
});

function workHost(name: string, work: (repo: string) => Promise<number>, conversations = async (n: number) => links([], [[n, name, 1]])): WorkHost {
  return { name, publicKey: name, connection: {
    projectWorkAvailable: true, subscribe: () => () => {},
    projectWork: async (repo: string) => ({ pulls: [], issues: [{ number: await work(repo) }] }),
    projectLinks: async (_: string, numbers: { issues: number[] }) => conversations(numbers.issues[0]!),
  } as unknown as WorkHost["connection"] };
}

it.each(["success", "failure"])("ignores a stale list %s, including its preferred host and fallback", async result => {
  resetWork();
  const old = Promise.withResolvers<number>();
  const a = workHost("a", () => old.promise);
  const b = workHost("b", async () => 2);
  const slow = refreshWork(["Octo/Demo"], [a, b]);
  await refreshWork(["octo/demo"], [workHost("a", async () => { throw new Error(); }), b]);
  const saved = readWork();
  if (result === "failure") old.reject(new Error()); else old.resolve(1);
  await slow;
  expect(readWork()).toBe(saved);
  expect(saved["octo/demo"]?.work?.issues[0]?.number).toBe(2);
  await refreshWork(["octo/demo"], [workHost("a", async () => 3), b]);
  expect(readWork()["octo/demo"]?.work?.issues[0]?.number).toBe(2);
});

it("ignores obsolete links and errors after a newer refresh", async () => {
  resetWork();
  const start = Promise.withResolvers<void>(), reply = Promise.withResolvers<ReturnType<typeof links>>();
  const slow = refreshWork(["o/r"], [workHost("a", async () => 1, async () => { start.resolve(); return reply.promise; })]);
  await start.promise;
  const fresh = workHost("a", async () => 2);
  await refreshWork(["o/r"], [fresh]);
  reply.resolve(links([], [[1, "old", 1]]));
  await slow;
  expect(readWork()["o/r"]?.links.a).toEqual(links([], [[2, "a", 1]]));
  const failure = Promise.withResolvers<number>();
  const obsolete = refreshWork(["o/r"], [workHost("a", () => failure.promise)]);
  await refreshWork(["o/r"], [fresh]);
  failure.reject(new Error());
  await obsolete;
  expect(readWork()["o/r"]?.error).toBeUndefined();
});

it("orders refreshes at enqueue time, even when all three readers are busy", async () => {
  resetWork();
  const old = Promise.withResolvers<number>();
  const slow = refreshWork(["o/a", "o/b", "o/c", "o/d"], [workHost("a", () => old.promise)]);
  await refreshWork(["o/d"], [workHost("a", async () => 2)]);
  old.resolve(1);
  await slow;
  expect(readWork()["o/d"]?.work?.issues[0]?.number).toBe(2);
  expect(readWork()["o/a"]?.work?.issues[0]?.number).toBe(1);
});
