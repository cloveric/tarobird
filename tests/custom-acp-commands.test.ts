// What /model, /effort, /timeout and /yolo say and do for a Bot with a custom ACP agent.
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { expect, it, vi } from "vitest";

import { handleCoreMessage } from "../src/core/message-handler.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import { customAgentsFile } from "../src/runtime/custom-acp-agents.js";
import { fakeChannel, fakeLarkMessage } from "./helpers/core-compat-fixtures.js";

const capabilities = {
  protocolVersion: 1, loadSession: true, listSessions: false, toolApprovals: true, modelSelection: false, models: [] as { id: string }[],
  imagePrompt: false, audioPrompt: false, embeddedContext: false,
};

it("confirms only what the agent of the Bot gets", async () => {
  const host = await mkdtemp(path.join(os.tmpdir(), "custom-acp-commands-"));
  const stateDir = path.join(host, "bots", "b1");
  const configFile = path.join(stateDir, "config.json");
  const config = async () => JSON.parse(await readFile(configFile, "utf8")) as Record<string, unknown>;
  const register = async (offered: Partial<typeof capabilities>) => {
    await mkdir(path.dirname(customAgentsFile(host)), { recursive: true });
    await writeFile(customAgentsFile(host), JSON.stringify({ version: 1, agents: [{
      id: "helper", name: "Helper", protocol: "acp-stdio", executable: "helper", args: [], verifiedAt: 1, capabilities: { ...capabilities, ...offered },
    }] }));
  };
  const bridge = { checkAccess: vi.fn(async () => ({ kind: "allow" as const })), handleAuthorizedMessage: vi.fn(async () => ({ text: "unused" })) };
  let sequence = 0;
  const send = async (text: string) => {
    const channel = fakeChannel();
    await handleCoreMessage({ channel, bridge, runtime: createCoreServiceRuntime(), stateDir, message: fakeLarkMessage({ messageId: `om_custom_${++sequence}`, content: text }) });
    return (channel.send.mock.calls as unknown[][]).map((call) => (call[1] as { markdown?: string } | undefined)?.markdown ?? "").join("\n");
  };
  try {
    await mkdir(stateDir, { recursive: true });
    await writeFile(configFile, JSON.stringify({ locale: "zh", engine: "custom-acp", customAgentId: "helper", approvalMode: "normal" }));
    await register({});
    const none = "Helper 没有向 TaroBird 提供模型选择，不能在这里更改模型。请在该程序自己的设置中选择。";
    expect(await send("/model")).toBe(none);
    expect(await send("/model vendor/fast")).toBe(none);
    expect(await config()).not.toHaveProperty("model");
    expect(await send("/effort high")).toBe("Helper 没有向 TaroBird 提供思考强度设置，不能在这里更改。请在该程序自己的设置中调整。");
    expect(await config()).not.toHaveProperty("effort");
    expect(await send("/yolo on")).toBe("自定义 ACP Agent 不提供带沙箱的 full-auto，权限未更改。逐项确认请用 /yolo off；自动同意工具请求请用 /yolo unsafe，这不会提供 OS 沙箱。");
    expect(await config()).toMatchObject({ approvalMode: "normal" });
    expect(await send("/timeout")).toBe("自定义 ACP Agent 运行时保护当前已启用：60 分钟硬上限。用 /timeout on 或 /timeout off 调整。");
    expect(await send("/timeout off")).toContain("已放开 自定义 ACP Agent 运行时限制，已关闭 60 分钟硬上限；真卡死的任务不会自动恢复。下一轮生效。");

    await register({ modelSelection: true, models: [{ id: "fast" }, { id: "deep" }] });
    expect(await send("/model deep")).toBe("模型已设为 `deep`。");
    expect(await config()).toMatchObject({ model: "deep" });
    expect(await send("/model")).toBe("当前模型: deep\n用 /model <id> 选择 Helper 提供的模型。\n/model off\n/model fast\n/model deep");
    expect(await send("/model off")).toBe("已不再为 Helper 指定模型。新会话使用该程序自己的默认模型，进行中的会话可能沿用之前的模型。");
    expect(await config()).not.toHaveProperty("model");
    expect(bridge.handleAuthorizedMessage).not.toHaveBeenCalled();
  } finally { await rm(host, { recursive: true, force: true }); }
});
