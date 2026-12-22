//! The `herd` multi-call binary as a library: the CLI verbs, the socket client, the spool
//! writer, `herd hook`, `herd-<name>` dispatch, and `herd daemon`, which wires herd-observe
//! and herd-exec into herdd through [`engines::RealEngines`].
//!
//! The caller context is read only in [`ctx`].
#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cli;
pub mod client;
pub mod ctx;
pub mod engines;
pub mod ext;
pub mod hook;
pub mod spool;

use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use herd_protocol::Home;

/// The entry point: argv[0] basename `herdd` runs `herd daemon`.
pub fn main_entry(args: Vec<OsString>) -> u8 {
    let name = args
        .first()
        .and_then(|a| {
            Path::new(a)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    if name == "herdd" {
        let mut a = vec![OsString::from("herd"), OsString::from("daemon")];
        a.extend(args.into_iter().skip(1));
        return cli::run(a);
    }
    cli::run(args)
}

/// The per-user I14 lock directory: `<temp_dir>/herd-<uid>` (the uid of the home's owner).
pub fn default_instance_lock_dir(home: &Home) -> PathBuf {
    let uid = std::fs::metadata(home.root())
        .map(|m| m.uid())
        .or_else(|_| std::fs::metadata(std::env::temp_dir()).map(|m| m.uid()))
        .unwrap_or(0);
    std::env::temp_dir().join(format!("herd-{uid}"))
}

/// `herd daemon [--herdr-socket P] [--web-code-file P]`.
pub fn daemon_main(
    home: Home,
    herdr_socket: Option<PathBuf>,
    web_code_file: Option<PathBuf>,
) -> u8 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("herdd: cannot start the runtime: {e}");
            return 1;
        }
    };
    let herd_exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .unwrap_or_else(|_| PathBuf::from("herd"));
    let profile = herd_profile::ActiveProfile::load_acked(&home).ok();
    let (repos, worktrees) = profile
        .as_ref()
        .and_then(|p| p.profile.as_ref())
        .map(|p| {
            (
                PathBuf::from(&p.paths.repos_root),
                PathBuf::from(&p.paths.worktrees_root),
            )
        })
        .unwrap_or_default();
    let opener: Arc<dyn herdd::WebOpener> = match web_code_file {
        Some(p) => Arc::new(herdd::CodeFileOpener(p)),
        None => Arc::new(herdd::SystemOpener),
    };
    let engines = engines::RealEngines {
        versions: Arc::new(herd_exec::ProcessVersionProbe::new()),
        composer: Arc::new(herd_exec::BuiltinComposer),
        layout: Arc::new(herd_exec::PlanLayout),
        worktrees: Arc::new(herd_exec::WtCli {
            bin: PathBuf::from("wt"),
            repos_root: repos,
            worktrees_root: worktrees,
        }),
        herd_exe,
        daemon_path: std::env::var_os("PATH"),
        exec_timings: herd_exec::ExecTimings::default(),
    };
    // The forge goes through the `gh` program on herdd's PATH, with the profile's account
    // passed explicitly (profile.md P6); no `gh`, no forge.
    let forge = herdd::ForgeSetup {
        client: herd_forge::find_gh(std::env::var_os("PATH").as_deref())
            .map(|bin| Arc::new(herd_forge::GhCli::new(bin)) as Arc<dyn herd_forge::GitHub>),
        poll_override: None,
    };
    let cfg = herdd::DaemonConfig {
        instance_lock_dir: default_instance_lock_dir(&home),
        forge,
        linear: herdd::LinearSetup::default(),
        home,
        herdr_socket_override: herdr_socket,
        clock: Arc::new(herd_store::inject::SystemClock),
        entropy: Arc::new(herd_store::inject::OsEntropy),
        opener,
        engines: Arc::new(engines),
        timings: herdd::Timings::default(),
        temp_roots: vec![
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
            PathBuf::from("/private/tmp"),
        ],
    };
    rt.block_on(herdd::run(cfg))
}
