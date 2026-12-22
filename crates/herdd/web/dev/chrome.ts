// Finding and starting headless Chrome for dev/browser-check.ts and e2e/run.ts.
//
// CHROME names the binary when it is not in a usual place. In a container (running as root,
// or with CI or a container variable set) Chrome needs --no-sandbox, and a small /dev/shm
// needs --disable-dev-shm-usage; both are added there. CHROME_FLAGS adds more, split on spaces.

import { existsSync, mkdirSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { homedir } from "node:os";

/** Playwright's bundled Chromium, newest first, when one is installed. */
function playwrightChromes(): string[] {
  const roots = [process.env.PLAYWRIGHT_BROWSERS_PATH, join(homedir(), ".cache/ms-playwright"), join(homedir(), "Library/Caches/ms-playwright")].filter(Boolean) as string[];
  const out: string[] = [];
  for (const root of roots) {
    let dirs: string[] = [];
    try { dirs = readdirSync(root).filter(d => d.startsWith("chromium")).sort().reverse(); } catch { continue; }
    for (const d of dirs) {
      out.push(join(root, d, "chrome-linux/chrome"), join(root, d, "chrome-linux64/chrome"),
        join(root, d, "chrome-mac/Chromium.app/Contents/MacOS/Chromium"), join(root, d, "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"));
    }
  }
  return out;
}

/** The Chrome binary to use, or null with none found. */
export function findChrome(): string | null {
  const candidates = [
    process.env.CHROME,
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/snap/bin/chromium",
    ...playwrightChromes(),
  ].filter(Boolean) as string[];
  return candidates.find(p => existsSync(p)) || null;
}

/** True where Chrome's sandbox cannot start: as root, or in CI or a container. */
export function inContainer(): boolean {
  if (process.getuid?.() === 0) return true;
  if (["CI", "CODESPACES", "GITPOD_WORKSPACE_ID", "REMOTE_CONTAINERS", "container"].some(k => process.env[k])) return true;
  return existsSync("/.dockerenv") || existsSync("/run/.containerenv");
}

/** The command line for headless Chrome with DevTools on a free port and its own profile. */
export function chromeArgs(chrome: string, profile: string): string[] {
  // The checks keep the profile and Chrome's log side by side (target/ on a fresh clone):
  // without the folder, opening the log fails as a misleading ENOENT on Chrome itself.
  mkdirSync(dirname(profile), { recursive: true });
  const extra = inContainer() ? ["--no-sandbox", "--disable-dev-shm-usage"] : [];
  const user = (process.env.CHROME_FLAGS || "").split(/\s+/).filter(Boolean);
  return [chrome, "--headless=new", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run", "--no-default-browser-check", "--hide-scrollbars", ...extra, ...user, "about:blank"];
}

/** What to tell someone whose Chrome did not open its DevTools port. */
export function chromeHelp(stderr: string): string {
  const tail = stderr.trim().split("\n").slice(-6).join("\n");
  return "Chrome did not start" + (tail ? ":\n" + tail : ".") +
    "\nIn a container, install Chromium (for example `apt-get install -y chromium`) and set CHROME if it is not found." +
    " --no-sandbox and --disable-dev-shm-usage are added as root or in CI; CHROME_FLAGS adds more.";
}
