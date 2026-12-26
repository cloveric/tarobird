// What the desktop island shows and what its buttons do. Everything comes from
// this document's own Host connections and cache; the desktop main process only
// draws it and hands back presses.
import { avatarKey } from "../../src/client-protocol/avatars.js";
import { blocksText, type CardElement, type Conversation, type Message } from "../../src/client-protocol/index.js";
import { anyRun, isRunActive, runFinalAnswer } from "../../src/client-protocol/run.js";
import { agentSignal } from "./agent-state.js";
import { loadAvatarFace, type FaceEye } from "./avatar-face.js";
import { defaultBotAvatar } from "./bot-avatar-catalog.js";
import { botAvatarImage } from "./bot-avatar-images.js";
import type { HubConnection } from "./connection.js";
import { conversationBlocksPreview, conversationPreview } from "./conversation-preview.js";
import { liveUnreadConversations } from "./conversation-unread.js";
import type { ConnectedHost } from "./host-connections.js";
import { getLocale, localeBcp47, t } from "./i18n.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import { nativeQuestionData } from "./question-draft.js";
import { readAllStoredQuotas, subscribeQuotaStore } from "./quota-store.js";
import { runEntryTitle, runPhaseLabel } from "./run-presentation.js";
import type { ConversationActivity } from "./storage.js";
import { quotaView, type QuotaView } from "./usage-readings.js";
import { liveDirectory, type TrayDirectory } from "./windows-tray-activity.js";

export type IslandState = "approval" | "question" | "failed" | "done" | "working";
export type IslandRow = {
  hostId: string; registrationId: string; conversationId: string; title: string; botName: string; hostName: string;
  state: IslandState; since: number; avatar: string; text: string; detail?: string; requestId?: string; allow?: boolean; deny?: boolean; reply?: boolean;
};
export type IslandQuota = { name: string; label: string; left: number; resetsAt: number; emptyAt: number | null; note: string };
export type IslandPicture = { src: string; foot: number; round: boolean; eyes?: [FaceEye, FaceEye]; ink?: string };
export type IslandAction = { id: string; act: "allow" | "deny" | "reply" | "read"; hostId: string; registrationId: string; conversationId: string; requestId?: string; text?: string };
export type IslandInput = { entries: readonly ConnectedHost[]; directories: Readonly<Record<string, TrayDirectory>>; localHostKey: string; ready: boolean; motion: boolean };

const MAX_ROWS = 24, MAX_PICTURES = 48, TEXT = 600, DETAIL = 4000;
/** A finished reply nobody opened stays this long; the sidebar keeps it unread. */
export const ISLAND_FINISHED_MS = 30 * 60_000;
const RANK: Record<IslandState, number> = { approval: 0, question: 0, failed: 1, done: 2, working: 3 };
const HOUR = 3_600_000;

/** One line without control or direction marks. */
function plain(raw: string | undefined, limit: number): string {
  return cut((raw ?? "").replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, " ").replace(/\s+/g, " ").trim(), limit);
}
/** `limit` counts UTF-16 units, as the desktop process does; characters stay whole. */
function cut(text: string, limit: number): string {
  if (text.length <= limit) return text;
  let out = "";
  for (const char of text) { if (out.length + char.length > limit - 1) break; out += char; }
  return `${out}…`;
}

// ---- requests -------------------------------------------------------------
export type IslandApproval = { requestId: string; allow?: string; deny?: string; text: string; detail?: string; complete: boolean };
const INVISIBLE = /[^\P{C}\n\t]|[\u2028\u2029]/gu;
const visible = (text: string) => text.replace(INVISIBLE, char => `\\u{${char.codePointAt(0)!.toString(16)}}`);
const record = (value: unknown): Record<string, unknown> | undefined => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
const REASONS = ["description", "justification", "reason"], COMMANDS = ["command", "cmd"];

