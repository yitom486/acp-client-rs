//! Open two real sessions using only ACP types. No prompt is sent.
use acp_client::{
    Error,
    adapters::runtime::{CloseSessionRequest, Launch, NewSessionRequest, SessionGroup, lookup},
};
use std::path::{Path, PathBuf};

async fn check(group: &mut SessionGroup<'_>, cwd: &Path) -> Result<(), Error> {
    let first = group
        .new_session(NewSessionRequest::new(cwd))
        .await?
        .session_id;
    let second = group
        .new_session(NewSessionRequest::new(cwd))
        .await?
        .session_id;
    println!("Opened two distinct sessions");
    for id in [first, second] {
        if group
            .agent_capabilities()
            .is_some_and(|caps| caps.session_capabilities.close.is_some())
        {
            group.close_session(CloseSessionRequest::new(id)).await?;
            println!("Session close acknowledged");
        } else {
            group.release(&id).await?;
            println!("Local session released");
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let id = args.next().ok_or("expected ACP runtime ID")?;
    let agent = lookup(id.to_str().ok_or("invalid runtime")?).ok_or("unknown runtime")?;
    let program = PathBuf::from(args.next().ok_or("expected absolute executable path")?);
    if args.next().is_some() {
        return Err("unexpected argument".into());
    }
    let cwd = std::env::current_dir()?;
    let mut group = Launch::new(agent, &program).sessions(&cwd)?;
    let checked = check(&mut group, &cwd).await;
    let closed = group.disconnect().await;
    checked?;
    closed?;
    Ok(())
}
