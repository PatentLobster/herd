//! The `artifacts` binary: argv dispatch only.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(artifacts::cli::main(&args));
}
