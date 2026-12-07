//! Her desktop on another computer, opt-in.
//!
//! It drives the real desktop reached at `LUCINA_TETRIS_SPACE` (the phone tetris, through
//! the tunnel unit on nezopt), so it is `#[ignore]` by default and also wants
//! `LUCINA_TETRIS_LIVE=1`:
//!
//! ```text
//! LUCINA_TETRIS_LIVE=1 LUCINA_TETRIS_SPACE=direct:127.0.0.1:32181 \
//!   LUCINA_TETRIS_SHELL=/home/nez/Projects/Lucina/lucina-cua/scripts/tetris-cua-mcp.sh \
//!   cargo test -p lucina-computer-use --test tetris -- --ignored --nocapture
//! ```
//!
//! With the two environment names of [`lucina_computer_use::Spaces`] set, it proves what the
//! apps' Computer page needs from a desktop that is not the `lucina-workspace` container: the
//! shell and the screen come from that computer, its address resolves without the container
//! registry, and the live view mints a ticket there.

use std::time::Duration;

use lucina_computer_use::{
    viewer::{machine_url, mint, ViewMode, ViewerConfig},
    Sandbox, SandboxId, Spaces,
};
use serde_json::json;

fn var(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| panic!("{name} must be set: this test drives one real computer"))
}

#[tokio::test]
#[ignore = "drives the real desktop named by LUCINA_TETRIS_SPACE"]
async fn her_desktop_is_the_computer_the_environment_names() {
    if std::env::var("LUCINA_TETRIS_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: set LUCINA_TETRIS_LIVE=1 to drive the real computer");
        return;
    }
    let space = var("LUCINA_TETRIS_SPACE");
    let shell = var("LUCINA_TETRIS_SHELL");
    // This test is the only thread of its process so far: the names are read once, below.
    std::env::set_var("LUCINA_CUA_WORKSPACE_SPACE", &space);
    std::env::set_var("LUCINA_CUA_WORKSPACE_SHELL", &shell);

    // The desktop is the computer the environment names, and nothing else moved.
    let spaces = Spaces::global();
    assert_eq!(spaces.workspace, space, "the desktop's space");
    assert_eq!(
        spaces.workspace_shell,
        std::path::Path::new(&shell),
        "the desktop's proxy"
    );
    assert_eq!(
        spaces.android,
        Spaces::DEFAULT_ANDROID_SPACE,
        "the Android sandbox keeps its default"
    );
    assert_eq!(
        Spaces::global().space(SandboxId::Workspace),
        SandboxId::Workspace.space()
    );

    // Her shell runs there.
    let sb = Sandbox::workspace();
    assert_eq!(sb.space(), space);
    assert_eq!(sb.script(), std::path::Path::new(&shell));
    let who = sb.bash("uname -m; id -un", Some(15)).await.unwrap();
    let who = lucina_computer_use::text_of(&who);
    eprintln!("the computer says: {who}");
    assert!(who.contains("exit 0"), "{who}");

    // Her screen comes from there, as an image the apps can show.
    let r = lucina_computer_use::input::agent_tool(
        &sb,
        SandboxId::Workspace,
        "get_desktop_state",
        json!({}),
    )
    .await
    .unwrap();
    let (mime, data) = lucina_computer_use::image_of(&r).expect("a screenshot from the desktop");
    eprintln!("screen: {mime}, {} bytes of base64", data.len());

    // The live view finds the computer by its address, with no container registry involved.
    let cfg = ViewerConfig::from_env();
    let want = format!(
        "http://{}",
        space
            .strip_prefix("direct:")
            .expect("a space reached by address")
    );
    assert_eq!(machine_url(&cfg, SandboxId::Workspace).unwrap(), want);
    let ticket = mint(
        &cfg,
        SandboxId::Workspace,
        ViewMode::Watch,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!(ticket.machine, want);
    assert!(!ticket.ticket.is_empty(), "a viewer ticket");
    eprintln!("live view: a ticket for {}", ticket.machine);
}
