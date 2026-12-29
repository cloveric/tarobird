import { realpath } from "node:fs/promises";
import path from "node:path";
import { emptyProjectsState, isProject, mergeProjects, PROJECTS_LIMIT, projectsChangeSchema, projectsStateSchema, sameRepository, type ProjectFolder, type ProjectsState } from "../client-protocol/projects.js";
import type { Conversation } from "../client-protocol/index.js";
import type { HubDatabase } from "./database.js";
import { HubError } from "./store.js";
import { homeRelativePath } from "./workspace-files.js";
import { createWorkspaceGitRunner, resolveWorkspaceGit, type WorkspaceGitCommand } from "./workspace-diff.js";

/** The owner's projects. Every Host keeps the whole list, so it is there whichever
 * Host is online; clients pass newer versions on to the others. */
export class HubProjects {
  constructor(private readonly db: HubDatabase) {}

  private async load(userId: string): Promise<ProjectsState> {
    const row = await this.db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [`projects:${userId}`]);
    return row ? projectsStateSchema.parse(JSON.parse(row.value)) : emptyProjectsState();
  }

  read(userId: string, validate: () => Promise<unknown>): Promise<ProjectsState> {
    return this.db.serial(async () => { await validate(); return this.load(userId); });
  }

  change(userId: string, value: unknown, validate: () => Promise<unknown>): Promise<{ state: ProjectsState; changed: boolean }> {
    const input = projectsChangeSchema.parse(value);
    return this.db.transaction(async () => {
      await validate();
      const state = await this.load(userId);
      const { projects, changed } = mergeProjects(state.projects, input.projects);
      if (!changed) return { state, changed };
      if (projects.filter(isProject).length > PROJECTS_LIMIT) throw new HubError("projects_limit", 409);
      const next: ProjectsState = { version: 1, projects };
      await this.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [`projects:${userId}`, JSON.stringify(next)]);
      return { state: next, changed };
    });
  }
}

/** `owner/name` when a Git remote points at github.com. Everything else in the URL,
 * a user name or token included, is dropped here and never stored, logged or sent. */
export function githubRepository(remote: string): string | undefined {
  const match = /^(?:(?:https?|ssh|git|git\+ssh):\/\/(?:[^/@]*@)?(?:www\.|ssh\.)?github\.com(?::\d+)?\/|(?:[^/@:]+@)?github\.com:\/?)([A-Za-z0-9][A-Za-z0-9-]{0,38})\/([A-Za-z0-9._-]{1,100}?)(?:\.git)?\/?$/i.exec(remote.trim());
  return match && !/^\.+$/.test(match[2]!) ? `${match[1]}/${match[2]}` : undefined;
}

type DefaultWorkspace = (botId: string) => Promise<string | undefined>;
const CACHE_MS = 60_000, CACHE_SIZE = 1000, DEADLINE_MS = 10_000, WORKERS = 6;

/** Which GitHub repositories the workspaces belong to, from each checkout's own remotes. */
export class WorkspaceRepositories {
  private readonly cache = new Map<string, { at: number; repositories: string[] }>();
  constructor(private readonly options: { env?: NodeJS.ProcessEnv; runGit?: WorkspaceGitCommand; now?: () => number } = {}) {}

  private async read(workspace: string, signal: AbortSignal): Promise<string[]> {
    const run = this.options.runGit ?? createWorkspaceGitRunner(await resolveWorkspaceGit(workspace, this.options.env, { signal }), this.options.env);
    const result = await run(workspace, ["config", "--local", "--null", "--get-regexp", "^remote\\..*\\.url$"], signal, 64 * 1024, true);
    if (result.code !== 0 && !result.limited) return [];
    const found = result.stdout.toString("utf8").split("\0").flatMap(record => githubRepository(record.slice(record.indexOf("\n") + 1)) ?? []);
    return [...new Map(found.map(name => [name.toLowerCase(), name])).values()].slice(0, 8);
  }

