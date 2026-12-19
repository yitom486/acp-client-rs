#![cfg(feature = "codex")]
use acp_client::{
    OpenMode,
    adapters::codex::{Config, with_session},
};

// Never change the parent's environment or read its Codex account.
#[tokio::test]
#[ignore = "set CODEX_TEST_CLI to a trusted absolute path to Codex 0.178.0"]
async fn isolated_native_discovery() {
    let program =
        std::path::PathBuf::from(std::env::var_os("CODEX_TEST_CLI").expect("CODEX_TEST_CLI"));
    assert!(program.is_absolute());
    if std::env::var_os("ACP_DISCOVERY_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "isolated_native_discovery"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home.path())
            .env("CODEX_HOME", home.path())
            .env("CODEX_TEST_CLI", program)
            .env("ACP_DISCOVERY_CHILD", "1")
            .current_dir(home.path())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.program = program;
    config.experimental_queue = true;
    with_session(config, tmp.path(), OpenMode::New, async |chat| {
        assert!(chat.queue_page(None, 5).await?.entries.is_empty());
        let _catalog = chat.skills(false).await?;
        chat.refresh_models().await?;
        assert!(chat.cached_models().is_some());
        // Codex 0.178.0 cannot list an unmaterialized thread. Surface the
        // refusal instead of claiming the turn was absent or not executed.
        assert_eq!(
            chat.saved_turn("00000000-0000-4000-8000-000000000001")
                .await,
            Err(acp_client::Error::Rpc(-32600))
        );
        Ok(())
    })
    .await
    .unwrap();
}
