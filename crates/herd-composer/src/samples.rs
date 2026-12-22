//! Sample screens for other crates' tests (feature `samples`, off by default).
//!
//! A small subset of the captures in `tests/fixtures`, at most three per label, embedded from
//! `samples/<harness>-<version>.jsonl`. The lines are copied from the fixtures, which are
//! already anonymised (placeholders such as `hostname`, `/private/tmp/scratch-00/...`).
//!
//! A label names what the screen shows. Two Codex captures in the fixtures carry a label
//! other than the screen they hold: the trust dialog appears under `dialog-first-start` and
//! `dialog-hooks-review` (after an update dialog was skipped), and the verifier's
//! `dialog-trust` capture shows the update dialog. Here `dialog-trust` holds the two screens
//! that show the trust dialog; each such line keeps the fixture's label in `fixture_state`.
//!
//! Pi's `gate_dialog` captures were taken before the dialog was drawn (the screen shows
//! Working, as the fixture expectations say); `gate_dialog_b` shows the dialog itself.

use std::sync::OnceLock;

use serde_json::Value;

use crate::model::ReadKind;

const FILES: [(&str, &str, &str); 5] = [
    (
        "claude",
        "2.1.325",
        include_str!("../samples/claude-2.1.325.jsonl"),
    ),
    (
        "claude",
        "2.1.330",
        include_str!("../samples/claude-2.1.330.jsonl"),
    ),
    (
        "claude",
        "2.1.351",
        include_str!("../samples/claude-2.1.351.jsonl"),
    ),
    (
        "codex",
        "0.154.0",
        include_str!("../samples/codex-0.154.0.jsonl"),
    ),
    ("pi", "1.6.1", include_str!("../samples/pi-1.6.1.jsonl")),
];

struct Sample {
    harness: &'static str,
    version: &'static str,
    label: String,
    visible_ansi: Option<String>,
    visible: Option<String>,
    detection: Option<String>,
    herdr_status: Option<String>,
}

impl Sample {
    fn read(&self, kind: ReadKind) -> Option<&str> {
        match kind {
            ReadKind::VisibleAnsi => self.visible_ansi.as_deref(),
            ReadKind::Visible => self.visible.as_deref(),
            ReadKind::Detection => self.detection.as_deref(),
        }
    }
}

fn all() -> &'static [Sample] {
    static ALL: OnceLock<Vec<Sample>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut out = Vec::new();
        for (harness, version, text) in FILES {
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let v: Value = serde_json::from_str(line).expect("sample line is JSON (tested)");
                let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
                out.push(Sample {
                    harness,
                    version,
                    label: s("state").expect("sample line has a state (tested)"),
                    visible_ansi: s("visible_ansi"),
                    visible: s("visible"),
                    detection: s("detection"),
                    herdr_status: s("herdr_status"),
                });
            }
        }
        out
    })
}

fn matching<'a>(
    harness: &'a str,
    version: &'a str,
    label: &'a str,
) -> impl Iterator<Item = &'static Sample> + 'a {
    let version = version.trim();
    all()
        .iter()
        .filter(move |s| s.harness == harness && s.version == version && s.label == label)
}

/// The first sample screen with this label that has this read kind. `ReadKind::VisibleAnsi`
/// is the fixture's `visible_ansi` field (`pane read --source visible --format ansi`),
/// `ReadKind::Detection` its `detection` field, `ReadKind::Visible` its plain `visible` field
/// (Codex, Claude 2.1.330 and 2.1.351). `None` for an unknown harness, version or label, or when
/// no sample of the label has that read.
pub fn screen(harness: &str, version: &str, label: &str, kind: ReadKind) -> Option<&'static str> {
    matching(harness, version, label).find_map(|s| s.read(kind))
}

/// Every sample screen with this label that has this read kind (at most three).
pub fn screens(harness: &str, version: &str, label: &str, kind: ReadKind) -> Vec<&'static str> {
    matching(harness, version, label)
        .filter_map(|s| s.read(kind))
        .collect()
}

/// herdr's agent status recorded with the first sample of this label that has this read kind,
/// when the capture recorded one (Codex, Pi, Claude 2.1.330 and 2.1.351 captures do, Claude
/// 2.1.325's do not).
pub fn status(harness: &str, version: &str, label: &str, kind: ReadKind) -> Option<&'static str> {
    matching(harness, version, label)
        .find(|s| s.read(kind).is_some())
        .and_then(|s| s.herdr_status.as_deref())
}

/// The labels with samples for this harness version, in file order, each once.
pub fn labels(harness: &str, version: &str) -> Vec<&'static str> {
    let version = version.trim();
    let mut out: Vec<&'static str> = Vec::new();
    for s in all()
        .iter()
        .filter(|s| s.harness == harness && s.version == version)
    {
        if !out.contains(&s.label.as_str()) {
            out.push(s.label.as_str());
        }
    }
    out
}
