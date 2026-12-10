// esbuild options for the admin bundle; build.mjs runs them, tests check them.
export const options = {
  entryPoints: ["src/admin.js", "src/editor.js", "src/editor.css", "src/import.js"],
  outdir: "dist",
  bundle: true,
  minify: true,
  target: "es2020",
  format: "iife",
  legalComments: "eof",
  logLevel: "info",
};
