use harper_core::{
    Dialect, DictWordMetadata, IgnoredLints, linting::FlatConfig, spell::MutableDictionary,
};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, Stdin, Stdout},
    time::{Instant, timeout_at},
};

use super::error::ProtocolError;
use super::framing::write_message;
use super::message::{Request, Response};
use crate::config::LlmSettings;

/// How long the client waits for the response to one request.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a request waits for late responses before it gives up without being sent.
const CATCH_UP_WAIT: Duration = Duration::from_millis(50);

/// Highlighter-side protocol endpoint for requesting state from the Tauri server over async I/O.
pub struct Client<R, W> {
    reader: BufReader<R>,
    writer: W,
    response_timeout: Duration,
    /// The bytes of a response line that a timed-out read left. The next read continues it.
    partial_line: Vec<u8>,
    /// Requests whose wait timed out before their response arrived. The server answers the
    /// requests in order, so the next response lines belong to them and are skipped.
    late_responses: usize,
}

impl<R, W> Client<R, W>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader: BufReader::new(reader),
            writer,
            response_timeout: RESPONSE_TIMEOUT,
            partial_line: Vec::new(),
            late_responses: 0,
        }
    }

    /// Sets how long the client waits for the response to one request.
    pub fn with_response_timeout(mut self, response_timeout: Duration) -> Self {
        self.response_timeout = response_timeout;
        self
    }

    pub async fn open_settings(&mut self) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::OpenSettings).await
    }

    pub async fn get_lint_config(&mut self) -> Result<FlatConfig, ProtocolError> {
        match self.send_request(Request::GetLintConfig).await? {
            Response::GetLintConfig { config } => Ok(config),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetLintConfig",
            }),
        }
    }

    pub async fn get_weirpacks(
        &mut self,
    ) -> Result<Vec<crate::config::InstalledWeirpack>, ProtocolError> {
        match self.send_request(Request::GetWeirpacks).await? {
            Response::GetWeirpacks { packs } => Ok(packs),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetWeirpacks",
            }),
        }
    }

    pub async fn get_dictionary(&mut self) -> Result<MutableDictionary, ProtocolError> {
        match self.send_request(Request::GetDictionary).await? {
            Response::GetDictionary { words } => {
                let mut dictionary = MutableDictionary::new();
                dictionary.extend_words(words.into_iter().map(|word| {
                    (
                        word.chars().collect::<Vec<_>>(),
                        DictWordMetadata::default(),
                    )
                }));

                Ok(dictionary)
            }
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetDictionary",
            }),
        }
    }

    pub async fn get_dialect(&mut self) -> Result<Dialect, ProtocolError> {
        match self.send_request(Request::GetDialect).await? {
            Response::GetDialect { dialect } => Ok(dialect),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetDialect",
            }),
        }
    }

    pub async fn get_debounce_ms(&mut self) -> Result<u64, ProtocolError> {
        match self.send_request(Request::GetDebounceMs).await? {
            Response::GetDebounceMs { debounce_ms } => Ok(debounce_ms),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetDebounceMs",
            }),
        }
    }

    pub async fn get_llm_settings(&mut self) -> Result<LlmSettings, ProtocolError> {
        match self.send_request(Request::GetLlmSettings).await? {
            Response::GetLlmSettings { settings } => Ok(settings),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetLlmSettings",
            }),
        }
    }

    pub async fn get_ignored_lints(&mut self) -> Result<IgnoredLints, ProtocolError> {
        match self.send_request(Request::GetIgnoredLints).await? {
            Response::GetIgnoredLints { ignored_lints } => Ok(ignored_lints),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetIgnoredLints",
            }),
        }
    }

    pub async fn get_integrations(
        &mut self,
    ) -> Result<Vec<crate::config::Integration>, ProtocolError> {
        match self.send_request(Request::GetIntegrations).await? {
            Response::GetIntegrations { integrations } => Ok(integrations),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetIntegrations",
            }),
        }
    }

    pub async fn get_auto_enable_new_apps(&mut self) -> Result<bool, ProtocolError> {
        match self.send_request(Request::GetAutoEnableNewApps).await? {
            Response::GetAutoEnableNewApps { enabled } => Ok(enabled),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "GetAutoEnableNewApps",
            }),
        }
    }

    /// Checks the parent's current app policy, registering and persisting an unknown app if allowed.
    /// Explicitly disabled integrations are preserved even if the caller's snapshot is stale.
    pub async fn resolve_integration(&mut self, bundle_id: &str) -> Result<bool, ProtocolError> {
        match self
            .send_request(Request::ResolveIntegration {
                bundle_id: bundle_id.to_owned(),
            })
            .await?
        {
            Response::ResolveIntegration { enabled } => Ok(enabled),
            _ => Err(ProtocolError::UnexpectedResponse {
                expected: "ResolveIntegration",
            }),
        }
    }

    pub async fn ignore_lint(&mut self, ignored_lints: &IgnoredLints) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::IgnoreLint {
            ignored_lints: ignored_lints.clone(),
        })
        .await
    }

    pub async fn set_lint_config(&mut self, config: &FlatConfig) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::SetLintConfig {
            config: config.clone(),
        })
        .await
    }

    pub async fn set_llm_enabled(&mut self, enabled: bool) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::SetLlmEnabled { enabled })
            .await
    }

    pub async fn disable_rule(&mut self, rule_name: &str) -> Result<FlatConfig, ProtocolError> {
        let mut config = self.get_lint_config().await?;
        config.set_rule_enabled(rule_name, false);
        self.set_lint_config(&config).await?;

        Ok(config)
    }

    pub async fn add_to_dictionary(&mut self, word: &str) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::AddToDictionary {
            word: word.to_string(),
        })
        .await
    }

    pub async fn add_integration(&mut self, bundle_id: &str) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::AddIntegration {
            bundle_id: bundle_id.to_string(),
        })
        .await
    }

    pub async fn remove_integration(&mut self, bundle_id: &str) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::RemoveIntegration {
            bundle_id: bundle_id.to_string(),
        })
        .await
    }

    pub async fn set_integration_enabled(
        &mut self,
        bundle_id: &str,
        enabled: bool,
    ) -> Result<(), ProtocolError> {
        self.send_ack_request(Request::SetIntegrationEnabled {
            bundle_id: bundle_id.to_string(),
            enabled,
        })
        .await
    }

    async fn send_ack_request(&mut self, request: Request) -> Result<(), ProtocolError> {
        match self.send_request(request).await? {
            Response::Ack => Ok(()),
            _ => Err(ProtocolError::UnexpectedResponse { expected: "Ack" }),
        }
    }

    /// Sends `request` and waits for its response.
    ///
    /// A parent that does not answer in time is not an error that ends the highlighter: the
    /// parent can be slow for some seconds, for example while the Mac wakes from sleep. The
    /// request then fails with [`ProtocolError::Timeout`], and its response is skipped when it
    /// arrives later. Until all late responses have arrived, requests fail at once with
    /// [`ProtocolError::Timeout`] and are not sent, so a slow parent blocks the caller for at
    /// most [`CATCH_UP_WAIT`] per request, not for the full response timeout each time.
    async fn send_request(&mut self, request: Request) -> Result<Response, ProtocolError> {
        if !self.catch_up().await? {
            return Err(ProtocolError::Timeout);
        }

        write_message(&mut self.writer, &request).await?;

        match self
            .read_line_until(Instant::now() + self.response_timeout)
            .await?
        {
            Some(line) => Ok(serde_json::from_slice(&line)?),
            None => {
                self.late_responses += 1;
                Err(ProtocolError::Timeout)
            }
        }
    }

    /// Reads and drops the late responses that have arrived. Returns whether no response is
    /// missing now.
    async fn catch_up(&mut self) -> Result<bool, ProtocolError> {
        if self.late_responses == 0 {
            return Ok(true);
        }

        let deadline = Instant::now() + CATCH_UP_WAIT;
        while self.late_responses > 0 {
            if self.read_line_until(deadline).await?.is_none() {
                return Ok(false);
            }
            self.late_responses -= 1;
        }

        Ok(true)
    }

    /// Reads one whole response line, or returns `None` at `deadline`.
    async fn read_line_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>, ProtocolError> {
        // `read_until` keeps the bytes it read when the timeout drops it.
        let Ok(bytes_read) = timeout_at(
            deadline,
            self.reader.read_until(b'\n', &mut self.partial_line),
        )
        .await
        else {
            return Ok(None);
        };
        if bytes_read? == 0 || !self.partial_line.ends_with(b"\n") {
            // The stream ended, maybe inside a line.
            return Err(ProtocolError::UnexpectedEof);
        }

        Ok(Some(std::mem::take(&mut self.partial_line)))
    }
}

impl Client<Stdin, Stdout> {
    pub fn current_process() -> Self {
        Self::new(tokio::io::stdin(), tokio::io::stdout())
    }
}
