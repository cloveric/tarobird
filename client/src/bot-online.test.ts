import { describe, expect, it } from "vitest";
import { isBotOnline, onlineBots } from "./bot-online.js";
import type { Bot } from "./connection.js";

const bot = (id: string, online: boolean, role?: "worker") => ({ id, name: id, engine: "codex", model: "", effort: "", online, ...(role ? { role } : {}) }) as unknown as Bot;
describe("Bots that can be reached", () => {
  const state = { status: "online" as const, bots: [bot("a", true), bot("b", false)], dispatchWorkers: [bot("ticket", true, "worker"), bot("idle", false, "worker")] };
  it("counts the workers behind tickets, which the list of Bots leaves out", () => {
    expect(["a", "b", "ticket", "idle", "gone", undefined].map(id => isBotOnline(state, id))).toEqual([true, false, true, false, false, false]);
    expect([...onlineBots(state)]).toEqual(["a", "ticket"]);
    expect(isBotOnline({ ...state, dispatchWorkers: undefined }, "ticket")).toBe(false);
  });
  it("counts nobody while the host itself is out of reach", () => {
    const away = { ...state, status: "offline" as const };
    expect([isBotOnline(away, "a"), isBotOnline(away, "ticket"), onlineBots(away).size]).toEqual([false, false, 0]);
  });
});
