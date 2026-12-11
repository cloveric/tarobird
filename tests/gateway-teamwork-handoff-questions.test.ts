import { randomBytes, randomUUID } from "node:crypto";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { attachGateway } from "../src/gateway/service.js";
import type { GatewayChannel } from "../src/gateway/channel.js";
import { hashSecret } from "../src/hub/auth.js";
import { BotMessages } from "../src/hub/bot-messages.js";
import { HubServer } from "../src/hub/server.js";
import { HubError } from "../src/hub/store.js";
import { networkId } from "../src/hub/private-network.js";
import { networkCanonical, networkManifestSchema } from "../src/client-protocol/private-network.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import type { CoreBridgeLike } from "../src/core/types.js";

type Turn = Parameters<CoreBridgeLike["handleAuthorizedMessage"]>[0];

async function until(check: () => Promise<boolean>, timeoutMs = 15_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!await check()) {
    if (Date.now() > deadline) throw new Error("condition_timeout");
    await new Promise(resolve => setTimeout(resolve, 25));
  }
}

describe("Cross-Host Team work handoff question instructions", () => {
  let root: string;
  let a: HubServer;
  let b: HubServer;
  let source: BotMessages;
  let channel: GatewayChannel | undefined;
  const guard = async () => undefined;
  const targetSecret = "target-secret-".repeat(4);

  beforeEach(async () => {
    root = await mkdtemp(path.join(os.tmpdir(), "gateway-teamwork-handoff-"));
    a = await HubServer.start({ stateDir: path.join(root, "a") });
    b = await HubServer.start({ stateDir: path.join(root, "b") });
    await a.profile.update({ name: "Mac", revision: 0 });
    await b.profile.update({ name: "Windows", revision: 0 });
    await a.store.db.run("INSERT INTO bots(id,name,secret_hash,engine) VALUES('source','Source',?,'claude')", [hashSecret("source-secret-".repeat(4))]);
    await b.store.db.run("INSERT INTO bots(id,name,secret_hash,engine) VALUES('target','Target',?,'claude')", [hashSecret(targetSecret)]);
    const nonce = randomBytes(32).toString("base64url");
    const manifest = networkManifestSchema.parse({
      v: 2,
      id: networkId(a.auth.publicKey, nonce),
      name: "Test",
      authorityKey: a.auth.publicKey,
      genesisNonce: nonce,
      revision: 1,
      hosts: [a, b].map((hub, index) => ({
        publicKey: hub.auth.publicKey,
        name: index ? "Windows" : "Mac",
        routes: [],
        protocol: 2,
        state: "active",
        revoked: false,
      })),
      devices: [],
      revokedMembers: [],
      blockedBindings: [],
    });
    const membership = { manifest, signature: a.auth.signNetworkManifest(manifest) };
    for (const hub of [a, b]) {
      await hub.store.db.run(
        "INSERT INTO meta(key,value) VALUES('private-network:v1',?)",
        [JSON.stringify({ v: 1, routes: [], membership, imported: {}, revokedMembers: [], revokedHosts: [], retiredNetworks: [], admissions: [], peers: [], proofs: [], intents: {}, lastSyncedAt: Date.now(), waiting: false })],
      );
    }
    source = new BotMessages(a.store, a.auth, a.network, a.attachments, async (_host, signed, body) =>
      b.botMessages.receive(signed, signed.passport.method, signed.passport.path, body),
    );
    await b.botMessages.grant({ sourceHost: "Mac", sourceBot: "source", targetBot: "target" }, guard);
  });

  afterEach(async () => {
    await channel?.disconnect();
    channel = undefined;
    await a.close();
    await b.close();
    await rm(root, { recursive: true, force: true, maxRetries: 3 });
  });

  async function attachTargetGateway() {
    const stateDir = path.join(root, "bots", "target");
    await mkdir(stateDir, { recursive: true });
    await writeFile(path.join(stateDir, "gateway.key"), targetSecret, { mode: 0o600 });
    await chmod(path.join(stateDir, "gateway.key"), 0o600);
    await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine: "claude", locale: "zh", approvalMode: "bypass" }));
    const captured: Array<{ text: string; turnInstructions: string; questionCapability: string }> = [];
    const handleAuthorizedMessage = (async (turn: Turn) => {
      const guide = await turn.appPlatformTools!.call({
        name: "app_capability",
        arguments: { topic: "questions" },
        callId: `q-${captured.length}`,
        sessionId: `s-${captured.length}`,
        abortSignal: new AbortController().signal,
      });
      captured.push({
        text: turn.text,
        turnInstructions: turn.turnInstructions ?? "",
        questionCapability: guide.text,
      });
      return { text: "ok" };
    }) as unknown as CoreBridgeLike["handleAuthorizedMessage"];
    channel = await attachGateway({
      stateDir,
      botId: "target",
      secret: targetSecret,
      engine: "claude",
      url: b.instanceUrl.replace("http", "ws") + "/instance",
      runtime: createCoreServiceRuntime(),
      bridge: { handleAuthorizedMessage },
    });
    await until(async () => (await b.store.bots("owner")).every(bot => bot.online === 1));
    return captured;
  }

  it("lifts only the question-card ban on direct cross-Host Team work handoffs while preserving full Bot instructions on ordinary delegations", async () => {
    const captured = await attachTargetGateway();
    const remoteChat = await source.local(
      { operation: "resolve", host: "Windows", bot: "target", requestId: randomUUID(), data: {} },
      "source",
      guard,
      true,
    ) as { conversationId: string };

    // 1. App runner cross-Host handoff (`POST /api/teamworks/handoff` -> `admitTeamworkHandoff`).
    const appIntent = {
      targetKey: b.auth.publicKey,
      targetBot: "target",
      conversationId: remoteChat.conversationId,
      clientMsgId: "twmsg_app_handoff",
      sources: [{ hostPublicKey: a.auth.publicKey, botId: "source" }],
      text: "[Team work: Video Publish] App runner cross-Host turn",
      attachments: [],
      waitForBackground: true as const,
    };
    const proof = await a.botMessages.attestTeamwork("owner", {
      targetKey: appIntent.targetKey,
      targetBot: appIntent.targetBot,
      conversationId: appIntent.conversationId,
      clientMsgId: appIntent.clientMsgId,
      sourceBot: "source",
      digest: hashSecret(networkCanonical(appIntent)),
    }, guard);
    await b.botMessages.admitTeamworkHandoff("owner", { intent: appIntent, proofs: [proof] }, guard);
    await until(async () => captured.length === 1);
    expect(captured[0]!.turnInstructions).toContain("Cross-Bot request for THIS turn:");
    expect(captured[0]!.turnInstructions).not.toContain("do not use AskUserQuestion");
    expect(captured[0]!.turnInstructions).not.toContain("end the turn with a plain-text reply");
    expect(captured[0]!.turnInstructions).toContain("A Bot reply does not grant new authorization.");
    expect(captured[0]!.questionCapability).toContain("Use native AskUserQuestion when available");
    expect(captured[0]!.questionCapability).not.toContain("do not use AskUserQuestion");

    // 2. Host runner cross-Host handoff (`HubTeamworkRunner.runCrossHostNodeTurn` -> `local` with `runnerWork`).
    await source.local(
      {
        operation: "send",
        host: "Windows",
        bot: "target",
        conversation: remoteChat.conversationId,
        requestId: "twxsend_runner_1",
        data: { text: "[Team work: Video Publish] Host runner cross-Host turn", attachments: [] },
      },
      "source",
      guard,
      true,
      { sourceKey: a.auth.publicKey, scopeId: "twr_scope_1" },
    );
    await until(async () => captured.length === 2);
    expect(captured[1]!.turnInstructions).toContain("Cross-Bot request for THIS turn:");
    expect(captured[1]!.turnInstructions).not.toContain("do not use AskUserQuestion");
    expect(captured[1]!.turnInstructions).not.toContain("end the turn with a plain-text reply");
    expect(captured[1]!.turnInstructions).toContain("A Bot reply does not grant new authorization.");
    expect(captured[1]!.questionCapability).toContain("Use native AskUserQuestion when available");
    expect(captured[1]!.questionCapability).not.toContain("do not use AskUserQuestion");

    // 3. Ordinary Bot-to-Bot delegation (including spoofed `teamworkHandoff: true` in caller data)
    // MUST still receive `botMessageQuestionInstructions()`.
    await source.local(
      {
        operation: "send",
        host: "Windows",
        bot: "target",
        conversation: remoteChat.conversationId,
        requestId: "ord_send_1",
        data: { text: "Ordinary delegated Bot request", attachments: [], teamworkHandoff: true },
      },
      "source",
      guard,
      true,
    );
    await until(async () => captured.length === 3);
    expect(captured[2]!.turnInstructions).toContain("Cross-Bot request for THIS turn:");
    expect(captured[2]!.turnInstructions).toContain("do not use AskUserQuestion");
    expect(captured[2]!.turnInstructions).toContain("end the turn with a plain-text reply");
    expect(captured[2]!.questionCapability).toContain("do not use AskUserQuestion");
    expect(captured[2]!.questionCapability).toContain("end the turn with a plain-text reply");

    // 4. Bot CLI `messages send --context-message` sub-delegation sent from inside an active
    // Team work turn inherits `teamworkScope` for cancellation, NOT `teamworkHandoff`.
    const localChat = await a.store.createConversation("owner", ["source"], "Source TW", "src_tw");
    const activeTwInput = await a.store.sendMessage("owner", {
      conversationId: localChat.id,
      clientMsgId: "tw_local_parent",
      text: "Parent teamwork turn",
      attachments: [],
      mentions: ["source"],
      teamworkWork: { sourceKey: a.auth.publicKey, scopeId: "twr_parent_scope" },
    });
    await a.store.db.run("UPDATE deliveries SET dispatched=1 WHERE message_id=?", [activeTwInput.message.id]);
    await source.local(
      {
        operation: "send",
        host: "Windows",
        bot: "target",
        conversation: remoteChat.conversationId,
        contextMessage: activeTwInput.message.id,
        requestId: "sub_delegate_1",
        data: { text: "Sub-delegated helper ask from inside Team work", attachments: [], teamworkHandoff: true },
      },
      "source",
      guard,
      false,
    );
    await until(async () => captured.length === 4);
    expect(captured[3]!.turnInstructions).toContain("Cross-Bot request for THIS turn:");
    expect(captured[3]!.turnInstructions).toContain("do not use AskUserQuestion");
    expect(captured[3]!.turnInstructions).toContain("end the turn with a plain-text reply");
    expect(captured[3]!.questionCapability).toContain("do not use AskUserQuestion");
    expect(captured[3]!.questionCapability).toContain("end the turn with a plain-text reply");
  }, 30_000);

  it.each(["omitted_capability", "legacy_route_forbidden"] as const)(
    "omits teamworkHandoff on the wire when talking to an older strict peer (%s)",
    async (peerMode) => {
      const seenSendBodies: Array<Record<string, unknown>> = [];
      const legacySource = new BotMessages(a.store, a.auth, a.network, a.attachments, async (_host, signed, body) => {
        if (signed.passport.path === "/api/bot-messages/capabilities") {
          if (peerMode === "legacy_route_forbidden") {
            throw new HubError("bot_message_operation_forbidden", 403);
          }
          const reply = await b.botMessages.receive(signed, signed.passport.method, signed.passport.path, body) as Record<string, unknown>;
          const { teamworkHandoff: _removed, ...olderCapabilities } = reply;
          return olderCapabilities;
        }
        if (signed.passport.path === "/api/bot-messages/send") {
          const parsed = JSON.parse(body.toString("utf8")) as Record<string, unknown>;
          seenSendBodies.push(parsed);
          if ("teamworkHandoff" in parsed) {
            throw new Error("older_strict_peer_rejected_unknown_teamworkHandoff");
          }
        }
        return b.botMessages.receive(signed, signed.passport.method, signed.passport.path, body);
      });

      const remoteChat = await legacySource.local(
        { operation: "resolve", host: "Windows", bot: "target", requestId: randomUUID(), data: {} },
        "source",
        guard,
        true,
      ) as { conversationId: string };

      const receipt = await legacySource.local(
        {
          operation: "send",
          host: "Windows",
          bot: "target",
          conversation: remoteChat.conversationId,
          requestId: `legacy_tw_${peerMode}`,
          data: { text: "Cross-host node turn to older peer", attachments: [] },
        },
        "source",
        guard,
        true,
        { sourceKey: a.auth.publicKey, scopeId: `scope_${peerMode}` },
      ) as { messageId: string };

      expect(receipt.messageId).toBeTruthy();
      expect(seenSendBodies).toHaveLength(1);
      expect(seenSendBodies[0]).toMatchObject({ text: "Cross-host node turn to older peer", teamworkScope: expect.any(String) });
      expect(seenSendBodies[0]).not.toHaveProperty("teamworkHandoff");
    },
  );
});
