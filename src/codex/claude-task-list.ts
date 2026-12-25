/** Claude's checklist tools that name one task at a time. People see them as the
 * one list that TodoWrite writes, never as steps of their own. */
const TASK_TOOLS = new Set(["TaskCreate", "TaskUpdate", "TaskList", "TaskGet"]);

type Task = { content: string; status: string; activeForm?: string };

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function filled(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value : undefined;
}

/** The tasks of one Claude process. They outlive a turn: a later turn updates
 * by number what an earlier one created. */
export class ClaudeTaskList {
  private readonly tasks = new Map<string, Task>();
  private readonly calls = new Map<string, { name: string; input: Record<string, unknown> }>();
  private turn?: number;

  /** False when the call must stay a step: another tool, or a task this process never saw. */
  begin(callId: unknown, name: unknown, input: unknown, turn: number | undefined): boolean {
    if (typeof callId !== "string" || !callId || typeof name !== "string" || !TASK_TOOLS.has(name)) return false;
    const fields = record(input);
    if ((name === "TaskUpdate" || name === "TaskGet") && !this.tasks.has(String(fields.taskId))) return false;
    // Work that was done before this turn is not part of its new list.
    if (name === "TaskCreate" && this.turn !== turn) {
      this.turn = turn;
      if ([...this.tasks.values()].every(task => task.status === "completed")) this.tasks.clear();
    }
    this.calls.set(callId, { name, input: fields });
    return true;
  }

  /** The list as it is now, null when there is none to show, undefined when the result belongs to another tool. */
  finish(callId: unknown, failed: boolean, result: unknown): { todos: Task[] } | null | undefined {
    const call = typeof callId === "string" ? this.calls.get(callId) : undefined;
    if (!call) return;
    this.calls.delete(callId as string);
    const shown = this.tasks.size;
    if (!failed) this.apply(call.name, call.input, record(result));
    if (!shown && !this.tasks.size) return null;
    return { todos: [...this.tasks.values()].map(task => ({ ...task })) };
  }

  private apply(name: string, input: Record<string, unknown>, result: Record<string, unknown>): void {
    if (name === "TaskList") {
      if (!Array.isArray(result.tasks)) return;
      const listed = result.tasks.map(record);
      const known = new Set(listed.map(task => String(task.id)));
      for (const id of this.tasks.keys()) if (!known.has(id)) this.tasks.delete(id);
      // The CLI also lists what earlier turns finished; that stays out of this list.
      for (const task of listed) if (this.tasks.has(String(task.id)) || task.status !== "completed") this.put(String(task.id), task);
      return;
    }
    if (name === "TaskUpdate") {
      const id = String(input.taskId);
      if (result.success === false) return;
      if (input.status === "deleted") this.tasks.delete(id);
      else this.put(id, input);
      return;
    }
    const task = record(result.task);
    if (task.id !== undefined) this.put(String(task.id), { activeForm: input.activeForm, ...task });
  }

  private put(id: string, fields: Record<string, unknown>): void {
    const task = this.tasks.get(id);
    const content = filled(fields.subject) ?? task?.content;
    if (!content) return;
    const activeForm = filled(fields.activeForm) ?? task?.activeForm;
    this.tasks.set(id, { content, status: filled(fields.status) ?? task?.status ?? "pending", ...(activeForm ? { activeForm } : {}) });
  }
}
