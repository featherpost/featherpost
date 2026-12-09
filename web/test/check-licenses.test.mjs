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
