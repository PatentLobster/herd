//! Method names (wire.md sections 3, 6 and 7).

/// `hello`: versions, identity of the event stream, capabilities.
pub const HELLO: &str = "hello";
/// `whoami`: the actor herdd derived for the caller.
pub const WHOAMI: &str = "whoami";
/// `board.get`: the board.
pub const BOARD_GET: &str = "board.get";
/// `items.list`.
pub const ITEMS_LIST: &str = "items.list";
/// `items.get`.
pub const ITEMS_GET: &str = "items.get";
/// `events.read`: one page of events by cursor or consumer (open until api 1).
pub const EVENTS_READ: &str = "events.read";
/// `events.follow`: events pushed as they are appended (open until api 1).
pub const EVENTS_FOLLOW: &str = "events.follow";
/// `events.ack`: move a named consumer (open until api 1).
pub const EVENTS_ACK: &str = "events.ack";
/// `cmd.submit`: every write a client asks for.
pub const CMD_SUBMIT: &str = "cmd.submit";
/// `cmd.approve`: the owner on web approves a suggested command.
pub const CMD_APPROVE: &str = "cmd.approve";
/// `cmd.dismiss`.
pub const CMD_DISMISS: &str = "cmd.dismiss";
/// `cmd.get`.
pub const CMD_GET: &str = "cmd.get";
/// `policy.show`.
pub const POLICY_SHOW: &str = "policy.show";
/// `contract.get`.
pub const CONTRACT_GET: &str = "contract.get";
/// `session.report`: an observation from a hook, not a command.
pub const SESSION_REPORT: &str = "session.report";
/// `session.gate`: herd's Pi extension asks before a tool call (api 0 addition).
pub const SESSION_GATE: &str = "session.gate";
/// `session.deliver`: herd's Claude hooks and Pi extension ask for the session's next message;
/// socket only.
pub const SESSION_DELIVER: &str = "session.deliver";
/// `web.open`: socket only.
pub const WEB_OPEN: &str = "web.open";
/// `web.signout`: ends every web session (api 0 addition); socket only, never
/// for an agent session.
pub const WEB_SIGNOUT: &str = "web.signout";
/// `sessions.list`: full session facts for the board (api 0 addition).
pub const SESSIONS_LIST: &str = "sessions.list";
/// `cmd.list`: commands, newest first (api 0 addition).
pub const CMD_LIST: &str = "cmd.list";
/// `layout.get`: herdr's workspaces, tabs and panes from the last snapshot; web only (api 0
/// addition).
pub const LAYOUT_GET: &str = "layout.get";
/// `ack.diff`: what an `ack` command would install, file by file (api 0 addition).
pub const ACK_DIFF: &str = "ack.diff";
/// `pane.peek`: the last lines of panes herd started; web only (api 0 addition).
pub const PANE_PEEK: &str = "pane.peek";
/// `ack.file`: the live content of one file an `ack` lists, for editing; web only (api 0
/// addition).
pub const ACK_FILE: &str = "ack.file";
/// `ack.approve_edited`: the owner approves an `ack` with their own edits of listed files;
/// owner on the web only (api 0 addition).
pub const ACK_APPROVE_EDITED: &str = "ack.approve_edited";
/// `library.list`: the artifacts in the store, for the board's Library; web only (api 0
/// addition).
pub const LIBRARY_LIST: &str = "library.list";
/// `library.get`: one artifact with the sessions that made it; web only (api 0 addition).
pub const LIBRARY_GET: &str = "library.get";
/// `library.comment`: the owner's comment on an artifact, which herd hands to the session that
/// made it; the owner on the web only (api 0 addition).
pub const LIBRARY_COMMENT: &str = "library.comment";
/// `settings.get`: this machine's board settings (the repositories it shows); web only (api 0
/// addition).
pub const SETTINGS_GET: &str = "settings.get";
/// `settings.set`: the owner sets which repositories this machine's board hides; the owner on
/// the web only (api 0 addition).
pub const SETTINGS_SET: &str = "settings.set";
/// `prs.list`: the owner's open PRs from the forge's facts, for the board's PRs screen; web
/// only (api 0 addition).
pub const PRS_LIST: &str = "prs.list";
/// `layout.tidy`: herd's own panes regrouped into one tab per plan, or the plan of it; the
/// owner or a `local` shell only (api 0 addition).
pub const LAYOUT_TIDY: &str = "layout.tidy";
/// `sessions.timeline`: each session's last six hours in five-minute buckets, the owner's
/// replies, its turns and herd's nudges, for board v2's strips; web only (api 0 addition).
pub const SESSIONS_TIMELINE: &str = "sessions.timeline";
/// `presence.here`: the board tells herdd the owner is at it, so herd knows the owner is back
/// after a supervisor's shift; web only (api 0 addition).
pub const PRESENCE_HERE: &str = "presence.here";
/// `term.control`: a live view of a session's terminal gets herdr's keyboard of the pane,
/// while the owner holds the session; the owner on the web only (api 0 addition).
pub const TERM_CONTROL: &str = "term.control";
/// `term.input`: text typed into the pane through a view's keyboard; the owner on the web only
/// (api 0 addition).
pub const TERM_INPUT: &str = "term.input";
/// `term.release`: a view lets go of the pane's keyboard; the owner on the web only (api 0
/// addition).
pub const TERM_RELEASE: &str = "term.release";
/// `profile.read`: one profile file the board may edit, with its hash, its values and how it
/// stands against the approved copy; the owner on the web only (api 0 addition).
pub const PROFILE_READ: &str = "profile.read";
/// `profile.write`: the owner's new text of one profile file, checked, or with `check` only
/// checked; the owner on the web only (api 0 addition).
pub const PROFILE_WRITE: &str = "profile.write";
/// `profile.set`: one key of a profile file set or removed, comments kept, then as
/// `profile.write`; the owner on the web only (api 0 addition).
pub const PROFILE_SET: &str = "profile.set";
/// `rescues.list`: the rescues herd keeps of the worktrees it removed, with where each one
/// is; web only (api 0 addition).
pub const RESCUES_LIST: &str = "rescues.list";

