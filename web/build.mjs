// Bundles the admin JavaScript and CSS into web/dist/.
import { build } from "esbuild";
import { options } from "./build-options.mjs";

await build(options);
