#![cfg(all(feature = "test-agent", feature = "codex"))]
use acp_client::{
    Error, OpenMode,
    adapters::{codex, events::SessionEvent::*, stdio},
};
use std::{fs, path::Path, time::Duration};
use tempfile::tempdir;
use tokio::sync::broadcast::error::TryRecvError;

fn agent(dir: &Path, mode: &str) -> stdio::AcpAgentConfig {
    stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg(mode)
}
fn config(dir: &Path, mode: &str) -> codex::Config {
    fs::write(dir.join("mode"), mode).unwrap();
    let mut c = codex::Config::default();
    c.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    c
}

#[tokio::test]
async fn probes_only_negotiate_and_inspect_without_starting_chats() {
    let tmp = tempdir().unwrap();
    let info = stdio::probe(agent(tmp.path(), "catalog"), Default::default())
        .await
        .unwrap();
    assert_eq!(info.agent_info.unwrap().version, "1.2.3");
    assert_eq!(info.auth_methods.len(), 1);
    let log = fs::read_to_string(tmp.path().join("events")).unwrap();
    assert_eq!(log.lines().next(), Some("initialize"));
    assert!(!log.contains("session/"));
    let tmp = tempdir().unwrap();
    let info = codex::probe(&config(tmp.path(), "signed-out"), tmp.path())
        .await
        .unwrap();
    assert_eq!(info.user_agent, "codex-test");
    assert_eq!(info.account.kind, None);
    assert!(info.account.requires_openai_auth);
    let log = fs::read_to_string(tmp.path().join("log")).unwrap();
    assert!(!log.contains("thread/") && !log.contains("rateLimits"));
}
#[tokio::test]
async fn commands_can_arrive_before_first_prompt_and_are_replaced_even_by_empty_lists() {
    let tmp = tempdir().unwrap();
    stdio::with_session(
        agent(tmp.path(), "catalog"),
        tmp.path(),
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            let mut first = chat.subscribe();
            let mut second = chat.subscribe();
            assert!(chat.available_commands().is_none());
            let cmds = chat.wait_for_commands(Duration::from_secs(3)).await?;
            assert_eq!(cmds[0].name, "review");
            assert_eq!(first.try_recv().unwrap(), CommandsChanged { count: 1 });
            assert_eq!(second.try_recv().unwrap(), CommandsChanged { count: 1 });
            drop(first);
            chat.prompt("go", |_| panic!()).await?;
            assert_eq!(chat.available_commands(), Some([].as_slice()));
            assert_eq!(second.try_recv().unwrap(), CommandsChanged { count: 0 });
            assert_eq!(
                second.try_recv().unwrap(),
                Context {
                    used: 20,
                    capacity: 128
                }
            );
            for status in [
                stdio::ToolCallStatus::InProgress,
                stdio::ToolCallStatus::Completed,
            ] {
                assert_eq!(
                    second.try_recv().unwrap(),
                    Tool {
                        id: "call".into(),
                        status: Some(status)
                    }
                );
            }
            assert_eq!(second.try_recv().unwrap(), ConfigChanged);
            assert_eq!(second.try_recv(), Err(TryRecvError::Empty));
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(tmp.path().join("events")).unwrap();
    assert_eq!(log.matches("session/prompt").count(), 1);
}
#[tokio::test]
async fn missing_catalog_does_not_invent_commands_or_block_the_next_turn() {
    let tmp = tempdir().unwrap();
    stdio::with_session(
        agent(tmp.path(), "normal"),
        tmp.path(),
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            assert_eq!(
                chat.wait_for_commands(Duration::from_millis(40)).await,
                Err(Error::TimedOut)
            );
            assert!(chat.available_commands().is_none());
            let mut events = chat.subscribe();
            chat.prompt("hello", |_| {}).await?;
            assert_eq!(events.try_recv().unwrap(), Output { bytes: 6 });
            assert_eq!(events.try_recv().unwrap(), Output { bytes: 5 });
            assert_eq!(events.try_recv(), Err(TryRecvError::Empty));
            Ok(())
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn native_account_and_quota_exclude_identity_and_preserve_unknown_usage() {
    let tmp = tempdir().unwrap();
    codex::with_session(
        config(tmp.path(), "catalog"),
        tmp.path(),
        OpenMode::New,
        async |chat| {
            let mut events = chat.subscribe();
            let a = chat.account().await?;
            assert_eq!(a.kind.as_deref(), Some("chatgpt"));
            assert_eq!(a.plan.as_deref(), Some("pro"));
            assert!(!format!("{a:?}").contains("sensitive"));
            let limits = chat.rate_limits().await?;
            assert_eq!(limits.rate_limits.primary.unwrap().used_percent, 39);
            assert!(
                limits.rate_limits_by_limit_id.unwrap()["extra"]
                    .primary
                    .is_none()
            );
            chat.prompt("hello", |_| {}).await?;
            assert_eq!(events.try_recv(), Ok(AccountChanged));
            assert_eq!(events.try_recv(), Ok(RateLimitsChanged));
            assert_eq!(events.try_recv(), Ok(Output { bytes: 5 }));
            assert_eq!(events.try_recv(), Err(TryRecvError::Empty));
            Ok(())
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn malformed_quota_is_not_reported_as_zero() {
    let tmp = tempdir().unwrap();
    codex::with_session(
        config(tmp.path(), "bad-quota"),
        tmp.path(),
        OpenMode::New,
        async |chat| {
            assert_eq!(chat.rate_limits().await, Err(Error::InvalidResponse));
            chat.prompt("hello", |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
}
