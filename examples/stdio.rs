//! Pass a trusted executable and its arguments, then pipe one text line per turn.
//! Set ACP_RESTORE_ID to reopen an existing session without creating a replacement.
use acp_client::{
    OpenMode,
    adapters::{
        mcp::{McpServer, McpServerStdio},
        stdio::{AcpAgentConfig, PermissionMode, Permissions, SessionOptions, with_session},
    },
};
use std::io::{self, BufRead, Write};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut options = SessionOptions::default();
    let program = loop {
        match args.next().as_deref() {
            Some("--auto") => options.permissions = Permissions::new(PermissionMode::Auto),
            Some("--mcp-stdio") => {
                let name = args.next().ok_or("expected server name")?;
                let command = args.next().ok_or("expected server executable")?;
                options
                    .mcp_servers
                    .push(McpServer::Stdio(McpServerStdio::new(name, command)));
            }
            Some(program) => break program.to_owned(),
            None => {
                return Err("expected [--auto] [--mcp-stdio name command] agent [args...]".into());
            }
        }
    };
    let agent = AcpAgentConfig::new(program).args(args);
    let cwd = std::env::current_dir()?;
    let id = match std::env::var("ACP_RESTORE_ID") {
        Ok(id) => Some(id),
        Err(std::env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let mode = id.as_deref().map_or(OpenMode::New, OpenMode::RestoreOnly);
    // Read the batch before starting the subprocess. Never block the SDK's runtime on stdin.
    let prompts: Vec<_> = io::stdin().lock().lines().collect::<Result<_, _>>()?;
    if prompts.is_empty() {
        return Err("pipe one or more lines of text to stdin".into());
    }
    with_session(agent, &cwd, mode, options, async |conversation| {
        eprintln!(
            "opened {:?} {}",
            conversation.opened().method,
            conversation.opened().id
        );
        for question in prompts {
            let reason = conversation
                .prompt(&question, |text| {
                    print!("{text}");
                    let _ = io::stdout().flush();
                })
                .await?;
            println!();
            eprintln!("stop: {reason:?}");
        }
        Ok(())
    })
    .await?;
    Ok(())
}
