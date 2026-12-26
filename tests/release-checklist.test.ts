import { readFile } from "node:fs/promises";
import path from "node:path";

import { describe, expect, it } from "vitest";
import { parse } from "yaml";

describe("release checklist", () => {
  it("defines independent product and forbids retired fleet release actions", async () => {
    const checklist = await readFile(path.join(process.cwd(), "docs/release-checklist.md"), "utf8");

    expect(checklist).toContain("GitHub Release");
    expect(checklist).toContain("Retired Telegram/Lark adapters are not shipped");
    expect(checklist).toContain("Do not restart old fleets or migrate their data");
    expect(checklist).toContain("never reinstall the retired SDK");
    expect(checklist).toContain("npm run pack:standalone");
    expect(checklist).toContain("Do not call a release complete");
    expect(checklist).toContain("external package-registry publishing");
  });

  it("preserves the verified CLI for the canonical page while publishing the DMG with the Mac update", async () => {
    const workflow = await readFile(path.join(process.cwd(), ".github/workflows/macos-updates.yml"), "utf8");
    expect(workflow).toContain("verify-standalone-package.mjs");
    const steps = parse(workflow).jobs["publish-private-update"].steps as { run?: string }[];
    const publish = steps.map(step => step.run ?? "").join("\n");
    expect(publish).toContain('test -s "test-results/macos-extra/$cli"');
    expect(publish).toContain('--file "test-results/macos-extra/$dmg"');
    expect(publish).not.toContain("macos-extra/*");
    expect(publish.match(/--file\b/g)).toHaveLength(1);
  });

  it("keeps package metadata out of registry publishing", async () => {
    const packageJson = JSON.parse(await readFile(path.join(process.cwd(), "package.json"), "utf8")) as {
      private?: boolean;
      bin?: Record<string, string>;
      files?: string[];
      publishConfig?: { access?: string };
    };

    expect(packageJson.private).toBe(true);
    expect(packageJson.bin).toEqual({ tarobot: "bin/tarobot.mjs", tarobird: "bin/tarobot.mjs" });
    expect(packageJson.files).toContain("bin");
    expect(packageJson.files).toContain("dist/src");
    expect(packageJson.files).not.toContain("adapters");
    expect(packageJson.publishConfig).toBeUndefined();
  });

  it("keeps package and lockfile release versions aligned", async () => {
    const [packageJson, packageLock] = await Promise.all([
      readFile(path.join(process.cwd(), "package.json"), "utf8").then((raw) => JSON.parse(raw) as { version?: string }),
      readFile(path.join(process.cwd(), "package-lock.json"), "utf8").then((raw) => JSON.parse(raw) as {
        version?: string;
        packages?: Record<string, { version?: string }>;
      }),
    ]);

    expect(packageLock.version).toBe(packageJson.version);
    expect(packageLock.packages?.[""]?.version).toBe(packageJson.version);
  });
});

it("collects every CLI worker before packing and rechecks the renamed tarball", async () => {
  const { targets } = await import("../scripts/verify-standalone-workers.mjs");
  const { jobs } = parse(await readFile(".github/workflows/macos-updates.yml", "utf8"));
  const build = jobs["cli-worker"];
  expect(build.strategy.matrix.include.map((row: { target: string }) => row.target).sort()).toEqual(targets);
  expect(build.steps.some((step: { run?: string }) => step.run?.includes("node scripts/standalone-workers.mjs"))).toBe(true);
  expect(jobs.macos.needs).toContain("cli-worker");
  const actions = jobs.macos.steps.map((step: { run?: string; uses?: string }) => step.run ?? step.uses).join("\n");
  let offset = 0;
  for (const command of ["actions/download-artifact", "node scripts/package-standalone.mjs", "npm ci --omit=dev --prefix dist/standalone-package",
    "npm pack --pack-destination", "release-artifact-names.mjs --kind cli", "tar -xzf", 'verify-standalone-package.mjs "$RUNNER_TEMP/tarobot-cli-extracted/package"']) {
    const at = actions.indexOf(command, offset);
    expect(at, command).toBeGreaterThanOrEqual(offset);
    offset = at + command.length;
  }
});
