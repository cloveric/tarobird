// What the original card actions do in the scenarios of card-actions-cases.ts,
// for crates/core/src/card_actions/tests/replay.rs.
// Run: npx tsx bot-worker/vectors/card-actions.ts
//
// A scenario is a list of steps (ask, tap, abort, …). After every step the
// record holds what the step returned, every call of the channel and of the
// bridge, the new timeline entries, the settled decisions and how many requests
// still wait. Ids and times are replaced by names.
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { EngineSteeringRejectedError, EngineTurnCancelledError, withFailedTurnUsage } from "../../src/codex/adapter.js";
import { CoreGoalRunController } from "../../src/core/bus.js";
import { abortCoreConversation, handleCoreApprovalTextCommand, handleCoreCardAction, isCoreApprovalTextCommand, renderCoreConversationStop, requestCoreApproval, stopCoreConversation, stopCoreRunForMessage } from "../../src/core/card-actions.js";
import { sendManagedCard } from "../../src/core/managed-card.js";
import { stableCoreNumericId } from "../../src/core/message-normalizer.js";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";
import { registerTeamworkAutonomousTurn } from "../../src/core/teamwork-question.js";
import { withChannelProfile } from "../../src/gateway/platform-profile.js";
import { bridgeConversationLockId, sessionLockNamespace, withBridgeTurnLock } from "../../src/runtime/turn-lock.js";
import { FileWorkflowStore } from "../../src/state/file-workflow-store.js";
import { SessionStore } from "../../src/state/session-store.js";
import { UsageStore } from "../../src/state/usage-store.js";
import { randomForms, scenarios, textCommands, type Scenario, type Step } from "./card-actions-cases.js";

const root = realpathSync(mkdtempSync(path.join(tmpdir(), "tb-card-actions-")));

