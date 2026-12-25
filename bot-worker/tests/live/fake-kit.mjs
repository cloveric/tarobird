// What the stand-in engine programs share: their log, and the parts of the
// scenarios of fake-codex.mjs that do not depend on how an engine talks.
import { appendFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const folder = path.dirname(fileURLToPath(import.meta.url));
/** The name this program was copied to, e.g. `kimi`. */
export const engine = path.basename(process.argv[1], ".mjs");
export const log = entry => appendFileSync(path.join(folder, `${engine}.log`), JSON.stringify({ ...entry, process: process.pid }) + "\n");
/** How this program was started, with every variable a shell does not set itself. */
export const logStart = () => log({
  spawn: process.argv.slice(2), cwd: process.cwd(),
  env: Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(?:_|PWD|OLDPWD|SHLVL|TMPDIR|__CF\w*)$/u.test(name)).sort(([a], [b]) => a < b ? -1 : 1)),
});
export const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
export const words = text => text.split(/(?<=\s)/u);
export const scenarioOf = text => /\[\[([a-z-]+)\]\]/u.exec(text)?.[1] ?? "plain";
/** The last line a person wrote, without the wrapping, the paths and the identifiers around it. */
export const echo = text => `Echo: ${text.split("\n").filter(line => line && !/^<\/?\w+/u.test(line) && !line.includes(folder.slice(0, -4)) && !line.includes("--context-message")).at(-1)?.slice(0, 80)}`;
export const longText = () => Array.from({ length: 700 }, (_, index) => `Line ${index + 1} of a long answer with some 中文 and emoji 🎉.`).join("\n");
/** What an engine thinks, in the pieces in which it arrives: nothing says that
 * they belong together, except that they follow one another. */
export const thoughts = ["Looking around ", "the folder ", "for ", "the notes."];
/** Hands over an output line by line, as much of it as there is by then, and
 * stays at work long enough for a card to show it. */
export async function grow(output, show) {
  let sofar = "";
  for (const line of output.split(/(?<=\n)/u)) { sofar += line; show(sofar, line); await wait(20); }
  await wait(600);
}
export const tableText = "Done. The notes have **two** lines now.\n\n| a | b |\n| - | - |\n| 1 | 2 |\n";

/** What an engine does with the App's own tools, when it is given them: one that
 * explains, one that sends a file, one that cannot and one that shows a widget. */
export const appCalls = () => {
  const file = path.join(process.cwd(), "report.txt");
  writeFileSync(file, "report\n".repeat(40));
  return [
    ["app_capability", { topic: "files" }], ["app_send_file", { path: file, kind: "file", caption: "The report" }], ["app_send_file", { path: `${file}.none`, kind: "file" }],
    ["app_show_widget", { title: "Two", summary: "One and one", html: "<p>1 + 1 = 2</p>" }], ["app_send_file", { nonsense: true }],
  ];
};

/** Answers that only need text and a file; undefined for the other scenarios. */
export function plainAnswer(scenario, text) {
  switch (scenario) {
    case "long": return longText();
    case "file": {
      const file = path.join(process.cwd(), "report.txt");
      writeFileSync(file, "report\n".repeat(40));
      return `Here is the report.\n\n[send-file:${file}]`;
    }
    case "image": {
      const file = path.join(process.cwd(), "dot.png");
      writeFileSync(file, Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64"));
      return `A dot:\n\n[send-image:${file}]`;
    }
    case "choice": return "Please choose.\n\n```tool-call\n" + JSON.stringify({ name: "send.choice", payload: { question: "Which one?", options: ["First", "Second"] } }) + "\n```";
    case "plain": case "tool-call": return echo(text);
    default: return undefined;
  }
}
