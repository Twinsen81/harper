mod highlighter_process;
mod highlighter_worker;
pub mod log_file;
mod restart_policy;

use crate::config::Config;
use highlighter_worker::HighlighterWorker;
use log_file::LogFile;
use restart_policy::{ExitDecision, Restarts};
use std::{
    io,
    sync::{
        Arc, Mutex as StdMutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::Manager as _;
use tokio::sync::Mutex;

/// How often the supervision loop looks for a highlighter that exited by itself.
const SUPERVISION_INTERVAL: Duration = Duration::from_millis(250);

/// The worker and the restart state. One lock guards both, so that a stop request and the
/// discovery of an exit cannot interleave: a stop always cancels the restart.
#[derive(Default)]
struct ServiceState {
    worker: Option<HighlighterWorker>,
    restarts: Restarts,
}

/// What the service does when it finds a worker whose highlighter exited by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterExit {
    /// Plan an automatic restart.
    PlanRestart,
    /// Nothing: a start that the user asked for follows at once.
    StartNow,
}

/// Wraps around a [`HighlighterWorker`] and turns it into a service that is easier to manage.
/// We can start and stop it and simply provide a shared `Config` object that we can update whenever.
/// The service will sync the changes to the underlying highlighter process.
///
/// A highlighter that exits by itself is started again after a short wait (see
/// [`restart_policy`]) when [`HighlighterService::restart_if_due`] runs, which
/// [`start_supervision`] does in a loop.
pub struct HighlighterService {
    config: Arc<Mutex<Config>>,
    app: tauri::AppHandle,
    state: StdMutex<ServiceState>,
    restarting: AtomicBool,
    log: Option<Arc<LogFile>>,
}

impl HighlighterService {
    /// Create a new highlighter process service, without starting it.
    /// The provided config pointer will be automatically synced to the new process when changes are
    /// made.
    pub fn new(config: Arc<Mutex<Config>>, app: tauri::AppHandle) -> Self {
        Self {
            config,
            app,
            state: StdMutex::new(ServiceState::default()),
            restarting: AtomicBool::new(false),
            log: LogFile::system_path()
                .map(|path| Arc::new(LogFile::new(path, log_file::MAX_BYTES))),
        }
    }

    /// Starts the highlighter worker if it is not already running.
    ///
    /// This is a start that the user asked for: it forgets earlier exits, so the service restarts
    /// the highlighter again after it gave up.
    pub fn start(&self) -> io::Result<bool> {
        // The start follows at once, so an exited worker needs no restart plan.
        self.reap_finished_worker(AfterExit::StartNow);

        let mut state = self.lock_state();
        state.restarts.reset();
        self.spawn_worker(&mut state)
    }

    /// Starts the worker unless one runs or the app restarts.
    fn spawn_worker(&self, state: &mut ServiceState) -> io::Result<bool> {
        if self.restarting.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if state.worker.is_some() {
            return Ok(true);
        }

        state.worker = Some(HighlighterWorker::spawn(
            self.config.clone(),
            self.app.clone(),
            self.log.clone(),
        )?);

        Ok(true)
    }

    /// Stop and reap the child before launching a replacement parent. Block service starts
    /// until exit, but allow another attempt if launching fails.
    pub fn restart_app(&self, launch: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        crate::app_restart::restart_once(
            &self.restarting,
            || {
                self.stop();
            },
            launch,
        )
    }

    /// Stops the highlighter worker if one is running. A stop is never followed by an automatic
    /// restart.
    pub fn stop(&self) -> bool {
        let worker = {
            let mut state = self.lock_state();
            state.restarts.reset();
            state.worker.take()
        };

        if let Some(mut worker) = worker {
            worker.stop();
        }

        false
    }

    /// Starts or stops the worker based on the current state.
    ///
    /// The tray menu uses this as its single action for the highlighter service. Returns whether the
    /// service is running after the toggle completes.
    pub fn toggle(&self) -> io::Result<bool> {
        let has_live_worker = self
            .lock_state()
            .worker
            .as_ref()
            .is_some_and(|worker| !worker.is_finished());
        if has_live_worker {
            Ok(self.stop())
        } else {
            self.start()
        }
    }

    /// Reports whether a live worker is currently owned by the service.
    pub fn is_running(&self) -> bool {
        self.reap_finished_worker(AfterExit::PlanRestart);

        self.lock_state().worker.is_some()
    }

    /// Starts the highlighter again when it exited by itself and its wait is over.
    pub fn restart_if_due(&self) {
        self.reap_finished_worker(AfterExit::PlanRestart);

        let mut state = self.lock_state();
        if state.worker.is_some() || !state.restarts.take_due(Instant::now()) {
            return;
        }

        self.write_log("restarting the highlighter");
        match self.spawn_worker(&mut state) {
            Ok(_) => {}
            Err(error) => {
                self.write_log(&format!("cannot restart the highlighter: {error}"));
                self.plan_restart(&mut state);
            }
        }
    }

    /// Joins and removes a worker whose thread has already exited, and plans its restart.
    ///
    /// The worker thread ends by itself only when the highlighter exits: a stop request takes the
    /// worker out of the state first.
    fn reap_finished_worker(&self, after_exit: AfterExit) {
        let worker = {
            let mut state = self.lock_state();
            if state
                .worker
                .as_ref()
                .is_some_and(HighlighterWorker::is_finished)
            {
                if after_exit == AfterExit::PlanRestart {
                    self.plan_restart(&mut state);
                }
                state.worker.take()
            } else {
                None
            }
        };

        if let Some(mut worker) = worker {
            worker.stop();
        }
    }

    /// Records an exit that nobody asked for and writes the decision to the log.
    fn plan_restart(&self, state: &mut ServiceState) {
        let line = match state.restarts.exited(Instant::now()) {
            ExitDecision::Restart { delay, attempt } => format!(
                "restart {attempt} of {} in {} ms",
                restart_policy::RESTART_DELAYS.len(),
                delay.as_millis()
            ),
            ExitDecision::GiveUp { exits } => format!(
                "the highlighter exited {exits} times in {} s; no further restart until \"Toggle Service\"",
                restart_policy::EXIT_WINDOW.as_secs()
            ),
        };
        self.write_log(&line);
    }

    fn write_log(&self, line: &str) {
        match &self.log {
            Some(log) => log.write_line(line),
            None => eprintln!("{line}"),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, ServiceState> {
        self.state
            .lock()
            .expect("highlighter service lock poisoned")
    }
}

impl Drop for HighlighterService {
    /// Stops the worker when the Tauri-managed service is dropped.
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .expect("highlighter service lock poisoned");

        if let Some(mut worker) = state.worker.take() {
            worker.stop();
        }
    }
}

/// Starts the loop that restarts a highlighter that exited by itself. The loop lives as long as
/// the app; it finds the service in the app state.
pub fn start_supervision(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(SUPERVISION_INTERVAL).await;
            app.state::<HighlighterService>().restart_if_due();
        }
    });
}
