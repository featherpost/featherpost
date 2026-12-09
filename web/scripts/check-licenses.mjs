// Fails when a package that can reach dist/ has a licence outside the allowlist.
import { readFileSync } from "node:fs";

const ALLOWED = new Set(["MIT", "ISC", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD"]);
// Build tools that never reach dist/.
const BUILD_ONLY = /^node_modules\/(@esbuild\/[^/]+|esbuild)$/;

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
    if (info.dev && BUILD_ONLY.test(path)) continue;
    if (!isAllowed(info.license)) bad.push(`${path}: ${info.license ?? "no license"}`);
  }
  return bad;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const lock = JSON.parse(readFileSync(new URL("../package-lock.json", import.meta.url)));
  const bad = check(lock);
  if (bad.length > 0) {
    console.error("Disallowed licences:\n" + bad.join("\n"));
    process.exit(1);
  }
  console.log("Licences OK");
}
