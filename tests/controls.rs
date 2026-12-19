#![cfg(all(feature = "test-agent", feature = "codex"))]
use acp_client::{
    Error, OpenMode,
    adapters::{codex, mcp::*, stdio},
};
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::tempdir;

fn agent(dir: &Path, mode: &str) -> stdio::AcpAgentConfig {
    stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg(mode)
}
fn native(dir: &Path, mode: &str) -> codex::Config {
    fs::write(dir.join("mode"), mode).unwrap();
    let mut config = codex::Config::default();
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    config
}
#[tokio::test]
async fn acp_settings_and_usage_follow_peer_snapshots() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    stdio::with_session(
        agent(dir, "controls"),
        dir,
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            assert_eq!(chat.config_options()[0].id.to_string(), "llm");
            assert_eq!(
                chat.set_config_option("llm", "other").await,
                Err(Error::Configuration)
            );
            chat.set_config_option("llm", "big").await?;
            assert_eq!(chat.config_options().len(), 2);
            chat.set_config_option("depth", "high").await?;
            let tools = Arc::new(Mutex::new(vec![]));
            let seen = tools.clone();
            chat.on_tool_event(move |e| seen.lock().unwrap().push((e.id, e.status)));
            chat.prompt("run", |_| panic!("non-text")).await?;
            assert_eq!(chat.context_usage(), Some((20, 128)));
            assert_eq!(chat.token_usage().unwrap().total_tokens, 25);
            assert_eq!(chat.config_options().len(), 1);
            assert_eq!(
                *tools.lock().unwrap(),
                vec![
                    ("call".into(), Some(stdio::ToolCallStatus::InProgress)),
                    ("call".into(), Some(stdio::ToolCallStatus::Completed))
                ]
            );
            assert_eq!(
                chat.set_config_option("llm", "big").await,
                Err(Error::Configuration)
            );
            Ok(())
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn codex_selection_refreshes_media_and_distinguishes_last_from_total() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    codex::with_session(native(dir, "controls"), dir, OpenMode::New, async |chat| {
        assert_eq!(chat.models().await?.len(), 2);
        assert_eq!(chat.input_modalities().await?.audio, Some(false));
        assert_eq!(
            chat.select_model("big", "low").await,
            Err(Error::Configuration)
        );
        assert_eq!(chat.model(), "fixture-model");
        chat.select_model("big", "high").await?;
        assert_eq!(chat.input_modalities().await?.audio, Some(true));
        chat.prompt("run", |_| {}).await?;
        let u = chat.token_usage().unwrap();
        assert_eq!(
            (
                u.last.total_tokens,
                u.total.total_tokens,
                u.model_context_window
            ),
            (25, 60, Some(128))
        );
        assert_eq!(u.last.cached_input_tokens, 5);
        assert_eq!(chat.turn_usage().unwrap().total_tokens, 60);
        assert_eq!(chat.context_usage(), Some((25, 128)));
        chat.prompt("second", |_| {}).await?;
        assert_eq!(chat.turn_usage().unwrap().total_tokens, 25);
        chat.verify_selection().await?;
        Ok(())
    })
    .await
    .unwrap();
}
fn math() -> McpServer {
    McpServer::Stdio(McpServerStdio::new("math", "fake"))
}
#[tokio::test]
async fn acp_recovery_waits_for_rediscovery_before_the_next_prompt() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            let monitor = chat.monitor_mcp("math")?;
            let first = monitor.discovered();
            chat.prompt("one", |_| {}).await?;
            drop(first);
            let new_client = async {
                wait_for_load(dir).await;
                monitor.discovered()
            };
            let mut output = String::new();
            let (result, _guard) =
                tokio::join!(chat.prompt("two", |s| output.push_str(s)), new_client);
            result?;
            assert_eq!(output, "你好two");
            Ok(())
        },
    )
    .await
    .unwrap();
    let events = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(events.matches("session/load").count(), 1);
    assert_eq!(events.matches("session/prompt").count(), 2);
}
#[tokio::test]
async fn codex_checks_exact_tools_before_submitting_input() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut config = native(dir, "health");
    config.mcp_servers.push(math());
    codex::with_session(config, dir, OpenMode::New, async |chat| {
        chat.require_mcp_tool("math", "add")?;
        chat.prompt("one", |_| {}).await?;
        chat.prompt("two", |_| {}).await?;
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(log.matches("turn/start").count(), 2);
    assert_eq!(log.matches("thread/resume").count(), 1);
    assert_eq!(log.matches("mcpServerStatus/list").count(), 3);
}

#[tokio::test]
async fn restored_settings_must_not_silently_change_the_selected_model() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "controls"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            chat.set_config_option("llm", "big").await?;
            let monitor = chat.monitor_mcp("math")?;
            drop(monitor.discovered());
            let rediscover = async {
                wait_for_load(dir).await;
                monitor.discovered()
            };
            let (result, _guard) = tokio::join!(chat.prompt("question", |_| {}), rediscover);
            assert_eq!(result, Err(Error::Configuration));
            Ok(())
        },
    )
    .await
    .unwrap();
    assert!(
        !fs::read_to_string(dir.join("events"))
            .unwrap()
            .contains("session/prompt")
    );
}

