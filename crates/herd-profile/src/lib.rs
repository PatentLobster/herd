//! herd's profile directory: `profile.toml`, `policy.toml`, `rules.toml`, harness manifests
//! and templates; validation, acknowledgement classes, [`ActiveProfile`] and the pure
//! [`policy::decide`].
//!
//! - [`files`]: the three TOML files, typed and validated (profile.md sections 2, 3, 6).
//! - [`ack`]: what applies at once and what waits; hashes; installing an acknowledged copy
//!   (profile.md section 4).
//! - [`edit`]: the owner's edits from the board: one key set with comments kept, and what
//!   a new copy would change, each change marked as applying at once or waiting.
//! - [`policy`]: levels, compiled defaults and maxima, `decide()` (profile.md section 3).
//! - [`paths`]: what the lanes read of a pull request: its files, path globs, its labels.
//! - [`harness`]: manifests, argv, agent names, the hook dialect (harness.md).
//! - [`template`]: strict rendering, contracts, first prompts (profile.md section 5).
//! - [`zone`]: time zones by name, for the lanes' schedules (profile.md section 3).
//!
//! A pure library: no herdr, no network, no processes; it reads only the paths it is given,
//! and the machine's time zone files.
//! Contract: `docs/reference/` DRAFT api 0, revision 3.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ack;
pub mod diff;
pub mod edit;
pub mod files;
pub mod harness;
pub mod paths;
pub mod policy;
pub mod rights;
pub mod schedule;
pub mod template;
pub mod zone;

use std::path::Path;

use herd_protocol::Home;

use files::{PolicyToml, ProfileError, ProfileToml, RulesToml};

/// The profile herdd runs on.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveProfile {
    /// False: compiled defaults (P5, I13): no herdr connection, no rules, no grants.
    pub acked: bool,
    /// The profile name stamped on events.
    pub name: String,
    /// The acknowledged `profile.toml`.
    pub profile: Option<ProfileToml>,
    /// The acknowledged `policy.toml`. With an acknowledged profile this is always `Some`
    /// (the compiled policy when the profile has no `policy.toml`), so grants apply.
    pub policy: Option<PolicyToml>,
    /// The acknowledged `rules.toml`.
    pub rules: Option<RulesToml>,
    /// Built-in manifests with the acknowledged `harness/` applied.
    pub manifests: harness::Manifests,
    /// The acknowledged templates.
    pub templates: template::Templates,
    /// Content hash of the acknowledged `policy.toml` as loaded; None when there is none
    /// (the compiled policy applies).
    pub policy_hash: Option<String>,
    /// profile.md section 9: the acknowledgement of `policy.toml` checks out against the
    /// store (its `ack:policy.toml` row and that row's event: the owner on the web, or
    /// herdd installing a free or tightening change, with this hash). herdd sets it after
    /// each load; a loaded profile starts untrusted unless it has no `policy.toml`. While
    /// false, no act of another caller runs at `auto` (it is clamped to `click`).
    pub policy_trusted: bool,
    /// Content hash of the acknowledged `rules.toml` as loaded; None when there is none.
    pub rules_hash: Option<String>,
    /// profile.md section 9 for `rules.toml`: its acknowledgement points at the owner's web
    /// event with this hash. herdd sets it after each load. While false no rule fires.
    pub rules_trusted: bool,
}

impl ActiveProfile {
    /// Compiled defaults (P5, I13): no profile, no policy file (every act kind at its
    /// compiled default: `click` for [`policy::CLICK_DEFAULT_KINDS`], `suggest` for the
    /// others, `merge` `off`), no rules, no grants, the built-in manifests, no templates.
    pub fn defaults(name: &str) -> ActiveProfile {
        ActiveProfile {
            acked: false,
            name: name.to_string(),
            profile: None,
            policy: None,
            rules: None,
            manifests: harness::Manifests::builtin(),
            templates: template::Templates::default(),
            policy_hash: None,
            policy_trusted: true,
            rules_hash: None,
            rules_trusted: false,
        }
    }

    /// The acknowledged profile: reads only `state/acked/`. An error when no `profile.toml`
    /// was ever acknowledged, or when an acknowledged file does not validate.
    pub fn load_acked(home: &Home) -> Result<ActiveProfile, Vec<ProfileError>> {
        load_dir(&home.acked_dir(), true)
    }

    /// The `name` of the live `profile.toml`, for the store open before the first
    /// acknowledgement. Reads only `profile/profile.toml`, and only its `name` key.
    pub fn live_name(home: &Home) -> Option<String> {
        let text = std::fs::read_to_string(home.profile_dir().join("profile.toml")).ok()?;
        let table: toml::Table = toml::from_str(&text).ok()?;
        table
            .get("name")
            .and_then(toml::Value::as_str)
            .filter(|n| !n.is_empty() && n.len() <= 64 && !n.chars().any(char::is_control))
            .map(str::to_string)
    }
}

fn read(dir: &Path, rel: &str, errors: &mut Vec<ProfileError>) -> Option<String> {
    match std::fs::read_to_string(dir.join(rel)) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            errors.push(ProfileError::new(rel, None, format!("cannot read: {e}")));
            None
        }
    }
}

