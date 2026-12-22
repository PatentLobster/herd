#!/usr/bin/env python3
"""Breaks the crate in one place at a time and checks that a test notices.

    scripts/break-and-check.py            every mutation (several minutes)
    scripts/break-and-check.py M3 M22     only these

Each mutation changes the source, runs the narrowest test that should
notice, and restores the source (also when interrupted by an error). A
mutation that no test catches, or that no longer applies to the source, makes
the script exit 1. Do not run it while editing the crate: it rewrites files.
"""
import subprocess, shutil, sys, os, re

CRATE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

def run(args):
    # The crate is a member of the herd workspace: name the package, so only its tests run
    # (the build goes to the workspace target directory).
    p = subprocess.run(["cargo", "test", "-p", "herd-store"] + args, cwd=CRATE, capture_output=True, text=True)
    out = p.stdout + p.stderr
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", out, re.M)
    compile_error = "error[" in out or "could not compile" in out
    return p.returncode, failed, compile_error, out

MUTATIONS = [
 ("M1 a column of the migration differs from data.md",
  "migrations/0001_init.sql", [("  expires_at  INTEGER,\n  level       TEXT,", "  expires_at  INTEGER NOT NULL,\n  level       TEXT,")],
  ["--lib", "contract_check"]),
 ("M2 a statement shape differs from data.md (S7 expiry)",
  "src/schema.rs", [("WHERE status IN ('suggested', 'approved') AND expires_at <= ?1", "WHERE status IN ('suggested', 'approved') AND expires_at < ?1")],
  ["--lib", "contract_check"]),
 ("M3 the lock is an fcntl record lock instead of flock",
  # The lock is on a directory. A directory cannot be opened for writing, so
  # the fcntl lock a process can take on it is a read lock: shared, and
  # dropped when any descriptor on the directory is closed.
  "src/lock.rs", [("let rc = unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };",
                   "let rc = unsafe { let mut fl: libc::flock = std::mem::zeroed(); fl.l_type = libc::F_RDLCK as _; fl.l_whence = libc::SEEK_SET as _; libc::fcntl(dir.as_raw_fd(), libc::F_SETLK, &fl) };")],
  ["--test", "lock"]),
 ("M4 no allowance for a child between fork and exec",
  "src/lock.rs", [("const TRANSIENT_WAIT: Duration = Duration::from_secs(1);", "const TRANSIENT_WAIT: Duration = Duration::from_secs(0);")],
  ["--test", "lock", "child_processes"]),
 ("M5 a counter may commit without an event",
  "src/tx.rs", [("            if self.events == 0 {\n                return Err(Error::rule(", "            if false {\n                return Err(Error::rule(")],
  ["--test", "tx_rule"]),
 ("M6 no fallback event for a command row",
  "src/tx.rs", [("            self.emit_cmd(EventKind::CmdFinished, &cmd)?;\n        }\n        if let Some(what) = self.bare_change {", "            let _ = &cmd;\n        }\n        if let Some(what) = self.bare_change {")],
  ["--test", "tx_rule"]),
 ("M7 running commands are not made unknown at open",
  "src/store.rs", [("writer.run_tx(Origin::herdd(), |tx| tx.running_to_unknown())?;", "writer.run_tx(Origin::herdd(), |_tx| Ok::<Vec<Command>, Error>(Vec::new()))?;")],
  ["--test", "commands", "rule_2"]),
 ("M8 expiry is not checked when intent is recorded",
  ["src/store.rs", "src/schema.rs"],
  [("if cmd.expires_at.is_none_or(|at| at <= tx.now()) {", "if false {"),
   ("WHERE id = ?1 AND status = 'approved' AND expires_at > ?2", "WHERE id = ?1 AND status = 'approved' AND ?2 = ?2")],
  ["--test", "commands", "rule_3"]),
 ("M9 a repeated id is accepted whatever its params",
  "src/tx.rs", [("return if stored.kind == row.kind && stored.params == row.params {", "return if true {")],
  ["--test", "commands", "the_same_id"]),
 ("M10 a pruned cursor is not a gap",
  "src/view.rs", [("} else if c.seq < 0 || (oldest > 0 && c.seq + 1 < oldest) {", "} else if c.seq < 0 {")],
  ["--test", "events", "gap_"]),
 ("M11 the verification does not look for commands without events",
  "src/schema.rs", [("        out.push(format!(\"command {} has no event\", r.text(0)?));", "        let _ = r.text(0)?;")],
  ["--test", "backup", "verification_catches"]),
 ("M12 every item transition is allowed",
  "src/tx.rs", [("        if !from.may_go(to, item.blocked_from) {", "        if false && !from.may_go(to, item.blocked_from) {")],
  ["--test", "items", "every_transition"]),
 ("M13 intent is reported without being recorded",
  "src/store.rs", [("IntentCheck::Go => Ok((tx.start_command(&cmd)?, true)),", "IntentCheck::Go => Ok((cmd.clone(), true)),")],
  ["--test", "commands", "rule_1"]),
 ("M14 a session can be bound to a terminal that is taken",
  "src/tx.rs", [("                if other.id != id {\n                    return Err(Error::precondition(\n                        \"in_use\",\n                        format!(\"terminal", "                if false && other.id != id {\n                    return Err(Error::precondition(\n                        \"in_use\",\n                        format!(\"terminal")],
  ["--test", "sessions", "binding_makes"]),
 ("M15 an unchanged snapshot still appends an event",
  "src/tx.rs", [("                if prev.head == fact.head && prev.snapshot == fact.snapshot {", "                if false && prev.head == fact.head && prev.snapshot == fact.snapshot {")],
  ["--test", "facts", "an_unchanged_snapshot"]),
 ("M16 an incident fires its signal again",
  "src/schema.rs", [("ON CONFLICT (kind, subject, head) DO NOTHING\nRETURNING id\";", "ON CONFLICT (kind, subject, head) DO UPDATE SET opened_at = excluded.opened_at\nRETURNING id\";")],
  ["--test", "facts", "an_incident_opens"]),
 ("M17 time may go backwards",
  "src/store.rs", [("let now = self.shared.clock.now_ms().max(self.last_ts);", "let now = self.shared.clock.now_ms();")],
  ["--test", "tx_rule", "events_can_be_annotated"]),
 ("M18 a newer schema is opened anyway",
  "src/migrate.rs", [("    if from > target {\n        // Not ours to touch", "    if false && from > target {\n        // Not ours to touch")],
  ["--test", "identity", "a_newer_schema"]),
 ("M19 a restore keeps the old epoch",
  "src/backup.rs", [("    schema::meta_set(&staged, schema::META_DB_EPOCH, &epoch)?;", "    let _ = &staged;")],
  ["--test", "identity", "restore_replaces"]),
 ("M20 waiters are not woken on commit",
  "src/store.rs", [("                        self.shared.publish_head(head);", "                        self.shared.head.store(head, Ordering::SeqCst);")],
  ["--test", "events", "waiting_for_events"]),
 ("M21 the backup is a plain file copy of the main database file",
  "src/engine.rs", [("        copy_all(&self.c, &mut dst)?;\n        dst.close().map_err(|(_, e)| map_err(e))?;",
                     "        let _ = &mut dst;\n        dst.close().map_err(|(_, e)| map_err(e))?;\n        std::fs::copy(self.c.path().unwrap_or_default(), dest).map_err(|e| Error::io(\"copy\", e))?;")],
  ["--test", "backup", "a_backup_under_write_load"]),
 ("M22 a write transaction is not a transaction (every statement commits alone)",
  "src/engine.rs", [("        self.c.execute_batch(\"BEGIN IMMEDIATE\").map_err(map_err)\n", "        Ok(())\n"),
                     ("    pub(crate) fn commit(&self) -> Result<()> {\n", "    pub(crate) fn commit(&self) -> Result<()> {\n        if self.c.is_autocommit() {\n            return Ok(());\n        }\n")],
  ["--test", "crash", "acknowledged_commits_survive_sigkill"]),
  # --- added after the review of 27 Nov 2026 ---
 ("M23 commits are synced NORMAL, not FULL (data.md R7)",
  "src/engine.rs", [("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;", "PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")],
  ["--lib", "the_live_connections"]),
 ("M24 foreign keys are not enforced (data.md R7)",
  "src/engine.rs", [("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;", "PRAGMA synchronous = FULL; PRAGMA foreign_keys = OFF;")],
  ["--lib", "the_"]),
 ("M25 Durability::FullFlush sets nothing",
  "src/engine.rs", [("        if durability == Durability::FullFlush {", "        if false && durability == Durability::FullFlush {")],
  ["--lib", "the_live_connections"]),
 ("M26 a backup is published by rename (which replaces) instead of a hard link",
  "src/backup.rs", [("    match std::fs::hard_link(tmp, dest) {", "    match std::fs::rename(tmp, dest) {")],
  ["--lib", "publishing_never_replaces"]),
 ("M27 expired approved commands are handed back at open",
  "src/store.rs", [("                .filter(|c| c.expires_at.is_some_and(|at| at > now))", "                .filter(|c| c.expires_at.is_some_and(|at| at > now || at <= now))")],
  ["--test", "commands", "an_approved_command_past"]),
 ("M28 an operation that failed after writing does not stop the commit",
  "src/tx.rs", [("                if self.failed.is_none() {", "                if false && self.failed.is_none() {")],
  ["--lib", "an_operation_that_fails_after_writing"]),
 ("M29 an item is inserted before its dependencies are checked, and nothing stops the commit",
  "src/tx.rs", [("            if self.view.item(dep)?.is_none() {\n                return Err(Error::not_found(\"item\", dep));\n            }\n", ""),
                ("                if self.failed.is_none() {", "                if false && self.failed.is_none() {")],
  ["--test", "tx_rule", "an_error_the_closure_handles_leaves_no_row"]),
 ("M30 a grant's event is appended although the id exists",
  "src/tx.rs", [("            if this.view.grant(&new.id)?.is_some() {", "            if false && this.view.grant(&new.id)?.is_some() {")],
  ["--test", "tx_rule", "an_error_the_closure_handles_leaves_no_event"]),
 ("M31 the pause is not looked at when a command is stored",
  "src/tx.rs", [("                && this.view.paused()?;", "                && false;")],
  ["--test", "commands", "an_act_stored_while_paused"]),
 ("M32 append_event takes the kinds that have a typed operation",
  "src/tx.rs", [("            if !draft.kind.stands_alone() {", "            if false && !draft.kind.stands_alone() {")],
  ["--test", "tx_rule", "an_event_of_a_row_change"]),
 ("M33 the import check opens whatever path it is given",
  "src/backup.rs", [("    refuse_live_file(path, \"export file\")?;", "    let _ = refuse_live_file;")],
  ["--test", "backup", "no_function_takes"]),
 ("M34 an export may be written over a file of the live database",
  "src/backup.rs", [("    refuse_live_file(dest, \"export destination\")?;", "")],
  ["--test", "backup", "no_function_takes"]),
 ("M35 restore does not compare the profile",
  "src/backup.rs", [("        Some(p) if *p == options.profile => {}", "        Some(p) if !p.is_empty() => {}")],
  ["--test", "identity", "restore_refuses_a_backup_of_another_profile"]),
 ("M36 restore keeps no copy of what it replaces",
  "src/backup.rs", [("    let replaced = if options.keep_replaced && has_content {", "    let replaced = if false && options.keep_replaced && has_content {")],
  ["--test", "identity", "restore_keeps"]),
 ("M37 the database path is not resolved before it is locked",
  "src/lock.rs", [("            Ok(real)", "            Ok(path.to_path_buf())")],
  ["--test", "lock", "a_symbolic_link"]),
 ("M38 a database file with a second hard link is opened",
  "src/lock.rs", [("        Ok(meta) if meta.nlink() > 1 => Err(Error::invalid(", "        Ok(meta) if meta.nlink() > 99 => Err(Error::invalid(")],
  ["--test", "lock", "a_database_file_with_a_second_hard_link"]),
 ("M39 the lock is on the note file beside the database, which can be deleted",
  "src/lock.rs", [("        let dir = File::open(&dir_path)\n", "        let _ = OpenOptions::new().write(true).create(true).truncate(false).open(&note_path);\n        let dir = File::open(&note_path)\n"),
                  ("        if now_there != key {", "        if false && now_there != key {")],
  ["--test", "lock", "deleting_the_lock_file"]),
 ("M40 the canonical JSON form takes the key order of the map",
  "src/model.rs", [("            keys.sort_unstable();", "")],
  ["--lib", "json_keys_are_sorted"]),
 ("M41 a wait that arrives after the writer ended is never answered",
  "src/store.rs", [("        if waiters.closed {", "        if false && waiters.closed {")],
  ["--lib", "a_wait_asked_after"]),
 ("M42 open sets the journal mode before it looks at the schema version",
  "src/store.rs", [("        migrate::refuse_unsupported(&conn, schema::MIGRATIONS)?;\n", "")],
  ["--test", "identity", "a_refused_open_leaves"]),
 ("M43 a verdict that does not count replaces the one that does",
  "src/tx.rs", [("            let stored = counted || !stored_counts;", "            let stored = counted || stored_counts || !stored_counts;")],
  ["--test", "items", "a_verdict_that_does_not_count"]),
 ("M44 a second worker session may start for an item",
  "src/tx.rs", [("            this.check_one_worker(&s)?;\n            schema::session_insert", "            schema::session_insert")],
  ["--test", "sessions", "an_item_has_one_worker"]),
 ("M45 a caller may give any event as the event of a plan change",
  "src/tx.rs", [("    if allowed.contains(&event.kind) {", "    if true || allowed.contains(&event.kind) {")],
  ["--test", "tx_rule", "the_event_a_caller_gives"]),
 ("M46 stale temporary copies are never swept",
  "src/backup.rs", [("        if stale {\n            let _ = std::fs::remove_file(entry.path());", "        if false && stale {\n            let _ = std::fs::remove_file(entry.path());")],
  ["--test", "backup", "a_backup_sweeps"]),
 ("M47 a store that breaks a rule cannot be backed up",
  "src/backup.rs", [("        if live != checked.rules {", "        if live == checked.rules {")],
  ["--test", "backup", "a_store_that_breaks_a_rule"]),
 # Revision 3.
 ("M48 the inbox ignores the actor rule (an event is news for the session that caused it)",
  "src/view.rs", [("                if e.actor_kind == ActorKind::Session.as_str() && e.actor_id == *id {", "                if false && e.actor_kind == ActorKind::Session.as_str() && e.actor_id == *id {")],
  ["--test", "events", "the_inbox_follows_who_has_news"]),
 ("M49 a session's consumer is not created at its session.started",
  "src/tx.rs", [("            schema::consumer_save(\n                this.view.conn,\n                &s.id,\n                &this.view.ident.epoch,\n                started.seq,\n                this.now,\n            )?;", "            let _ = started.seq;")],
  ["--test", "events", "a_session_consumer_starts_at_its_session_started"]),
 ("M50 a lost session clears its pane id",
  "src/tx.rs", [("            if how == SessionEnd::Exited {", "            if true {")],
  ["--test", "sessions", "lost_keeps_the_pane"]),
 ("M51 the status-events switch is ignored (always blocked and turns)",
  "src/tx.rs", [("            let with_event = this.status_events.emits(s.status, status);", "            let with_event = StatusEvents::BlockedAndTurns.emits(s.status, status);")],
  ["--test", "sessions", "status_events_blocked_only_switch"]),
 ("M52 start_item_run moves an item that is not todo",
  "src/tx.rs", [("            if item.state != ItemState::Todo {\n                return Ok(None);", "            if false {\n                return Ok(None);")],
  ["--test", "items", "a_workers_item_runs"]),
 ("M53 a herdr open replaces a report incident's source",
  "src/tx.rs", [("                if source == IncidentSource::Report {\n                    if let Some(h) = open.iter().find(|i| i.source_is(IncidentSource::Herdr)) {", "                if source != IncidentSource::Herd {\n                    if let Some(h) = open.iter().find(|i| !i.source_is(source)) {"),
                ("                            IncidentSource::Report.as_str(),\n                        )?;\n                        return this.view.incident(h.id);", "                            source.as_str(),\n                        )?;\n                        return this.view.incident(h.id);")],
  ["--test", "facts", "an_incident_records_its_source"]),
 ("M54 start_in_flight ignores approved commands",
  "src/schema.rs", [("WHERE status IN ('approved', 'running') AND kind = ?1 AND session_id = ?2", "WHERE status IN ('running') AND kind = ?1 AND session_id = ?2")],
  ["--test", "commands", "a_start_is_in_flight"]),
 ("M55 a signal about a session is news for that session",
  "src/view.rs", [("                if about_me && (e.kind.starts_with(\"signal.\") || e.kind.starts_with(\"cmd.\")) {", "                if false && about_me {")],
  ["--test", "events", "the_inbox_follows_who_has_news"]),
 ("M56 an ack waiting for the owner needs an expiry",
  "src/tx.rs", [("                    if new.expires_at.is_none() && new.kind != CommandKind::Ack =>", "                    if new.expires_at.is_none() =>")],
  ["--test", "commands", "an_ack_waits"]),
 ("M57 a session can be resumed from any state",
  "src/tx.rs", [("                Restart::Resume => (s.state == SessionState::Lost, \"resumed\"),", "                Restart::Resume => (true, \"resumed\"),")],
  ["--test", "sessions", "a_session_restarts_in_place"]),
 ("M58 the live session of a pane is the one bound first",
  "src/schema.rs", [("ORDER BY bound_at DESC, id DESC", "ORDER BY bound_at ASC, id ASC")],
  ["--test", "sessions", "the_live_session_of_a_pane"]),
 ("M59 a starting session is closable without force",
  "src/view.rs", [("            SessionState::Starting => force && s.pane_id.is_some(),", "            SessionState::Starting => s.pane_id.is_some(),")],
  ["--test", "sessions", "a_session_may_be_closed"]),
 ("M60 a session patch that changes nothing still appends session.changed",
  "src/tx.rs", [("            if set.is_empty() {\n                return Ok((before, false));", "            if false {\n                return Ok((before, false));")],
  ["--test", "sessions", "update_session_appends_session_changed"]),
 ("M61 session signals do not carry the session's plan",
  "src/tx.rs", [("                    if about.plan.is_none() {\n                        about.plan = s.plan_id;\n                    }", "")],
  ["--test", "facts", "an_incident_records_its_source"]),
 ("M62 migration 0002 is not listed as awaiting the contract",
  "src/schema.rs", [("&[(\"0002_incident_source\", \"incident source\")]", "&[]")],
  ["--lib", "contract_check"]),
 ("M63 cmd.* events do not carry `by`",
  "src/tx.rs", [("            draft = draft.field(\"by\", cmd.actor_id.as_str());", "            let _ = &draft;")],
  ["--test", "events", "the_inbox_follows_who_has_news"]),
]

