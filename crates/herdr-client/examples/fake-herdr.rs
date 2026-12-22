//! Runs the fake herdr server until stdin closes, for poking at it by hand:
//!
//! ```text
//! cargo run --example fake-herdr
//! cargo run --bin herdr-probe -- --socket <printed path> --write-checks
//! ```
//!
//! It is the in-memory fake of `herdr_client::fake`, not a herdr.

use herdr_client::fake::FakeHerdr;
use herdr_client::AgentStatus;
use tokio::io::AsyncReadExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let fake = FakeHerdr::start().await?;
    fake.with_model(|model| {
        for (n, status) in [
            AgentStatus::Working,
            AgentStatus::Idle,
            AgentStatus::Blocked,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some((_, pane)) = model.add_tab("w1", Some(&format!("item-{n}"))) {
                model.add_agent(&pane, Some(&format!("worker-{n}")), "claude", status);
            }
        }
    });
    println!("{}", fake.socket_path().display());
    eprintln!("fake herdr listening; close stdin (Ctrl-D) to stop");
    let mut sink = Vec::new();
    tokio::io::stdin().read_to_end(&mut sink).await?;
    Ok(())
}
