#![cfg(feature = "stdio")]
// The Bun process owns both short-lived tokens. Only their ACP descriptors cross the pipe.
use acp_client::{
    Error, OpenMode,
    adapters::{mcp::McpServer, stdio::*},
};
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::Notify,
    time::timeout,
};

const SERVER: &str = "lexdistill-session";
const TOOL: &str = "mistakes.list";

fn options(server: McpServer) -> SessionOptions {
    SessionOptions {
        mcp_servers: vec![server],
        ..Default::default()
    }
}

async fn query(chat: &mut Conversation) -> Result<(), Error> {
    let mut text = String::new();
    chat.prompt("main", |s| text.push_str(s)).await?;
    assert_eq!(text, r#"[{"id":"main"}]"#);
    Ok(())
}

#[tokio::test]
#[ignore = "requires Node, Bun and LEXDISTILL_ROOT with gateway dependencies installed"]
async fn isolate_and_revoke_lexdistill_session_tools() {
    timeout(Duration::from_secs(25), exercise())
        .await
        .expect("LexDistill test timed out")
        .unwrap();
}

async fn exercise() -> Result<(), Error> {
    let root = PathBuf::from(std::env::var_os("LEXDISTILL_ROOT").expect("missing LEXDISTILL_ROOT"))
        .canonicalize()
        .unwrap();
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let sdk = root.join("apps/gateway/node_modules/@modelcontextprotocol/sdk");
    let agent = || {
        AcpAgentConfig::new("node")
            .arg(fixtures.join("mcp-loopback.mjs").to_str().unwrap())
            .arg("lexdistill")
            .arg(sdk.to_str().unwrap())
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut host = Command::new("bun")
        .arg("--no-install")
        .arg(fixtures.join("lexdistill.mjs"))
        .arg(&root)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut commands = host.stdin.take().unwrap();
    let mut events = BufReader::new(host.stdout.take().unwrap()).lines();
    let specs = events
        .next_line()
        .await
        .unwrap()
        .expect("missing session descriptors");
    let [a, b]: [McpServer; 2] = serde_json::from_str(&specs).unwrap();
    let saved = with_session(agent(), dir, OpenMode::New, options(a), async |main| {
        with_session(agent(), dir, OpenMode::New, options(b), async |import| {
            assert_eq!(main.opened().id, import.opened().id);
            main.require_mcp_tool(SERVER, TOOL)?;
            import.require_mcp_tool(SERVER, TOOL)?;
            let primary = main.monitor_mcp(SERVER)?;
            let temporary = import.monitor_mcp(SERVER)?;
            commands.write_all(b"discovered\n").await.unwrap();
            let names = events.next_line().await.unwrap().unwrap();
            let [one, two]: [Vec<&str>; 2] = serde_json::from_str(&names).unwrap();
            let _main_live = primary.discovered_tools(&one)?;
            let temp_live = temporary.discovered_tools(&two)?;
            query(main).await?;

            // Revoke after one completed tool call while its ACP prompt is still live.
            let returned = Notify::new();
            let (interrupted, ()) = tokio::join!(
                import.prompt("import", |s| {
                    assert_eq!(s, r#"[{"id":"import"}]"#);
                    returned.notify_one();
                }),
                async {
                    returned.notified().await;
                    commands.write_all(b"revoke\n").await.unwrap();
                    assert_eq!(
                        events.next_line().await.unwrap().as_deref(),
                        Some("revoked")
                    );
                    temporary.revoke();
                }
            );
            assert_eq!(interrupted, Err(Error::McpUnavailable));
            drop(temp_live);
            assert!(!temporary.is_ready() && primary.is_ready());
            assert_eq!(
                import.prompt("blocked", |_| panic!()).await,
                Err(Error::McpUnavailable)
            );
            query(main).await?;
            Ok(main.opened().id.clone())
        })
        .await
    })
    .await?;
    // A new transport and credential require a fresh discovery on the saved session.
    commands.write_all(b"rotate\n").await.unwrap();
    let descriptor = events.next_line().await.unwrap().unwrap();
    let server = serde_json::from_str(&descriptor).unwrap();
    with_session(
        agent().arg("restore"),
        dir,
        OpenMode::RestoreOnly(&saved),
        options(server),
        async |chat| {
            chat.require_mcp_tool(SERVER, TOOL)?;
            let monitor = chat.monitor_mcp(SERVER)?;
            assert!(!monitor.is_ready());
            commands.write_all(b"restored\n").await.unwrap();
            let names = events.next_line().await.unwrap().unwrap();
            let tools: Vec<&str> = serde_json::from_str(&names).unwrap();
            let _live = monitor.discovered_tools(&tools)?;
            query(chat).await
        },
    )
    .await?;
    commands.write_all(b"finish\n").await.unwrap();
    drop(commands);
    assert_eq!(
        events.next_line().await.unwrap().as_deref(),
        Some("finished")
    );
    assert!(host.wait().await.unwrap().success());
    Ok(())
}