#[tokio::test]
async fn discovery_is_scoped_and_cancelled_recovery_sends_nothing() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            assert!(matches!(
                chat.monitor_mcp("unknown"),
                Err(Error::InvalidMcp)
            ));
            let monitor = chat.monitor_mcp("math")?;
            let first = monitor.discovered();
            let second = monitor.discovered();
            drop(first);
            chat.ensure_mcp().await?;
            drop(second);
            let cancel = async {
                wait_for_load(dir).await;
            };
            assert_eq!(
                chat.prompt_until("cancel", cancel, |_| {}).await,
                Err(Error::Cancelled)
            );
            let _late = monitor.discovered();
            assert!(!monitor.is_ready());
            assert_eq!(chat.prompt("late", |_| {}).await, Err(Error::SessionClosed));
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/load").count(), 1);
    assert!(!log.contains("session/prompt"));
}

#[tokio::test]
async fn required_tool_must_be_present_even_on_a_connected_server() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut config = native(dir, "health");
    config.mcp_servers.push(math());
    codex::with_session(config, dir, OpenMode::New, async |chat| {
        assert_eq!(
            chat.require_mcp_tool("unknown", "add"),
            Err(Error::InvalidMcp)
        );
        chat.require_mcp_tool("math", "subtract")?;
        assert_eq!(
            chat.prompt("question", |_| {}).await,
            Err(Error::McpUnavailable)
        );
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(!log.contains("turn/start"));
    assert!(!log.contains("thread/resume"));
}

async fn wait_for_load(dir: &Path) {
    tokio::time::timeout(Duration::from_secs(4), async {
        while !fs::read_to_string(dir.join("events"))
            .unwrap()
            .contains("session/load")
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("missing load request");
}

#[tokio::test]
async fn initial_discovery_timeout_does_not_restore_or_consume_the_session() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        limits: stdio::Limits {
            turn: Duration::from_millis(250),
            ..Default::default()
        },
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            let monitor = chat.monitor_mcp("math")?;
            assert_eq!(chat.prompt("not-sent", |_| {}).await, Err(Error::TimedOut));
            let _live = monitor.discovered();
            chat.prompt("sent", |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert!(!log.contains("session/load"));
    assert_eq!(log.matches("session/prompt").count(), 1);
}

#[tokio::test]
async fn restored_token_totals_require_a_known_baseline() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    codex::with_session(
        native(dir, "controls"),
        dir,
        OpenMode::RestoreOnly("saved"),
        async |chat| {
            chat.select_model("big", "high").await?;
            chat.prompt("one", |_| {}).await?;
            assert!(chat.turn_usage().is_none());
            assert_eq!(chat.token_usage().unwrap().total.total_tokens, 60);
            chat.prompt("two", |_| {}).await?;
            assert_eq!(chat.turn_usage().unwrap().total_tokens, 25);
            chat.revert_before("t2").await?;
            assert!(chat.token_usage().is_none());
            chat.prompt("three", |_| {}).await?;
            assert!(chat.turn_usage().is_none());
            Ok(())
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_late_discovery_cannot_revive_an_ended_session() {
    for explicit in [true, false] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        let opts = stdio::SessionOptions {
            mcp_servers: vec![math()],
            ..Default::default()
        };
        let (monitor, live) = stdio::with_session(
            agent(dir, if explicit { "life-mcp" } else { "recover" }),
            dir,
            OpenMode::New,
            opts,
            async |chat| {
                let monitor = chat.monitor_mcp("math")?;
                let live = monitor.discovered();
                assert!(monitor.is_ready());
                if explicit {
                    chat.close().await?;
                    assert!(!monitor.is_ready());
                    assert!(matches!(
                        chat.monitor_mcp("math"),
                        Err(Error::SessionClosed)
                    ));
                }
                Ok((monitor, live))
            },
        )
        .await
        .unwrap();
        assert!(!monitor.is_ready());
        drop(live);
        let _late = monitor.discovered();
        assert!(!monitor.is_ready());
    }
}

#[tokio::test]
async fn mode_switch_uses_one_advertised_route_and_tracks_live_changes() {
    for mode in ["legacy", "dual", "normal"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        stdio::with_session(
            agent(dir, mode),
            dir,
            OpenMode::New,
            stdio::Limits::default(),
            async |chat| {
                if mode == "normal" {
                    assert_eq!(chat.set_mode("plan").await, Err(Error::MethodNotFound));
                    return Ok(());
                }
                assert_eq!(chat.set_mode("missing").await, Err(Error::Configuration));
                let mut events = chat.subscribe();
                chat.set_mode("plan").await?;
                assert_eq!(
                    events.try_recv().unwrap(),
                    acp_client::adapters::events::SessionEvent::ConfigChanged
                );
                if mode == "legacy" {
                    assert_eq!(
                        chat.session_modes().unwrap().current_mode_id.to_string(),
                        "plan"
                    );
                    chat.prompt("change", |_| panic!()).await?;
                    assert_eq!(
                        chat.session_modes().unwrap().current_mode_id.to_string(),
                        "read"
                    );
                } else {
                    assert!(chat.session_modes().is_none());
                }
                Ok(())
            },
        )
        .await
        .unwrap();
        let log = fs::read_to_string(dir.join("events")).unwrap();
        assert_eq!(
            log.matches("session/set_mode").count(),
            usize::from(mode == "legacy")
        );
        assert_eq!(
            log.matches("session/set_config_option").count(),
            usize::from(mode == "dual")
        );
    }
}

#[tokio::test]
async fn changed_legacy_mode_blocks_recovered_prompt() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "legacy"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            chat.set_mode("plan").await?;
            let monitor = chat.monitor_mcp("math")?;
            drop(monitor.discovered());
            assert_eq!(
                chat.prompt("unsent", |_| {}).await,
                Err(Error::Configuration)
            );
            assert_eq!(
                chat.prompt("unsent", |_| {}).await,
                Err(Error::SessionClosed)
            );
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert!(log.contains("session/load"));
    assert!(!log.contains("session/prompt"));
}

#[tokio::test]
async fn acp_requires_one_live_discovery_with_all_exact_tools() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            assert_eq!(
                chat.require_mcp_tool("missing", "add"),
                Err(Error::InvalidMcp)
            );
            assert_eq!(chat.require_mcp_tool("math", "*"), Err(Error::InvalidMcp));
            let monitor = chat.monitor_mcp("math")?;
            let legacy = monitor.discovered();
            chat.require_mcp_tool("math", "add")?;
            chat.require_mcp_tool("math", "subtract")?;
            assert!(!monitor.is_ready());
            assert!(matches!(
                monitor.discovered_tools(&["add", "add"]),
                Err(Error::InvalidMcp)
            ));
            let mut a = monitor.discovered_tools(&["add"])?;
            let b = monitor.discovered_tools(&["subtract"])?;
            assert_eq!(
                chat.prompt("split", |_| panic!()).await,
                Err(Error::McpUnavailable)
            );
            a.replace_tools(&["add", "subtract"])?;
            assert!(monitor.is_ready());
            chat.prompt("allowed", |_| {}).await?;
            a.replace_tools(&["add"])?;
            assert!(!monitor.is_ready());
            assert_eq!(
                chat.prompt("revoked", |_| panic!()).await,
                Err(Error::McpUnavailable)
            );
            a.replace_tools(&["add", "subtract"])?;
            assert_eq!(a.replace_tools(&["*"]), Err(Error::InvalidMcp));
            assert!(!monitor.is_ready());
            drop((a, b, legacy));
            let _reconnected = monitor.discovered_tools(&["subtract", "add"])?;
            chat.prompt("reconnected", |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/prompt").count(), 2);
    assert!(!log.contains("session/load"));
}

#[tokio::test]
async fn restored_session_can_receive_a_corrected_mcp_inventory() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let opts = stdio::SessionOptions {
        mcp_servers: vec![math()],
        ..Default::default()
    };
    stdio::with_session(
        agent(dir, "recover"),
        dir,
        OpenMode::New,
        opts,
        async |chat| {
            chat.require_mcp_tool("math", "add")?;
            let monitor = chat.monitor_mcp("math")?;
            drop(monitor.discovered_tools(&["add"])?);
            let rediscover = async {
                wait_for_load(dir).await;
                monitor.discovered_tools(&["other"])
            };
            let (result, live) = tokio::join!(chat.prompt("blocked", |_| panic!()), rediscover);
            assert_eq!(result, Err(Error::McpUnavailable));
            let mut live = live?;
            live.replace_tools(&["add"])?;
            assert!(monitor.is_ready());
            chat.prompt("restored", |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/load").count(), 1);
    assert_eq!(log.matches("session/prompt").count(), 1);
}
