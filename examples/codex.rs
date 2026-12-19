//! Batch prompts over a native Codex App Server. The CLI owns local sign-in.
use acp_client::{
    OpenMode,
    adapters::codex::{Config, with_session},
};
use std::io::{self, BufRead, Write};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = Config::default();
    let mut args = std::env::args_os().skip(1);
    if let Some(program) = args.next() {
        config.program = program.into();
    }
    if args.next().is_some() {
        return Err("expected only a Codex executable path".into());
    }
    let id = std::env::var_os("CODEX_THREAD_ID")
        .map(|v| v.into_string().map_err(|_| "invalid thread id"))
        .transpose()?;
    let mode = id.as_deref().map_or(OpenMode::New, OpenMode::RestoreOnly);
    let cwd = std::env::current_dir()?;
    let prompts = io::stdin().lock().lines().collect::<Result<Vec<_>, _>>()?;
    if prompts.is_empty() {
        return Err("pipe one or more text lines".into());
    }
    with_session(config, &cwd, mode, async |chat| {
        eprintln!(
            "opened {:?} {} model {}",
            chat.opened().method,
            chat.opened().id,
            chat.model()
        );
        for question in prompts {
            let id = chat
                .prompt(&question, |s| {
                    print!("{s}");
                    let _ = io::stdout().flush();
                })
                .await?;
            println!();
            eprintln!("completed {id}");
        }
        Ok(())
    })
    .await?;
    Ok(())
}
