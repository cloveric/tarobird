import type { EngineTask } from "../../src/client-protocol/engine-tasks.js";

export type CrewMember = {
  id: string;
  /** Already at work when the row was first read, so it does not jump out again. */
  settled?: true;
  /** Its task is over: it finished the job, or it only stopped. */
  ended?: "done" | "left";
};
export type Crew = readonly CrewMember[];
/** The row has room for this many; its title always gives the full count. */
export const CREW_LIMIT = 4;

/** Who stands in the helper row after another reading of the tasks. A running
 * task takes a place in the order it was first seen. One that ended keeps its
 * place for the goodbye until `leaveCrew` takes it out. */
export function nextCrew(crew: Crew, tasks: readonly Pick<EngineTask, "id" | "status">[], running: readonly string[], first: boolean): Crew {
  const active = new Set(running), result: CrewMember[] = crew.map(member => member.ended || active.has(member.id) ? member
    : { id: member.id, ended: tasks.find(task => task.id === member.id)?.status === "done" ? "done" : "left" });
  for (const id of running) if (result.length < CREW_LIMIT && !result.some(member => member.id === id)) result.push(first ? { id, settled: true } : { id });
  return result.length === crew.length && result.every((member, i) => member === crew[i]) ? crew : result;
}
export function leaveCrew(crew: Crew, id: string): Crew { return crew.filter(member => member.id !== id || !member.ended); }
