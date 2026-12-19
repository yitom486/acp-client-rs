//! Exercise real stdio framing using the TS v0.4.11 prompt contract.
#![cfg(all(feature = "test-agent", feature = "codex"))]

use acp_client::{
    Error, OpenMode,
    adapters::{codex, stdio},
    prompt::*,
};
use serde_json::{Value, json};
use std::{fs, future::ready};
use tempfile::tempdir;

fn reference() -> Vec<ContentBlock> {
    serde_json::from_str(include_str!("fixtures/prompts.json")).unwrap()
}

fn audio() -> ContentBlock {
    ContentBlock::Audio(AudioContent::new("UklGRg==", "audio/wav"))
}

#[tokio::test]
async fn stdio_preserves_ts_order_and_attachment_only_turns() {
    let dir = tempdir().unwrap();
    let agent = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.path().to_str().unwrap())
        .arg("media");
    stdio::with_session(
        agent,
        dir.path(),
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            let caps = chat.prompt_capabilities();
            assert!(caps.image && caps.audio && caps.embedded_context);
            let mut got = String::new();
            chat.prompt_blocks(reference(), |s| got.push_str(s)).await?;
            let expected: Value =
                serde_json::from_str(include_str!("fixtures/prompts.json")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&got).unwrap(), expected);
            got.clear();
            chat.prompt_blocks(vec![audio()], |s| got.push_str(s))
                .await?;
            assert_eq!(
                serde_json::from_str::<Value>(&got).unwrap(),
                json!([{"type":"audio","data":"UklGRg==","mimeType":"audio/wav"}])
            );
            Ok(())
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn stdio_refuses_unadvertised_media_without_sending_a_partial_question() {
    let dir = tempdir().unwrap();
    let agent = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-test-agent"))
        .arg(dir.path().to_str().unwrap())
        .arg("links");
    stdio::with_session(
        agent,
        dir.path(),
        OpenMode::New,
        stdio::Limits::default(),
        async |chat| {
            assert!(!chat.prompt_capabilities().audio);
            for b in reference().into_iter().skip(1) {
                if matches!(b, ContentBlock::ResourceLink(_)) {
                    chat.prompt_blocks(vec![b], |_| {}).await?;
                } else {
                    assert!(matches!(
                        chat.prompt_blocks(vec!["question".into(), b], |_| {}).await,
                        Err(Error::UnsupportedBlock(_))
                    ));
                }
            }
            chat.prompt("after", |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("events"))
            .unwrap()
            .lines()
            .filter(|x| *x == "session/prompt")
            .count(),
        2
    );
}

fn config() -> codex::Config {
    let mut c = codex::Config::default();
    c.program = env!("CARGO_BIN_EXE_codex-test-server").into();
    c
}

#[tokio::test]
async fn codex_checks_the_selected_model_once_and_sends_each_block_once() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("mode"), "media").unwrap();
    codex::with_session(
        config(),
        dir,
        OpenMode::RestoreOnly("saved"),
        async |chat| {
            assert_eq!(
                chat.prompt_blocks_until(vec![audio()], ready(()), |_| {})
                    .await,
                Err(Error::Cancelled)
            );
            assert!(matches!(
                chat.prompt_blocks(reference(), |_| {}).await,
                Err(Error::UnsupportedBlock("resource_link"))
            ));
            let mut got = String::new();
            chat.prompt_blocks(reference().into_iter().take(3).collect(), |s| {
                got.push_str(s)
            })
            .await?;
            assert_eq!(
                serde_json::from_str::<Value>(&got).unwrap(),
                json!([
                    {"type":"text","text":"听题"},
                    {"type":"image","url":"data:image/png;base64,iVBORw=="},
                    {"type":"audio","url":"data:audio/wav;base64,UklGRg=="}
                ])
            );
            chat.prompt_blocks(vec![audio()], |_| {}).await?;
            Ok(())
        },
    )
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(
        log == "initialize\ninitialized\nthread/resume\nmodel/list\nmodel/list\nturn/start\nturn/start\neof\n",
        "{log}"
    );
}

#[tokio::test]
async fn codex_rejects_bad_data_and_unsupported_audio_before_starting_a_turn() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("mode"), "vision").unwrap();
    codex::with_session(config(), dir, OpenMode::New, async |chat| {
        for (data, mime) in [
            ("", "image/png"),
            ("!!!", "image/png"),
            ("QQ==", "audio/wav"),
            ("QQ==", "image/png,evil"),
            ("QQ==", "image/*"),
        ] {
            let image = ContentBlock::Image(ImageContent::new(data, mime));
            assert_eq!(
                chat.prompt_blocks(vec![image], |_| {}).await,
                Err(Error::InvalidBlock)
            );
        }
        assert_eq!(
            chat.prompt_blocks(vec![], |_| {}).await,
            Err(Error::EmptyPrompt)
        );
        assert_eq!(
            chat.prompt_blocks(vec!["question".into(), audio()], |_| {})
                .await,
            Err(Error::UnsupportedBlock("audio"))
        );
        assert_eq!(
            chat.prompt_blocks(vec!["x".repeat(8 * 1024 * 1024).into()], |_| {})
                .await,
            Err(Error::InputLimit)
        );
        chat.prompt("after", |_| {}).await?;
        Ok(())
    })
    .await
    .unwrap();
    let log = fs::read_to_string(dir.join("log")).unwrap();
    assert!(
        log == "initialize\ninitialized\nthread/start\nmodel/list\nmodel/list\nturn/start\neof\n",
        "{log}"
    );
}

#[tokio::test]
async fn unknown_model_must_not_lose_media_behind_a_successful_turn() {
    for mode in ["unlisted", "missing-caps", "no-catalog"] {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("mode"), mode).unwrap();
        codex::with_session(config(), dir, OpenMode::New, async |chat| {
            for (b, kind) in reference().into_iter().skip(1).zip(["image", "audio"]) {
                let result = chat.prompt_blocks(vec!["question".into(), b], |_| {}).await;
                assert_eq!(result, Err(Error::UnconfirmedBlock(kind)), "{mode}");
            }
            chat.prompt("after", |_| {}).await?;
            Ok(())
        })
        .await
        .unwrap();
        let trace = fs::read_to_string(dir.join("log")).unwrap();
        assert_eq!(
            trace,
            "initialize\ninitialized\nthread/start\nmodel/list\nturn/start\neof\n"
        );
    }
}

#[tokio::test]
async fn oversized_native_envelope_fails_locally_without_poisoning_the_connection() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("mode"), "media").unwrap();
    codex::with_session(config(), dir, OpenMode::New, async |chat| {
        let extra = serde_json::to_vec(&vec![ContentBlock::Text(TextContent::new(""))])
            .unwrap()
            .len();
        let text = "x".repeat(MAX_INPUT_BYTES - extra);
        assert_eq!(chat.prompt(&text, |_| {}).await, Err(Error::InputLimit));
        chat.prompt("after", |_| {}).await?;
        Ok(())
    })
    .await
    .unwrap();
    let trace = fs::read_to_string(dir.join("log")).unwrap();
    assert_eq!(
        trace,
        "initialize\ninitialized\nthread/start\nturn/start\neof\n"
    );
}