only = sys.argv[1:]
results = []
for name, files, edits, test in MUTATIONS:
    if only and not any(name.startswith(o + " ") for o in only):
        continue
    files = [files] if isinstance(files, str) else files
    saved = {}
    ok_apply = True
    for f in files:
        path = os.path.join(CRATE, f)
        saved[path] = open(path).read()
    texts = dict(saved)
    for old, new in edits:
        hit = False
        for path in texts:
            if old in texts[path]:
                texts[path] = texts[path].replace(old, new, 1)
                hit = True
                break
        if not hit:
            ok_apply = False
            print(f"{name}: MUTATION DID NOT APPLY ({old[:50]!r})")
    try:
        if ok_apply:
            for path, text in texts.items():
                open(path, "w").write(text)
            code, failed, compile_error, out = run(test)
            if compile_error:
                verdict = "COMPILE ERROR (mutation is wrong)"
                print(out[-1500:])
            elif failed:
                verdict = "caught by " + ", ".join(sorted(set(failed)))
                why = [l for l in out.splitlines() if "panicked at" in l or "is not one snapshot" in l or "half a transaction" in l or "holds " in l]
                if only:
                    print("   " + "\n   ".join(why[:6])[:1500])
            else:
                verdict = "NOT CAUGHT"
            results.append((name, verdict))
            print(f"{name}: {verdict}", flush=True)
    finally:
        for path, text in saved.items():
            open(path, "w").write(text)

bad = [r for r in results if not r[1].startswith("caught")]
print(f"\n{len(results) - len(bad)} of {len(results)} mutations caught")
sys.exit(1 if bad else 0)
