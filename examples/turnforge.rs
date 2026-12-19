//! Run two real prompts. Only use trusted executables in an authorized workspace.
//! This illustrates ownership on one Tokio worker, without a persistent queue.
use acp_client::{
    Error,
    adapters::runtime::{
        Launch, NewSessionRequest, PromptRequest, SessionGroup, SessionUpdate, TurnFuture,
        TurnHandle, lookup,
    },
    prompt::ContentBlock,
};
use std::path::{Path, PathBuf};

async fn submit(
    group: &mut SessionGroup<'_>,
    cwd: &Path,
    input: String,
) -> Result<(TurnHandle, TurnFuture<'static>), Error> {
    let id = group
        .new_session(NewSessionRequest::new(cwd))
        .await?
        .session_id;
    group.start_turn(PromptRequest::new(id, vec![input.into()]))
}

async fn exercise(
    group: &mut SessionGroup<'_>,
    cwd: &Path,
    a: String,
    b: String,
) -> Result<(), Error> {
    group.on_update(|note| {
        if let SessionUpdate::AgentMessageChunk(chunk) = note.update
            && let ContentBlock::Text(t) = chunk.content
        {
            // A desktop host would forward these private chunks to its owning view.
            println!("[{}] {}", note.session_id, t.text);
        }
    });
    let (mut first, run_a) = submit(group, cwd, a).await?;
    let later = async {
        // In an application this wakeup would come from a UI request.
        while !first.snapshot().running && first.changed().await.is_some() {}
        let (second, run_b) = submit(group, cwd, b).await?;
        // Keep each handle in the owning request. Call second.cancel() or
        // first.steer("...").await from another branch while polling both futures.
        let result = run_b.await;
        eprintln!("B evidence: {:?}", second.snapshot().outcome);
        result
    };
    // Always drain both, even when a sibling fails.
    let (a, b) = tokio::join!(run_a, later);
    eprintln!("A evidence: {:?}", first.snapshot().outcome);
    for result in [a, b] {
        let report = result?;
        eprintln!(
            "stop={:?}, turn tokens={:?}",
            report.response.stop_reason,
            report.usage.turn.map(|u| u.total_tokens)
        );
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let [id, program, a, b]: [String; 4] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected runtime ID, absolute CLI path, and two prompts")?;
    let runtime = lookup(&id).ok_or("unknown runtime")?;
    let program = PathBuf::from(program);
    let cwd = std::env::current_dir()?;
    let mut group = Launch::new(runtime, &program).sessions(&cwd)?;
    let result = exercise(&mut group, &cwd, a, b).await;
    let stopped = group.disconnect().await;
    result?;
    stopped?;
    Ok(())
}
