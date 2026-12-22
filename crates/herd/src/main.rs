//! The `herd` binary (also run as `herdd`).

fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(herd::main_entry(std::env::args_os().collect()))
}
