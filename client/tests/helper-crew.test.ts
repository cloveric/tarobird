import { describe, expect, it } from "vitest";
import { CREW_LIMIT, leaveCrew, nextCrew, type Crew } from "../src/helper-crew.js";

const task = (id: string, status: "running" | "done" | "error" | "stopped" = "running") => ({ id, status });
const step = (crew: Crew, tasks: ReturnType<typeof task>[], first = false) => nextCrew(crew, tasks, tasks.filter(item => item.status === "running").map(item => item.id), first);

describe("helper crew", () => {
  it("does not replay helpers that were already at work", () => {
    const crew = step([], [task("a")], true);
    expect(crew).toEqual([{ id: "a", settled: true }]);
    expect(step(crew, [task("a"), task("b")])).toEqual([{ id: "a", settled: true }, { id: "b" }]);
  });
  it("keeps the same list when nothing changed", () => {
    const crew = step([], [task("a")]);
    expect(step(crew, [task("a")])).toBe(crew);
    expect(step([], [task("a", "done")])).toEqual([]);
  });
  it("gives a tick only to a helper that finished its job", () => {
    const crew = step([], ["a", "b", "c", "d"].map(id => task(id)));
    expect(step(crew, [task("a", "done"), task("b", "error"), task("c", "stopped")])).toEqual([
      { id: "a", ended: "done" }, { id: "b", ended: "left" }, { id: "c", ended: "left" }, { id: "d", ended: "left" },
    ]);
  });
  it("gives a place to the next helper once someone has left", () => {
    const ids = ["a", "b", "c", "d", "e"], crew = step([], ids.map(id => task(id)));
    expect(crew).toHaveLength(CREW_LIMIT);
    const tasks = [task("a", "done"), ...ids.slice(1).map(id => task(id))], ending = step(crew, tasks);
    expect(ending.map(member => member.id)).toEqual(["a", "b", "c", "d"]);
    expect(step(leaveCrew(ending, "a"), tasks).map(member => member.id)).toEqual(["b", "c", "d", "e"]);
  });
  it("only takes out a helper whose task is over", () => {
    const crew = step([], [task("a")]);
    expect(leaveCrew(crew, "a")).toEqual(crew);
  });
});
