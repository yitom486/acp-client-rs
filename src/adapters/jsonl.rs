//! Bounded newline-delimited JSON transport shared by local native agents.
use crate::Error;
use futures_util::StreamExt;
use process_wrap::tokio::*;
use serde_json::Value;

use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, ChildStdout},
    time::timeout,
};
use tokio_util::codec::{FramedRead, LinesCodec};

pub(super) const MAX_FRAME: usize = 8 * 1024 * 1024;

pub(super) struct Process {
    child: Option<Box<dyn ChildWrapper>>,
    input: Option<ChildStdin>,
    output: FramedRead<ChildStdout, LinesCodec>,
}
impl Process {
    pub fn spawn(program: &Path, cwd: &Path, args: &[&str]) -> Result<Self, Error> {
        Self::spawn_with_env(program, cwd, args, &[])
    }

    pub fn spawn_with_env(
        program: &Path,
        cwd: &Path,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> Result<Self, Error> {
        let mut cmd = CommandWrap::with_new(program, |cmd| {
            cmd.args(args)
                .envs(env.iter().copied())
                .current_dir(cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
        });
        cmd.wrap(KillOnDrop);
        #[cfg(unix)]
        cmd.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            // JobObject sets CREATE_SUSPENDED itself. Register the flags with
            // process-wrap so they survive that step for both probes and turns.
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.wrap(CreationFlags(CREATE_NO_WINDOW));
            cmd.wrap(JobObject);
        }
        let mut child = cmd.spawn().map_err(|_| Error::Disconnected)?;
        let input = child.stdin().take().ok_or(Error::Disconnected)?;
        let stdout = child.stdout().take().ok_or(Error::Disconnected)?;
        Ok(Self {
            child: Some(child),
            input: Some(input),
            output: FramedRead::new(stdout, LinesCodec::new_with_max_length(MAX_FRAME)),
        })
    }

    pub fn encode(value: Value) -> Result<Vec<u8>, Error> {
        let mut line = serde_json::to_vec(&value).map_err(|_| Error::Configuration)?;
        if line.len() > MAX_FRAME {
            return Err(Error::InputLimit);
        }
        line.push(b'\n');
        Ok(line)
    }

    #[cfg(feature = "runtimes")]
    pub async fn send(&mut self, value: Value) -> Result<(), Error> {
        self.write(Self::encode(value)?).await
    }

    pub async fn write(&mut self, line: Vec<u8>) -> Result<(), Error> {
        self.input
            .as_mut()
            .ok_or(Error::SessionClosed)?
            .write_all(&line)
            .await
            .map_err(|_| Error::Disconnected)
    }

    // FramedRead retains partial lines when a deadline wins a select.
    pub async fn read(&mut self) -> Result<Value, Error> {
        let frame = self
            .output
            .next()
            .await
            .ok_or(Error::Disconnected)?
            .map_err(|_| Error::InvalidResponse)?;

        serde_json::from_str(&frame).map_err(|_| Error::InvalidResponse)
    }
    pub fn is_alive(&mut self) -> bool {
        self.input.is_some()
            && self
                .child
                .as_mut()
                .is_some_and(|child| child.try_wait().ok().flatten().is_none())
    }

    pub async fn close(&mut self) -> Result<(), Error> {
        self.input.take();
        let child = self.child.as_mut().ok_or(Error::SessionClosed)?;
        let exit = timeout(Duration::from_secs(2), child.wait()).await;
        let status = match exit {
            Ok(status) => status.map_err(|_| Error::Disconnected)?,
            Err(_) => {
                let _ = child.start_kill();
                timeout(Duration::from_secs(2), child.wait())
                    .await
                    .map_err(|_| Error::TimedOut)?
                    .map_err(|_| Error::Disconnected)?;
                self.child.take();
                return Err(Error::TimedOut);
            }
        };
        self.child.take();
        if status.success() {
            Ok(())
        } else {
            Err(Error::Disconnected)
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}
