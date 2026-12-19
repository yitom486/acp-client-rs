use acp_client::{
    Capabilities, Error, Method, OpenMode, adapters::AcpV1, open_session, ports::SessionBackend,
};
use agent_client_protocol::{
    Agent, Client, on_receive_request, schema::ProtocolVersion, v1::schema::*,
};
use std::time::Duration;

#[tokio::test]
async fn official_endpoints_negotiate_and_restore_the_original_session() {
    let agent = Agent
        .v1()
        .on_receive_request(
            async |req: InitializeRequest, reply, _| {
                assert_eq!(req.protocol_version, ProtocolVersion::V1);
                let sessions = SessionCapabilities::new().resume(SessionResumeCapabilities::new());
                let caps = AgentCapabilities::new()
                    .load_session(true)
                    .session_capabilities(sessions);
                reply
                    .respond(InitializeResponse::new(req.protocol_version).agent_capabilities(caps))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async |req: NewSessionRequest, reply, _| {
                assert_eq!(req.cwd, std::env::current_dir().unwrap());
                assert!(req.mcp_servers.is_empty());
                reply.respond(NewSessionResponse::new("first"))
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async |req: ResumeSessionRequest, reply, _| match req.session_id.to_string().as_str() {
                "first" => reply.respond(ResumeSessionResponse::new()),
                "legacy" => {
                    reply.respond_with_error(agent_client_protocol::Error::method_not_found())
                }
                "locked" => reply.respond_with_error(agent_client_protocol::Error::auth_required()),
                "stop" => {
                    reply.respond_with_error(agent_client_protocol::Error::request_cancelled())
                }
                _ => panic!("unexpected id"),
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async |req: LoadSessionRequest, reply, _| {
                assert_eq!(req.session_id.to_string(), "legacy");
                reply.respond(LoadSessionResponse::new())
            },
            on_receive_request!(),
        );

    let exchange = Client.v1().connect_with(agent, async |cx| {
        let cwd = std::env::current_dir().unwrap();
        let mut backend = AcpV1::initialize(cx).await.unwrap();
        assert_eq!(
            backend.capabilities(),
            Capabilities {
                resume: true,
                load: true
            }
        );
        let first = open_session(&mut backend, &cwd, OpenMode::New)
            .await
            .unwrap();
        assert_eq!(first.id, "first");
        assert_eq!(first.method, Method::New);
        let resumed = open_session(&mut backend, &cwd, OpenMode::RestoreOnly(&first.id))
            .await
            .unwrap();
        assert_eq!(resumed.method, Method::Resume);
        assert_eq!(resumed.id, first.id);
        let loaded = open_session(&mut backend, &cwd, OpenMode::RestoreOnly("legacy"))
            .await
            .unwrap();
        assert_eq!(loaded.method, Method::Load);
        assert_eq!(loaded.id, "legacy");
        for (id, err) in [
            ("locked", Error::AuthenticationRequired),
            ("stop", Error::Cancelled),
        ] {
            assert_eq!(
                open_session(&mut backend, &cwd, OpenMode::RestoreOrCreate(id)).await,
                Err(err)
            );
        }
        Ok(())
    });
    tokio::time::timeout(Duration::from_secs(5), exchange)
        .await
        .unwrap()
        .unwrap();
}