/// Loads a directory laid out like `profile/` (the live one or `state/acked/`).
fn load_dir(dir: &Path, acked: bool) -> Result<ActiveProfile, Vec<ProfileError>> {
    let mut errors = Vec::new();
    let profile = match read(dir, "profile.toml", &mut errors) {
        Some(t) => files::parse_profile(&t).map_err(|e| errors.extend(e)).ok(),
        None => {
            errors.push(ProfileError::new("profile.toml", None, "no profile.toml"));
            None
        }
    };
    let policy_text = read(dir, "policy.toml", &mut errors);
    let policy_hash = policy_text
        .as_ref()
        .map(|t| ack::content_hash(t.as_bytes()));
    let policy = match policy_text {
        Some(t) => files::parse_policy(&t).map_err(|e| errors.extend(e)).ok(),
        None => Some(PolicyToml::default()),
    };
    let rules_text = read(dir, "rules.toml", &mut errors);
    let rules_hash = rules_text.as_ref().map(|t| ack::content_hash(t.as_bytes()));
    let rules = match rules_text {
        Some(t) => files::parse_rules(&t).map_err(|e| errors.extend(e)).ok(),
        None => Some(RulesToml {
            schema: files::SCHEMA,
            rule: Vec::new(),
            judge: None,
            supervisor: None,
        }),
    };
    let manifests = harness::Manifests::with_dir(&dir.join("harness"))
        .map_err(|e| errors.extend(e))
        .unwrap_or_else(|()| harness::Manifests::builtin());
    let templates = template::Templates::load(&dir.join("templates")).unwrap_or_else(|e| {
        errors.push(ProfileError::new(
            "templates",
            None,
            format!("cannot read: {e}"),
        ));
        template::Templates::default()
    });
    if let Some(p) = &profile {
        errors.extend(cross_check(p, &manifests));
    }
    if let Some(p) = &policy {
        errors.extend(zones_check(p));
    }
    match (profile, errors.is_empty()) {
        (Some(p), true) => Ok(ActiveProfile {
            acked,
            name: p.name.clone(),
            profile: Some(p),
            policy,
            rules,
            manifests,
            templates,
            policy_trusted: policy_hash.is_none(),
            policy_hash,
            rules_trusted: false,
            rules_hash,
        }),
        _ => Err(errors),
    }
}

/// The errors loading `state/acked/` would give once `changes` (relative path, bytes) are
/// installed over it: the acknowledged files are copied to a private scratch directory under
/// `state/`, the changes written over them and the copy loaded as herdd loads the
/// acknowledged profile (each file, then the checks across files). Nothing in `state/acked/`
/// or `profile/` is written. Empty = the profile would load.
pub fn check_acked_with(
    home: &Home,
    changes: &[(String, Vec<u8>)],
) -> std::io::Result<Vec<ProfileError>> {
    let acked = home.acked_dir();
    ack::create_private_dirs(&home.state_dir())?;
    let scratch = home
        .state_dir()
        .join(format!(".check.{}", ack::random_suffix()));
    std::fs::create_dir(&scratch)?;
    let result = (|| {
        ack::create_private_dirs(&scratch)?;
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for rel in ack::list(&acked)? {
            if !changes.iter().any(|(r, _)| *r == rel) {
                files.push((rel.clone(), std::fs::read(acked.join(&rel))?));
            }
        }
        files.extend(changes.iter().cloned());
        for (rel, bytes) in &files {
            if !ack::is_profile_file(rel) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{rel:?} is not a profile file"),
                ));
            }
            let path = scratch.join(rel);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, bytes)?;
        }
        Ok(load_dir(&scratch, true).err().unwrap_or_default())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// Every time zone a lane's schedule names is one this machine has.
fn zones_check(p: &PolicyToml) -> Vec<ProfileError> {
    p.lane
        .iter()
        .enumerate()
        .filter_map(|(i, l)| Some((i, l.schedule.as_ref()?.timezone.as_deref()?)))
        .filter(|(_, z)| zone::valid_name(z))
        .filter_map(|(i, z)| {
            let e = zone::Zone::load(z).err()?;
            Some(ProfileError::new(
                "policy.toml",
                Some(&format!("lane[{i}].schedule.timezone")),
                e,
            ))
        })
        .collect()
}

/// Checks across files: every harness a role allows has a manifest that lists the role.
fn cross_check(p: &ProfileToml, manifests: &harness::Manifests) -> Vec<ProfileError> {
    let mut out = Vec::new();
    for role in herd_protocol::Role::ALL {
        for h in p.roles.get(*role).allow.keys() {
            match manifests.get(h) {
                None => out.push(ProfileError::new(
                    "profile.toml",
                    Some(&format!("roles.{role}.allow")),
                    format!("no manifest has the id {h:?}"),
                )),
                Some(m) if !m.allows_role(*role) => out.push(ProfileError::new(
                    "profile.toml",
                    Some(&format!("roles.{role}.allow")),
                    format!("the {h} manifest does not list role {role}"),
                )),
                Some(_) => {}
            }
        }
    }
    for w in p.roles.reviewer.by_worker.keys() {
        if manifests.get(w).is_none() {
            out.push(ProfileError::new(
                "profile.toml",
                Some("roles.reviewer.by_worker"),
                format!("no manifest has the id {w:?}"),
            ));
        }
    }
    out
}

/// `herd config check` for a directory laid out like `profile/`: every file parses and
/// validates, the files agree with each other, and every template renders against the
/// longest allowed ids. Empty = the profile is good.
pub fn check_dir(dir: &Path, herd_home: &Path) -> Vec<ProfileError> {
    let mut errors = Vec::new();
    let active = match load_dir(dir, false) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if let (Some(p), Some(r)) = (&active.profile, &active.rules) {
        errors.extend(files::validate_rules_with_profile(r, p, herd_home));
        errors.extend(template::check(&active.templates, &active.manifests, p));
    }
    errors
}
