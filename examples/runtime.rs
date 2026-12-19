//! List installed candidates or run a trusted local runtime using one prompt per line.
use acp_client::{
    OpenMode,
    adapters::runtime::{BUILTINS, Launch, PromptRequest, SessionUpdate, lookup},
    prompt::ContentBlock,
};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let Some(id) = args.next() else {
        for r in BUILTINS {
            let candidate = r
                .discover()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "-".into());
            println!("{}\t{:?}\t{}", r.id, r.protocol, candidate);
        }
        return Ok(());
    };
    let runtime = lookup(id.to_str().ok_or("invalid runtime")?).ok_or("unknown runtime")?;
    let program = PathBuf::from(
        args.next()
            .ok_or("expected absolute path to a trusted executable")?,
    );
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    let launch = Launch::new(runtime, &program);
    let restore = std::env::var_os("ACP_RESTORE_ID")
        .map(|s| s.into_string().map_err(|_| "invalid session ID"))
        .transpose()?;
    let mode = restore
        .as_deref()
        .map_or(OpenMode::New, OpenMode::RestoreOnly);
    let prompts = io::stdin().lock().lines().collect::<Result<Vec<_>, _>>()?;
    let cwd = std::env::current_dir()?;
    let mut session = match std::env::var_os("ACP_FORK_FROM_ID") {
        Some(_) if restore.is_some() => return Err("choose fork or restore".into()),
        Some(parent) => {
            launch
                .fork_claude(
                    &cwd,
                    parent.to_str().ok_or("invalid parent")?,
                    Default::default(),
                )
                .await?
        }
        None => launch.open(&cwd, mode).await?,
    };
    eprintln!(
        "{} {:?} {}",
        runtime.id,
        session.opened().method,
        session.opened().id
    );
    session.on_update(|note| {
        if let SessionUpdate::AgentMessageChunk(chunk) = note.update
            && let ContentBlock::Text(text) = chunk.content
        {
            print!("{}", text.text);
            let _ = io::stdout().flush();
        }
    });
    let result = async {
        if let Ok(model) = std::env::var("ACP_EXAMPLE_MODEL") {
            session.select_model(&model).await?;
        }
        for text in prompts {
            let request = PromptRequest::new(session.opened().id.clone(), vec![text.into()]);
            let reply = session.prompt_acp(request, std::future::pending()).await?;
            println!();
            eprintln!(
                "{:?} tokens={:?}",
                reply.stop_reason,
                reply.usage.map(|u| u.total_tokens)
            );
        }
        Ok::<_, acp_client::Error>(())
    }
    .await;
    let closed = session.disconnect().await;
    result?;
    closed?;
    Ok(())
}
