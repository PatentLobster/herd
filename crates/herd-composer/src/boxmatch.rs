//! The line-based matcher behind [`crate::BoxPattern`].
//!
//! Claude Code's prototype pattern `P_ANSI` is
//!
//! ```text
//! (?:\A|\n) SGR RULE [^\n]*\n
//! RESET ❯\xa0 (?:\x1b[0m\x1b[2m [^\x1b\n]* \x1b[0m)? [ \t]*\n
//! SGR RULE SGR [ \t]*
//! (?:\n(?! SGR RULE)[^\n]*){0,8} \s*\Z
//! ```
//!
//! The negative look-ahead and `\Z` are not available in the Rust `regex` crate. Read line by
//! line the same language is:
//!
//! 1. some line starts with `SGR RULE` (`\A|\n` means "a line start", and `[^\n]*\n` means the
//!    line is followed by another one);
//! 2. the next line is exactly the composer line (the `\n` after it means a third line exists);
//! 3. the third line starts with `SGR RULE SGR [ \t]*`. That part is greedy and cannot give
//!    anything back usefully: a shorter match leaves `─`, `ESC` or a blank in front of the
//!    footer, and the footer must start with `\n` or be whitespace to the end. Call the rest of
//!    the line `R`;
//! 4. if `R` is not empty, the footer group cannot start (it needs `\n` first), so `\s*\Z`
//!    must take `R` and everything after it: all whitespace;
//! 5. if `R` is empty, the group takes up to 8 lines, each not starting with `SGR RULE`, and
//!    `\s*\Z` takes the rest. A line the group takes only in part leaves a whitespace rest,
//!    which is the same as taking it whole. So: let `m` be the number of footer lines up to the
//!    last one that is not whitespace only; it must be at most 8 and none of those `m` lines may
//!    start with `SGR RULE`. Taking more lines than `m` only adds conditions.
//!
//! Whitespace is Python's `str.isspace`, which is what `\s` meant in the prototype.

use regex::Regex;

use crate::model::BoxPattern;
use crate::PatternError;

#[derive(Clone, Debug)]
pub(crate) struct CompiledBox {
    top: Regex,
    line: Regex,
    bottom: Regex,
    footer_max: usize,
    footer_forbid: Regex,
}

/// Python's `str.isspace`: Unicode whitespace plus the four ASCII separators U+001C..U+001F.
pub(crate) fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn all_space(s: &str) -> bool {
    s.chars().all(py_space)
}

impl CompiledBox {
    pub(crate) fn new(name: &str, p: &BoxPattern) -> Result<CompiledBox, PatternError> {
        let compile = |part: &str, src: &str| {
            Regex::new(src).map_err(|e| PatternError {
                check: format!("{name}.{part}"),
                message: e.to_string(),
            })
        };
        Ok(CompiledBox {
            top: compile("top", &p.top)?,
            line: compile("line", &p.line)?,
            bottom: compile("bottom", &p.bottom)?,
            footer_max: p.footer_max,
            footer_forbid: compile("footer_forbid", &p.footer_forbid)?,
        })
    }

    pub(crate) fn is_match(&self, text: &str) -> bool {
        let lines: Vec<&str> = text.split('\n').collect();
        if lines.len() < 3 {
            return false;
        }
        (0..lines.len() - 2).any(|i| self.matches_at(&lines, i))
    }

    fn matches_at(&self, lines: &[&str], i: usize) -> bool {
        if !self.top.is_match(lines[i]) || !self.line.is_match(lines[i + 1]) {
            return false;
        }
        let third = lines[i + 2];
        let end = match self.bottom.find(third) {
            Some(m) if m.start() == 0 => m.end(),
            _ => return false,
        };
        let rest = &third[end..];
        let footer = &lines[i + 3..];
        if !rest.is_empty() {
            return all_space(rest) && footer.iter().all(|l| all_space(l));
        }
        let used = footer
            .iter()
            .rposition(|l| !all_space(l))
            .map_or(0, |p| p + 1);
        used <= self.footer_max
            && footer[..used]
                .iter()
                .all(|l| !self.footer_forbid.is_match(l))
    }
}
