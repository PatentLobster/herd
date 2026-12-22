// Builds board v2 (React and TypeScript, src/) into one ES module, ../v2.js, which herdd embeds
// and serves at /v2.js. The bundle is checked in, so building herd needs no Bun.
//
//   bun crates/herdd/web/v2/build.ts            writes crates/herdd/web/v2.js
//   bun crates/herdd/web/v2/build.ts --check    fails when v2.js is not a fresh build
//
// The output depends on the Bun version: package.json pins it (`packageManager`), and the
// check says so when another one runs.

import { join } from "node:path";

const HERE = import.meta.dir;
export const OUT = join(HERE, "..", "v2.js");

/** The Bun version package.json pins, e.g. "1.3.14". */
export async function pinnedBun(): Promise<string> {
  const pkg = await Bun.file(join(HERE, "package.json")).json();
  return String(pkg.packageManager || "").replace(/^bun@/, "");
}

export async function build(): Promise<string> {
  const r = await Bun.build({
    entrypoints: [join(HERE, "src/main.tsx")],
    target: "browser",
    format: "esm",
    minify: true,
    define: { "process.env.NODE_ENV": '"production"' },
  });
  if (!r.success || r.outputs.length !== 1) throw new Error("bun build failed: " + r.logs.join("\n"));
  return r.outputs[0]!.text();
}

if (import.meta.main) {
  const want = await pinnedBun();
  if (want && Bun.version !== want) console.warn(`[v2] package.json pins Bun ${want}; this is ${Bun.version}: the bundle may differ from the checked-in one`);
  const fresh = await build();
  if (process.argv.includes("--check")) {
    const disk = await Bun.file(OUT).text().catch(() => "");
    if (disk !== fresh) { console.error("crates/herdd/web/v2.js is not a fresh build: run bun crates/herdd/web/v2/build.ts"); process.exit(1); }
    console.log("crates/herdd/web/v2.js matches a fresh build");
  } else {
    await Bun.write(OUT, fresh);
    console.log(`wrote ${OUT}: ${fresh.length} bytes, ${Bun.gzipSync(Buffer.from(fresh)).length} gzip`);
  }
}
