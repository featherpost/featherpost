import { test } from "node:test";
import assert from "node:assert/strict";
import { check, isAllowed } from "../scripts/check-licenses.mjs";

test("allows the permitted licences and OR expressions", () => {
  for (const l of ["MIT", "ISC", "Apache-2.0", "BSD-3-Clause", "(MIT OR GPL-3.0)", "GPL-3.0 OR Apache-2.0"]) {
    assert.ok(isAllowed(l), l);
  }
  for (const l of ["GPL-3.0", "AGPL-3.0", "MIT AND GPL-3.0", undefined]) {
    assert.ok(!isAllowed(l), String(l));
  }
});

test("skips any package npm marks dev (reachable only from devDependencies)", () => {
  const lock = {
    packages: {
      "": { name: "x" },
      "node_modules/some-build-tool": { license: "GPL-3.0", dev: true },
      "node_modules/shipped": { license: "GPL-3.0", devOptional: true },
    },
  };
  // `devOptional` is also reachable from an optional runtime dependency: checked.
  assert.deepEqual(check(lock), ["node_modules/shipped: GPL-3.0"]);
});

test("skips the root and build-only dev packages", () => {
  const lock = {
    packages: {
      "": { name: "x" },
      "node_modules/esbuild": { license: "MIT", dev: true },
      "node_modules/@esbuild/darwin-arm64": { license: "GPL-3.0", dev: true },
      "node_modules/bad": { license: "GPL-3.0" },
    },
  };
  assert.deepEqual(check(lock), ["node_modules/bad: GPL-3.0"]);
});

test("the script exits 1 on a disallowed licence, also from a path with spaces", async () => {
  const { spawnSync } = await import("node:child_process");
  const { mkdtempSync, mkdirSync, copyFileSync, writeFileSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const dir = join(mkdtempSync(join(tmpdir(), "fp lic ")), "a b");
  mkdirSync(dir);
  const script = join(dir, "check-licenses.mjs");
  copyFileSync(new URL("../scripts/check-licenses.mjs", import.meta.url), script);
  const lock = (license) => {
    const path = join(dir, `lock-${license}.json`);
    writeFileSync(path, JSON.stringify({ packages: { "": {}, "node_modules/x": { license } } }));
    return path;
  };
  const bad = spawnSync(process.execPath, [script, lock("GPL-3.0")]);
  assert.equal(bad.status, 1);
  const good = spawnSync(process.execPath, [script, lock("MIT")]);
  assert.equal(good.status, 0);
});
