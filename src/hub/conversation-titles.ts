import { randomUUID } from "node:crypto";
import type { Block, Conversation } from "../client-protocol/index.js";
import { runFinalAnswer } from "../client-protocol/run.js";
import { titleUnavailableReasonSchema, type TitleUnavailableReason } from "../client-protocol/conversation-title.js";
import { HubError } from "./errors.js";
import type { HubStore, TransactionGuard } from "./store.js";

type Inputs = { conversationId: string; userId: string; prompt: string; reply: string };
type Pair = { request: string; answer: string; qid: string; aid: string };
type Chat = { owner_id: string; bot: string; title_generation: string | null; title_pending: number; binding_id: string | null };

// Skip conversational openers, not short questions such as "Why TLS?".
function topic(value: string) {
  if (value.startsWith("/")) return false;
  const words = value.toLowerCase().replace(/[\s\p{P}\p{S}]/gu, "");
  return words && !/^(?:(?:hi|hey|hello|thanks|thankyou|yes|no|ok(?:ay)?|sure|goahead|continue|goodmorning|你好[呀啊吗]?|您好|嗨|哈喽|在吗|早上好|早安|晚安|好[的啊呀]?|嗯|是的|行|可以|收到|谢谢[你您]?|继续|こんにちは|はい|ありがとう(?:ございます)?))+$/u.test(words);
}

// Only plain turns and the public Markdown answer of a finished foreground
// run. Never summarize process entries, widget payloads, file paths or buttons.
function excerpt(raw: string, answer: boolean) {
  const blocks = JSON.parse(raw) as Block[];
  if (answer) {
    const final = blocks.flatMap(b => b.type === "card" ? [runFinalAnswer(b)] : []).find(Boolean);
    if (final) return final.slice(0, 3000);
    if (blocks.some(b => b.type !== "text")) return "";
  }
  return blocks.flatMap(b => b.type === "text" ? [b.text] : []).join("\n").trim().slice(0, 3000);
}

const eligible = `SELECT c.owner_id, c.title_generation, c.title_pending, c.binding_id, b.member_id AS bot
 FROM conversations c JOIN conversation_members b ON b.conversation_id=c.id AND b.member_type='bot'
 WHERE c.id=? AND c.type='direct' AND c.archived=0 AND c.hidden=0 AND c.ticket_json IS NULL`;
const pairs = `SELECT a.blocks_json AS answer, q.blocks_json AS request,
 q.id AS qid,a.id AS aid
 FROM messages a JOIN messages q ON q.id=a.reply_to AND q.conversation_id=a.conversation_id
 WHERE a.conversation_id=? AND a.author_id=? AND a.author_type='bot' AND a.status='complete'
 AND q.author_id=? AND q.author_type='user' AND q.status='complete'
 AND q.bot_source_json IS NULL AND q.forwarded_json IS NULL AND q.discussion_json IS NULL
 AND NOT EXISTS(SELECT 1 FROM message_deletions d WHERE d.user_id=q.author_id AND d.message_id IN (q.id,a.id))
 AND COALESCE(q.teamwork_background,0)=0 AND COALESCE(q.teamwork_handoff,0)=0
 AND EXISTS(SELECT 1 FROM deliveries d WHERE d.message_id=q.id AND d.bot_id=a.author_id
   AND d.status='accepted' AND json_extract(d.outcome_json,'$.outcome')='completed')
 AND q.teamwork_context_json IS NULL AND q.history_json IS NULL AND a.history_json IS NULL`;

type TitleJob = { requestId?: string; claimed: boolean; finished: Promise<void> };

/** The owner asked for a title and none was saved. `reason` is a fixed code
 * for the App to explain; apps that predate it read only the error code. */
const noTitle = (reason?: TitleUnavailableReason) =>
  new HubError("conversation_title_unavailable", 409, reason ? { reason } : undefined);

export class ConversationTitles {
  private busy = new Map<string, TitleJob>();
  constructor(private store: HubStore,
    private generate: (botId: string, input: Inputs) => Promise<unknown>,
    private updated: (conversation: Conversation) => Promise<void>) {}

  // Only a successful foreground acknowledgement may start generation. A
  // standalone file caption or an intermediate tool publication cannot win.
  async onCompletedTurn(botId: string, requestId: string) {
    const source = await this.store.db.serial(async () => {
      const chat = await this.store.db.get<{ id: string; title_generation: string }>(
        `SELECT c.id, c.title_generation FROM messages m JOIN conversations c ON c.id=m.conversation_id
         JOIN deliveries d ON d.message_id=m.id WHERE m.id=? AND d.bot_id=? AND d.status='accepted'
         AND json_extract(d.outcome_json,'$.outcome')='completed' AND c.title_generation IS NOT NULL`, [requestId, botId]);
      return chat && (chat.title_generation === "pending" || this.busy.has(chat.id)) ? chat.id : undefined;
    });
    if (source) await this.summarize(source, { requestId, botId });
  }

