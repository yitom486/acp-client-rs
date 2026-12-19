#![cfg(all(feature = "test-agent", feature = "codex"))]
use acp_client::{
    Error, OpenMode,
    adapters::{codex, stdio},
};
use std::{fs, time::Duration};
use tempfile::tempdir;
use tokio::time::sleep;

fn limits() -> stdio::Limits {
    stdio::Limits {
        idle: Some(Duration::from_millis(160)),
        turn: Duration::from_millis(950),
        ..Default::default()
    }
}
#[tokio::test]
async fn acp_idle_cancels_silence_but_not_streaming_or_host_review() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    let options = stdio::SessionOptions {
        limits: limits(),
        permissions: stdio::Permissions::default().with_reviewer(|_| async {
            sleep(Duration::from_millis(280)).await;
            None
        }),
        ..Default::default()
    };
    let agent = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg("normal");
    stdio::with_session(agent, dir, OpenMode::New, options, async |chat| {
        assert_eq!(
            chat.prompt("hold", |s| assert_eq!(s, "ready")).await,
            Err(Error::IdleTimedOut)
        );
        let mut text = String::new();
        chat.prompt("stream", |s| text.push_str(s)).await?;
        assert_eq!(text, "abcdef");
        assert_eq!(
            chat.prompt("permission", |_| {}).await?,
            stdio::StopReason::Refusal
        );
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/cancel").count(), 1);
    assert_eq!(log.matches("session/prompt").count(), 3);
}

#[tokio::test]
async fn native_idle_ignores_foreign_deltas_and_waits_for_cancel_confirmation() {
    let temp = tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("mode"), "life").unwrap();
    let mut config = codex::Config::default().with_reviewer(|_| async {
        sleep(Duration::from_millis(280)).await;
        true
    });
    config.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    config.limits = limits();
    codex::with_session(config, dir, OpenMode::New, async |chat| {
        assert_eq!(
            chat.prompt("noise", |_| panic!()).await,
            Err(Error::IdleTimedOut)
        );
        assert_eq!(
            chat.prompt("approval", |s| assert_eq!(s, "accept")).await?,
            "t2"
        );
        let mut text = String::new();
        chat.prompt("stream", |s| text.push_str(s)).await?;
        assert_eq!(text, "abcdef");
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(log.matches("turn/interrupt").count(), 1);
    assert_eq!(log.matches("turn/start").count(), 3);
}

#[tokio::test]
async fn unconfirmed_idle_cancel_closes_the_route_and_never_replays_input() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let mut l = limits();
    l.cancel_grace = Duration::from_millis(160);
    let agent = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.to_str().unwrap())
        .arg("ignore");
    stdio::with_session(agent, dir, OpenMode::New, l, async |chat| {
        assert_eq!(
            chat.prompt("hold", |_| {}).await,
            Err(Error::CancelUnconfirmed)
        );
        assert_eq!(
            chat.prompt("unsafe retry", |_| panic!()).await,
            Err(Error::SessionClosed)
        );
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("events")).unwrap();
    assert_eq!(log.matches("session/prompt").count(), 1);
    assert_eq!(log.matches("session/cancel").count(), 1);
}

#[tokio::test]
async fn host_review_does_not_suspend_the_absolute_turn_deadline() {
    let tmp = tempdir().unwrap();
    let mut c = codex::Config::default().with_reviewer(|_| std::future::pending());
    fs::write(tmp.path().join("mode"), "life").unwrap();
    c.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    c.limits = limits();
    c.limits.turn = Duration::from_millis(360);
    codex::with_session(c, tmp.path(), OpenMode::New, async |chat| {
        assert_eq!(
            chat.prompt("approval", |_| panic!()).await,
            Err(Error::TimedOut)
        );
        chat.prompt("next", |s| assert_eq!(s, "next")).await?;
        Ok(())
    })
    .await
    .unwrap();
}
