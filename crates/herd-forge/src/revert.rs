//! Telling a revert of a merged pull request from other work on its base branch, by the
//! words git and GitHub write and nothing looser (profile.md section 3, "`[grades]`").
//!
//! A commit reverts a merged pull request when its message has a line that says so:
//!
//! - `This reverts commit <sha>`, which `git revert` writes, where `<sha>` is the PR's merge
//!   commit (at least 7 hex digits of it);
//! - `Reverts owner/name#N`, which GitHub's Revert button writes in the new PR's description,
//!   and which a squash merge of that PR keeps.
//!
//! A title that only looks like the PR's, a revert written by hand under other words, or one
//! of a single commit of a PR that was rebased in, is not counted.

use crate::query::PrRef;

/// The fewest hex digits of a sha herd matches.
const MIN_SHA: usize = 7;

/// `message` says its commit reverts `pr`, which GitHub merged as `merged_sha`. The merge
/// commit itself never reverts its own PR: the caller leaves it out.
pub fn reverts(message: &str, pr: &PrRef, merged_sha: &str) -> bool {
    message
        .lines()
        .map(str::trim)
        .any(|l| names_commit(l, merged_sha) || names_pr(l, pr))
}

/// `This reverts commit <sha>` with `<sha>` the start of `merged_sha`.
fn names_commit(line: &str, merged_sha: &str) -> bool {
    let Some(rest) = line.strip_prefix("This reverts commit ") else {
        return false;
    };
    let hex: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
    let after = rest[hex.len()..].chars().next();
    hex.len() >= MIN_SHA
        && merged_sha
            .get(..hex.len())
            .is_some_and(|m| m.eq_ignore_ascii_case(&hex))
        && after.is_none_or(|c| matches!(c, '.' | ',' | ' '))
}

/// `Reverts owner/name#N`, the whole line.
fn names_pr(line: &str, pr: &PrRef) -> bool {
    line.strip_prefix("Reverts ")
        .is_some_and(|r| r.trim_end_matches('.').eq_ignore_ascii_case(&pr.short()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MERGED: &str = "4f1c2b9a7d3e5f60718293a4b5c6d7e8f9a0b1c2";

    fn pr() -> PrRef {
        PrRef::new("example-org/docs", 12).unwrap()
    }

    #[test]
    fn git_revert_and_the_revert_button_are_counted() {
        // `git revert` of a squash merge, and of a merge commit.
        let git = format!("Revert \"Fix the intro (#12)\"\n\nThis reverts commit {MERGED}.\n");
        assert!(reverts(&git, &pr(), MERGED));
        let merge = format!(
            "Revert \"Merge pull request #12 from example-org/fix\"\n\nThis reverts commit \
             {MERGED}, reversing\nchanges made to 0123456789abcdef0123456789abcdef01234567.\n"
        );
        assert!(reverts(&merge, &pr(), MERGED));
        // A shortened sha, at least seven digits of it.
        assert!(reverts("x\n\nThis reverts commit 4f1c2b9.", &pr(), MERGED));
        // GitHub's Revert button, squashed with the new PR's description.
        let button = "Revert \"Fix the intro\" (#13)\n\nReverts example-org/docs#12";
        assert!(reverts(button, &pr(), MERGED));
    }

    #[test]
    fn anything_looser_is_not_counted() {
        for message in [
            // Another commit, or too few digits to tell.
            "Revert \"x\"\n\nThis reverts commit 0000000000000000000000000000000000000000.",
            "Revert \"x\"\n\nThis reverts commit 4f1c2b.",
            // More digits than the merge commit has in common with it.
            "Revert \"x\"\n\nThis reverts commit 4f1c2b9a7d3e5f60718293a4b5c6d7e8f9a0b1c3.",
            // Another PR, or a number that only starts the same.
            "Reverts example-org/docs#13",
            "Reverts example-org/docs#123",
            "Reverts example-org/app#12",
            // The words in a sentence, or a title alone.
            "Fix the intro again; this reverts commit 4f1c2b9 in part",
            "Revert \"Fix the intro (#12)\"",
            "Mentions example-org/docs#12 and Reverts example-org/docs#12 later in a line",
        ] {
            assert!(!reverts(message, &pr(), MERGED), "{message}");
        }
    }
}
