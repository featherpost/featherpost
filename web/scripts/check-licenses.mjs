// Fails when a package that can reach dist/ has a licence outside the allowlist.
import { readFileSync, realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

const ALLOWED = new Set(["MIT", "ISC", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD"]);
// Build-only packages are derived from the lockfile: npm marks `dev: true`
// on a package reachable only from devDependencies (esbuild and its
// platform binaries). Those never reach dist/: everything bundled is in
// dependencies, which test/bundle_imports.test.mjs enforces. `devOptional`
// packages are also reachable from runtime dependencies, so they are checked.

export function isAllowed(license) {
  if (typeof license !== "string") return false;
  return license
    .replace(/[()]/g, " ")
    .split(/\s+OR\s+/)
    .some((part) => ALLOWED.has(part.trim()));
}

export function check(lock) {
  const bad = [];
  for (const [path, info] of Object.entries(lock.packages ?? {})) {
    if (path === "") continue;
    if (info.dev === true) continue;
    if (!isAllowed(info.license)) bad.push(`${path}: ${info.license ?? "no license"}`);
  }
  return bad;
}

const isMain =
  process.argv[1] !== undefined &&
  fileURLToPath(import.meta.url) === realpathSync(process.argv[1]);

if (isMain) {
  // An optional argument names another lockfile (used by the tests).
  const lockPath =
    process.argv[2] ?? fileURLToPath(new URL("../package-lock.json", import.meta.url));
  const lock = JSON.parse(readFileSync(lockPath, "utf8"));
  const bad = check(lock);
  if (bad.length > 0) {
    console.error("Disallowed licences:\n" + bad.join("\n"));
    process.exit(1);
  }
  console.log("Licences OK");
}
