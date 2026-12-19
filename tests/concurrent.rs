#![cfg(all(feature = "test-agent", feature = "codex"))]
// Deliberately reuse the same provider IDs on independent child connections.
use acp_client::{
    Error, OpenMode,
    adapters::{
        codex,
        mcp::{McpServer, McpServerStdio},
        stdio,
    },
};
use std::{fs, future::pending, path::Path, time::Duration};
use tempfile::tempdir;
use tokio::{
    sync::{Barrier, Notify},
    time::timeout,
};

fn agent(dir: &Path, mode: &str) -> stdio::AcpAgentConfig {
    stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg(mode)
}
fn native(dir: &Path) -> codex::Config {
    fs::write(dir.join("mode"), "life").unwrap();
    let mut config = codex::Config::default();
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    config
}
fn options(trust: bool) -> stdio::SessionOptions {
    let mut permissions = stdio::Permissions::default();
    if trust {
        permissions = permissions.trust_tool("math", "add");
    }
    stdio::SessionOptions {
        permissions,
        mcp_servers: vec![McpServer::Stdio(McpServerStdio::new("math", "fixture"))],
        ..Default::default()
    }
}

#[tokio::test]
async fn cancelling_import_does_not_share_discovery_or_grants_with_main_and_topic() {
    let import = tempdir().unwrap();
    let main = tempdir().unwrap();
    let topic = tempdir().unwrap();
    let synced = Barrier::new(3);
    let cancelled = Barrier::new(3);
    let run_peer = |dir: &Path, trust| {
        let dir = dir.to_path_buf();
        let (synced, cancelled) = (&synced, &cancelled);
        async move {
            stdio::with_session(agent(&dir,"policy"),&dir,OpenMode::New,options(trust),async |chat| {
                let monitor=chat.monitor_mcp("math")?;
                let _live=monitor.discovered();
                let request=serde_json::json!({
                    "toolCall":{"toolCallId":"a","name":"mcp__math__add","title":"add","rawInput":{"n":1}},
                    "options":[{"optionId":"yes","name":"Yes","kind":"allow_once"}]
                }).to_string();
                for round in 0..2 {
                    let mut out=String::new();
                    chat.prompt(&request,|s|out.push_str(s)).await?;
                    assert_eq!(out,if trust {"yes"}else{"cancelled"});
                    if round==0 {
                        synced.wait().await;
                        cancelled.wait().await;
                        assert!(monitor.is_ready());
                    }
                }
                Ok(())
            }).await
        }
    };
    let importing = stdio::with_session(
        agent(import.path(), "recover"),
        import.path(),
        OpenMode::New,
        options(false),
        async |chat| {
            let monitor = chat.monitor_mcp("math")?;
            let live = monitor.discovered();
            let ready = Notify::new();
            let cancel = async {
                ready.notified().await;
                synced.wait().await;
            };
            let result = chat
                .prompt_until("hold", cancel, |s| {
                    assert_eq!(s, "ready");
                    ready.notify_one();
                })
                .await;
            assert_eq!(result, Err(Error::Cancelled));
            drop(live);
            assert!(!monitor.is_ready());
            cancelled.wait().await;
            Ok(())
        },
    );
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            importing,
            run_peer(main.path(), true),
            run_peer(topic.path(), false)
        )
    })
    .await
    .unwrap()
    .unwrap();
    for dir in [&main, &topic, &import] {
        let log = fs::read_to_string(dir.path().join("events")).unwrap();
        assert_eq!(
            log.matches("session/cancel").count(),
            usize::from(dir.path() == import.path())
        );
        assert!(!log.contains("session/load"));
    }
}

#[tokio::test]
async fn codex_interrupt_and_steer_target_only_their_respective_live_turns() {
    let main = tempdir().unwrap();
    let import = tempdir().unwrap();
    let both = Barrier::new(2);
    let interrupted = Notify::new();
    let importing = codex::with_session(
        native(import.path()),
        import.path(),
        OpenMode::New,
        async |chat| {
            let ready = Notify::new();
            let result = chat
                .prompt_until(
                    "hold",
                    async {
                        ready.notified().await;
                        both.wait().await;
                    },
                    |s| {
                        assert_eq!(s, "ready");
                        ready.notify_one();
                    },
                )
                .await;
            assert_eq!(result, Err(Error::Cancelled));
            interrupted.notify_one();
            Ok(())
        },
    );
    let chatting = codex::with_session(
        native(main.path()),
        main.path(),
        OpenMode::New,
        async |chat| {
            let ready = Notify::new();
            let (handle, receiver) = codex::steering();
            let mut out = String::new();
            let (turn, ack) = tokio::join!(
                chat.prompt_steerable("hold", receiver, pending(), |s| {
                    out.push_str(s);
                    ready.notify_one();
                }),
                async {
                    ready.notified().await;
                    both.wait().await;
                    interrupted.notified().await;
                    handle.steer("clarify").await
                }
            );
            ack?;
            assert_eq!(turn?, "t1");
            assert_eq!(out, "readycontinued");
            assert_eq!(chat.prompt("next", |s| assert_eq!(s, "next")).await?, "t2");
            Ok(())
        },
    );
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(importing, chatting)
    })
    .await
    .unwrap()
    .unwrap();
    for dir in [&main, &import] {
        let log = fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(
            log.matches("turn/interrupt").count(),
            usize::from(dir.path() == import.path())
        );
        assert_eq!(
            log.matches("turn/steer").count(),
            usize::from(dir.path() == main.path())
        );
    }
}

#[tokio::test]
async fn revoked_mcp_cancels_a_live_turn_and_cannot_be_rediscovered() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        options(false),
        async |chat| {
            let monitor = chat.monitor_mcp("math")?;
            let live = monitor.discovered();
            let result = chat
                .prompt("hold", |s| {
                    assert_eq!(s, "ready");
                    monitor.revoke();
                })
                .await;
            assert_eq!(result, Err(Error::McpUnavailable));
            drop(live);
            assert_eq!(chat.ensure_mcp().await, Err(Error::McpUnavailable));
            let _late = monitor.discovered();
            assert!(!monitor.is_ready());
            assert_eq!(
                chat.prompt("blocked", |_| panic!()).await,
                Err(Error::McpUnavailable)
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/cancel").count(), 1);
    assert_eq!(log.matches("session/prompt").count(), 1);
    assert!(!log.contains("session/load"));
}

#[tokio::test]
async fn revoking_a_different_service_wakes_initial_discovery() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut opts = options(false);
    opts.mcp_servers
        .push(McpServer::Stdio(McpServerStdio::new("second", "fixture")));
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            let _first = chat.monitor_mcp("math")?;
            let second = chat.monitor_mcp("second")?;
            let _live = second.discovered();
            let (result, ()) =
                tokio::join!(timeout(Duration::from_secs(1), chat.ensure_mcp()), async {
                    tokio::task::yield_now().await;
                    second.revoke();
                });
            assert_eq!(result.unwrap(), Err(Error::McpUnavailable));
            Ok(())
        },
    )
    .await
    .unwrap();
}
