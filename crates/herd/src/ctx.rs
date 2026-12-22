//! The caller context: the only place in herd's own crates that reads `HERDR_PANE_ID`,
//! `HERD_SESSION`, `HERD_RULE_RUN` and the harness session id variables (test a0 checks it).
//! herdd decides who the caller is from this evidence (wire.md section 5).

use herd_profile::harness::Manifests;
use herd_protocol::{Ctx, Home};

/// The variables the manifests name in `[session].id_env` (wire.md section 2: manifests as
/// data): the acknowledged manifests under `state/acked/harness` when a home is known, else
/// the built-in ones. Sorted and deduplicated, so the first set variable wins in a stable
/// order.
pub fn harness_id_vars(home: Option<&Home>) -> Vec<String> {
    let manifests = home
        .and_then(|h| Manifests::with_dir(&h.acked_dir().join("harness")).ok())
        .unwrap_or_else(Manifests::builtin);
    let mut vars: Vec<String> = manifests
        .iter()
        .map(|m| m.session.id_env.clone())
        .filter(|v| !v.is_empty())
        .collect();
    vars.sort();
    vars.dedup();
    vars
}

/// The pane id herdr set (`HERDR_PANE_ID`).
pub fn pane() -> Option<String> {
    std::env::var("HERDR_PANE_ID")
        .ok()
        .filter(|s| !s.is_empty())
}

/// `HERD_SESSION`, only when it has the session id form (cli.md section 1).
pub fn herd_session() -> Option<String> {
    std::env::var("HERD_SESSION")
        .ok()
        .filter(|s| herd_protocol::ids::session_id(s).is_ok())
}

/// The caller context sent with every request, with the built-in manifests' id variables.
pub fn from_env() -> Ctx {
    from_env_in(None)
}

/// The caller context, with the id variables of the manifests acknowledged under `home`.
pub fn from_env_in(home: Option<&Home>) -> Ctx {
    let mut c = with_harness_id(home, |v| std::env::var(v).ok());
    c.session = herd_session();
    c.pane = pane();
    c.rule_run = std::env::var("HERD_RULE_RUN")
        .ok()
        .filter(|s| !s.is_empty());
    c.cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    c
}

/// A context with only the harness session id: the first id variable of the manifests
/// that `get` answers with a non-empty value.
fn with_harness_id(home: Option<&Home>, get: impl Fn(&str) -> Option<String>) -> Ctx {
    let mut c = Ctx::default();
    for v in harness_id_vars(home) {
        if let Some(val) = get(&v).filter(|val| !val.is_empty()) {
            c.harness_session = Some(val);
            c.harness_session_var = Some(v);
            break;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_variables_come_from_the_manifests() {
        let vars = harness_id_vars(None);
        // Every built-in manifest's id_env, Pi's included.
        for v in ["CLAUDE_CODE_SESSION_ID", "CODEX_THREAD_ID", "PI_SESSION_ID"] {
            assert!(vars.iter().any(|x| x == v), "{v} in {vars:?}");
        }
        // A profile manifest adds its own variable.
        let home = herd_testkit::temp_home();
        let dir = home.home.acked_dir().join("harness");
        std::fs::create_dir_all(&dir).unwrap();
        let text = herd_profile::harness::builtin_text("pi")
            .unwrap()
            .replace("id_env = \"PI_SESSION_ID\"", "id_env = \"PI_THREAD_X\"");
        std::fs::write(dir.join("pi.toml"), text).unwrap();
        let vars = harness_id_vars(Some(&home.home));
        assert!(vars.iter().any(|x| x == "PI_THREAD_X"), "{vars:?}");
        assert!(!vars.iter().any(|x| x == "PI_SESSION_ID"), "{vars:?}");
    }

    #[test]
    fn the_context_carries_pis_session_id() {
        // Only PI_SESSION_ID is set: the context sends it, and names the variable.
        let c = with_harness_id(None, |v| {
            (v == "PI_SESSION_ID").then(|| "pi-123".to_string())
        });
        assert_eq!(c.harness_session.as_deref(), Some("pi-123"));
        assert_eq!(c.harness_session_var.as_deref(), Some("PI_SESSION_ID"));
        // An empty value is not an id.
        let c = with_harness_id(None, |v| (v == "PI_SESSION_ID").then(String::new));
        assert_eq!(c.harness_session, None);
    }
}
