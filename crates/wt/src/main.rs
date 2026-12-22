use std::io::Write;

use wt::config::Env;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `guard` branches off before the argument parser: nothing but a real deny may
    // exit with 2 there.
    if args.first().map(String::as_str) == Some("guard") {
        wt::guard::run(&args[1..]);
    }
    // A Ctrl-C or a harness timeout must not leave a `git fetch` behind (see `exec`).
    wt::exec::forward_signals_to_children();
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
    let done = wt::cli::run(&args, &Env::Process, cwd);
    if !done.stdout.is_empty() {
        let mut so = std::io::stdout().lock();
        let _ = so.write_all(done.stdout.as_bytes());
        let _ = so.flush();
    }
    std::process::exit(done.exit);
}
