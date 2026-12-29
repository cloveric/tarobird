import { z } from "zod";
import { mergeRecords, supersedesRecord } from "./records.js";

export const PROJECTS_CAPABILITY = "github-projects.v1";
/** The Host also reads the open pull requests and Issues of a repository. */
export const PROJECT_WORK_CAPABILITY = "github-project-work.v1";
/** Pull requests, and Issues, read from one repository at a time. */
export const PROJECT_WORK_LIMIT = 100;
export const PROJECTS_LIMIT = 200;
export const PROJECTS_BATCH_LIMIT = PROJECTS_LIMIT * 2;
export const PROJECT_ITEMS_LIMIT = 1000;

/** `owner/name` on github.com. GitHub treats both parts as case-insensitive. */
export const repositoryNameSchema = z.string().max(140).regex(/^[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})\/[A-Za-z0-9._-]{1,100}$/);
export const sameRepository = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

const idSchema = z.string().min(1).max(128).regex(/^[A-Za-z0-9_-]+$/);
const timestamp = z.number().int().nonnegative().safe();

/** One conversation, group or Teamwork on one Host. `host` is the Host's public key,
 * so the same project reads the same on every Host and device. */
export const projectItemSchema = z.object({
  host: z.string().min(1).max(256),
  kind: z.enum(["conversation", "teamwork"]),
  id: idSchema,
}).strict();
export type ProjectItem = z.infer<typeof projectItemSchema>;

export const projectSchema = z.object({
  id: idSchema,
  name: z.string().trim().min(1).max(80),
  repositories: z.array(repositoryNameSchema).max(50),
  pinned: z.boolean(),
  /** Added by hand. */
  items: z.array(projectItemSchema).max(PROJECT_ITEMS_LIMIT),
  /** Taken out by hand although the workspace belongs to one of the repositories. */
  excluded: z.array(projectItemSchema).max(PROJECT_ITEMS_LIMIT),
  updatedAt: timestamp,
}).strict();
export type Project = z.infer<typeof projectSchema>;

/** A removal must reach Hosts that were offline, so it stays as a marker. */
export const removedProjectSchema = z.object({ id: idSchema, removed: z.literal(true), updatedAt: timestamp }).strict();
export const projectRecordSchema = z.union([removedProjectSchema, projectSchema]);
export type ProjectRecord = z.infer<typeof projectRecordSchema>;

// A device can hold the union of multiple Hosts while they sync. The Host limits
// live projects on write. Never expire removal IDs while a device may be offline.
export const projectsStateSchema = z.object({
  version: z.literal(1),
  projects: z.array(projectRecordSchema),
});
export type ProjectsState = z.infer<typeof projectsStateSchema>;
export const projectsChangeSchema = z.object({ projects: z.array(projectRecordSchema).min(1).max(PROJECTS_BATCH_LIMIT) }).strict();

export const emptyProjectsState = (): ProjectsState => ({ version: 1, projects: [] });
export function isProject(record: ProjectRecord): record is Project { return !("removed" in record); }

/** The same bytes for the same content, whatever order the keys arrived in. */
function canonical(record: ProjectRecord): string {
  const items = (list: ProjectItem[]) => list.map(item => [item.host, item.kind, item.id]);
  return JSON.stringify(isProject(record)
    ? [record.name, record.repositories, record.pinned, items(record.items), items(record.excluded)]
    : ["", "removed"]);
}

/** Adding the same repository again uses a fresh ID, so a removal can stay final. */
export function supersedesProject(known: ProjectRecord | undefined, next: ProjectRecord): boolean {
  return supersedesRecord(known, next, canonical);
}

/** Every Host and device keeps the newest version of each project, so all of them end up equal. */
export function mergeProjects(current: readonly ProjectRecord[], incoming: readonly ProjectRecord[]): { projects: ProjectRecord[]; changed: boolean } {
  const { records, changed } = mergeRecords(current, incoming, canonical);
  return { projects: records, changed };
}