async function play(scenario: Scenario, index: number): Promise<unknown[]> {
  const stateDir = path.join(root, `s${index}`);
  mkdirSync(path.join(stateDir, "workspace"), { recursive: true });
  if (scenario.config) writeFileSync(path.join(stateDir, "config.json"), JSON.stringify(scenario.config).replaceAll("$ROOT", stateDir));
  if (scenario.sessions) for (const session of scenario.sessions) await new SessionStore(path.join(stateDir, "session.json")).upsert({ ...session, updatedAt: "2026-12-25T00:00:00.000Z" } as never);
  if (scenario.spent) await new UsageStore(stateDir).record({ inputTokens: 1, outputTokens: 1, costUsd: scenario.spent });

  for (const workflow of scenario.workflows ?? []) {
    const extractedPath = path.join(stateDir, "workspace", `archive-${workflow.uploadId}`);
    mkdirSync(extractedPath, { recursive: true });
    writeFileSync(path.join(extractedPath, "summary.txt"), "Fixture\n");
    await new FileWorkflowStore(stateDir).append({
      chatId: stableCoreNumericId("lark:oc_chat"), userId: 5, kind: "archive", status: "awaiting_continue", sourceFiles: [], derivedFiles: [], summary: "Two files",
      extractedPath, createdAt: "2026-12-25T00:00:00.000Z", updatedAt: "2026-12-25T00:00:00.000Z", ...workflow,
    } as never);
  }

  const runtime = createCoreServiceRuntime();
  let calls: unknown[] = [], serial = 0, sends = 0, updates = 0, canSteer = 0;
  const aborts = new Map<string, AbortController>(), decisions = new Map<string, unknown>(), ids: string[] = [], live = new Map<string, boolean>(), progress = new Map<string, any>();
  const releases = new Map<string, () => void>();
  const channel = {
    profile: "gateway" as const,
    send: async (to: string, input: any, options: any = {}) => {
      const failed = scenario.failSends?.includes(++sends) ?? false;
      const id = failed ? undefined : `m${++serial}`;
      calls.push({ send: to, input, options, id });
      if (failed) throw new Error("fixture send failure");
      return { messageId: id! };
    },
    updateCard: async (id: string, card: unknown) => {
      const failed = scenario.failUpdates?.includes(++updates) ?? false;
      calls.push({ update: id, card, failed });
      if (failed) throw new Error("fixture update failure");
    },
    recallMessage: async (id: string) => { calls.push({ recall: id }); },
    closeInactiveQuestion: async (question: unknown) => { calls.push({ closeInactiveQuestion: question }); return true; },
    getChatMode: async () => (scenario.groupChat ? "group" : "p2p") as never,
    canSteerConversation: async () => scenario.canSteer?.[Math.min(canSteer++, scenario.canSteer.length - 1)] ?? true,
    stream: async () => { throw new Error("unexpected_stream"); },
    downloadResource: async () => Buffer.alloc(0),
  };
  let turns = 0, hanging = 0, asking = 0;
  const bridge = scenario.noBridge ? undefined : {
    checkAccess: async (input: any) => {
      calls.push({ checkAccess: input });
      if (scenario.abortDuringAccess) aborts.get(scenario.abortDuringAccess)!.abort();
      return (scenario.access ?? { kind: "allow" }) as never;
    },
    handleAuthorizedMessage: async (input: any) => {
      const script = scenario.turns?.[turns++] ?? {};
      const { onApprovalRequest, onEngineEvent, abortSignal, instructions, turnInstructions, ...rest } = input;
      calls.push({ turn: rest, instructions: typeof instructions, turnInstructions: turnInstructions ?? null });
      for (const event of (script.events ?? []) as any[]) {
        if (event.approve) { asking++; try { const decided = await onApprovalRequest(event.approve); calls.push({ decided }); } finally { asking--; } }
        else if (event.hold) await new Promise<void>((resolve) => releases.set(event.hold, resolve));
        else if (event.hang) { hanging++; await new Promise((_, reject) => abortSignal.addEventListener("abort", () => { hanging--; reject(new EngineTurnCancelledError("stopped by user")); })); }
        else await onEngineEvent(event);
      }
      if (script.error) throw script.usage ? withFailedTurnUsage(new Error(script.error), script.usage as never) : new Error(script.error);
      return { text: script.text ?? "Done", ...(script.usage ? { usage: script.usage } : {}) };
    },
    validateCodexThread: async (sessionId: string, options?: any) => {
      calls.push({ validate: sessionId, options });
      const found = scenario.validated;
      if (!found) throw new Error("unknown session");
      return JSON.parse(JSON.stringify(found).replaceAll("$ROOT", stateDir));
    },
    listExternalSessions: async (options: any) => { calls.push({ listExternalSessions: options }); return scenario.external ?? []; },
    ...(scenario.steer === undefined ? {} : { supportsSteering: () => true, supportsSteerOutcome: () => false, steerActiveTurn: async (input: any) => {
      calls.push({ steer: input.text });
      if (scenario.steer === "rejected") throw new EngineSteeringRejectedError("not_ready");
      if (scenario.steer === "throws") throw new Error("transport_uncertain");
      return scenario.steer as boolean;
    } }),
    stopBackgroundWork: async (input: any) => { calls.push({ stopBackgroundWork: input }); return (scenario.background ?? { stopped: false }) as never; },
  };

  // A run card that only records what is asked of it.
  const shape = scenario.runCard;
  const did = async <T>(run: string, args: object, result?: T): Promise<T> => {
    calls.push({ run, ...args });
    if (shape?.throws?.includes(run)) throw new Error(`fixture ${run} failure`);
    return result as T;
  };
  const createRunCard = shape && (async (input: any) => {
    calls.push({ run: "create", replyTo: input.replyTo, replyInThread: input.replyInThread ?? false, elementStream: input.elementStream, locale: input.locale });
    if (shape.holdCreate) await new Promise<void>((resolve) => releases.set("create", resolve));
    if (shape.throws?.includes("create")) throw new Error("fixture create failure");
    return {
      apply: (event: unknown) => did("apply", { event }), setPhase: (phase: string) => { calls.push({ run: "phase", phase }); }, beginAnswerAttempt: () => { calls.push({ run: "attempt" }); },
      splitContinuation: (anchor?: unknown) => did("split", { anchor }), settlePendingSplits: () => did("settle", {}), markSteer: async () => undefined,
      resolveFinalText: (text: string) => shape.resolve ?? text, beginDelivery: (text: string) => did("begin", { text }, { shown: shape.shown ?? true }),
      finish: (text: string) => did("finish", { text }, { shown: shape.shown ?? true }), failDelivery: (text: string, error: string) => did("failDelivery", { text, error }, { shown: true }),
      fail: (text: string) => did("fail", { text }, shape.partial ? "partial" : "error"), interrupt: () => did("interrupt", {}), idleTimeout: (minutes: number) => did("idleTimeout", { minutes }),
      runtimeLimit: (minutes: number) => did("runtimeLimit", { minutes }), isFinished: () => false,
    };
  });

  let timelineRead = 0;
  const timeline = () => {
    let text = "";
    try { text = readFileSync(path.join(stateDir, "timeline.log.jsonl"), "utf8"); } catch { /* nothing yet */ }
    const lines = text.split("\n").filter(Boolean).slice(timelineRead);
    timelineRead += lines.length;
    return lines.map((line) => { const { timestamp: _t, ...entry } = JSON.parse(line); return entry; });
  };
  const names = () => { for (const id of runtime.pendingApprovals.keys()) if (!ids.includes(id)) ids.push(id); };
  const known = <T>(value: T): T => {
    names();
    let text = JSON.stringify(value ?? null);
    ids.forEach((id, at) => { text = text.replaceAll(`$${at + 1}`, id); });
    return JSON.parse(text.replaceAll("$ROOT", stateDir)) as T;
  };
  const quiet = async () => {
    for (let round = 0, before = -1; round < 4; round = before === calls.length && !runtime.chatQueue.isBusy("lark:oc_busy") ? round + 1 : 0) {
      before = calls.length;
      names();
      await new Promise((resolve) => setTimeout(resolve, 4));
      if (runtime.chatQueue.isBusy("lark:oc_chat") && releases.size === 0 && hanging === 0 && asking === 0) before = -1;
    }
  };

  async function run(step: Step): Promise<unknown> {
    if ("ask" in step) {
      const { ask, name = `r${ids.length + 1}`, async: question, request, ...input } = step.ask as any;
      const controller = new AbortController();
      aborts.set(name, controller);
      live.set(name, question?.live ?? false);
      const asyncQuestion = question && {
        nativeRequestId: question.requestId, nativeSessionId: question.sessionId, isCurrentTurn: () => live.get(name)!,
        ...(question.answers === undefined ? {} : { answerActiveTurn: async (text: string, anchor?: unknown) => {
          calls.push({ answer: text, anchor });
          if (question.endsTurn) live.set(name, false);
          if (question.answers === "rejected") throw new EngineSteeringRejectedError("not_ready");
          if (question.answers === "throws") throw new Error("transport_uncertain");
          return question.answers;
        } }),
      };
      void requestCoreApproval({
        channel, runtime, chatId: "oc_chat", conversationKey: "lark:oc_chat", replyTo: "om_1", abortSignal: controller.signal,
        onPresented: (id: string | undefined) => { calls.push({ presented: id ?? null }); }, onSubmitted: (id: string | undefined) => { calls.push({ submitted: id ?? null }); },
        ...input, request, ...(asyncQuestion ? { asyncQuestion } : {}),
      } as never).then((decision) => { progress.set(name, (decision as any).onAnswerProgress); decisions.set(name, decision); }, (error) => decisions.set(name, { error: String(error.message) }));
      return null;
    }
    if ("tap" in step) {
      const { value, form, formKey = "form_value", text = false, message = `m${serial}`, chat = "oc_chat", operator = "ou_user", receipt } = step.tap;
      const action: any = { value: text ? JSON.stringify(known(value)) : known(value), ...(form === undefined ? {} : { [formKey]: form }) };
      return await handleCoreCardAction({
        channel, bridge: bridge as never, runtime, ...(scenario.config ? { stateDir } : {}), instanceName: "alpha",
        ...(createRunCard ? { createRunCard: createRunCard as never } : {}),
        event: { messageId: message, chatId: chat, ...(receipt ? { receiptId: receipt } : {}), operator: { openId: operator }, action, raw: { event: { action }, action } },
      });
    }
    if ("tapTwice" in step) return await Promise.all([run({ tap: step.tapTwice }), run({ tap: step.tapTwice })]);
    if ("command" in step) {
      return await handleCoreApprovalTextCommand({
        channel, runtime, chatId: "oc_chat", messageId: "om_command", conversationKey: "lark:oc_chat", bridgeChatType: "private", ...known(step.command),
      } as never) ?? null;
    }
    if ("abort" in step) { aborts.get(step.abort)!.abort(); return null; }
    if ("timeout" in step) {
      names();
      for (const pending of [...runtime.pendingApprovals.values()]) { const timer = pending.timer as any, fire = timer._onTimeout; clearTimeout(timer); fire(); }
      return null;
    }
    if ("endTurn" in step) { live.set(step.endTurn, false); return null; }
    if ("choice" in step) {
      const { message, card, handle = true, preserveBody, answers } = step.choice;
      const managed = handle ? await sendManagedCard(channel, "oc_chat", card ?? {}, {}) : undefined;
      runtime.choiceCards.set(managed?.messageId ?? message!, {
        messageId: managed?.messageId ?? message!, status: "active", createdAt: 1, ...(managed ? { handle: managed } : {}), ...(card ? { originalCard: card as never } : {}),
        ...(preserveBody ? { preserveBody: true } : {}),
        ...(answers === undefined ? {} : { answerActiveTurn: async (text: string, anchor?: unknown) => { calls.push({ answer: text, anchor }); return answers; } }),
      });
      return null;
    }
    if ("hold" in step) {
      const { hold: key, task, card } = step;
      if (card) runtime.queueCards.set(task!, { messageId: "queue_card", ...(card === "managed" ? { handle: await sendManagedCard(channel, "oc_chat", {}, {}) } : {}) } as never);
      void runtime.chatQueue.enqueue(key, () => { calls.push({ job: task ?? null }); return new Promise<void>((resolve) => releases.set(task ?? key, resolve)); },
        { ...(task ? { taskId: task } : {}), onSkipped: async () => { calls.push({ skipped: task ?? null }); } });
      return null;
    }
    if ("choices" in step) return Object.fromEntries([...runtime.choiceCards].map(([id, card]) => [id, [card.status, card.selectedLabel ?? null]]));
    if ("release" in step) { for (const [name, release] of releases) if (step.release === true || step.release === name) { release(); releases.delete(name); } return null; }
    if ("clearQueue" in step) return runtime.chatQueue.clearPending(step.clearQueue);
    if ("active" in step) {
      const controller = step.active.goal ? new CoreGoalRunController() : new AbortController();
      controller.signal.addEventListener("abort", () => { calls.push({ aborted: step.active.name, reason: String((controller.signal.reason as Error).message) }); });
      runtime.activeRuns.set("lark:oc_chat", { abortController: controller, startedAt: 1, ...(step.active.card ? { hasRunCard: true } : {}), ...(step.active.goal ? { goalWatch: true } : {}), ...(step.active.message ? { sourceMessageId: step.active.message } : {}) } as never);
      aborts.set(step.active.name, controller);
      return null;
    }
    if ("lock" in step) {
      const id = bridgeConversationLockId({ chatId: 1, conversationKey: "lark:oc_chat" }, await sessionLockNamespace(path.join(stateDir, "session.json")));
      await new Promise<void>((locked) => { void withBridgeTurnLock(id, () => { locked(); return new Promise<void>((resolve) => releases.set("lock", resolve)); }); });
      return null;
    }
    if ("activeRun" in step) {
      const run = runtime.activeRuns.get("lark:oc_chat");
      return { active: Boolean(run), hasRunCard: run?.hasRunCard ?? null, replyTo: run?.replyToMessageId ?? null, split: Boolean(run?.splitRunCard), concurrent: runtime.concurrentRuns.size };
    }
    if ("stop" in step) {
      const stopped = await stopCoreConversation(runtime, step.stop, scenario.config ? stateDir : undefined, bridge as never, "zh");
      return { active: Boolean(stopped.active), cancelledQuestions: stopped.cancelledQuestions, text: renderCoreConversationStop(stopped, "zh") ?? null };
    }
    if ("abortConversation" in step) return abortCoreConversation(runtime, step.abortConversation, bridge as never, "zh").cancelledQuestions;
    if ("stopMessage" in step) return stopCoreRunForMessage(runtime, "lark:oc_chat", step.stopMessage);
    if ("progress" in step) {
      const report = progress.get(step.progress);
      report?.({ phase: step.phase, ...(step.toolName ? { toolName: step.toolName } : {}) });
      return Boolean(report);
    }
    if ("autonomous" in step) { registerTeamworkAutonomousTurn("lark:oc_chat", "om_1", { runId: "run_1", nodeId: "node_1", startedAt: 1, ...step.autonomous } as never); return null; }
    throw new Error(`unknown step ${JSON.stringify(step)}`);
  }

  const record: unknown[] = [];
  for (const step of scenario.steps) {
    calls = [];
    let returned: unknown;
    try { returned = await run(step); } catch (error) { returned = { error: (error as Error).message }; }
    await quiet();
    const settled = Object.fromEntries(decisions);
    decisions.clear();
    const store = scenario.showState ? JSON.parse((() => { try { return readFileSync(path.join(stateDir, "session.json"), "utf8"); } catch { return "null"; } })()) : undefined;
    const reading = (name: string) => { try { return JSON.parse(readFileSync(path.join(stateDir, name), "utf8")); } catch { return null; } };
    const workflows = scenario.workflows && Object.fromEntries(reading("file-workflow.json").records.map((one: any) => [one.uploadId, one.status]));
    const spent = scenario.showUsage && (({ totalInputTokens, totalOutputTokens, totalCostUsd, requestCount }) => ({ totalInputTokens, totalOutputTokens, totalCostUsd, requestCount }))(await new UsageStore(stateDir).load());
    const config = scenario.showState ? JSON.parse(readFileSync(path.join(stateDir, "config.json"), "utf8")) : undefined;
    let text = JSON.stringify({ returned: returned ?? null, calls, decisions: settled, pending: runtime.pendingApprovals.size, timeline: timeline(), ...(store === undefined ? {} : { store, config }), ...(workflows ? { workflows } : {}), ...(spent ? { spent } : {}) });
    names();
    ids.forEach((id, at) => { text = text.replaceAll(id, `request-${at + 1}`); });
    text = text.replaceAll(stateDir, "$ROOT").replaceAll(/"(startedAt|at)":\d{13}/g, '"$1":0').replaceAll(/"(updatedAt|updated_at)":"[^"]*"/g, '"$1":""')
      // How long ago a session was used.
      .replaceAll(/· [^"·]*(?:前|ago)"/g, '· ago"');
    record.push(JSON.parse(text));
  }
  for (const release of releases.values()) release();
  for (const controller of aborts.values()) controller.abort();
  return record;
}

const digest = (value: unknown) => createHash("sha256").update(JSON.stringify(value)).digest("hex").slice(0, 16);

await withChannelProfile("gateway", async () => {
  const played = [];
  for (const [index, scenario] of scenarios.entries()) played.push({ ...scenario, record: await play(scenario, index) });
  // Random forms are only compared by a digest of each step and the answers.
  const forms = [];
  for (const [index, scenario] of randomForms().entries()) {
    const record = await play(scenario, scenarios.length + index) as Array<{ decisions: Record<string, unknown> }>;
    forms.push({ steps: scenario.steps, answers: record.at(-1)!.decisions, digests: record.map(digest) });
  }
  const commands = textCommands.map((text) => [text, isCoreApprovalTextCommand(text)]);
  writeFileSync(path.join(import.meta.dirname, "card-actions.json"), `${JSON.stringify({ scenarios: played, forms, commands })}\n`);
  console.log(`${played.length} scenarios with ${played.reduce((count, one) => count + one.steps.length, 0)} steps, ${forms.length} random forms, ${commands.length} commands`);
});
rmSync(root, { recursive: true, force: true });
process.exit(0);
