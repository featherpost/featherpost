// Bundles the admin JavaScript and CSS into web/dist/.
import { build } from "esbuild";

await build({
  entryPoints: ["src/admin.js", "src/editor.js", "src/editor.css"],
  outdir: "dist",
  bundle: true,
  minify: true,
  target: "es2020",
  format: "iife",
  legalComments: "none",
  logLevel: "info",
});
