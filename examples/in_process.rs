//! Two official SDK endpoints in one process. No model, credentials or network.
use acp_client::{OpenMode, adapters::AcpV1, open_session};
use agent_client_protocol::{Agent, Client, on_receive_request, v1::schema::*};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let agent = Agent
        .v1()
        .on_receive_request(
            async |req: InitializeRequest, reply, _| {
                reply.respond(
                    InitializeResponse::new(req.protocol_version)
                        .agent_capabilities(AgentCapabilities::new().load_session(true)),
                )
            },
            on_receive_request!(),
        )
        .on_receive_request(
            async |_: NewSessionRequest, reply, _| reply.respond(NewSessionResponse::new("demo")),
            on_receive_request!(),
        )
        .on_receive_request(
            async |_: LoadSessionRequest, reply, _| reply.respond(LoadSessionResponse::new()),
            on_receive_request!(),
        );

    let cwd = std::env::current_dir()?;
    let exchange = Client.v1().connect_with(agent, async move |cx| {
        let result = async {
            let mut backend = AcpV1::initialize(cx).await?;
            let first = open_session(&mut backend, &cwd, OpenMode::New).await?;
            let restored =
                open_session(&mut backend, &cwd, OpenMode::RestoreOnly(&first.id)).await?;
            println!(
                "{:?} -> {:?} ({})",
                first.method, restored.method, restored.id
            );
            Ok::<_, acp_client::Error>(())
        }
        .await;
        Ok(result)
    });
    let result = tokio::time::timeout(Duration::from_secs(5), exchange).await??;
    result?;
    Ok(())
}
