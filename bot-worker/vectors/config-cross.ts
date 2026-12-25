// The original at work on a Bot's config.json while the Rust test
// `shares_the_file_with_the_original` (crates/config/src/settings_tests.rs)
// changes it too. Usage: tsx bot-worker/vectors/config-cross.ts <state dir> <rounds>
import "./config-lib.js";

const [root, rounds] = [process.argv[2]!, Number(process.argv[3])];
const { updateInstanceConfig } = await import("../../src/state/instance-config.js"), { permissionSettings } = await import("../../src/runtime/permissions-settings.js");
for (let round = 1; round <= rounds; round++) {
  await updateInstanceConfig(root, config => { config.originalRounds = ((config.originalRounds as number | undefined) ?? 0) + 1; });
  // Another process may change the permissions' revision only through its own choice, and none does.
  const before = await permissionSettings(root, "codex", 0);
  if (!before.ok) throw new Error(before.error);
  const saved = await permissionSettings(root, "codex", 0, { revision: before.settings.revision, choice: round % 2 ? "normal" : "bypass" });
  if (!saved.ok) throw new Error(saved.error);
}
