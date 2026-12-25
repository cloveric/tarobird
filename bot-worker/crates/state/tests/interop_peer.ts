// The TypeScript half of interop.rs: a process that carries out one step per
// line of standard input with the real modules, and answers on standard output.
import { appendFile, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

import { ConversationHistoryController, type NativeConversationHistoryAdapter } from "../../../../src/runtime/conversation-history.js";
import { clearRestartLoopState, isRestartLoopTripped, recordUncleanBootAndCheck } from "../../../../src/runtime/restart-loop-guard.js";
import { appendServiceLifecycleEventSync } from "../../../../src/runtime/service-lifecycle-log.js";
import { bridgeConversationLockId, resolveBridgeTurnLockPath, sessionLockNamespace, withBridgeTurnLock } from "../../../../src/runtime/turn-lock.js";
import { AccessStore } from "../../../../src/state/access-store.js";
import { appendAuditEvent, parseAuditEvents, resolveAuditLogPath } from "../../../../src/state/audit-log.js";
import { CronStore } from "../../../../src/state/cron-store.js";
import { markDeliveryAbandoned, markDeliveryAttempting, markDeliveryDelivered, markDeliveryFailed, readDeliveryObligationContent, readDeliveryObligations, recordDeliveryObligation, sweepRecoverableDeliveries } from "../../../../src/state/delivery-obligation-store.js";
import { withFileMutex } from "../../../../src/state/file-mutex.js";
import { FileWorkflowStore } from "../../../../src/state/file-workflow-store.js";
import { acquireInstanceLock, resolveInstanceLockPath } from "../../../../src/state/instance-lock.js";
import { readProcessEpoch } from "../../../../src/state/process-epoch.js";
import { SessionStore } from "../../../../src/state/session-store.js";
import { appendTimelineEvent, parseTimelineEvents, resolveTimelineLogPath } from "../../../../src/state/timeline-log.js";
import { UsageStore } from "../../../../src/state/usage-store.js";

type Input = any; // eslint-disable-line @typescript-eslint/no-explicit-any -- test data chosen by interop.rs

const sessionsOf = (dir: string) => new SessionStore(path.join(dir, "session.json"));
const accessOf = (dir: string) => new AccessStore(path.join(dir, "access.json"));
const cronOf = (dir: string) => new CronStore(dir, { defaultTimezone: "Asia/Tokyo" });
const textOf = (file: string) => readFile(file, "utf8").catch(() => "");

/** One visit to what the lock protects. Fails if anybody else is inside. */
async function visit(dir: string): Promise<void> {
  const inside = path.join(dir, "inside"), count = path.join(dir, "count");
  await writeFile(inside, "ts", { flag: "wx" });
  const seen = Number(await textOf(count));
  await sleep(Math.random() * 3);
  await writeFile(count, String(seen + 1));
  await appendFile(path.join(dir, "order"), "ts\n");
  await rm(inside);
}

async function contend(dir: string, { kind, rounds }: Input): Promise<void> {
  for (let round = 0; round < rounds; round++) {
    if (kind === "mutex") await withFileMutex(path.join(dir, "target.json"), () => visit(dir));
    else if (kind === "turn") await withBridgeTurnLock(`interop:${dir}`, () => visit(dir));
    else for (;;) {
      const lock = await acquireInstanceLock(dir).catch((error: Error) => {
        if (!/^Instance lock already held by pid \d+$/.test(error.message)) throw error;
      });
      if (!lock) { await sleep(1 + Math.random() * 4); continue; }
      await visit(dir);
      if (round % 2) lock.releaseSync(); else await lock.release();
      break;
    }
    await sleep(Math.random() * 2);
  }
}

function history(dir: string): ConversationHistoryController {
  const store = sessionsOf(dir);
  const adapter: NativeConversationHistoryAdapter = {
    getHistoryState: async () => ({ rewind: true, fork: { whole: true, anchored: true }, head: "head-1" }),
    forkHistory: async () => ({ outcome: "applied", sessionId: "native-fork", head: "fork-head", boundary: "whole" }),
    rewindHistory: async () => ({ outcome: "applied", sessionId: "native-7", head: "head-0", boundary: "before-input", excludedInputIds: ["input-1"] }),
  } as never;
  return new ConversationHistoryController({
    getLockNamespace: () => sessionLockNamespace(path.join(dir, "session.json")),
    getHistoryBinding: scope => store.inspectHistory(scope.conversationKey),
    reserveHistory: (scope, revision, operation) => store.reserveHistory(scope.conversationKey, revision, operation),
    releaseHistory: (scope, operation) => store.releaseHistory(scope.conversationKey, operation),
    finalizeHistory: (scope, input) => store.finalizeHistory(scope.conversationKey, input),
  }, adapter);
}

const steps: Record<string, (dir: string, input: Input) => unknown> = {
  pid: () => process.pid,
  die: () => process.kill(process.pid, "SIGKILL"),
  epoch: (_dir, pid) => readProcessEpoch(pid),
  contend,
  "turn.names": async (dir, { session, scope }) => {
    const namespace = await sessionLockNamespace(path.join(dir, session));
    return [namespace, bridgeConversationLockId(scope, namespace), bridgeConversationLockId(scope), resolveBridgeTurnLockPath(bridgeConversationLockId(scope, namespace))];
  },
  // Taken and kept until this process is killed.
  hold: async dir => {
    const lock = await acquireInstanceLock(dir);
    await new Promise<void>((resolve, reject) => { withFileMutex(path.join(dir, "target.json"), () => { resolve(); return new Promise(() => {}); }).catch(reject); });
    return { pid: lock.pid, record: JSON.parse(await textOf(resolveInstanceLockPath(dir))) as unknown };
  },
  try: async dir => {
    const lock = await acquireInstanceLock(dir).then(async lock => { await lock.release(); return { recoveredStale: lock.recoveredStale }; }, (error: Error) => error.message);
    const mutex = await withFileMutex(path.join(dir, "target.json"), async () => "entered", { waitTimeoutMs: 400 }).catch((error: Error) => `${error.name}: ${error.message.replace(/waited \d+ms/, "waited")}`);
    return { lock, mutex };
  },

  "session.upsert": (dir, record) => sessionsOf(dir).upsert(record),
  "session.remove": (dir, key) => sessionsOf(dir).removeByConversationKey(key),
  "session.clear": dir => sessionsOf(dir).clearAll(),
  "history.begin": async (dir, { scope, operationId, action }) => {
    const { revision } = await history(dir).get(scope) as { revision?: string };
    const result = await history(dir).apply({ ...scope, operationId, expectedRevision: revision ?? "", action });
    await writeFile(path.join(dir, "operation"), JSON.stringify({ revision, result }));
    return result;
  },
  "history.finish": async (dir, { scope, operationId, action, destination }) => {
    const { revision, result } = JSON.parse(await textOf(path.join(dir, "operation"))) as { revision: string; result: never };
    await history(dir).finalize({ ...scope, operationId, expectedRevision: revision, action, result, destination });
    // A repeated answer after a lost reply must be recognised as the same one.
    await history(dir).finalize({ ...scope, operationId, expectedRevision: revision, action, result, destination });
  },
  "usage.record": (dir, { turn, now }) => turn ? new UsageStore(dir).record(turn, new Date(now)) : new UsageStore(dir).recordUnmetered(new Date(now)),
  "access.policy": (dir, policy) => accessOf(dir).setPolicy(policy),
  "access.multi": (dir, enabled) => accessOf(dir).setMultiChat(enabled),
  "access.allow": async (dir, { chat, user }) => { await accessOf(dir).allowChat(chat); await accessOf(dir).allowUser(user); },
  "access.revoke": (dir, chat) => accessOf(dir).revokeChat(chat),
  "access.issue": (dir, { user, chat, now }) => accessOf(dir).issuePairingCode({ telegramUserId: user, telegramChatId: chat, now: new Date(now) }),
  "access.redeem": async (dir, now) => accessOf(dir).redeemPairingCode((await accessOf(dir).load()).pendingPairs.at(-1)!.code, new Date(now)),
  "cron.add": (dir, input) => cronOf(dir).add(input),
  "cron.toggle": async (dir, at) => cronOf(dir).toggleEnabled((await cronOf(dir).list())[at]!.id),
  "cron.update": async (dir, { at, patch }) => cronOf(dir).update((await cronOf(dir).list())[at]!.id, patch),
  "cron.ran": async (dir, { at, result }) => cronOf(dir).recordRun((await cronOf(dir).list())[at]!.id, result),
  "cron.claim": async (dir, at) => { const job = (await cronOf(dir).list())[at]!; return cronOf(dir).claimRunOnce(job.id, job.updatedAt, "scheduled"); },
  "cron.recover": dir => cronOf(dir).recoverRunOnceExecutions(),
  "cron.remove": async (dir, at) => cronOf(dir).remove((await cronOf(dir).list())[at]!.id),
  "delivery.record": (dir, { size, ...input }) => recordDeliveryObligation(dir, { ...input, content: size ? "长".repeat(size) : input.content }),
  "delivery.mark": async (dir, { at, state, error }) => {
    const { id } = (await readDeliveryObligations(dir))[at]!;
    if (state === "attempting") await markDeliveryAttempting(dir, id);
    else if (state === "delivered") await markDeliveryDelivered(dir, id);
    else if (state === "failed") await markDeliveryFailed(dir, id, error);
    else await markDeliveryAbandoned(dir, id, error);
  },
  "delivery.sweep": dir => sweepRecoverableDeliveries(dir),
  "workflow.append": (dir, record) => new FileWorkflowStore(dir).append(record),
  "workflow.settle": (dir, { id, outcome }) => new FileWorkflowStore(dir).settleProcessing(id, outcome),
  "workflow.continue": (dir, chatId) => new FileWorkflowStore(dir).beginArchiveContinuation({ chatId }),
  "workflow.fail": dir => new FileWorkflowStore(dir).failInterruptedProcessing(),
  "timeline.append": (dir, event) => appendTimelineEvent(dir, event),
  "audit.append": (dir, event) => appendAuditEvent(dir, event),
  "lifecycle.append": (dir, event) => appendServiceLifecycleEventSync(dir, event),
  "boots.record": (dir, now) => recordUncleanBootAndCheck(dir, { now }),
  "boots.clear": dir => clearRestartLoopState(dir),

  /** Everything as the stores see it. */
  read: async dir => {
    const deliveries = await readDeliveryObligations(dir);
    return {
      sessions: await sessionsOf(dir).load(), usage: await new UsageStore(dir).load(), access: await accessOf(dir).load(), cron: await cronOf(dir).list(),
      workflows: await new FileWorkflowStore(dir).load(), deliveries, bodies: await Promise.all(deliveries.map(row => readDeliveryObligationContent(dir, row))),
      timeline: parseTimelineEvents(await textOf(resolveTimelineLogPath(dir))), audit: parseAuditEvents(await textOf(resolveAuditLogPath(dir))),
      boots: await isRestartLoopTripped(dir, { now: 1_700_000_000_500 }),
    };
  },
};

for await (const line of createInterface({ input: process.stdin })) {
  const { id, step, dir, input } = JSON.parse(line) as { id: number; step: string; dir: string; input: Input };
  void (async () => steps[step]!(dir, input))().then(
    value => ({ id, value: value ?? null }),
    (error: Error) => ({ id, error: `${error.name}: ${error.message}` }),
  ).then(answer => process.stdout.write(`${JSON.stringify(answer)}\n`));
}
// Whatever is still waiting for a lock must not outlive the test.
process.exit(0);
