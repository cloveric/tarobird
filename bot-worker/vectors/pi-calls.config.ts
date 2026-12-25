/**
 * Records what the original Pi modules answer to every call the TypeScript
 * tests make, so the Rust port is compared on all of their inputs.
 *
 *     PATH=<node only> npx vitest run --config bot-worker/vectors/pi-calls.config.ts
 *
 * The tests run unchanged (their processes are scripted fakes); only their
 * imports of the listed modules go through `wrap` in `pi-calls.ts`. Each test
 * file leaves one part in `PI_CALLS_DIR`; `pi-calls-join.ts` puts them together
 * and adds cases of its own. One test of `pi-provider-errors` that needs the
 * client's packages fails; its calls are recorded all the same.
 */
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

const root = fileURLToPath(new URL("../../", import.meta.url));
const recorder = fileURLToPath(new URL("./pi-calls.ts", import.meta.url));
/** Module → functions whose calls are recorded. */
const RECORDED: Record<string, string[]> = {
  "pi-rpc-protocol": ["classifyPiError", "encodePiRecord", "isPiPlaceholderModel", "parsePiFrame", "parsePiSlashCommand", "piDisplayText", "piProviderFailure", "samePiModel", "sanitizePiErrorText", "toPiModelRef", "piClip"],
  "pi-turn-mapper": ["addPiUsage", "piUsageCostBreakdown", "piToolResultText", "piImageMimeType", "piSkippedImagesNotice", "piQuestionWithDetail", "piDialogQuestion", "piDialogResponse", "piNativeTree", "piUserEntryText", "piMessageText", "PiTurnMapper"],
  "pi-question-identity": ["piQuestionText", "piQuestionSelection", "piLabelAnswer", "piLabelValue"],
  "pi-session-store": ["isSafePiSessionId", "piWorkspaceCwd", "samePiWorkspace", "piNativeSessionDir", "piBotDefaultFingerprint"],
  "pi-bridge-host": ["escapePiConfigLiteral"],
  "pi-native-commands": ["piBuiltinYieldsToSessionCommand", "runPiNativeCommand"],
};

export default defineConfig({
  root,
  plugins: [{
    name: "record-pi-calls",
    enforce: "pre",
    resolveId(source, importer) {
      // Only the client's Markdown reader is not installed here; what the tests ask of it is not recorded.
      if (source.endsWith("/client/src/markdown-parser.js")) return "\0no-markdown";
      const name = /src\/codex\/(pi-[a-z-]+)\.js$/.exec(source)?.[1];
      if (!name || !RECORDED[name] || !importer || !path.relative(path.join(root, "tests"), importer.split("?")[0]).match(/^[^/]+\.test\.ts$/)) return;
      return `\0recorded:${name}`;
    },
    load(id) {
      if (id === "\0no-markdown") return "export const parseMarkdownSyntax = () => { throw new Error('not recorded'); };";
      const name = id.startsWith("\0recorded:") ? id.slice(10) : undefined;
      if (!name) return;
      const file = JSON.stringify(path.join(root, "src/codex", `${name}.ts`));
      return [`import * as real from ${file};`, `import { wrap } from ${JSON.stringify(recorder)};`, `export * from ${file};`,
        ...RECORDED[name].map(entry => `export const ${entry} = wrap(${JSON.stringify(entry)}, real.${entry});`)].join("\n");
    },
  }],
  test: {
    include: ["tests/pi-rpc-protocol.test.ts", "tests/pi-turn-mapper.test.ts", "tests/pi-question-identity.test.ts", "tests/pi-session-store.test.ts", "tests/pi-native-commands.test.ts", "tests/pi-command-edge-cases.test.ts", "tests/pi-provider-errors.test.ts", "tests/pi-bridge.test.ts"],
    setupFiles: ["./tests/setup-instance-env.ts", "./tests/setup-tmpdir.ts", "./tests/setup-gateway-guard.ts", recorder],
  },
});
