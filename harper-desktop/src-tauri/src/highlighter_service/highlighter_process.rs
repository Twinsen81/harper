use crate::communication::Server;
use crate::config::Config;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

/// Represents a highlighter process.
pub struct HighlighterProcess {
    child: Child,
}

impl HighlighterProcess {
    /// Must be called from within a Tokio runtime
    pub fn spawn() -> io::Result<Self> {
        let child = Command::new(std::env::current_exe()?)
            .arg("highlighter")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // The worker copies stderr to the highlighter log. When the app is started with
            // `open`, an inherited stderr goes nowhere, and the reason of an exit is lost.
            .stderr(Stdio::piped())
            .spawn()?;

        Ok(Self { child })
    }

    /// Builds the Tauri-side protocol server from the highlighter process stdio handles.
    ///
    /// This consumes the child stdio handles and can only succeed once per process.
    pub fn create_server(
        &mut self,
        config: Arc<Mutex<Config>>,
    ) -> io::Result<Server<ChildStdout, ChildStdin>> {
        let stdout = self.child.stdout.take().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "highlighter stdout is unavailable",
            )
        })?;
        let stdin = self.child.stdin.take().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                "highlighter stdin is unavailable",
            )
        })?;

        Ok(Server::new(stdout, stdin, config))
    }

    /// The process ID, while the process runs.
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Takes the stderr handle of the process. Returns `None` after the first call.
    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.stderr.take()
    }

    /// Waits up to `grace` for the process to end by itself, ends it if it still runs, and
    /// returns how it ended.
    pub async fn terminate(&mut self, grace: Duration) -> io::Result<ExitStatus> {
        if let Ok(status) = timeout(grace, self.child.wait()).await {
            return status;
        }

        let _ = self.child.start_kill();
        self.child.wait().await
    }
}

impl Drop for HighlighterProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}