function cardElements(message: Message): CardElement[] {
  const all: CardElement[] = [], visit = (elements: readonly CardElement[]) => { for (const element of elements) { if (element.disabled) continue; all.push(element); visit(element.children ?? []); } };
  for (const block of message.blocks) if (block.type === "card") visit(block.elements);
  return all;
}
/** The open approval in a message. `complete` is true only when every field of
 * the request is in `text` and `detail`, readable and unshortened: nothing may
 * be allowed from a summary. */
export function islandApproval(message: Message): IslandApproval | undefined {
  const elements = cardElements(message), actions: Record<string, string> = {};
  let requestId: string | undefined, single = true;
  for (const element of elements) {
    const value = record(element.value);
    if (element.type !== "button" || !element.actionId || element.url || value?.cctb_lark !== "approval" || typeof value.requestId !== "string" || typeof value.decision !== "string") continue;
    if (requestId !== undefined && requestId !== value.requestId) single = false;
    requestId ??= value.requestId; actions[value.decision] ??= element.actionId;
  }
  if (!requestId || requestId.length > 256) return;
  // renderCoreApprovalCard: "**heading**（来自 …）\ntool\n\n```json\n{…}\n```". Anything else is only opened.
  const source = elements.find(element => element.type === "markdown")?.text ?? "";
  const match = /^\*\*[^\n]+\n([^\n]+)(?:\n\n(`{3,})json\n([\s\S]*)\n\2)?$/.exec(source.trimEnd());
  const tool = match?.[1]?.trim() ?? "";
  let fields: Record<string, unknown> | undefined;
  try { fields = match?.[3] === undefined ? {} : record(JSON.parse(match[3])); } catch { /* Shortened by the Host. */ }
  if (!tool || !fields) return { requestId, ...(actions.deny ? { deny: actions.deny } : {}), text: plain(tool ? t("请求使用 {0}", tool) : conversationBlocksPreview(message.blocks), TEXT), complete: false };
  const written = (value: unknown) => typeof value === "string" ? value : JSON.stringify(value, null, 2);
  const command = COMMANDS.find(name => typeof fields[name] === "string" && fields[name]);
  const reason = REASONS.find(name => typeof fields[name] === "string" && fields[name]);
  const lines = [...(command ? [written(fields[command])] : []), ...Object.entries(fields).filter(([name]) => name !== command && name !== reason).map(([name, value]) => `${name}: ${written(value)}`)];
  const why = reason ? written(fields[reason]).trim() : "";
  const text = why ? command ? why : `${tool} · ${why}` : t("请求使用 {0}", tool), detail = lines.join("\n");
  const hidden = [tool, text, detail].some(part => part.search(INVISIBLE) >= 0);
  const complete = single && !hidden && !!detail && text.length <= TEXT && detail.length <= DETAIL;
  return { requestId, ...(actions.allow_once ? { allow: actions.allow_once } : {}), ...(actions.deny ? { deny: actions.deny } : {}),
    text: cut(visible(text), TEXT), ...(detail ? { detail: cut(visible(detail), DETAIL) } : {}), complete };
}
function islandQuestion(message: Message): { requestId?: string; text: string } {
  for (const element of cardElements(message)) {
    const data = element.type === "form" ? nativeQuestionData(element) : undefined;
    if (data) return { ...(data.requestId.length <= 256 && data.requestId ? { requestId: data.requestId } : {}), text: data.questions[0]!.question };
  }
  return { text: conversationBlocksPreview(message.blocks) };
}
function answerText(message: Message): string {
  const parts = message.blocks.map(block => block.type === "card" ? runFinalAnswer(block) ?? "" : block.type === "text" ? blocksText([block]) : "").filter(Boolean);
  return conversationPreview(parts.join("\n") || conversationBlocksPreview(message.blocks));
}
function workingStep(message: Message | undefined): { text: string; startedAt?: number } {
  for (const block of message?.blocks ?? []) {
    const run = block.type === "card" ? anyRun(block) : undefined;
    if (run && isRunActive(run.phase)) return { text: run.phase === "working" && run.current ? runEntryTitle(run.current) : runPhaseLabel(run.phase), startedAt: run.startedAt };
  }
  return { text: "" };
}

// ---- rows -----------------------------------------------------------------
type Candidate = { entry: ConnectedHost; connection: HubConnection; directory: TrayDirectory; chat: Conversation; activity: ConversationActivity; state: IslandState; messageId: string; at: number };
const candidateKey = (hostId: string, conversationId: string) => `${hostId}:${conversationId}`;

const newestWork = (activity: ConversationActivity) => Object.entries(activity.workingReplies ?? {}).sort(([, a], [, b]) => b - a)[0]?.[0];
/** Live conversations with something to show. `seen` keeps the message this document
 * watched at work in each, so an old unread backlog never fills the screen edge. */
export function islandCandidates(input: Pick<IslandInput, "entries" | "directories" | "localHostKey">, seen: Map<string, string>, now: number): Candidate[] {
  const found: Candidate[] = [];
  for (const entry of input.entries) {
    const { host, connection } = entry, directory = liveDirectory(entry, input.directories[host.id], input.localHostKey);
    if (!directory || !connection) continue;
    const offset = connection.state.serverTimeOffset ?? 0, muted = new Set(connection.state.notifications?.mutedConversations);
    for (const chat of liveUnreadConversations(directory.conversations, directory.activity)) {
      const activity = directory.activity[chat.id], key = candidateKey(host.id, chat.id);
      if (!activity || !connection.hasLiveConversation(chat.id)) continue;
      const signal = agentSignal([activity]), base = { entry, connection, directory, chat, activity };
      if (signal.state === "ask") {
        const [messageId, request] = Object.entries(activity.attention ?? {}).sort(([a, x], [b, y]) => x.at - y.at || a.localeCompare(b))[0]!;
        seen.set(key, newestWork(activity) ?? seen.get(key) ?? ""); found.push({ ...base, state: request.kind, messageId, at: request.at - offset });
      } else if (signal.state === "working") {
        const messageId = newestWork(activity) ?? Object.values(activity.replies ?? {}).find(reply => reply.status === "streaming")?.id;
        seen.set(key, messageId ?? ""); if (messageId) found.push({ ...base, state: "working", messageId, at: signal.at - offset });
      } else if (signal.state === "done" || signal.state === "failed") {
        const work = seen.get(key); if (work === undefined || muted.has(chat.id)) continue;
        const replies = Object.values(activity.replies ?? {}), reply = replies.find(item => activity.unread[item.id] !== undefined && item.at === signal.at);
        // An answered approval card is newer than the turn that asked for it; the result is in the turn.
        const turn = activity.unread[work] !== undefined && !replies.some(item => item.id === work);
        const messageId = turn ? work : reply?.id, at = (turn ? Math.max(signal.at, activity.at) : signal.at) - offset;
        if (messageId && now - at < ISLAND_FINISHED_MS) found.push({ ...base, state: signal.state, messageId, at });
      } else seen.delete(key);
    }
  }
  return found.sort((a, b) => RANK[a.state] - RANK[b.state] || (a.state === "done" || a.state === "failed" ? b.at - a.at : a.at - b.at) || a.chat.id.localeCompare(b.chat.id));
}

type Portrait = { key: string; load: () => Promise<{ url: string; release?: () => void }> };
/** The same picture the sidebar uses for a direct chat; in a group, the Bot at work. */
function portraitFor({ entry, connection, chat }: Candidate, message: Message | undefined): Portrait {
  const { avatars, bots } = connection.state, remote = message?.botSource;
  const custom = (kind: "group" | "bot", id: string) => avatars.find(avatar => avatar.kind === kind && avatar.id === id && avatar.hasImage);
  const botId = chat.type === "direct" ? chat.botIds[0] : remote ? undefined : message?.authorType === "bot" ? message.authorId : chat.botIds[0];
  const picture = chat.type === "direct" && custom("group", chat.id) || botId && custom("bot", botId);
  if (picture) return { key: `${entry.host.id}:${avatarKey(picture)}:${picture.revision}`, load: async () => { const url = URL.createObjectURL(await connection.avatarBlob(picture)); return { url, release: () => URL.revokeObjectURL(url) }; } };
  const member = remote && chat.remoteAvatarMembers?.find(item => item.profile?.hostId === remote.hostId && item.profile.botId === remote.botId);
  const preset = member ? defaultBotAvatar(member.memberKey, member.preset) : defaultBotAvatar(botId ?? remote?.botId ?? chat.id, bots.find(bot => bot.id === botId)?.defaultAvatar);
  return { key: `preset:${preset.id}`, load: async () => ({ url: botAvatarImage(preset).url }) };
}

export type IslandTarget = { messageId: string; requestId?: string; mention?: string };
export function islandRow(candidate: Candidate, message: Message | undefined, onlyHost = false): { row: IslandRow; target: IslandTarget; portrait: Portrait } | undefined {
  const { entry, connection, directory, chat, messageId, at } = candidate, { host } = entry, finished = candidate.state === "done" || candidate.state === "failed";
  const state = finished && message ? message.status === "error" ? "failed" : "done" : candidate.state;
  const approval = state === "approval" && message ? islandApproval(message) : undefined, question = state === "question" && message ? islandQuestion(message) : undefined;
  const step = state === "working" ? workingStep(message) : undefined;
  const bots = new Map([...directory.bots, ...(connection.state.dispatchWorkers ?? [])].map(bot => [bot.id, bot.name]));
  const author = message?.authorType === "bot" && !message.botSource ? message.authorId : undefined;
  const botName = message?.botSource?.botName || bots.get(author ?? "") || bots.get(chat.botIds[0] ?? "") || "";
  // A reply goes to the Bot that finished. Another Host's group member has no address here.
  const recipient = chat.type === "direct" ? chat.botIds[0] : author;
  const portrait = portraitFor(candidate, message), requestId = approval?.requestId ?? question?.requestId ?? messageId;
  const row: IslandRow = {
    hostId: host.id, registrationId: host.registrationId, conversationId: chat.id,
    title: plain(chat.title, 160) || plain(botName, 160), botName: plain(botName, 120), hostName: onlyHost ? "" : plain(host.name, 120), state,
    // Whole seconds: a reconnect measures the Host clock again and must not make an old reply look new.
    since: Math.round((step?.startedAt !== undefined ? step.startedAt - (connection.state.serverTimeOffset ?? 0) : at) / 1000) * 1000,
    avatar: portrait.key, text: "",
    ...(state === "working" ? {} : { requestId }),
  };
  if (approval) Object.assign(row, { text: approval.text, ...(approval.detail ? { detail: approval.detail } : {}), allow: !!approval.allow && approval.complete, deny: !!approval.deny });
  else if (question) row.text = plain(conversationPreview(question.text), TEXT);
  else if (step) row.text = plain(step.text, 160);
  else if (finished && message) { row.text = plain(answerText(message), 300); row.reply = !!recipient && directory.bots.some(bot => bot.id === recipient); }
  return { row, portrait, target: { messageId, ...(state === "working" ? {} : { requestId }), ...(chat.type === "group" && author ? { mention: author } : {}) } };
}

// ---- quotas ---------------------------------------------------------------
function moment(at: number, now: number): string {
  const day = (value: number) => new Date(value).toDateString(), far = at - now > 6 * 24 * HOUR;
  return new Intl.DateTimeFormat(localeBcp47(getLocale()), { ...(day(at) === day(now) ? {} : far ? { month: "numeric", day: "numeric" } : { weekday: "short" }), hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(at);
}
/** How long each plan lasts if the pace since its last reset continues. Reads
 * what the App already knows; it never asks an engine for a new reading. */
export function islandQuotas(readings: readonly { engine: string; name: string; view: QuotaView }[], now: number): IslandQuota[] {
  const found: (IslandQuota & { engine: string; period: number; observedAt: number })[] = [];
  for (const { engine, name, view } of readings) {
    const observedAt = Date.parse(view.observedAt);
    const windows = view.windows.flatMap(window => {
      const period = (window.periodSeconds ?? 0) * 1000, resetsAt = window.resetsAt ? Date.parse(window.resetsAt) : NaN;
      // An old reading says little about now.
      if (!period || !(resetsAt > now) || view.ageMs > Math.min(period / 10, 6 * HOUR)) return [];
      const used = 100 - window.left, spent = period - (resetsAt - observedAt);
      const emptyAt = window.left <= 0 ? now : used >= 5 && spent >= period / 10 ? observedAt + window.left / used * spent : null;
      return [{ window, period, resetsAt, emptyAt: emptyAt === null ? null : Math.max(now, emptyAt) }];
    });
    // The window that runs out first, otherwise the longest one.
    const tight = windows.filter(item => item.emptyAt !== null && item.emptyAt < item.resetsAt).sort((a, b) => a.emptyAt! - b.emptyAt!)[0];
    const chosen = tight ?? windows.sort((a, b) => b.period - a.period)[0];
    if (!chosen) continue;
    const { period, resetsAt, emptyAt, window } = chosen, days = period / (24 * HOUR), hours = period / HOUR;
    const note = window.left <= 0 ? t("已用完，{0} 重置", moment(resetsAt, now)) : tight ? t("约 {0} 用完", moment(emptyAt!, now)) : emptyAt === null ? t("{0} 重置", moment(resetsAt, now)) : t("够用到 {0}", moment(resetsAt, now));
    found.push({ engine, period, observedAt, name, label: days >= 1 ? t("{0} 天", Math.round(days)) : t("{0} 小时", Math.round(hours)), left: window.left, resetsAt, emptyAt, note });
  }
  // Bots on one account report the same reset moment; keep the newest reading.
  const accounts: typeof found = [];
  for (const item of found.sort((a, b) => b.observedAt - a.observedAt)) if (!accounts.some(other => other.engine === item.engine && other.period === item.period && Math.abs(other.resetsAt - item.resetsAt) < 120_000)) accounts.push(item);
  const low = (item: IslandQuota) => item.emptyAt !== null && item.emptyAt < item.resetsAt;
  return accounts.sort((a, b) => Number(low(b)) - Number(low(a)) || (low(a) && low(b) ? a.emptyAt! - b.emptyAt! : a.left - b.left)).slice(0, 3)
    .map(({ name, label, left, resetsAt, emptyAt, note }) => ({ name, label, left, resetsAt, emptyAt, note }));
}
function quotaReadings(entries: readonly ConnectedHost[], now: number) {
  return entries.flatMap(({ connection }) => connection && !connection.isClosed && connection.state.status === "online" ? [...readAllStoredQuotas(connection, now)].flatMap(([botId, stored]) => {
    const bot = connection.state.bots.find(item => item.id === botId), view = bot && quotaView(stored.scope, bot.model, now, { fromCache: stored.fromCache });
    return view?.windows.length ? [{ engine: stored.scope.engine as string, name: NEW_BOT_ENGINE_LABELS[stored.scope.engine], view }] : [];
  }) : []);
}

export const islandLabels = (): Record<string, string> => ({
  approval: t("等你批准"), question: t("等你回答"), failed: t("出错了"), done: t("做完了"), working: t("工作中"),
  allow: t("允许一次"), allowed: t("已允许"), deny: t("拒绝"), open: t("打开对话"), answer: t("去回答"), read: t("标为已读"),
  replyPlaceholder: t("回一句…"), reply: t("回复"), send: t("发送"), all: t("查看全部"), expand: t("展开小岛"), hello: t("小岛已打开"),
  justNow: t("刚开始"), minutes: t("{0} 分钟"), hours: t("{0} 小时 {1} 分"), more: t("还有 {0} 个对话，在 TaroBird 里查看"), left: t("剩 {0}%"),
  readFirst: t("内容较长，请打开对话看完再决定。"), actionFailed: t("没有成功，请打开对话处理。"),
});

// ---- pictures -------------------------------------------------------------
const EDGE = 192, FEET_ALPHA = 60;
/** A small copy for the island page, with the eyes and feet it animates. */
export async function islandPicture(url: string): Promise<IslandPicture> {
  const face = await loadAvatarFace(url), image = new Image(); image.src = face?.plain ?? url; await image.decode();
  const canvas = document.createElement("canvas"); canvas.width = canvas.height = EDGE;
  const context = canvas.getContext("2d", { willReadFrequently: true }); if (!context) throw new Error("canvas_unavailable");
  const scale = Math.max(EDGE / image.naturalWidth, EDGE / image.naturalHeight), w = image.naturalWidth * scale, h = image.naturalHeight * scale;
  context.drawImage(image, (EDGE - w) / 2, (EDGE - h) / 2, w, h);
  const { data } = context.getImageData(0, 0, EDGE, EDGE), alpha = (x: number, y: number) => data[(y * EDGE + x) * 4 + 3]!;
  const last = EDGE - 1, round = [alpha(0, 0), alpha(last, 0), alpha(0, last), alpha(last, last)].every(value => value > 200);
  let foot = EDGE;
  for (let y = last; y >= 0 && foot === EDGE; y--) { let solid = 0; for (let x = 0; x < EDGE; x++) if (alpha(x, y) > FEET_ALPHA) solid++; if (solid >= 4) foot = y + 1; }
  return { src: canvas.toDataURL("image/webp", .92), foot: foot / EDGE, round, ...(face ? { eyes: face.eyes, ink: face.ink } : {}) };
}

// ---- feed -----------------------------------------------------------------
type Invoke = (args: Record<string, unknown>) => Promise<unknown>;
const wait = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms); });

/** Publishes this document's rows while the island is on. One publish at a time,
 * a fixed pause between two, and nothing when nothing changed. */
export class DesktopIslandFeed {
  private input?: IslandInput;
  private readonly seen = new Map<string, string>();
  private readonly pictures = new Map<string, number>();
  private readonly targets = new Map<string, IslandTarget>();
  private readonly quotaStops = new Map<HubConnection, () => void>();
  private busy = false; private again = false; private closed = false; private last = ""; private at = 0;
  private timer?: ReturnType<typeof setTimeout>; private minute?: ReturnType<typeof setInterval>;
  constructor(private readonly invoke: Invoke, private readonly picture: (url: string) => Promise<IslandPicture> = islandPicture, private readonly pause = 700) {}

  update(input: IslandInput): void {
    if (this.closed) return;
    this.input = input;
    // Mark work as seen at once: a short turn can finish before the next publish.
    if (input.ready) islandCandidates(input, this.seen, Date.now());
    const connections = new Set(input.entries.flatMap(entry => entry.connection ? [entry.connection] : []));
    for (const [connection, stop] of this.quotaStops) if (!connections.has(connection)) { stop(); this.quotaStops.delete(connection); }
    for (const connection of connections) if (!this.quotaStops.has(connection)) this.quotaStops.set(connection, subscribeQuotaStore(connection, () => this.request()));
    this.request();
  }
  close(): void {
    this.closed = true; clearTimeout(this.timer); clearInterval(this.minute); this.minute = undefined;
    for (const stop of this.quotaStops.values()) stop(); this.quotaStops.clear();
  }
  private request(): void {
    if (this.closed) return;
    if (this.busy) { this.again = true; return; }
    if (this.timer !== undefined) return;
    this.timer = setTimeout(() => { this.timer = undefined; void this.run(); }, Math.max(0, this.at + this.pause - Date.now()));
  }
  private async run(): Promise<void> {
    this.busy = true; this.again = false; this.at = Date.now();
    try { await this.publish(); } catch { this.last = ""; }
    finally { this.busy = false; if (this.again) this.request(); }
  }
  private async publish(): Promise<void> {
    const input = this.input; if (!input) return;
    const now = Date.now(), candidates = input.ready ? islandCandidates(input, this.seen, now) : [], shown = candidates.slice(0, MAX_ROWS), onlyHost = input.entries.length < 2;
    const built = (await Promise.all(shown.map(async candidate => islandRow(candidate, await candidate.connection.cache.workbenchSourceMessage(candidate.messageId).catch(() => undefined), onlyHost)))).filter(item => !!item);
    if (this.closed) return;
    this.targets.clear(); for (const { row, target } of built) this.targets.set(candidateKey(row.hostId, row.conversationId), target);
    // Reset times and finished rows also change without an event from a Host.
    if (built.length && this.minute === undefined) this.minute = setInterval(() => this.request(), 60_000);
    if (!built.length) { clearInterval(this.minute); this.minute = undefined; }
    const update = { action: "update", rows: built.map(item => item.row), more: built.length ? candidates.length - shown.length : 0, quotas: built.length ? islandQuotas(quotaReadings(input.entries, now), now) : [], labels: islandLabels(), motion: input.motion, lang: localeBcp47(getLocale()) };
    // Faces first, but a slow picture never holds a request back.
    await Promise.race([Promise.all(built.map(item => this.sendPicture(item.portrait))), wait(400)]);
    const key = JSON.stringify(update); if (this.closed || key === this.last) return;
    this.last = key; await this.invoke(update);
  }
  private async sendPicture({ key, load }: Portrait): Promise<void> {
    if ((this.pictures.get(key) ?? 0) > Date.now()) return;
    if (this.pictures.size >= MAX_PICTURES) this.pictures.clear();
    this.pictures.set(key, Infinity);
    let release: (() => void) | undefined;
    try { const source = await load(); release = source.release; const picture = await this.picture(source.url); if (!this.closed) await this.invoke({ action: "avatar", key, ...picture }); }
    catch { this.pictures.set(key, Date.now() + 60_000); }
    finally { release?.(); }
  }

  /** A press on the island. True once the Host connection has taken it. */
  async act(action: IslandAction): Promise<boolean> {
    const input = this.input, entry = input?.entries.find(item => item.host.id === action.hostId && item.host.registrationId === action.registrationId), connection = entry?.connection;
    const directory = input?.ready && entry ? liveDirectory(entry, input.directories[action.hostId], input.localHostKey) : undefined;
    const target = this.targets.get(candidateKey(action.hostId, action.conversationId));
    if (!connection || !directory || !target || !connection.hasLiveConversation(action.conversationId)) return false;
    const { conversationId } = action, message = await connection.cache.workbenchSourceMessage(target.messageId);
    if (message?.conversationId !== conversationId || !connection.hasLiveConversation(conversationId)) return false;
    if (action.act === "allow" || action.act === "deny") {
      const approval = islandApproval(message), actionId = action.act === "allow" ? approval?.complete ? approval.allow : undefined : approval?.deny;
      if (!actionId || approval!.requestId !== action.requestId || approval!.requestId !== target.requestId) return false;
      await connection.send({ v: 1, type: "interaction.submit", conversationId, messageId: message.id, actionId, values: {}, clientActionId: `action_${crypto.randomUUID()}` });
      return true;
    }
    if (action.act === "reply") {
      const text = action.text?.trim(); if (!text) return false;
      await connection.send({ v: 1, type: "message.send", conversationId, clientMsgId: `client_${crypto.randomUUID()}`, text, attachments: [], ...(target.mention ? { mentions: [target.mention] } : {}) });
    }
    const unread = Object.values(directory.activity[conversationId]?.unread ?? {});
    // The reply is already on its way; a failed read mark must not invite a second one.
    if (unread.length) await connection.send({ v: 1, type: "read.mark", conversationId, seq: Math.max(...unread) }).catch(error => { if (action.act === "read") throw error; });
    return true;
  }
}
