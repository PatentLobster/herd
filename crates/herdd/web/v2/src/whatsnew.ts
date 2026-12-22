// What's new on the board: the list Home and Settings show, newest first. To announce a
// release, put its entries at the top and change WHATS_NEW_VERSION: an owner who dismissed the
// last list sees the new one once. Each entry links to where the thing is on the board.

/** The version of the list below. Dismissing it is kept under this in herd's board settings
 * (settings `seen`), not in the browser. */
export const WHATS_NEW_VERSION = "2026-12-w9";

export interface NewThing { title: string; text: string; href: string; link: string }

export const WHATS_NEW: NewThing[] = [
  { title: "Get started", text: "Every capability of herd with whether your profile has it on, and a form or an example to turn it on. Each change shows herd's dry run first; a loosening still waits for your Approve.", href: "#settings&s=start", link: "Settings › Get started" },
  { title: "Edit the profile on the board", text: "profile.toml, policy.toml and rules.toml in an editor with Check and Save, and levels, lanes, merging, reviews, cleanup and notices as controls.", href: "#settings&s=files", link: "Profile files" },
  { title: "Lanes, with auto-merge", text: "Add a lane from a form, change what its dim and dark lights raise, give it a schedule, or let it merge by itself while it is dark.", href: "#settings&s=auto&at=lane-tables", link: "Lane tables" },
  { title: "Lit, skip next", text: "On a scheduled lane's row: end its switch now and skip its next opening in one click.", href: "#settings&s=auto&at=lanes", link: "Lanes" },
  { title: "Who merges by itself", text: "One card says where herd may merge without your click: [levels] pr.merge, each lane's dim and dark tables and the [grades] audit.", href: "#settings&s=auto&at=who-merges", link: "Who merges by itself" },
  { title: "Hand back", text: "Choose what herd does with the acts it parked while you held a session: cards, typed after your note, or dropped.", href: "#settings&s=auto&at=hand-back", link: "Hand back" },
  { title: "A merge checked first", text: "Merge… on a ready item runs herd's checks before anything is merged, and says what would happen.", href: "#plans", link: "Plans" },
  { title: "Items made and edited", text: "Register a plan, add an item and edit its title, repository, kind and dependencies from Plans, as herd item does.", href: "#plans", link: "Plans" },
  { title: "An item's contract", text: "Read the role contract an item's worker got, or would get now, from the item's panel.", href: "#plans", link: "Plans" },
  { title: "Tidy herd's panes", text: "One tab per plan in herdr, with a preview of the moves first.", href: "#settings&s=floor&at=tidy", link: "Tidy herd's panes" },
  { title: "Rescues", text: "What the cleanup kept of each worktree it removed, and the commands that bring it back.", href: "#settings&s=rescues", link: "Rescues" },
  { title: "Worktrees that go away", text: "wt rm by hand no longer refuses for an idle shell, a reused process id or an ignored file the main checkout also has: it warns. herd's own cleanup still keeps a worktree an idle shell or anything else wt names holds, until nothing does. wt rm finishes removals a read-only folder or an interrupted run left half done, and wt rm --explain lists every check.", href: "#settings&s=rescues", link: "Rescues" },
  { title: "Phone and notice fixes", text: "On a phone a tapped session's panel comes into view and the nav keeps the current screen in sight. Notices show local times and point at the board's buttons.", href: "#home", link: "Home" },
  { title: "A supervisor switch with an end", text: "Switch the supervisor up for a few hours; herd puts it back by itself.", href: "#settings&s=auto&at=supervisor", link: "Supervisor" },
];

/** Whether the owner marked the list of `version` read, from herd's board settings
 * (settings `seen`): never in the browser's storage. */
export const isRead = (seen: { whats_new: string | null } | null | undefined, version = WHATS_NEW_VERSION) => !!seen && seen.whats_new === version;
