import { describe, expect, it, vi } from "vitest";
import { ompFieldAnswer, parseOmpFormRequest } from "../src/codex/omp-form.js";
import { requestCoreApproval } from "../src/core/card-actions.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import { withChannelProfile } from "../src/gateway/platform-profile.js";

const read = (html: string) => parseOmpFormRequest({ type: "extension_ui_request", id: "form", method: "form", html });

describe("omp forms", () => {
  it("answers a lone checkbox with one value and a group with a list", () => {
    const [lone, group] = read(`<form>
      <label><input type="checkbox" name="tests" value="yes"> Run the tests</label>
      <fieldset><legend>Parts</legend><label><input type="checkbox" name="parts" value="a"> A</label><label><input type="checkbox" name="parts" value="b"> B</label></fieldset>
    </form>`);
    expect(lone).toEqual({ name: "tests", kind: "checkbox", label: "Run the tests", options: [{ value: "yes", label: "Run the tests" }], required: false });
    expect(ompFieldAnswer(lone!, { options: [0], text: "ignored" }, "")).toBe("yes");
    expect(ompFieldAnswer(lone!, { options: [] }, "")).toBeUndefined();
    expect(group).toMatchObject({ label: "Parts", list: true, other: true });
    expect(ompFieldAnswer(group!, { options: [0, 1], text: " c " }, "")).toEqual(["a", "b", "c"]);
    expect(ompFieldAnswer(group!, { options: [] }, "")).toEqual([]);
    expect(ompFieldAnswer(group!, undefined, "B, new")).toEqual(["b", "new"]);
  });

  it("takes an own answer only where omp takes one", () => {
    const [size, radio, own] = read(`<form>
      <label>Size <select name="size"><option value="">Any</option><option value="s">Small</option><option value="x" disabled>None left</option></select></label>
      <p>Which database?</p><label><input type="radio" name="db" value="pg"> PostgreSQL</label><label><input type="radio" name="db" value="lite"> SQLite</label>
      <p>Which queue?</p><label><input type="radio" name="queue" value="redis"> Redis</label><label><input type="radio" name="queue" value="own"> Other (say which)</label>
    </form>`);
    expect(size).toEqual({ name: "size", kind: "select", label: "Size", options: [{ value: "", label: "Any", checked: true }, { value: "s", label: "Small" }], required: false });
    expect(ompFieldAnswer(size!, { options: [], text: "XL" }, "")).toBeUndefined();
    expect(ompFieldAnswer(size!, { options: [0] }, "")).toBe("");
    expect(radio).toMatchObject({ label: "Which database?", other: true });
    expect(radio).not.toHaveProperty("context");
    expect(ompFieldAnswer(radio!, { options: [], text: "MySQL" }, "")).toBe("MySQL");
    expect(own).toMatchObject({ label: "Which queue?" });
    expect(own).not.toHaveProperty("other");
  });

  it("shows the text around a field and what is already picked", () => {
    const [store, note] = read(`<form>
      <h2>Storage</h2><p>The load test found <b>two</b> limits:<br>reads &amp; writes.</p><ul><li>SQLite: 400/s</li><li>Redis: 9000/s</li></ul>
      <table><tr><th>Store</th><th>Cost</th></tr><tr><td>Redis</td><td>a|b</td></tr></table><pre><code>store = open()
run(\`x\`)</code></pre>
      <p>Which store?</p>
      <label><input type="radio" name="store" value="sqlite"> SQLite</label> <p>Needs a server:</p> <label><input type="radio" name="store" value="redis" checked> Redis</label>
      <p>Anything else?</p><textarea name="note" placeholder="Optional">
As discussed</textarea>
      <p>Thank you.</p><script>var x</script><button>Send</button>
    </form><p>outside</p>`);
    expect(store).toMatchObject({ label: "Which store?", options: [{ value: "sqlite", label: "SQLite" }, { value: "redis", label: "Redis", checked: true }] });
    expect(store!.context).toBe([
      "Storage", "The load test found two limits:  \nreads & writes.", "- SQLite: 400/s\n- Redis: 9000/s",
      "| Store | Cost |\n| --- | --- |\n| Redis | a\\|b |", "```\nstore = open()\nrun(`x`)\n```", "Needs a server:",
    ].join("\n\n"));
    expect(note).toEqual({ name: "note", kind: "textarea", label: "Anything else?", context: "Thank you.", placeholder: "Optional", prefill: "As discussed", options: [], required: false });
  });

  it("asks with the legend and shows the text below it", () => {
    const fields = read(`<form><p>Two things.</p><fieldset><legend>Where to keep sessions</legend><p>Redis needs a server.</p>
      <label><input type="radio" name="store" value="a" checked> SQLite</label><label><input type="radio" name="store" value="b"> Redis</label>
      <p>How long?</p><input name="days"></fieldset></form>`);
    expect(fields.map(({ label, context }) => [label, context])).toEqual([["Where to keep sessions", "Two things.\n\nRedis needs a server."], ["How long?", undefined]]);
  });

  it("reads the cards of a deck as yes/no questions", () => {
    const cards = read(`<form><p>Which findings should I fix?</p><booldeck yes="Fix" no="Ignore">
      <card name="n_plus_one"><p>N+1 queries in /orders</p><p>Seen twice.</p></card>
      <card name="badge" no="Later"><img src="badge.png" alt="Badge after logout"></card>
    </booldeck></form>`);
    expect(cards).toEqual([
      { name: "n_plus_one", kind: "card", label: "N+1 queries in /orders", context: "Which findings should I fix?\n\nSeen twice.", options: [{ value: "true", label: "Fix" }, { value: "false", label: "Ignore" }], required: false },
      { name: "badge", kind: "card", label: "Badge after logout", options: [{ value: "true", label: "Fix" }, { value: "false", label: "Later" }], required: false },
    ]);
    expect([{ options: [0] }, { options: [1] }, { options: [] }].map(picked => ompFieldAnswer(cards[0]!, picked, ""))).toEqual([true, false, undefined]);
  });

  it("names the controls of a table by its rows and columns", () => {
    const [rows, first, second, name] = read(`<form><p>Which one?</p><table><tr><th></th><th>Store</th><th>Speed</th></tr>
      <tr><td><input type="radio" name="store" value="pg"></td><td>PostgreSQL</td><td>fast</td></tr><tr><td><input type="radio" name="store" value="lite"></td><td>SQLite</td><td>small</td></tr></table>
      <table><tr><th>Finding</th><th>Fix</th><th>Skip</th></tr>
      <tr><td>Leak</td><td><input type="radio" name="leak" value="fix"></td><td><input type="radio" name="leak" value="skip"></td></tr>
      <tr><td>Typo</td><td><input type="radio" name="typo" value="fix"></td><td><input type="radio" name="typo" value="skip"></td></tr></table>
      <table><tr><td>Your name</td><td><input name="who"></td></tr></table></form>`);
    expect(rows).toMatchObject({ label: "Which one?", options: [{ label: "PostgreSQL · fast" }, { label: "SQLite · small" }] });
    expect(first).toMatchObject({ name: "leak", label: "Leak", options: [{ label: "Fix" }, { label: "Skip" }] });
    expect(second).toMatchObject({ name: "typo", label: "Typo" });
    expect(name).toMatchObject({ name: "who", label: "Your name" });
  });

  it("shows what is picked beforehand, under a title in the reader's language", async () => {
    const cards: unknown[] = [], stop = new AbortController();
    const channel = { profile: "gateway", send: async (_to: string, input: { card?: unknown }) => { cards.push(input.card); return { messageId: "card" }; }, updateCard: async () => {}, recallMessage: async () => {} };
    const questions = [{ question: "Which mode?", options: [{ label: "Fast" }, { label: "Careful", selected: true }] }, { question: "Which parts?", multiSelect: true, options: [{ label: "A", selected: true }, "B"] }];
    const asked = withChannelProfile("gateway", () => requestCoreApproval({
      channel: channel as never, runtime: createCoreServiceRuntime(), chatId: "fixture", abortSignal: stop.signal, locale: "zh",
      request: { engine: "omp", toolName: "AskUserQuestion", toolInput: { questions } },
    }));
    await vi.waitFor(() => expect(cards).toHaveLength(1));
    const card = JSON.stringify(cards[0]);
    expect(card).toContain('"initial_option":"1"');
    expect(card).toContain('"initial_options":["0"]');
    expect(card).toContain('{"label":"Careful","selected":true}');
    expect(card).toContain('"header":"问题"');
    stop.abort();
    await asked.catch(() => undefined);
  });
});
