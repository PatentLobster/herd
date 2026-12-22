// Board v2, the board at / (and /v2): the frame (top bar, live dot, hash routes) and the
// screens.

import { StrictMode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { Activity } from "./activity";
import { codeRefused } from "./api";
import { CommandBar, isMac, openCommandBar } from "./cmdk";
import { CommandScreen } from "./command";
import { Floor } from "./floor";
import { Banners, Status } from "./frame";
import { Home, useInboxTotal } from "./home";
import { Library } from "./library";
import { Plans } from "./plans";
import { Prs } from "./prs";
import { Settings } from "./settings";
import { Start } from "./start";
import { retrySignIn, start, useStore } from "./store";
import { inboxCount } from "./words";

/** The nav: each screen's route and its label. */
const NAV: [string, string][] = [
  ["home", "Home"],
  ["floor", "Floor"],
  ["plans", "Plans"],
  ["prs", "PRs"],
  ["library", "Library"],
  ["activity", "Activity"],
];
const SETTINGS: [string, string] = ["settings", "Settings"];

function Top() {
  const route = useStore(s => s.route);
  const board = useStore(s => s.board.data);
  const sessions = useStore(s => s.sessions.data);
  const prs = useStore(s => s.prs.data);
  const hidden = useStore(s => (s.settings.data ? s.settings.data.hidden.length : 0));
  const need = useInboxTotal() ?? (board ? inboxCount(board) : null);
  // On a phone the nav scrolls sideways: keep the screen shown in sight (Settings sits last).
  useEffect(() => {
    const a = document.querySelector<HTMLElement>('.nav a[aria-current="page"]');
    const nav = a && a.parentElement;
    if (!a || !nav) return;
    const ar = a.getBoundingClientRect(), nr = nav.getBoundingClientRect();
    if (ar.left < nr.left || ar.right > nr.right) nav.scrollLeft += ar.left + ar.width / 2 - (nr.left + nr.width / 2);
  }, [route]);
  const count = (k: string): { n: number; hot?: boolean; title?: string } | null => {
    if (k === "home" && need != null) return { n: need, hot: need > 0, title: `${need} waiting for you` };
    if (k === "floor" && sessions) return { n: sessions.filter(s => s.state === "live" || s.state === "starting").length, title: "live sessions" };
    if (k === "plans" && board) return { n: board.plans.length, title: "plans" };
    if (k === "prs" && prs && prs.forge !== "off") return { n: prs.prs.length, title: "open PRs" };
    if (k === "settings" && hidden) return { n: hidden, title: `${hidden} ${hidden === 1 ? "repository" : "repositories"} hidden on this computer` };
    return null;
  };
  const link = ([k, label]: [string, string]) => {
    const c = count(k);
    return (
      <a key={k} href={"#" + k} aria-current={route === k ? "page" : undefined}>
        {label}{c ? <sup className={c.hot ? "hot" : undefined} title={c.title}>{c.n}</sup> : null}
      </a>
    );
  };
  return (
    <header className="top"><div className="wrap">
      <a className="brand" href="#floor"><i />herd</a>
      <nav className="nav" aria-label="Screens">
        {NAV.map(link)}
        <span className="gap" />
        {link(SETTINGS)}
      </nav>
      <button className="kbtn" onClick={openCommandBar} aria-keyshortcuts={isMac() ? "Meta+K" : "Control+K"}><span>Do anything</span><kbd>{isMac() ? "⌘K" : "Ctrl K"}</kbd></button>
      <Status />
    </div></header>
  );
}

function Wall() {
  const auth = useStore(s => s.auth);
  useEffect(() => {
    const t = setInterval(() => { void retrySignIn(); }, 3000);
    return () => clearInterval(t);
  }, []);
  const refused = codeRefused();
  return (
    <section className="view">
      <div className="card later">
        <h1>{refused ? "That sign-in link was already used or has expired" : auth === "ended" ? "This sign-in ended" : "Sign in first"}</h1>
        <p>
          {refused ? "A link from herd web open signs in once, within a minute. " : auth === "ended" ? "herd ended this page's sign-in (it expired, or herd web signout ran). " : ""}
          Run <code>herd web open</code> in a terminal: it opens the board signed in, and this tab signs in by itself while that one is open.
        </p>
      </div>
    </section>
  );
}

function Toast() {
  const t = useStore(s => s.toast);
  return t ? <div className="toast" role="status" aria-live="polite">{t.text}</div> : <div className="sr" role="status" aria-live="polite" />;
}

function App() {
  const route = useStore(s => s.route);
  const auth = useStore(s => s.auth);
  let body;
  if (auth === "unknown") body = <section className="view"><p className="stamp">Loading the board.</p></section>;
  else if (auth !== "in") body = <Wall />;
  else if (route === "floor") body = <Floor />;
  else if (route === "plans") body = <Plans />;
  else if (route === "prs") body = <Prs />;
  else if (route === "library") body = <Library />;
  else if (route === "start") body = <Start />;
  else if (route === "home") body = <Home />;
  else if (route === "activity") body = <Activity />;
  else if (route.startsWith("cmd/")) body = <CommandScreen id={route.slice(4)} />;
  else if (route === "settings") body = <Settings />;
  else body = <Floor />;
  return (
    <>
      <Top />
      <Banners />
      <main className="wrap" id="main">{body}</main>
      <CommandBar />
      <Toast />
    </>
  );
}

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(<StrictMode><App /></StrictMode>);
  void start();
}
