// Records which texts the parsers of src/core/commands.ts and of the shared
// commands take for a command, and what they read from it. Run with
// `npx tsx bot-worker/vectors/commands-parse.ts`; replayed by
// crates/core/src/commands/tests/parse_vectors.rs.
import { writeFileSync } from "node:fs";

import { isLarkAccountCommand } from "../../src/core/account-card.js";
import { isCoreConfigCommand } from "../../src/core/config-card.js";
import { parseAntigravityLocalCommand } from "../../src/core/shared/antigravity-commands.js";
import { isCronCommand } from "../../src/core/shared/cron-commands.js";
import { loadCommands, pick, random } from "./commands-lib.js";

const { commands } = await loadCommands();
const engines = ["claude", "codex", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"];

const readers: Record<string, (text: string) => unknown> = {
  help: commands.isHelpCommand!, status: commands.isStatusCommand!, usage: commands.isUsageCommand!,
  model: commands.parseCoreModelCommand!, effort: commands.parseCoreEffortCommand!, fast: commands.parseCoreFastCommand!,
  stream: commands.parseCoreStreamCommand!, timeout: commands.parseCoreTimeoutCommand!, steer: commands.parseCoreSteerCommand!,
  isBg: commands.isCoreBgCommand!, bg: commands.parseCoreBgCommand!, engine: commands.parseCoreEngineCommand!, yolo: commands.parseCoreYoloCommand!,
  newGroup: commands.parseCoreNewGroupCommand!, control: commands.isCoreGoalControlCommand!, restart: commands.isRestartCommand!, stop: commands.isStopCommand!,
  group: commands.isGroupCommand!, access: text => commands.isCoreInviteRemoveCommand!(text) ? commands.extractCoreInviteRemoveCommandName!(text) : null,
  local: commands.isCoreLocalEngineCommand!, cron: isCronCommand, automation: parseAntigravityLocalCommand, account: isLarkAccountCommand, config: isCoreConfigCommand,
};

const words = ["/help", "/start", "/status", "/usage", "/model", "/effort", "/fast", "/stream", "/timeout", "/steer", "/bg", "/engine", "/yolo", "/newgroup", "/newtopic", "/goal",
  "/restart", "/stop", "/group", "/invite", "/remove", "/compact", "/context", "/ultrareview", "/swarm", "/cron", "/automation", "/account", "/config", "/code-review", "/resume", "/unknown"];
const spaces = [" ", " ", " ", "  ", "\t", "\n", "\r\n", "\u00a0", "\u3000", "\u2028", "\ufeff", "\u200b", ""];
const mentions = ["", "", "", "@bot", "@Bot_1.a-b", "@机器人", "@", "_x", ".x", "-x", "s", "！", "，"];
const args = ["on", "off", "ON", "status", "Status", "killall", "kill 42", "kill  0042", "KILL 7", "kill -1", "kill 99999999999999999999", "kill x", "list", "claude", "codex cli", "gpt-6.3 sol", "high", "XHIGH", "İstanbul", "ΑΣ", "ẞ",
  "topic 计划", "--topic  名字", "Topic", "topics x", "项目　讨论", "clear", "stop", "off now", "reset", "none", "cancel", "pause", "resume", "pause it", "Resume\nnow", "edit", "edit 新目标", "edit --budget 5k", "edit -b=2m go", "edit --unbounded",
  "--budget 10k 写完报告", "--budget=1.5M finish\nthis", "-b 1_000,000 x", "-b 0 x", "-b 0.5 x", "-b 1.0001k x", "-b 9007199254740991 x", "-b 9007199254740993 x", "-b", "--budget", "--budget=", "--unbounded", "--unbounded go", "--NO-BUDGET go", "--unboundedx go", "--budgetx 5 y",
  "多写测试", "実装を終える", "Закончить отчёт", "🎯 aim 👩‍👩‍👧", "@someone", "\u00a0x\u00a0", "30", "unlimited", "`x`", "[x]"];
const texts = new Set<string>(["", " ", "/", "//", "hello", "帮我 /status", "/ status", "／status", "/ｓｔａｔｕｓ", "/STATUS", "/ſtatus", "/ſtop", "/\u212aompact", "/bg\u0000", "\ufeff/status\ufeff", "\u200b/status", "/status\u200b"]);
for (const word of words) {
  for (const mention of new Set(mentions)) texts.add(word + mention);
  for (const arg of args) texts.add(`${word} ${arg}`);
  texts.add(word.toUpperCase());
}
for (let round = 0; round < 3000; round += 1) {
  const word = random(4) ? pick(words) : pick(words).replace(/[a-z]/g, letter => random(3) ? letter : letter.toUpperCase());
  texts.add(`${random(5) ? "" : pick(spaces)}${word}${pick(mentions)}${random(6) ? pick(spaces) + pick(args) : ""}${random(3) ? "" : pick(spaces) + pick(args)}${random(5) ? "" : pick(spaces)}`);
}
for (const length of [3999, 4000, 4001]) texts.add(`/goal ${"目".repeat(length)}`).add(`/goal edit ${"x".repeat(length)}`).add(`/goal ${"😀".repeat(length / 2 | 0)}${length % 2 ? "x" : ""}`);

const drop = (value: unknown) => value === null || value === false || value === undefined;
const rows = [...texts].map(text => {
  const found: Record<string, unknown> = {};
  for (const [name, read] of Object.entries(readers)) { const value = read(text); if (!drop(value)) found[name] = value; }
  const goals = engines.map(engine => JSON.stringify(commands.parseCoreGoalCommand!(text, engine)));
  if (goals[0] !== "null") found.goal = [...new Set(goals)].map(goal => [engines.filter((_, index) => goals[index] === goal), JSON.parse(goal)]);
  const body = commands.extractCoreMessageBody!(text);
  if (body !== text) found.body = body;
  return [text, found];
});

const context = "\n\n[引用消息]\n> 旧内容";
const bodies = ["/status@bot", " /status@bot now ", "/a.b-c_d@x.y-z rest", "/status@bot,", "/1x@bot", "/x@-bad", `/status@bot${context}`, "看 /status@bot", "@bot /status"].map(text => [text, commands.extractCoreMessageBody!(text)]);
const codes = ["ABC123", "abc123", "ABCDE", "ABCDEFGHJKLM", "ABCDEFGHJKLMN", "AB 123"];
const pairing = [...codes.flatMap(code => [`使用配对码 ${code} 配对`, `请使用配对码　${code}\n配对这个会话`, `Pair this private chat with code ${code}`, `PAIR THIS PRIVATE CHAT WITH CODE  ${code}.`]), "lark access pair ABC123 使用配对码 ABC123 配对", "没有权限", ""]
  .map(text => [text, commands.formatCoreAccessReply!(text)]);

writeFileSync(new URL("commands-parse.json", import.meta.url), `${JSON.stringify({ rows, bodies, pairing })}\n`);
console.log(`${rows.length} texts, ${rows.filter(row => Object.keys(row[1] as object).length).length} with a result; ${bodies.length} bodies, ${pairing.length} access replies`);
