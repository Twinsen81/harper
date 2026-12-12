//! Start the default local LM Studio endpoint before the existing model warm-up.
//! An existing listener is left alone. No settings in LM Studio are changed.

use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};

use tokio::{
    net::TcpStream,
    process::Command,
    sync::Mutex,
    time::{sleep, timeout},
};

use crate::{
    config::LlmSettings,
    highlighter_service::log_file::{LogFile, MAX_BYTES},
};

const PORT: u16 = 1234;
const READY_FOR: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(45);
static STARTUP: Mutex<()> = Mutex::const_new(());

#[derive(Debug, PartialEq)]
pub enum ServerState {
    Unmanaged,
    AlreadyListening,
    Started,
}

/// Local server management applies only to LM Studio's default endpoint. Remote endpoints,
/// other ports, proxies and URLs with credentials keep their existing behavior.
fn managed(settings: &LlmSettings) -> bool {
    if !settings.check.enabled || !settings.auto_start_server {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(&settings.check.endpoint) else {
        return false;
    };
    url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
        && url.port_or_known_default() == Some(PORT)
        && url.path() == "/v1/chat/completions"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Settings changes that require preparing the model again. Saving unrelated preferences
/// does not start a server or send another warm-up request.
pub fn needs_preparation(before: &LlmSettings, after: &LlmSettings) -> bool {
    after.check.enabled
        && (!before.check.enabled
            || (!before.auto_start_server && after.auto_start_server)
            || before.check.endpoint != after.check.endpoint
            || before.check.model != after.check.model)
}

fn find_cli() -> Option<PathBuf> {
    let name = format!("lms{}", std::env::consts::EXE_SUFFIX);
    let home = dirs::home_dir().map(|home| home.join(".lmstudio/bin").join(&name));
    home.into_iter()
        .chain([
            PathBuf::from("/opt/homebrew/bin").join(&name),
            PathBuf::from("/usr/local/bin").join(&name),
        ])
        .chain(std::env::var_os("PATH").into_iter().flat_map(|paths| {
            std::env::split_paths(&paths)
                .map(|path| path.join(&name))
                .collect::<Vec<_>>()
        }))
        .find(|path| path.is_file())
}

/// Serializes startup attempts from application launch, Settings and connection tests.
pub async fn ensure(settings: &LlmSettings) -> Result<ServerState, String> {
    if !managed(settings) {
        return Ok(ServerState::Unmanaged);
    }
    let _guard = STARTUP.lock().await;
    let started = Instant::now();
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    let result = ensure_at(address, find_cli(), run_cli, READY_FOR).await;
    match &result {
        Ok(ServerState::AlreadyListening) => log("server already listening on 127.0.0.1:1234"),
        Ok(ServerState::Started) => log(&format!(
            "started LM Studio server on 127.0.0.1:1234 in {} ms",
            started.elapsed().as_millis()
        )),
        Err(error) => log(&format!("cannot prepare LM Studio server: {error}")),
        _ => {}
    }
    result
}

async fn listening(address: SocketAddr) -> bool {
    matches!(
        timeout(Duration::from_millis(500), TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

async fn ensure_at<R, F>(
    address: SocketAddr,
    cli: Option<PathBuf>,
    run: R,
    ready_for: Duration,
) -> Result<ServerState, String>
where
    R: FnOnce(PathBuf, Vec<String>) -> F,
    F: Future<Output = Result<(), String>>,
{
    if listening(address).await {
        return Ok(ServerState::AlreadyListening);
    }
    let cli = cli.ok_or("LM Studio's lms command was not found. Open LM Studio and install its CLI, or start the server there.")?;
    log("starting LM Studio server in the background");
    run(
        cli,
        vec![
            "server".to_owned(),
            "start".to_owned(),
            "--port".to_owned(),
            address.port().to_string(),
            "--bind".to_owned(),
            "127.0.0.1".to_owned(),
        ],
    )
    .await?;
    timeout(ready_for, async {
        while !listening(address).await {
            sleep(Duration::from_millis(100)).await
        }
    })
    .await
    .map_err(|_| "LM Studio returned success, but its server did not start listening".to_owned())?;
    Ok(ServerState::Started)
}

async fn run_cli(cli: PathBuf, args: Vec<String>) -> Result<(), String> {
    run_cli_for(cli, args, COMMAND_TIMEOUT).await
}

async fn run_cli_for(cli: PathBuf, args: Vec<String>, time_limit: Duration) -> Result<(), String> {
    let output = timeout(
        time_limit,
        Command::new(cli).args(args).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| {
        format!(
            "LM Studio server startup timed out after {} seconds",
            time_limit.as_secs_f64()
        )
    })?
    .map_err(|error| format!("cannot run LM Studio's lms command: {error}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(format!(
            "lms server start failed ({}): {}",
            output.status,
            error.trim().chars().take(1000).collect::<String>()
        ));
    }
    Ok(())
}

/// Startup diagnostics contain no typed text and use the same bounded file writer as the
/// highlighter. A separate file keeps startup failures easy to find.
pub fn log(message: &str) {
    static LOG: OnceLock<Option<LogFile>> = OnceLock::new();
    let file = LOG.get_or_init(|| {
        LogFile::system_path()
            .map(|path| LogFile::new(path.with_file_name("llm-server.log"), MAX_BYTES))
    });
    if let Some(file) = file {
        file.write_line(message);
    }
    eprintln!("LLM server: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        sync::{Arc, Mutex as StdMutex},
    };
    use tokio::net::TcpListener;

    fn settings() -> LlmSettings {
        let mut settings = LlmSettings::default();
        settings.check.enabled = true;
        settings
    }

    #[test]
    fn only_manages_the_default_local_endpoint_when_enabled() {
        let mut s = settings();
        assert!(managed(&s));
        s.check.endpoint = "http://127.0.0.1:1234/v1/chat/completions".to_owned();
        assert!(managed(&s));
        for endpoint in [
            "https://example.com/v1/chat/completions",
            "http://localhost:11434/v1/chat/completions",
            "http://localhost:1234/proxy/v1/chat/completions",
            "http://user:pass@localhost:1234/v1/chat/completions",
            "http://localhost:1234/v1/chat/completions?x=1",
        ] {
            s.check.endpoint = endpoint.to_owned();
            assert!(!managed(&s), "{endpoint}");
        }
        let mut s = settings();
        s.auto_start_server = false;
        assert!(!managed(&s));
        let mut s = settings();
        s.check.enabled = false;
        assert!(!managed(&s));
    }

    #[test]
    fn enabling_checks_or_server_startup_prepares_but_unrelated_saves_do_not() {
        let before = settings();
        let mut after = before.clone();
        after.suggestion_log = !after.suggestion_log;
        after.check.proofreading = true;
        assert!(!needs_preparation(&before, &after));
        after.check.enabled = false;
        assert!(!needs_preparation(&before, &after));
        assert!(needs_preparation(&after, &before));
        let mut off = before.clone();
        off.auto_start_server = false;
        assert!(needs_preparation(&off, &before));
        assert!(!needs_preparation(&before, &off));
        after = before.clone();
        after.check.model = "another-model".to_owned();
        assert!(needs_preparation(&before, &after));
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn command_failures_and_timeouts_are_reported_without_waiting_forever() {
        run_cli(
            PathBuf::from("/bin/sh"),
            vec!["-c".to_owned(), "exit 0".to_owned()],
        )
        .await
        .unwrap();
        let error = run_cli(
            PathBuf::from("/bin/sh"),
            vec!["-c".to_owned(), "printf 'not ready'; exit 7".to_owned()],
        )
        .await
        .unwrap_err();
        assert!(error.contains("not ready"));
        let error = run_cli_for(
            PathBuf::from("/bin/sleep"),
            vec!["1".to_owned()],
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert!(error.contains("timed out"));
    }

    #[tokio::test]
    async fn an_existing_listener_does_not_need_or_invoke_the_cli() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let result = ensure_at(
            listener.local_addr().unwrap(),
            None,
            |_, _| async { panic!("must not start an existing server") },
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(result.unwrap(), ServerState::AlreadyListening);
    }

    async fn unused_address() -> SocketAddr {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap()
            .local_addr()
            .unwrap()
    }

    #[tokio::test]
    async fn starts_a_missing_server_with_fixed_loopback_arguments_and_waits_for_it() {
        let address = unused_address().await;
        let listener = Arc::new(StdMutex::new(None));
        let opened = listener.clone();
        let result = ensure_at(
            address,
            Some(PathBuf::from("/test/lms")),
            move |cli, args| async move {
                assert_eq!(cli, PathBuf::from("/test/lms"));
                assert_eq!(
                    args,
                    [
                        "server",
                        "start",
                        "--port",
                        &address.port().to_string(),
                        "--bind",
                        "127.0.0.1"
                    ]
                );
                *opened.lock().unwrap() = Some(TcpListener::bind(address).await.unwrap());
                Ok(())
            },
            Duration::from_secs(1),
        )
        .await;
        assert_eq!(result.unwrap(), ServerState::Started);
    }

    #[tokio::test]
    async fn unavailable_cli_and_startup_errors_leave_clear_failures() {
        let address = unused_address().await;
        let result = ensure_at(
            address,
            None,
            |_, _| async { panic!("CLI missing") },
            Duration::ZERO,
        )
        .await;
        assert!(result.unwrap_err().contains("not found"));
        let called = RefCell::new(false);
        let result = ensure_at(
            address,
            Some(PathBuf::from("/test/lms")),
            |_, _| async {
                *called.borrow_mut() = true;
                Err("failed to wake LM Studio".to_owned())
            },
            Duration::ZERO,
        )
        .await;
        assert!(result.unwrap_err().contains("failed to wake"));
        assert!(*called.borrow());
        let result = ensure_at(
            address,
            Some(PathBuf::from("/test/lms")),
            |_, _| async { Ok(()) },
            Duration::ZERO,
        )
        .await;
        assert!(result.unwrap_err().contains("did not start listening"));
    }
}
