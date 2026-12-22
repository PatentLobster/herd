//! A fake herdr for trying herd by hand: the
//! in-memory fake of `herdr_client::fake`, set up as the acceptance tests set it up. A
//! started agent is ready at once and shows Claude 2.1.351's empty composer (a sample from
//! herd-composer); a prompt gives a short turn. Runs until stdin closes.
//!
//! ```text
//! cargo run -p herd --example story-herdr
//! ```
//!
//! It is not herdr, and it never touches a real herdr socket.

use std::time::Duration;

use herd_composer::ReadKind;
use herdr_client::fake::{FakeHerdr, LaunchOutcome, LaunchPlan, PromptPlan};
use herdr_client::AgentStatus;
use tokio::io::AsyncReadExt;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let idle =
        herd_composer::samples::screen("claude", "2.1.351", "idle-empty", ReadKind::VisibleAnsi)
            .unwrap_or_default()
            .to_string();
    let fake = FakeHerdr::start().await?;
    fake.on_agent_start(LaunchPlan {
        delay: Duration::from_millis(300),
        outcome: LaunchOutcome::Ready {
            status: AgentStatus::Idle,
            screen: Some(idle.clone()),
            session: None,
        },
    });
    fake.on_agent_prompt(PromptPlan::Turn {
        working_after: Duration::from_millis(200),
        working_for: Duration::from_secs(2),
        then: AgentStatus::Idle,
        screen_after: Some(idle),
    });
    println!("{}", fake.socket_path().display());
    eprintln!("story herdr listening; close stdin (Ctrl-D) to stop");
    let mut sink = Vec::new();
    tokio::io::stdin().read_to_end(&mut sink).await?;
    Ok(())
}
