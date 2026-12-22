//! The nightly backup. Once a day herdd copies the store into `state/backups/` as one verified
//! snapshot made by the engine (`Store::backup`), while herd keeps working, and keeps the
//! newest [`KEEP`] copies. The copies made before a schema migration sit beside them and are
//! never removed here.

use std::path::Path;
use std::sync::Arc;

use herd_protocol::time::format_ms;

use crate::state::Shared;

/// How many nightly copies are kept.
pub(crate) const KEEP: usize = 14;
const PREFIX: &str = "herd.db.nightly-";
const SUFFIX: &str = ".backup";

/// Looks for a due backup `backup_first` after start, then every `backup_check`.
pub(crate) async fn run(shared: Arc<Shared>) {
    tokio::time::sleep(shared.timings.backup_first).await;
    loop {
        pass(&shared).await;
        tokio::time::sleep(shared.timings.backup_check).await;
    }
}

/// Today's date where the owner is, `YYYY-MM-DD`.
fn today(shared: &Shared) -> String {
    let now = shared.now();
    let local = now + i64::from(shared.zone.offset_s(now)) * 1000;
    format_ms(local)[..10].to_string()
}

/// Makes today's copy unless it is there, then drops the oldest beyond [`KEEP`].
async fn pass(shared: &Arc<Shared>) {
    let dir = shared.home.backups_dir();
    let day = today(shared);
    let name = format!("{PREFIX}{day}{SUFFIX}");
    if dir.join(&name).exists() {
        return;
    }
    match shared.store.backup(dir.join(&name)).await {
        Ok(report) => {
            prune(&dir);
            if !report.problems.is_empty() {
                shared
                    .notice_once(
                        &format!("backup_problems:{day}"),
                        "backup",
                        format!(
                            "the nightly backup {name} was made, but the database breaks some \
                             of its own rules: {}",
                            report.problems.join("; ")
                        ),
                    )
                    .await;
            }
        }
        Err(e) => {
            shared
                .notice_once(
                    &format!("backup_failed:{day}"),
                    "backup",
                    format!("the nightly backup failed ({e}); herd tries again within the hour"),
                )
                .await;
        }
    }
}

/// Removes the oldest nightly copies beyond [`KEEP`]. The date in the name sorts them.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with(PREFIX) && n.ends_with(SUFFIX))
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(KEEP);
    for n in &names[..extra] {
        let _ = std::fs::remove_file(dir.join(n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_the_newest_nightly_copies_and_nothing_else_is_touched() {
        let dir = herd_testkit::test_dir();
        for d in 1..=20 {
            std::fs::write(
                dir.path().join(format!("{PREFIX}2026-11-{d:02}{SUFFIX}")),
                "",
            )
            .unwrap();
        }
        std::fs::write(dir.path().join("herd.db.v1-to-v2.backup"), "").unwrap();
        prune(dir.path());
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left.len(), KEEP + 1);
        assert_eq!(left[0], format!("{PREFIX}2026-11-07{SUFFIX}"));
        assert_eq!(left[KEEP - 1], format!("{PREFIX}2026-11-20{SUFFIX}"));
        assert_eq!(left[KEEP], "herd.db.v1-to-v2.backup");
    }
}
