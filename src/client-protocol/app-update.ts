import { z } from "zod";

/** Updating every computer from one of them. A Host never downloads anything
 * here: it only passes "please update" to the App on its own computer, which
 * then fetches the official release itself and checks its signature. No version,
 * address or file is ever taken from the device that asked. */
export const APP_UPDATE_CAPABILITY = "app-update.v1";
export const APP_UPDATE_PATH = "/api/app-update";
/** Sent to owner devices with the view below (without `notes`) when it changed. */
export const APP_UPDATE_FRAME = "app-update.updated";

/** What the App on that computer is doing. `waiting`: downloaded, and tasks are
 * still running there. `manual`: this App cannot replace itself (Linux, or a
 * package manager owns it). */
export const appUpdatePhaseSchema = z.enum(["checking", "current", "available", "downloading", "waiting", "installing", "failed", "manual"]);
export type AppUpdatePhase = z.infer<typeof appUpdatePhaseSchema>;
const versionSchema = z.string().min(1).max(64).regex(/^[0-9A-Za-z.+-]+$/), codeSchema = z.string().min(1).max(64).regex(/^[a-z0-9_]+$/);
const requestIdSchema = z.string().min(1).max(64).regex(/^[A-Za-z0-9_-]+$/);

export const appUpdateReportSchema = z.object({
  version: versionSchema, phase: appUpdatePhaseSchema, nextVersion: versionSchema.optional(),
  percent: z.number().int().min(0).max(100).optional(), error: codeSchema.optional(), notes: z.string().max(16 * 1024).optional(),
}).strict();
export type AppUpdateReport = z.infer<typeof appUpdateReportSchema>;

export const appUpdateCommandSchema = z.discriminatedUnion("action", [
  z.object({ action: z.literal("start") }).strict(),
  z.object({ action: z.literal("cancel"), requestId: requestIdSchema.optional() }).strict(),
  /** Only from the App on this computer. `finished` names the request it is done with. */
  z.object({ action: z.literal("report"), report: appUpdateReportSchema, finished: requestIdSchema.optional() }).strict(),
]);
export type AppUpdateCommand = z.infer<typeof appUpdateCommandSchema>;

/** `app`: a TaroBird App updates this computer. `cli` and `docker` are updated by hand. */
export const appUpdateKindSchema = z.enum(["app", "cli", "docker"]);
export type AppUpdateKind = z.infer<typeof appUpdateKindSchema>;
/** Read leniently: a newer Host may know more fields and phases than this App. */
export const appUpdateViewSchema = z.object({
  v: z.literal(1), version: versionSchema, kind: appUpdateKindSchema.catch("cli"),
  /** Grows with every state this Host process sends, so an older one can be told apart. */
  seq: z.number().int().min(0),
  /** The App on this computer is connected now; `opening` while the Host starts it. */
  appOpen: z.boolean(), opening: z.boolean().default(false),
  /** Conversations with a task running on this computer. */
  running: z.number().int().min(0),
  request: z.object({ id: requestIdSchema }).nullable().default(null),
  app: appUpdateReportSchema.strip().nullable().catch(null),
});
export type AppUpdateView = z.infer<typeof appUpdateViewSchema>;
