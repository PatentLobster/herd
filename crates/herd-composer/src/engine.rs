//! Compiles a [`PatternSet`] and decides a verdict.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;

use crate::boxmatch::CompiledBox;
use crate::model::{
    Check, KnownGap, Matcher, PatternSet, ReadKind, Reason, View, DEFAULT_RESTING_STATUS,
};
use crate::{PatternError, Read, Unsupported, Verdict};

#[derive(Clone, Debug)]
enum CompiledMatcher {
    Regex(Regex),
    Box(CompiledBox),
}

#[derive(Clone, Debug)]
struct CompiledCheck {
    name: String,
    on: View,
    matcher: CompiledMatcher,
}

#[derive(Clone, Debug)]
struct CompiledRead {
    read: ReadKind,
    empty: Vec<CompiledCheck>,
    busy: Vec<(Reason, CompiledCheck)>,
    known_gap: Option<KnownGap>,
    reasons: Vec<(Reason, CompiledCheck)>,
}

/// A [`PatternSet`] whose patterns all compiled. Compile once, check many times.
#[derive(Clone, Debug)]
pub struct CompiledSet {
    harness: String,
    version: String,
    resting_status: Vec<String>,
    reads: Vec<CompiledRead>,
}

/// What every check said about one read, for logs and tests. The patterns run even when
/// herdr's status already decides the verdict, so the screen's answer is always visible here;
/// they do not run for a read kind without patterns, an empty read, one with stray control
/// characters, or a `visible_ansi` read without any SGR sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explain {
    pub verdict: Verdict,
    /// `(name, matched)` for the `empty` checks, in order. Empty when no pattern ran.
    pub empty: Vec<(String, bool)>,
    /// `(name, matched)` for the `busy` checks, in order. Empty when no pattern ran.
    pub busy: Vec<(String, bool)>,
}

fn sgr() -> &'static Regex {
    static SGR: OnceLock<Regex> = OnceLock::new();
    SGR.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*m").expect("SGR pattern compiles"))
}

/// Removes every SGR sequence, as the prototypes' `STRIP` did.
pub fn strip_sgr(text: &str) -> Cow<'_, str> {
    sgr().replace_all(text, "")
}

/// Control characters that no tested screen contained. A read with one is not a screen the
/// patterns know. Tab, LF and ESC are allowed; a CR that is not part of CRLF is not.
fn has_stray_control(text: &str) -> bool {
    text.chars().any(|c| {
        let u = c as u32;
        (u < 0x20 && c != '\t' && c != '\n' && c != '\x1b') || (0x7f..=0x9f).contains(&u)
    })
}

fn compile_check(c: &Check, role: &str, index: usize) -> Result<CompiledCheck, PatternError> {
    let name = if c.name.is_empty() {
        format!("{role}[{index}]")
    } else {
        c.name.clone()
    };
    let matcher = match &c.matcher {
        Matcher::Regex(src) => {
            CompiledMatcher::Regex(Regex::new(src).map_err(|e| PatternError {
                check: name.clone(),
                message: e.to_string(),
            })?)
        }
        Matcher::Box(b) => CompiledMatcher::Box(CompiledBox::new(&name, b)?),
    };
    Ok(CompiledCheck {
        name,
        on: c.on,
        matcher,
    })
}

impl CompiledCheck {
    fn is_match(&self, as_read: &str, no_sgr: &str) -> bool {
        let text = match self.on {
            View::AsRead => as_read,
            View::NoSgr => no_sgr,
        };
        match &self.matcher {
            CompiledMatcher::Regex(r) => r.is_match(text),
            CompiledMatcher::Box(b) => b.is_match(text),
        }
    }
}

impl CompiledSet {
    /// Compiles every pattern. Any pattern that does not compile, a read kind listed twice, or a
    /// read without an `empty` check is an error: such a set can never give `Empty`.
    pub fn new(set: &PatternSet) -> Result<CompiledSet, PatternError> {
        let mut reads: Vec<CompiledRead> = Vec::new();
        for r in &set.reads {
            if reads.iter().any(|c| c.read == r.read) {
                return Err(PatternError {
                    check: r.read.as_str().to_string(),
                    message: "read kind listed twice".to_string(),
                });
            }
            if r.empty.is_empty() {
                return Err(PatternError {
                    check: r.read.as_str().to_string(),
                    message: "no empty check: the read would accept every screen".to_string(),
                });
            }
            let empty = r
                .empty
                .iter()
                .enumerate()
                .map(|(i, c)| compile_check(c, "empty", i))
                .collect::<Result<Vec<_>, _>>()?;
            let busy = r
                .busy
                .iter()
                .enumerate()
                .map(|(i, rr)| Ok((rr.reason, compile_check(&rr.check, "busy", i)?)))
                .collect::<Result<Vec<_>, PatternError>>()?;
            let reasons = r
                .reasons
                .iter()
                .enumerate()
                .map(|(i, rr)| Ok((rr.reason, compile_check(&rr.check, "reason", i)?)))
                .collect::<Result<Vec<_>, PatternError>>()?;
            reads.push(CompiledRead {
                read: r.read,
                empty,
                busy,
                known_gap: r.known_gap,
                reasons,
            });
        }
        Ok(CompiledSet {
            harness: set.harness.clone(),
            version: set.version.clone(),
            resting_status: set.resting_status.clone(),
            reads,
        })
    }

