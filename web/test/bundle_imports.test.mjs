import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

// The licence check skips devDependencies, so everything the bundle imports
// must be a (licence-checked) dependency.
const root = fileURLToPath(new URL("..", import.meta.url));
const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));

function sources(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? sources(join(dir, e.name)) : e.name.endsWith(".js") ? [join(dir, e.name)] : [],
  );
}

/** `@scope/name` or `name` of a bare import specifier. */
export function packageName(specifier) {
  const parts = specifier.split("/");
  return specifier.startsWith("@") ? parts.slice(0, 2).join("/") : parts[0];
}

test("src/ imports only packages listed in dependencies", () => {
  const deps = new Set(Object.keys(pkg.dependencies ?? {}));
  const missing = [];
  for (const file of sources(join(root, "src"))) {
    const text = readFileSync(file, "utf8");
    for (const [, spec] of text.matchAll(/\bfrom\s+["']([^"'.][^"']*)["']|\bimport\s*\(?\s*["']([^"'.][^"']*)["']/g)) {
      if (spec && !deps.has(packageName(spec))) missing.push(`${file}: ${spec}`);
    }
  }
  assert.deepEqual(missing, []);
});

test("packageName handles scoped and deep specifiers", () => {
  assert.equal(packageName("@tiptap/core"), "@tiptap/core");
  assert.equal(packageName("@tiptap/pm/state"), "@tiptap/pm");
  assert.equal(packageName("esbuild"), "esbuild");
});