  async summarize(id: string, action: { userId: string; validate: TransactionGuard } | { requestId: string; botId: string }) {
    const manual = "userId" in action;
    for (let active = this.busy.get(id); active; active = this.busy.get(id)) {
      if (manual) throw new HubError("conversation_title_busy", 409);
      await active.finished;
      // The same turn can notify through both publication and acknowledgement.
      // Rescan only if its earlier notification found nothing to claim.
      if (active.claimed && active.requestId === action.requestId) return;
    }
    let finish!: () => void;
    const finished = new Promise<void>(resolve => { finish = resolve; });
    const job: TitleJob = { requestId: manual ? undefined : action.requestId, claimed: false, finished };
    this.busy.set(id, job);
    const db = this.store.db;
    try {
      const claim = await db.transaction(async () => {
        if (manual) {
          await action.validate();
          await this.store.requireMember(action.userId, id);
        }
        const chat = await db.get<Chat>(eligible, [id]);
        if (!chat || (!manual && (chat.bot !== action.botId || chat.title_generation !== "pending" || chat.title_pending))) return;
        if (manual && action.userId !== chat.owner_id) throw new HubError("conversation_owner_required", 403);
        const entries = await db.all<Pair>(pairs + (manual ? "" : " AND q.id=?") + " ORDER BY a.created_at DESC,a.rowid DESC LIMIT 8",
          [id, chat.bot, chat.owner_id, ...(manual ? [] : [action.requestId])]);
        const turns = entries.flatMap(e => {
          const prompt = excerpt(e.request, false), reply = excerpt(e.answer, true);
          return prompt && topic(prompt) && reply ? [{ prompt, reply, e }] : [];
        }).reverse();
        if (!turns.length) return;
        const token = randomUUID();
        // Commit the claim BEFORE calling out. A failed call or a restart must
        // never schedule another automatic attempt. Explicit renames clear it.
        await db.run("UPDATE conversations SET title_generation=? WHERE id=?", [token, id]);
        const input = { conversationId: id, userId: chat.owner_id,
          prompt: turns.map(t => t.prompt).join("\n").slice(-3000),
          reply: turns.map(t => t.reply).join("\n").slice(-3000) };
        return { chat, token, input, turns };
      });
      if (!claim) {
        if (manual) throw noTitle("no_content");
        return;
      }
      job.claimed = true;
      const { chat, token, input, turns } = claim;
      const result = await this.generate(chat.bot, input).catch((error: unknown) =>
        ({ title: null, reason: error instanceof HubError && error.code === "bot_offline" ? "bot_offline" : "failed" }));
      if (result && typeof result === "object" && "deferred" in result && result.deferred === true) {
        // The worker declined before model invocation: a turn is starting or
        // another chat's title is being written. Asked for by hand, that is
        // "busy, try again", not a missing ability.
        // Nothing ran. Restore this claim's previous state without undoing a
        // concurrent rename or making a manually named chat eligible for auto titles.
        await db.transaction(() => db.run("UPDATE conversations SET title_generation=? WHERE id=? AND title_generation=?", [chat.title_generation, id, token]));
        if (manual) throw new HubError("conversation_title_busy", 409);
        return;
      }
      const title = result && typeof result === "object" && "title" in result && typeof result.title === "string"
        ? result.title.trim() : "";
      if (!title || title.length > 128 || /[\p{Cc}\u2028\u2029\u202a-\u202e\u2066-\u2069]/u.test(title)) {
        const reason = titleUnavailableReasonSchema.safeParse(result && typeof result === "object" && "reason" in result ? result.reason : undefined);
        // A title the worker sent but this Host refuses is "no usable title".
        throw noTitle(title ? "no_title" : reason.success ? reason.data : undefined);
      }
      await db.transaction(async () => {
        if (manual) await action.validate();
        const now = await db.get<Chat>(eligible, [id]);
        if (!now || now.title_generation !== token || now.owner_id !== chat.owner_id ||
          now.bot !== chat.bot || now.binding_id !== chat.binding_id) throw new HubError("conversation_title_stale", 409);
        // A scoped journal refresh can increment version without changing
        // the public answer. Compare content and recheck owner visibility.
        for (const { e, prompt, reply } of turns) {
          const latest = await db.get<Pair>(pairs + " AND q.id=? AND a.id=?", [id, chat.bot, chat.owner_id, e.qid, e.aid]);
          if (!latest || excerpt(latest.request, false) !== prompt || excerpt(latest.answer, true) !== reply)
            throw new HubError("conversation_title_stale", 409);
        }
        await db.run("UPDATE conversations SET title=?,title_pending=0,title_generation=NULL WHERE id=?", [title, id]);
      });
      const conversation = await this.store.conversation(chat.owner_id, id);
      await this.updated(conversation);
      return conversation;
    } finally { this.busy.delete(id); finish(); }
  }
}