  async find(workspaces: Iterable<string>): Promise<Map<string, string[]>> {
    const now = this.options.now?.() ?? Date.now(), signal = AbortSignal.timeout(DEADLINE_MS);
    const found = new Map<string, string[]>(), queue: string[] = [];
    for (const workspace of new Set(workspaces)) {
      const cached = this.cache.get(workspace);
      // An older answer stands in when Git is too slow or the folder cannot be read right now.
      if (cached) found.set(workspace, cached.repositories);
      if (!cached || now - cached.at >= CACHE_MS) queue.push(workspace);
    }
    await Promise.all(Array.from({ length: Math.min(WORKERS, queue.length) }, async () => {
      for (let workspace = queue.shift(); workspace !== undefined && !signal.aborted; workspace = queue.shift()) {
        // A folder that is gone, is no checkout or belongs to somebody else has no repository here.
        const repositories = await this.read(workspace, signal).catch(() => undefined);
        if (!repositories) continue;
        if (this.cache.size >= CACHE_SIZE) this.cache.delete(this.cache.keys().next().value!);
        this.cache.set(workspace, { at: now, repositories });
        found.set(workspace, repositories);
      }
    }));
    return found;
  }

  /** The folder each conversation works in. Without one of its own, that is its Bot's default folder. */
  private async working(conversations: readonly Conversation[], defaultWorkspace: DefaultWorkspace): Promise<{ conversation: Conversation; own?: string }[]> {
    const defaults = new Map<string, Promise<string | undefined>>();
    const result: { conversation: Conversation; own?: string }[] = [];
    for (const conversation of conversations) {
      if (conversation.archived) continue;
      let own = conversation.ticket?.workspace ?? conversation.workspacePath;
      if (!own && conversation.type === "direct" && conversation.botIds[0]) {
        const bot = conversation.botIds[0];
        if (!defaults.has(bot)) defaults.set(bot, defaultWorkspace(bot).catch(() => undefined));
        own = await defaults.get(bot);
      }
      result.push({ conversation, own });
    }
    return result;
  }

  /** The checkouts of one repository that conversations work in. A folder only used beside another
   * one is left out: files are read through a conversation's own folder. */
  async folders(repository: string, conversations: readonly Conversation[], defaultWorkspace: DefaultWorkspace): Promise<ProjectFolder[]> {
    const working = (await this.working(conversations, defaultWorkspace)).filter(item => item.own && item.conversation.botIds[0]);
    const repositories = await this.find(working.map(item => item.own!));
    const real = new Map<string, Promise<string | undefined>>(), found = new Map<string, ProjectFolder>();
    for (const { conversation, own } of working) {
      if (!repositories.get(own!)?.some(name => sameRepository(name, repository))) continue;
      if (!real.has(own!)) real.set(own!, realpath(own!).catch(() => undefined));
      const root = await real.get(own!);
      if (!root) continue;
      const folder = found.get(root) ?? { path: homeRelativePath(root), name: path.basename(root) || root, conversations: [] };
      if (folder.conversations.length < 100) folder.conversations.push({ id: conversation.id, botId: conversation.botIds[0]! });
      found.set(root, folder);
    }
    return [...found.values()].slice(0, 200);
  }

  /** Conversation → repositories. */
  async conversations(conversations: readonly Conversation[], defaultWorkspace: DefaultWorkspace): Promise<Record<string, string[]>> {
    const folders = new Map<string, string[]>();
    for (const { conversation, own } of await this.working(conversations, defaultWorkspace)) {
      const all = [...(own ? [own] : []), ...(conversation.extraWorkspacePaths ?? [])];
      if (all.length) folders.set(conversation.id, all);
    }
    const repositories = await this.find([...folders.values()].flat());
    return Object.fromEntries([...folders].flatMap(([id, paths]) => {
      const names = [...new Map(paths.flatMap(path => repositories.get(path) ?? []).map(name => [name.toLowerCase(), name])).values()].slice(0, 32);
      return names.length ? [[id, names] as const] : [];
    }));
  }
}
