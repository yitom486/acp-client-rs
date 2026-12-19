//! Inspect a trusted CLI without sending a model prompt. --open creates a session.
use acp_client::{
    OpenMode,
    adapters::{
        runtime::{Feature, Launch, Protocol, lookup},
        stdio,
    },
};
use std::path::PathBuf;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let id = args.next().ok_or("expected runtime ID")?;
    let recipe = lookup(id.to_str().ok_or("invalid runtime ID")?).ok_or("unknown runtime")?;
    let program = PathBuf::from(args.next().ok_or("expected trusted absolute CLI path")?);
    let caps = match (args.next(), args.next()) {
        (None, None) if recipe.protocol == Protocol::Acp => {
            let response = stdio::probe(recipe.acp_config(&program)?, Default::default()).await?;
            recipe.negotiated_capabilities(&response.agent_capabilities)?
        }
        (Some(flag), None) if flag == "--open" => {
            let mut chat = Launch::new(recipe, &program)
                .open(&std::env::current_dir()?, OpenMode::New)
                .await?;
            if let Err(error) = chat.model_ids().await {
                eprintln!("model catalog unavailable: {error}");
            }
            if recipe.protocol != Protocol::Codex
                && let Err(error) = chat
                    .wait_for_command_names(std::time::Duration::from_secs(1))
                    .await
            {
                eprintln!("command catalog unavailable: {error}");
            }
            let caps = chat.capabilities();
            chat.disconnect().await?;
            caps
        }
        _ => return Err("expected ID PROGRAM [--open]. Native protocols require --open".into()),
    };
    println!(
        "{} {:?} models={:?} commands={:?}",
        recipe.id,
        caps.protocol,
        caps.model_choices.as_ref().map(Vec::len),
        caps.commands.as_ref().map(Vec::len)
    );
    use Feature::*;
    for feature in [
        New,
        Resume,
        Load,
        List,
        Close,
        Fork,
        Rewind,
        Compact,
        Archive,
        Delete,
        Models,
        SelectModel,
        Thinking,
        SetThinking,
        Mode,
        Config,
        Commands,
        Image,
        Audio,
        File,
        ResourceLink,
        EmbeddedResource,
        Steer,
        NativeQueue,
        QueueList,
        QueueCancel,
        Cancel,
        CancelConfirmation,
        Approval,
        Questions,
        Forms,
        Mcp,
        McpDiscovery,
        Tokens,
        Context,
        Cost,
        Auth,
        Quota,
        Skills,
        History,
        FileCheckpoint,
        ToolDiffs,
        TaskActivity,
    ] {
        println!("{feature:?} {:?}", caps.get(feature));
    }
    Ok(())
}