/// Every method herdd serves: the walking skeleton's sixteen, the board's five, the two of
/// approving with changes, the Library's three, the Pi gate, the Claude hooks' messages, the
/// board's settings, the PRs screen's one, `herd layout tidy`'s, board v2's session strips,
/// the board's presence, the live view's keyboard, the profile editor's three and the rescues' list.
pub const ALL: &[&str] = &[
    HELLO,
    WHOAMI,
    BOARD_GET,
    ITEMS_LIST,
    ITEMS_GET,
    EVENTS_READ,
    EVENTS_FOLLOW,
    EVENTS_ACK,
    CMD_SUBMIT,
    CMD_APPROVE,
    CMD_DISMISS,
    CMD_GET,
    POLICY_SHOW,
    CONTRACT_GET,
    SESSION_REPORT,
    WEB_OPEN,
    WEB_SIGNOUT,
    SESSIONS_LIST,
    CMD_LIST,
    LAYOUT_GET,
    ACK_DIFF,
    PANE_PEEK,
    ACK_FILE,
    ACK_APPROVE_EDITED,
    LIBRARY_LIST,
    LIBRARY_GET,
    LIBRARY_COMMENT,
    SESSION_GATE,
    SESSION_DELIVER,
    SETTINGS_GET,
    SETTINGS_SET,
    PRS_LIST,
    LAYOUT_TIDY,
    SESSIONS_TIMELINE,
    PRESENCE_HERE,
    TERM_CONTROL,
    TERM_INPUT,
    TERM_RELEASE,
    PROFILE_READ,
    PROFILE_WRITE,
    PROFILE_SET,
    RESCUES_LIST,
];

/// The methods frozen at api 0. Empty: the event methods stay open until api 1, so no
/// method freezes at api 0.
pub const FROZEN: &[&str] = &[];

/// The event methods that stay open until api 1: their params, result shapes, gap
/// error, consumer naming, cursor-move rule and the SSE framing may still change, and a reader
/// written before api 1 may need updating. Tests pin today's shapes so a change is deliberate.
pub const OPEN_UNTIL_API_1: &[&str] = &[EVENTS_READ, EVENTS_FOLLOW, EVENTS_ACK];