export const projectRepositorySchema = z.object({
  name: repositoryNameSchema,
  fork: z.boolean(),
  archived: z.boolean(),
  private: z.boolean(),
  /** 0 when GitHub reports no push. */
  pushedAt: timestamp,
});
export type ProjectRepository = z.infer<typeof projectRepositorySchema>;

export const projectRepositoriesSchema = z.object({
  login: z.string().max(80),
  repositories: z.array(projectRepositorySchema).max(2000),
  /** More repositories exist than the Host reads at once. */
  truncated: z.boolean(),
});
export type ProjectRepositories = z.infer<typeof projectRepositoriesSchema>;

/** Which GitHub repositories the workspaces of this Host's conversations belong to. */
export const projectWorkspacesSchema = z.object({ conversations: z.record(z.string(), z.array(repositoryNameSchema).max(32)) });
export type ProjectWorkspaces = z.infer<typeof projectWorkspacesSchema>;

/** The Host can list the checkouts of a repository and open one in its file manager. */
export const PROJECT_FOLDERS_CAPABILITY = "github-projects.folders.v1";
/** One checkout on this Host, and the conversations that work in it, each with one of its Bots. */
export const projectFolderSchema = z.object({
  /** As the owner reads it: "~/code/demo" under the home directory. */
  path: z.string().min(1).max(4096),
  name: z.string().min(1).max(256),
  conversations: z.array(z.object({ id: idSchema, botId: idSchema })).min(1).max(100),
});
export type ProjectFolder = z.infer<typeof projectFolderSchema>;
/** `canOpen`: this Host's system has a file manager the Host can open. */
export const projectFoldersSchema = z.object({ folders: z.array(projectFolderSchema).max(200), canOpen: z.boolean() });
export type ProjectFolders = z.infer<typeof projectFoldersSchema>;

const workNumber = z.number().int().positive().safe();
const workTitle = z.string().max(1024);
export const projectPullSchema = z.object({
  number: workNumber,
  title: workTitle,
  /** `checking`: GitHub is still working out whether it can be merged. `blocked`: no conflict,
   * but the repository's rules (reviews, checks, an up-to-date branch) do not allow it yet. */
  state: z.enum(["ready", "conflict", "blocked", "draft", "checking"]),
  updatedAt: timestamp,
});
export type ProjectPull = z.infer<typeof projectPullSchema>;
export const projectIssueSchema = z.object({ number: workNumber, title: workTitle, updatedAt: timestamp });
export type ProjectIssue = z.infer<typeof projectIssueSchema>;
/** What is open in one repository. A full list means that there may be more. */
export const projectWorkSchema = z.object({
  pulls: z.array(projectPullSchema).max(PROJECT_WORK_LIMIT),
  issues: z.array(projectIssueSchema).max(PROJECT_WORK_LIMIT),
});
export type ProjectWork = z.infer<typeof projectWorkSchema>;

/** The conversation on this Host that a pull request or Issue belongs to, and since when. */
export const projectLinkSchema = z.object({ number: workNumber, conversation: idSchema, at: timestamp });
export type ProjectLink = z.infer<typeof projectLinkSchema>;
export const projectLinksSchema = z.object({
  pulls: z.array(projectLinkSchema).max(PROJECT_WORK_LIMIT),
  issues: z.array(projectLinkSchema).max(PROJECT_WORK_LIMIT),
});
export type ProjectLinks = z.infer<typeof projectLinksSchema>;
/** `12,15` in an address. */
export const projectNumbersSchema = z.string().max(PROJECT_WORK_LIMIT * 17).regex(/^(?:[1-9]\d{0,15}(?:,[1-9]\d{0,15})*)?$/)
  .transform(text => text ? text.split(",").map(Number) : []).pipe(z.array(workNumber).max(PROJECT_WORK_LIMIT));
