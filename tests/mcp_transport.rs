#![cfg(feature = "stdio")]
// Opt-in because this test needs a local Node installation and the official MCP SDK.
use acp_client::{
    Error, OpenMode,
    adapters::{mcp::*, stdio::*},
};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{ChildStdout, Command},
    time::timeout,
};

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/mcp-loopback.mjs"
);

fn agent() -> AcpAgentConfig {
    AcpAgentConfig::new("node").arg(SCRIPT)
}
fn options(port: u16, kind: &str) -> SessionOptions {
    let url = format!("http://127.0.0.1:{port}/{kind}");
    let headers = vec![HttpHeader::new(
        "Authorization",
        format!("Bearer fixture-{kind}"),
    )];
    let server = match kind {
        "http" => McpServer::Http(McpServerHttp::new("shared", url).headers(headers)),
        "sse" => McpServer::Sse(McpServerSse::new("shared", url).headers(headers)),
        _ => unreachable!(),
    };
    SessionOptions {
        mcp_servers: vec![server],
        ..Default::default()
    }
}

type Events = Lines<BufReader<ChildStdout>>;
async fn discover(events: &mut Events, kind: &str, monitor: &McpMonitor) -> McpConnection {
    eprintln!("waiting for {kind} tools/list");
    let event = events.next_line().await.unwrap().expect("MCP host stopped");
    eprintln!("received {kind} discovery");
    let tools: Vec<&str> =
        serde_json::from_str(event.strip_prefix(&format!("{kind} listed ")).unwrap()).unwrap();
    monitor.discovered_tools(&tools).unwrap()
}
async fn call(chat: &mut Conversation, input: &str, expected: &str) -> Result<(), Error> {
    eprintln!("waiting for {expected}");
    let mut text = String::new();
    chat.prompt(input, |s| text.push_str(s)).await?;
    assert_eq!(text, expected);
    eprintln!("received {expected}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires Node and MCP_TEST_SDK pointing at @modelcontextprotocol/sdk 1.32.0"]
async fn independent_http_and_sse_sessions_reconnect_without_replaying_tools() {
    timeout(Duration::from_secs(25), exercise())
        .await
        .expect("loopback timed out")
        .unwrap();
}

async fn exercise() -> Result<(), Error> {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path();
    let mut host = Command::new("node")
        .args([SCRIPT, "host"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut commands = host.stdin.take().unwrap();
    let mut events = BufReader::new(host.stdout.take().unwrap()).lines();
    let port = events
        .next_line()
        .await
        .unwrap()
        .expect("missing port")
        .parse()
        .unwrap();
    with_session(
        agent(),
        cwd,
        OpenMode::New,
        options(port, "http"),
        async |http| {
            http.require_mcp_tool("shared", "echo")?;
            let a = http.monitor_mcp("shared")?;
            let http_live = discover(&mut events, "http", &a).await;
            with_session(
                agent(),
                cwd,
                OpenMode::New,
                options(port, "sse"),
                async |sse| {
                    sse.require_mcp_tool("shared", "echo")?;
                    let b = sse.monitor_mcp("shared")?;
                    let sse_live = discover(&mut events, "sse", &b).await;
                    tokio::try_join!(
                        call(http, "main", "http/1/main"),
                        call(sse, "topic", "sse/1/topic")
                    )?;

                    commands.write_all(b"http\n").await.unwrap();
                    assert_eq!(events.next_line().await.unwrap().unwrap(), "http closed");
                    drop(http_live);
                    assert!(!a.is_ready() && b.is_ready());
                    let (result, http_restored) = tokio::join!(
                        async {
                            tokio::try_join!(
                                call(http, "again", "http/2/again"),
                                call(sse, "still", "sse/2/still")
                            )
                        },
                        discover(&mut events, "http", &a)
                    );
                    result?;
                    commands.write_all(b"sse\n").await.unwrap();
                    assert_eq!(events.next_line().await.unwrap().unwrap(), "sse closed");
                    drop(sse_live);
                    assert!(a.is_ready() && !b.is_ready());
                    let (result, sse_restored) = tokio::join!(
                        async {
                            tokio::try_join!(
                                call(http, "still", "http/3/still"),
                                call(sse, "again", "sse/3/again")
                            )
                        },
                        discover(&mut events, "sse", &b)
                    );
                    result?;
                    assert!(a.is_ready() && b.is_ready());
                    commands.write_all(b"revoke\n").await.unwrap();
                    assert_eq!(events.next_line().await.unwrap().unwrap(), "http closed");
                    drop(http_restored);
                    assert_eq!(
                        http.prompt("blocked", |_| panic!()).await,
                        Err(Error::AuthenticationRequired)
                    );
                    let _late = a.discovered();
                    assert!(!a.is_ready() && b.is_ready());
                    assert_eq!(
                        http.prompt("late", |_| panic!()).await,
                        Err(Error::SessionClosed)
                    );
                    call(sse, "independent", "sse/4/independent").await?;
                    drop(sse_restored);
                    Ok(())
                },
            )
            .await
        },
    )
    .await?;
    eprintln!("closing MCP host");
    drop(commands);
    assert!(host.wait().await.unwrap().success());
    Ok(())
}
