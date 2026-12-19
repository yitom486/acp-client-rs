//! A trusted host binds the scope. The agent never selects a user or writes grants.
use super::{Channel, Harness, Key, OpenMode, key};
use acp_client::adapters::{
    codex,
    mcp::{McpServer, McpServerStdio},
    stdio,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone)]
struct Grants {
    db: PathBuf,
    owner: Key,
}

impl Grants {
    fn set(&self, enabled: bool) {
        Harness::open(&self.db)
            .unwrap()
            .set_tool_access(&self.owner, "math", "add", enabled)
            .unwrap();
    }

    async fn allowed(self, server: String, tool: String) -> bool {
        tokio::task::spawn_blocking(move || {
            Harness::open(&self.db)?.tool_allowed(&self.owner, &server, &tool)
        })
        .await
        .is_ok_and(|result| matches!(result, Ok(true)))
    }
}

fn service() -> McpServer {
    McpServer::Stdio(McpServerStdio::new("math", "fixture"))
}

async fn open(dir: &Path, grants: Grants, mode: OpenMode<'_>) -> stdio::Connection {
    let agent = stdio::AcpAgentConfig::new(env!("CARGO_BIN_EXE_policy-peer"))
        .arg(dir.to_str().unwrap())
        .arg("policy");
    let options = stdio::SessionOptions {
        mcp_servers: vec![service()],
        permissions: stdio::Permissions::default().with_mcp_approval(move |r| {
            let grants = grants.clone();
            async move {
                r.review.request.session_id.to_string() == "fixture-1"
                    && grants.allowed(r.server_name, r.tool_name).await
            }
        }),
        ..Default::default()
    };
    stdio::Connection::open(agent, dir, mode, options)
        .await
        .unwrap()
}

async fn ask(peer: &mut stdio::Connection, tool: &str) -> String {
    let prompt=json!({
        "toolCall":{"toolCallId":"id","name":format!("mcp__math__{tool}"),"rawInput":{"a":12,"b":5}},
        "options":[{"optionId":"once","kind":"allow_once","name":"Allow once"}]
    }).to_string();
    let mut result = String::new();
    peer.run(async |chat| chat.prompt(&prompt, |s| result.push_str(s)).await)
        .await
        .unwrap();
    result
}

#[tokio::test]
async fn persisted_host_grants_survive_restore_but_never_cross_scope_or_revocation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let grants = Grants {
        db: dir.join("test.sqlite"),
        owner: key(Channel::Topic),
    };
    let mut peer = open(dir, grants.clone(), OpenMode::New).await;
    assert_eq!(ask(&mut peer, "add").await, "cancelled");
    grants.set(true);
    assert_eq!(ask(&mut peer, "add").await, "once");
    assert_eq!(ask(&mut peer, "remove").await, "cancelled");
    let id = peer.opened().id.clone();
    peer.disconnect().await.unwrap();
    let mut peer = open(dir, grants.clone(), OpenMode::RestoreOnly(&id)).await;
    assert_eq!(ask(&mut peer, "add").await, "once");
    grants.set(false);
    assert_eq!(ask(&mut peer, "add").await, "cancelled");
    peer.disconnect().await.unwrap();
    grants.set(true);
    for owner in [
        key(Channel::Main),
        Key::new("workspace", "other", Channel::Topic, "reading"),
        Key::new("workspace", "learner", Channel::Topic, "writing"),
    ] {
        let mut peer = open(
            dir,
            Grants {
                owner,
                ..grants.clone()
            },
            OpenMode::New,
        )
        .await;
        assert_eq!(ask(&mut peer, "add").await, "cancelled");
        peer.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn native_approvals_consult_the_same_store_for_each_call() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::write(dir.join("mode"), "plan").unwrap();
    let grants = Grants {
        db: dir.join("test.sqlite"),
        owner: key(Channel::Topic),
    };
    grants.set(true);
    let check = grants.clone();
    let mut config = codex::Config::default().with_mcp_approval(move |r| {
        let check = check.clone();
        async move { r.thread_id == "saved" && check.allowed(r.server_name, r.tool_name).await }
    });
    config.program = env!("CARGO_BIN_EXE_native-peer").into();
    config.collaboration_mode = Some(codex::CollaborationMode::Plan);
    config.effort = Some("high".into());
    config.mcp_servers.push(service());
    let mut chat = codex::Conversation::open(config, dir, OpenMode::New)
        .await
        .unwrap();
    for expected in ["accept", "cancel"] {
        let mut out = String::new();
        chat.prompt("tool-add", |s| out.push_str(s)).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&out).unwrap()["action"],
            expected
        );
        grants.set(false);
    }
    chat.disconnect().await.unwrap();
}