    pub fn harness(&self) -> &str {
        &self.harness
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// The read kinds this set has tested patterns for.
    pub fn read_kinds(&self) -> Vec<ReadKind> {
        self.reads.iter().map(|r| r.read).collect()
    }

    /// The verdict for one read. Does not look at the harness version: see
    /// [`CompiledSet::check_version`].
    pub fn check(&self, read: &Read<'_>) -> Verdict {
        self.explain(read).verdict
    }

    /// The verdict for one read of a harness whose running version is `version`. A version
    /// other than the one the set was tested on is `Unsupported`.
    pub fn check_version(&self, version: &str, read: &Read<'_>) -> Verdict {
        if version.trim() != self.version {
            return Verdict::Unsupported(Unsupported::UntestedVersion {
                harness: self.harness.clone(),
                version: version.to_string(),
            });
        }
        self.check(read)
    }

    /// The verdict and what each check said.
    pub fn explain(&self, read: &Read<'_>) -> Explain {
        let unrun = |verdict| Explain {
            verdict,
            empty: Vec::new(),
            busy: Vec::new(),
        };
        let Some(rules) = self.reads.iter().find(|r| r.read == read.kind) else {
            return unrun(Verdict::Unsupported(Unsupported::ReadKind {
                read: read.kind,
                tested: self.read_kinds(),
            }));
        };
        // The status gate comes first in the verdict, but the patterns still run below so that
        // `explain` shows what the screen said. A set with `resting_status` requires the status;
        // any other set takes it as optional, but a status that is given is always honoured.
        let resting = |s: &str| {
            if self.resting_status.is_empty() {
                DEFAULT_RESTING_STATUS.contains(&s)
            } else {
                self.resting_status.iter().any(|r| r == s)
            }
        };
        let status_verdict = match read.herdr_status {
            None if self.resting_status.is_empty() => None,
            None => Some(Verdict::Unsupported(Unsupported::StatusRequired)),
            Some(s) if resting(s) => None,
            Some("working") => Some(Verdict::NotEmpty(Reason::Busy)),
            Some("blocked") => Some(Verdict::NotEmpty(Reason::Dialog)),
            Some(_) => Some(Verdict::NotEmpty(Reason::UnknownLayout)),
        };
        let text: Cow<'_, str> = if read.text.contains("\r\n") {
            Cow::Owned(read.text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(read.text)
        };
        if text.trim().is_empty() || has_stray_control(&text) {
            return unrun(status_verdict.unwrap_or(Verdict::NotEmpty(Reason::UnknownLayout)));
        }
        // Every real ANSI read has SGR codes. One without any is a plain read handed in as the
        // ANSI read, and on plain text Claude's running turn (a grey `❯`) looks like a resting one.
        if read.kind == ReadKind::VisibleAnsi && !sgr().is_match(&text) {
            return unrun(status_verdict.unwrap_or(Verdict::Unsupported(Unsupported::NotAnsi)));
        }
        let no_sgr = strip_sgr(&text);
        let empty: Vec<(String, bool)> = rules
            .empty
            .iter()
            .map(|c| (c.name.clone(), c.is_match(&text, &no_sgr)))
            .collect();
        let busy_hit: Vec<(Reason, String, bool)> = rules
            .busy
            .iter()
            .map(|(r, c)| (*r, c.name.clone(), c.is_match(&text, &no_sgr)))
            .collect();
        let first_busy = busy_hit.iter().find(|(_, _, m)| *m).map(|(r, _, _)| *r);
        let busy: Vec<(String, bool)> = busy_hit.into_iter().map(|(_, n, m)| (n, m)).collect();
        let verdict = if let Some(v) = status_verdict {
            v
        } else if let Some(reason) = first_busy {
            Verdict::NotEmpty(reason)
        } else if empty.iter().all(|(_, m)| *m) {
            Verdict::Empty {
                known_gap: rules.known_gap,
            }
        } else {
            let reason = rules
                .reasons
                .iter()
                .find(|(_, c)| c.is_match(&text, &no_sgr))
                .map_or(Reason::UnknownLayout, |(r, _)| *r);
            Verdict::NotEmpty(reason)
        };
        Explain {
            verdict,
            empty,
            busy,
        }
    }
}
