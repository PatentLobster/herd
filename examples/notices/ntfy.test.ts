// The ntfy example refuses a topic anyone could guess, and posts with a long random one. A fake
// curl and jq stand in for the real ones, so nothing leaves the machine.
//
//   bun test examples/

import { afterAll, expect, test } from "bun:test";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SCRIPT = join(import.meta.dir, "ntfy.sh");
const bin = mkdtempSync(join(tmpdir(), "herd-ntfy-"));
const posted = join(bin, "posted");
writeFileSync(join(bin, "jq"), "#!/bin/sh\ncat >/dev/null\necho x\n", { mode: 0o755 });
writeFileSync(join(bin, "curl"), `#!/bin/sh\ncat > '${posted}'\n`, { mode: 0o755 });
afterAll(() => rmSync(bin, { recursive: true, force: true }));

function run(topic: string) {
  rmSync(posted, { force: true });
  const r = Bun.spawnSync(["sh", SCRIPT, "https://ntfy.example.org", topic], {
    stdin: Buffer.from(JSON.stringify({ kind: "review", text: "a notice" })),
    env: { PATH: `${bin}:/usr/bin:/bin` },
  });
  return { code: r.exitCode, err: r.stderr.toString(), posted: existsSync(posted) };
}

test("the example's placeholder topic posts nothing", () => {
  const r = run("a-long-random-topic");
  expect(r.code).toBe(2);
  expect(r.err).toContain("openssl rand -hex 16");
  expect(r.posted).toBe(false);
});

test("a topic shorter than 20 characters posts nothing", () => {
  expect(run("herd-notices").posted).toBe(false);
  expect(run("0123456789abcdef012").code).toBe(2);
});

test("a long random topic posts the notice", () => {
  const r = run("6f1c0e9a4b7d2385c1e0f4a9b8d7c6e5");
  expect(r.code).toBe(0);
  expect(r.posted).toBe(true);
});
