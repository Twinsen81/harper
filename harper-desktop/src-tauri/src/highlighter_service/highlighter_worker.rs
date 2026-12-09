use super::highlighter_process::HighlighterProcess;
use super::log_file::LogFile;
use crate::{
    communication::{Request, Server},
    config::Config,
    windows::show_settings_window,
};
use std::{
    io,
    process::ExitStatus,
    sync::Arc,
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncWrite, BufReader};
use tokio::process::ChildStderr;
use tokio::time::timeout;
use tokio::{
    io::AsyncRead,
    runtime::Builder,
    sync::{Mutex, oneshot},
};

/// How long a highlighter that closed its stdout has to end by itself before it is killed. Its
/// own exit status tells more than the kill.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// How long the worker waits for the last stderr lines of an ended highlighter, such as a panic
/// message.
const STDERR_DRAIN_TIME: Duration = Duration::from_secs(1);

/// Represents a thread that manages the communication and state for a highlighter process.
pub struct HighlighterWorker {
    shutdown_sender: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl HighlighterWorker {
    /// Spawns a new highlighter process and thread to manage it. The stderr of the process and
    /// a line about how it ended go to `log`.
    pub fn spawn(
        config: Arc<Mutex<Config>>,
        app: tauri::AppHandle,
        log: Option<Arc<LogFile>>,
    ) -> io::Result<Self> {
        let (shutdown_sender, shutdown_receiver) = oneshot::channel();
        let (startup_sender, startup_receiver) = std::sync::mpsc::sync_channel(1);

        // Start a thread to manage communication with the new process.
        let thread = thread::Builder::new()
            .name("harper-highlighter-service".to_string())
            .spawn(move || {
                let runtime = match Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = startup_sender.send(Err(io::Error::other(error)));
                        return;
                    }
                };

                runtime.block_on(async move {
                    let mut highlighter_process = match HighlighterProcess::spawn() {
                        Ok(process) => process,
                        Err(error) => {
                            let _ = startup_sender.send(Err(error));
                            return;
                        }
                    };

                    let mut server = match highlighter_process.create_server(config) {
                        Ok(server) => server,
                        Err(error) => {
                            let _ = startup_sender.send(Err(error));
                            return;
                        }
                    };

                    write_log(
                        log.as_deref(),
                        &format!(
                            "highlighter started, pid {}",
                            highlighter_process
                                .id()
                                .map_or_else(|| "unknown".to_owned(), |id| id.to_string())
                        ),
                    );
                    let stderr_copy = highlighter_process
                        .take_stderr()
                        .map(|stderr| tokio::spawn(copy_stderr(stderr, log.clone())));

                    let _ = startup_sender.send(Ok(()));
                    let end =
                        run_server_until_shutdown(&mut server, shutdown_receiver, &app, &log).await;
                    let grace = match end {
                        ServerEnd::StopRequested => Duration::ZERO,
                        ServerEnd::ChildClosed => EXIT_GRACE,
                    };
                    let status = highlighter_process.terminate(grace).await;
                    if let Some(stderr_copy) = stderr_copy {
                        let _ = timeout(STDERR_DRAIN_TIME, stderr_copy).await;
                    }
                    write_log(log.as_deref(), &exit_line(end, &status));
                });
            })?;

        match startup_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                shutdown_sender: Some(shutdown_sender),
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(io::Error::other(
                    "highlighter service exited before reporting startup status",
                ))
            }
        }
    }

    /// Reports whether the worker thread has exited.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Requests shutdown and joins the worker thread.
    pub fn stop(&mut self) {
        if let Some(shutdown_sender) = self.shutdown_sender.take() {
            let _ = shutdown_sender.send(());
        }

        if let Some(thread) = self.thread.take()
            && let Err(error) = thread.join()
        {
            eprintln!("highlighter service thread panicked: {error:?}");
        }
    }
}

impl Drop for HighlighterWorker {
    /// Ensures a worker cannot be dropped while its thread and child process are still running.
    fn drop(&mut self) {
        self.stop();
    }
}

/// Why the worker stopped serving the highlighter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerEnd {
    /// The service asked the worker to stop.
    StopRequested,
    /// The highlighter closed its stdout: it exited or is about to exit by itself.
    ChildClosed,
}

/// The log line about how the highlighter ended.
fn exit_line(end: ServerEnd, status: &io::Result<ExitStatus>) -> String {
    match (end, status) {
        (ServerEnd::StopRequested, _) => "highlighter stopped on request".to_owned(),
        (ServerEnd::ChildClosed, Ok(status)) => format!("highlighter exited by itself: {status}"),
        (ServerEnd::ChildClosed, Err(error)) => {
            format!("highlighter exited by itself, exit status unknown: {error}")
        }
    }
}

/// Writes `line` to the highlighter log, or to stderr when there is no log.
fn write_log(log: Option<&LogFile>, line: &str) {
    match log {
        Some(log) => log.write_line(line),
        None => eprintln!("{}", line.trim_end()),
    }
}

/// Copies the highlighter's stderr to the log line by line until the highlighter closes it.
/// The pipe must always be read: a full pipe would block the highlighter at its next write.
async fn copy_stderr(stderr: ChildStderr, log: Option<Arc<LogFile>>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();

    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => write_log(log.as_deref(), &String::from_utf8_lossy(&line)),
        }
    }
}

/// Serves highlighter IPC requests until shutdown or child EOF.
/// This is the content of the thread the above struct represents.
async fn run_server_until_shutdown<R, W>(
    server: &mut Server<R, W>,
    mut shutdown_receiver: oneshot::Receiver<()>,
    app: &tauri::AppHandle,
    log: &Option<Arc<LogFile>>,
) -> ServerEnd
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        tokio::select! {
            _ = &mut shutdown_receiver => return ServerEnd::StopRequested,
            request = server.receive_request() => {
                match request {
                    Ok(Some(Request::OpenSettings)) => {
                        let settings_app = app.clone();
                        if let Err(error) = app.run_on_main_thread(move || {
                            if let Err(error) = show_settings_window(&settings_app) {
                                eprintln!("failed to open settings window: {error}");
                            }
                        }) {
                            eprintln!("failed to schedule settings window: {error}");
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => return ServerEnd::ChildClosed,
                    Err(error) => write_log(
                        log.as_deref(),
                        &format!("failed to receive highlighter request: {error}"),
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_line_tells_a_requested_stop_from_an_exit() {
        let status = Err(io::Error::other("no status"));

        assert_eq!(
            exit_line(ServerEnd::StopRequested, &status),
            "highlighter stopped on request"
        );
        assert_eq!(
            exit_line(ServerEnd::ChildClosed, &status),
            "highlighter exited by itself, exit status unknown: no status"
        );
    }

    #[cfg(unix)]
    #[test]
    fn exit_line_names_the_exit_code() {
        use std::os::unix::process::ExitStatusExt;

        assert_eq!(
            exit_line(ServerEnd::ChildClosed, &Ok(ExitStatus::from_raw(1 << 8))),
            "highlighter exited by itself: exit status: 1"
        );
    }
}
