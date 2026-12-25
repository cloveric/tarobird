import { execFile } from "node:child_process";
import { killProcessTree } from "./process-tree.js";

/** A command that is over sooner needs no look. */
const LOOK_DELAY_MS = 500;
/** The longest wait between two looks at an engine that is its own shell. */
const LONGEST_WAIT_MS = 30_000;

/** What an engine process started itself: the shells of its commands. When the engine dies they go to init and
 * nothing leads to them any more, so they are noted while it lives, each with its start time. Only its own
 * children: what a command left behind on purpose is nobody's once the shell of that command is over. */
export class EngineChildren {
  private children = new Map<number, string>();
  private readonly running = new Set<string>();
  private background = false;
  private timer?: ReturnType<typeof setTimeout>;
  private again = false;
  private later?: ReturnType<typeof setTimeout>;
  private wait = LOOK_DELAY_MS;
  private ended = false;

  constructor(private readonly pid: number | undefined, private readonly deps: {
    execFileFn?: typeof execFile; killTree?: (pid: number) => Promise<void>; platform?: NodeJS.Platform;
    /** The engine runs the programs of a command itself, one after the other, without a shell process around them. */
    ownShell?: boolean;
  } = {}) {}

  /** The engine was told to run a command, or was allowed to. One in the background goes on after its result. */
  started(id: string, background: boolean): void {
    this.running.add(id);
    this.background ||= background;
    this.wait = LOOK_DELAY_MS;
    this.look();
  }

  /** A command has its result, so the next in line may start. */
  finished(id: string): void {
    if (this.running.delete(id) && this.running.size) this.look();
  }

  /** The engine is gone. `died`: nobody asked it to, so what it had started is ended for it. */
  async end(died: boolean): Promise<void> {
    this.ended = true;
    clearTimeout(this.timer);
    clearTimeout(this.later);
    if (!died || !this.children.size) return;
    // A number that went to another process meanwhile has another start time.
    const left = (await this.list()).filter(row => this.children.get(row.pid) === row.started);
    await Promise.all(left.map(row => (this.deps.killTree ?? killProcessTree)(row.pid)));
  }

  /** Looks a moment later, once for all that start until then. */
  private look(): void {
    if (!this.pid || this.ended || (this.deps.platform ?? process.platform) === "win32") return;
    if (this.timer) { this.again = true; return; }
    this.timer = setTimeout(() => {
      this.timer = undefined;
      if (this.running.size || this.background) {
        this.background = false;
        void this.list().then(rows => {
          if (this.ended || !rows.some(row => row.pid === this.pid)) return;
          this.children = new Map(rows.filter(row => row.parent === this.pid).map(row => [row.pid, row.started]));
        });
      }
      if (this.again) { this.again = false; this.look(); }
      else if (this.deps.ownShell && this.running.size) {
        // The next program of a command can start at any time, so the looks go on, each after twice the wait.
        clearTimeout(this.later);
        this.later = setTimeout(() => this.look(), this.wait);
        this.later.unref?.();
        this.wait = Math.min(this.wait * 2, LONGEST_WAIT_MS);
      }
    }, LOOK_DELAY_MS);
    this.timer.unref?.();
  }

  private list(): Promise<Array<{ pid: number; parent: number; started: string }>> {
    return new Promise(resolve => {
      (this.deps.execFileFn ?? execFile)("ps", ["-axo", "pid=,ppid=,lstart="], { timeout: 3_000 }, (error, stdout) => resolve(error ? []
        : [...String(stdout).matchAll(/^\s*(\d+)\s+(\d+)\s+(\S.*?)\s*$/gm)].map(row => ({ pid: Number(row[1]), parent: Number(row[2]), started: row[3]! }))));
    });
  }
}
