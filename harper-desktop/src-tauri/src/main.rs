// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod debug_broker;
mod tray;
mod windows;

use self::debug_broker::DebugBroker;
use self::highlighter::Highlighter;
use self::highlighter_service::HighlighterService;
use self::tray::set_up_tray_menu;
use crate::args::{Args, Command};
use crate::communication::{Client, ProtocolError};
use crate::config::{Config, Integration, LlmSettings, OnboardingState};
use crate::debounce::{DebounceState, DebounceStatus};
use crate::fix_all::{
    Choice, LlmOnlyEdits, LlmState, VisibleLint, choose_fixes, line_edits, llm_only_fixes,
};
use crate::highlighter::{LlmOnlyHooks, PendingFixAll, PendingLlmOnlyPreview};
use crate::llm_only::{LintMode, drop_dictionary_word_changes, lint_mode, mode_change_message};
use crate::llm_worker::{EditorLlmCheck, LlmWorker, drop_user_dictionary_words, merge_llm_lints};
use crate::suggestion_log::{Observation, SuggestionLog, Tracker, UserAction};
use crate::typing_hold::TypingHold;
use clap::Parser;
use harper_core::{
    DictWordMetadata, Document, IgnoredLints,
    linting::{FlatConfig, Lint, LintGroup},
    spell::{MergedDictionary, MutableDictionary},
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::stderr;
use std::time::{Duration, Instant};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex as StdMutex, RwLock},
};
use tauri::Manager as _;
use tracing::{Level, error};
use tracing_subscriber::FmtSubscriber;

use crate::os_broker::{AccessibilityPermissionStatus, ObservedText, OsBroker, TextObserver};
use tokio::{
    io::{Stdin, Stdout},
    runtime::{Builder, Handle, Runtime},
    sync::Mutex,
};

mod app_restart;
mod args;
mod bundle_check;
pub mod color;
mod commands;
pub mod communication;
pub mod config;
mod debounce;
mod desktop_updater;
mod fix_all;
pub mod highlighter;
pub mod highlighter_service;
pub mod lint_kind_color;
mod llm_only;
mod llm_server;
mod llm_worker;
mod log_text;
mod os_broker;
mod preview_diagnostics;
mod proofreading;
pub mod rect;
mod suggestion_log;
mod typing_hold;

#[cfg(target_os = "macos")]
mod mac_broker;

#[cfg(target_os = "windows")]
mod windows_broker;

#[derive(Debug, Clone, Serialize)]
struct IntegrationView {
    bundle_id: String,
    enabled: bool,
    display_name: String,
}

#[cfg(target_os = "macos")]
pub(crate) type PlatformBroker = mac_broker::MacBroker;

#[cfg(target_os = "windows")]
pub(crate) type PlatformBroker = windows_broker::WindowsBroker;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) type PlatformBroker = os_broker::NoopBroker;

/// Creates the process-local platform broker.
///
/// The Tauri process stores its single broker as managed state, while the highlighter subprocess
/// creates its own broker because it is a separate process.
fn platform_broker(
    is_integration_enabled: impl FnMut(&str) -> bool + Send + Sync + 'static,
) -> PlatformBroker {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        PlatformBroker::new(is_integration_enabled)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = is_integration_enabled;
        PlatformBroker::default()
    }
}

fn warm_app_search_cache(app: tauri::AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        let broker = app.state::<RwLock<PlatformBroker>>();
        let result = broker
            .read()
            .map_err(|error| format!("failed to read platform broker: {error}"))
            .and_then(|broker| broker.search_apps("").map(|_| ()));

        if let Err(error) = result {
            eprintln!("failed to warm app search cache: {error}");
        }
    });
}

/// PROTOTYPE: how long the start-up warm-up is sent again while the model server cannot be
/// reached. At login, Harper can start before the model server listens.
const LLM_WARM_UP_RETRY_FOR: Duration = Duration::from_secs(90);

/// PROTOTYPE: the pause between two warm-up attempts.
const LLM_WARM_UP_RETRY_INTERVAL: Duration = Duration::from_secs(3);

/// Prepares the local server when automatic startup is on, then sends a short warm-up
/// when the LLM check is on. The server loads the model before the first real check. This runs in the
/// background on `runtime` and is sent again while the server cannot be reached (see
/// [`LLM_WARM_UP_RETRY_FOR`]). A failure is only logged. Returns `None` when the check is off.
fn warm_up_llm(settings: &LlmSettings, runtime: &Handle) -> Option<tokio::task::JoinHandle<()>> {
    if !settings.check.enabled {
        return None;
    }

    let settings = settings.clone();
    Some(runtime.spawn(async move {
        if let Err(error) = llm_server::ensure(&settings).await {
            llm_server::log(&format!("automatic server startup failed: {error}"));
        }
        if let Err(error) = harper_llm::LlmChecker::default()
            .warm_up_with_retry(
                &settings.check,
                LLM_WARM_UP_RETRY_FOR,
                LLM_WARM_UP_RETRY_INTERVAL,
            )
            .await
        {
            llm_server::log(&format!("model warm-up failed: {error:#}"));
        } else {
            llm_server::log("model warm-up succeeded");
        }
    }))
}

pub fn main() {
    let subscriber = FmtSubscriber::builder()
        .map_writer(move |_| stderr)
        .with_ansi(false)
        .with_max_level(Level::WARN)
        .finish();

    tracing::subscriber::set_global_default(subscriber)
        .expect("Unable to set up tracing subscriber.");

    let args = Args::parse();

    match args.command {
        Some(Command::CheckBundle) => match bundle_check::check() {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("Harper bundle check failed: {error}");
                std::process::exit(1);
            }
        },
        Some(Command::Highlighter { no_parent }) => run_highlighter(!no_parent),
        Some(Command::PopupDebug) => popup_debug(),
        None => run_tauri(),
    }
}

pub fn run_tauri() {
    let async_runtime = Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build config runtime");

    // Infer
    let is_first_launch = match Config::main_config_exists() {
        Ok(exists) => !exists,
        Err(error) => {
            eprintln!("failed to check config existence: {error}");
            false
        }
    };

    let config = if is_first_launch {
        let config = Config::new();

        if let Err(error) = async_runtime.block_on(config.save_to_system()) {
            eprintln!("failed to save initial config: {error}");
        }

        config
    } else {
        match async_runtime.block_on(Config::load_from_system()) {
            Ok(config) => config,
            Err(error) => {
                eprintln!("failed to load config, using defaults: {error}");
                Config::new()
            }
        }
    };

    let show_onboarding = config.onboarding_state != OnboardingState::Complete;
    warm_up_llm(&config.llm, async_runtime.handle());
    let broker = platform_broker(|_| false);

    let should_start_highlighter = config.highlighter_service_enabled
        && broker.accessibility_permission_status() == AccessibilityPermissionStatus::Granted;
    let config = Arc::new(Mutex::new(config));

    tauri::Builder::default()
        .manage(config.clone())
        .manage(desktop_updater::DesktopUpdater::default())
        .manage(RwLock::new(broker))
        .manage(async_runtime)
        // PROTOTYPE: the LLM check of the editor window. Its cache is not shared with the
        // highlighter, which is a separate process.
        .manage(StdMutex::new(EditorLlmCheck::new()))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_os::init())
        .invoke_handler(commands::application_message_handler())
        .setup(move |app| {
            app.handle()
                .plugin(tauri_plugin_updater::Builder::new().build())?;

            let highlighter_service = HighlighterService::new(config, app.handle().clone());
            if should_start_highlighter {
                let _ = highlighter_service
                    .start()
                    .inspect_err(|err| error!("Unable to start highlighter: {err}"));
            }
            app.manage(highlighter_service);
            highlighter_service::start_supervision(app.handle().clone());

            set_up_tray_menu(app.handle())?;
            warm_app_search_cache(app.handle().clone());
            desktop_updater::start_auto_updates(app.handle().clone());

            if is_first_launch || show_onboarding {
                windows::show_settings_window(app.handle())?;
            }

            #[cfg(target_os = "macos")]
            windows::sync_dock_visibility(app.handle(), None)?;

            Ok(())
        })
        .build(bundle_check::context())
        .expect("error while building tauri application")
        .run(|_app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::WindowEvent {
                label,
                event: tauri::WindowEvent::Destroyed,
                ..
            } = &event
            {
                let _ = windows::sync_dock_visibility(_app, Some(label))
                    .inspect_err(|err| error!("Could not update Dock visibility: {err}"));
            }

            // Keep the tray and service alive after the last window closes, but allow Quit.
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });
}

pub fn popup_debug() {
    let highlighter = Highlighter::new(
        DebugBroker,
        |_| BTreeMap::new(),
        |_, _| {},
        |_| {},
        |_| {},
        || {},
        || {},
        |_, _| Box::new(|| Some(Vec::new())),
        |_| {},
        LlmOnlyHooks::inactive(),
    )
    .unwrap();
    highlighter.run_window_for_each_monitor().unwrap();
}

/// Run as a highlighter process.
/// Can configure whether to run standalone, or with a parent Tauri process
pub fn run_highlighter(has_parent: bool) {
    // The parent app keeps stderr in the highlighter log, which must not hold the user's text.
    log_text::install_panic_hook();
    let client = Arc::new(StdMutex::new(Client::current_process()));
    let sync_runtime = Arc::new(
        Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("failed to build highlighter protocol runtime"),
    );

    let startup_config = if has_parent {
        fetch_highlighter_config(
            &mut client.lock().expect("IPC client lock poisoned"),
            &sync_runtime,
        )
    } else {
        Ok(Config::default())
    };

    let startup_config = match startup_config {
        Ok(config) => config,
        Err(error) => {
            eprintln!("failed to hydrate highlighter config, using defaults: {error}");
            Config::new()
        }
    };

    let startup_linter = startup_config.create_linter();
    let ignored_lints = Rc::new(RefCell::new(startup_config.ignored_lints.clone()));
    let dictionary = Rc::new(RefCell::new(startup_config.create_dictionary()));
    let integrations = Arc::new(StdMutex::new(IntegrationState {
        integrations: startup_config.integrations.clone(),
        auto_enable_new_apps: startup_config.auto_enable_new_apps,
    }));
    let debounce_ms = Rc::new(RefCell::new(startup_config.debounce_ms));
    let llm_settings = Rc::new(RefCell::new(startup_config.llm_settings()));

    // PROTOTYPE: the suggestion log. It writes nothing while its setting is off.
    let suggestion_log =
        Config::suggestion_log_folder().map_or_else(SuggestionLog::inactive, SuggestionLog::start);
    let tracker = Rc::new(RefCell::new(Tracker::default()));
    let hidden_llm_lints = Rc::new(RefCell::new(HiddenLlmLints::default()));
    set_suggestion_log_enabled(
        &suggestion_log,
        &tracker,
        &hidden_llm_lints,
        startup_config.llm.suggestion_log,
    );

    let llm_worker = Rc::new(RefCell::new(
        LlmWorker::new().with_log(suggestion_log.clone()),
    ));
    let linter = Rc::new(RefCell::new(startup_linter));
    let config_snapshot = Rc::new(RefCell::new(startup_config));

    let integration_client = client.clone();
    let integration_runtime = sync_runtime.clone();
    let is_integration_enabled = integration_callback(integrations.clone(), move |bundle_id| {
        if !has_parent {
            return true;
        }
        match integration_runtime.block_on(
            integration_client
                .lock()
                .expect("IPC client lock poisoned")
                .resolve_integration(bundle_id),
        ) {
            Ok(enabled) => enabled,
            Err(error) => {
                eprintln!("failed to register integration: {error}");
                false
            }
        }
    });
    let mut broker = platform_broker(is_integration_enabled);

    let observer_log = suggestion_log.clone();
    let active_log = suggestion_log.clone();
    let observer_tracker = tracker.clone();
    let observer_hidden = hidden_llm_lints.clone();
    let mut field_trace = suggestion_log::FieldTrace::default();
    broker.set_diagnostic_log(suggestion_log.clone());
    broker.set_text_observer(TextObserver {
        is_active: Box::new(move || active_log.is_enabled()),
        observe: Box::new(move |observed: &ObservedText| {
            field_trace.observe(&observer_log, observed, Instant::now());
            let hidden = observer_hidden.borrow();
            let events = observer_tracker.borrow_mut().observe(
                Observation {
                    field: observed.field,
                    app: observed.app,
                    text: observed.text,
                    lints: observed.lints,
                    hidden: hidden.of(observed.text),
                },
                Instant::now(),
            );
            observer_log.write(events);
        }),
    });

    let lint_ignored_lints = ignored_lints.clone();
    let lint_linter = linter.clone();
    let lint_dictionary = dictionary.clone();
    let lint_debounce_ms = debounce_ms.clone();
    let lint_debounce_state = Rc::new(RefCell::new(DebounceState::default()));
    let lint_snapshot = config_snapshot.clone();
    let lint_llm_settings = llm_settings.clone();
    let lint_llm_worker = llm_worker.clone();
    let lint_log = suggestion_log.clone();
    let lint_hidden = hidden_llm_lints.clone();
    let mut typing_hold = TypingHold::default();
    // PROTOTYPE: the mode of the last lint. Only `lint_text` changes it.
    let current_mode = Rc::new(Cell::new(None::<LintMode>));
    let lint_mode_cell = current_mode.clone();

    let ignore_client = client.clone();
    let ignore_runtime = sync_runtime.clone();
    let ignore_ignored_lints = ignored_lints.clone();
    let ignore_llm_worker = llm_worker.clone();
    let ignore_debounce_state = lint_debounce_state.clone();

    let dictionary_client = client.clone();
    let dictionary_runtime = sync_runtime.clone();
    let dictionary_config = config_snapshot.clone();
    let dictionary_linter = linter.clone();
    let dictionary_merged = dictionary.clone();
    let dictionary_debounce_state = lint_debounce_state.clone();
    let dictionary_llm_settings = llm_settings.clone();

    let disable_client = client.clone();
    let disable_runtime = sync_runtime.clone();
    let disable_linter = linter.clone();
    let disable_llm_settings = llm_settings.clone();
    let disable_debounce_state = lint_debounce_state.clone();

    let settings_client = client.clone();
    let settings_runtime = sync_runtime.clone();

    let refresh_client = client.clone();
    let refresh_runtime = sync_runtime.clone();
    let refresh_ignored_lints = ignored_lints.clone();
    let refresh_snapshot = config_snapshot.clone();
    let refresh_dictionary = dictionary.clone();
    let refresh_debounce_state = lint_debounce_state.clone();
    let refresh_integrations = integrations.clone();
    let refresh_debounce_ms = debounce_ms.clone();
    let refresh_llm_settings = llm_settings.clone();
    let refresh_linter = linter.clone();
    let refresh_llm_worker = llm_worker.clone();
    let refresh_log = suggestion_log.clone();
    let refresh_tracker = tracker.clone();
    let refresh_hidden = hidden_llm_lints.clone();

    let action_log = suggestion_log.clone();
    let action_tracker = tracker.clone();

    let fix_llm_settings = llm_settings.clone();
    let fix_llm_worker = llm_worker.clone();
    let fix_snapshot = config_snapshot.clone();
    let fix_dictionary = dictionary.clone();
    let fix_ignored_lints = ignored_lints.clone();

    let lint_text = move |text: &str| {
        let make_document = || {
            let dictionary = lint_dictionary.borrow();
            Document::new_markdown_default(text, &*dictionary)
        };

        // PROTOTYPE: the LLM-only mode (see `llm_only`). A mode change is logged once.
        let mode = {
            let settings = lint_llm_settings.borrow();
            let reachable = lint_llm_worker.borrow().is_reachable();
            let mode = lint_mode(&settings, reachable);
            if let Some(message) =
                mode_change_message(lint_mode_cell.get(), mode, &settings, reachable)
            {
                eprintln!("{message}");
            }
            mode
        };
        lint_mode_cell.set(Some(mode));
        lint_log.set_mode(mode);

        let (mut organized_lints, hidden) = lints_for_mode(
            mode,
            || {
                harper_lints(
                    text,
                    *lint_debounce_ms.borrow(),
                    &mut lint_debounce_state.borrow_mut(),
                    &mut lint_linter.borrow_mut(),
                    &lint_ignored_lints.borrow(),
                    make_document,
                )
            },
            // PROTOTYPE: the LLM lints are added after the debounce step, so they never wait
            // for Harper's debounce delay and are never stored in the debounce cache.
            || {
                lint_llm_worker.borrow_mut().lints(
                    &lint_llm_settings.borrow(),
                    lint_snapshot.borrow().dialect,
                    text,
                    &lint_ignored_lints.borrow(),
                    make_document,
                )
            },
            text,
            &lint_snapshot.borrow().mutable_dictionary,
        );

        // After the merge, so that an LLM lint on the word being typed is held too.
        let now = Instant::now();
        typing_hold.hold(text, &mut organized_lints, now);

        // PROTOTYPE: the suggestion log also gets the hidden LLM lints, held in the same way.
        if lint_log.is_enabled() {
            let mut hidden = BTreeMap::from([(String::new(), hidden)]);
            typing_hold.hold(text, &mut hidden, now);
            lint_hidden
                .borrow_mut()
                .set(text, hidden.into_values().flatten().collect());
        }

        organized_lints
    };

    let ignore_lint = move |lint: &Lint, document: &Document| {
        ignore_lint_locally(
            lint,
            document,
            &mut ignore_ignored_lints.borrow_mut(),
            &mut ignore_debounce_state.borrow_mut(),
        );
        ignore_llm_worker.borrow_mut().invalidate();

        let snapshot = ignore_ignored_lints.borrow().clone();
        if let Err(error) = ignore_runtime.block_on(
            ignore_client
                .lock()
                .expect("IPC client lock poisoned")
                .ignore_lint(&snapshot),
        ) {
            eprintln!("failed to sync ignored lints: {error}");
        }
    };

    let add_to_dictionary = move |word: &str| {
        add_word_to_dictionary(
            word,
            &mut dictionary_config.borrow_mut(),
            &mut dictionary_linter.borrow_mut(),
            &mut dictionary_merged.borrow_mut(),
            &mut dictionary_debounce_state.borrow_mut(),
            &mut dictionary_llm_settings.borrow_mut(),
        );

        if let Err(error) = dictionary_runtime.block_on(
            dictionary_client
                .lock()
                .expect("IPC client lock poisoned")
                .add_to_dictionary(word),
        ) {
            eprintln!("failed to sync dictionary update: {error}");
        }
    };

    let disable_rule = move |rule_name: &str| {
        // PROTOTYPE: "Turn off AI check" in the popup of an LLM lint.
        if rule_name == harper_llm::LLM_ORIGIN_TAG {
            disable_llm_settings.borrow_mut().check.enabled = false;
            if let Err(error) = disable_runtime.block_on(
                disable_client
                    .lock()
                    .expect("IPC client lock poisoned")
                    .set_llm_enabled(false),
            ) {
                eprintln!("failed to turn off the LLM check: {error}");
            }
            return;
        }

        match disable_runtime.block_on(
            disable_client
                .lock()
                .expect("IPC client lock poisoned")
                .disable_rule(rule_name),
        ) {
            Ok(config) => apply_lint_config(
                config,
                &mut disable_linter.borrow_mut(),
                &mut disable_debounce_state.borrow_mut(),
            ),
            Err(error) => eprintln!("failed to disable rule {rule_name}: {error}"),
        }
    };

    let open_settings = move || {
        if !has_parent {
            eprintln!("cannot open settings without a parent app");
            return;
        }

        if let Err(error) = settings_runtime.block_on(
            settings_client
                .lock()
                .expect("IPC client lock poisoned")
                .open_settings(),
        ) {
            eprintln!("failed to request settings window: {error}");
        }
    };

    // When the parent app stopped answering, if it did.
    let mut parent_silent_since: Option<Instant> = None;
    let refresh_config = move || {
        if !has_parent {
            return;
        }

        match fetch_highlighter_config(
            &mut refresh_client.lock().expect("IPC client lock poisoned"),
            &refresh_runtime,
        ) {
            Ok(config) => {
                parent_silent_since = None;
                // The ignored lints may have changed in the settings window.
                refresh_llm_worker.borrow_mut().invalidate();
                if apply_highlighter_config(
                    config,
                    &refresh_ignored_lints,
                    &refresh_snapshot,
                    &refresh_dictionary,
                    &refresh_integrations,
                    &refresh_debounce_ms,
                    &refresh_llm_settings,
                    &refresh_linter,
                ) {
                    refresh_debounce_state.borrow_mut().invalidate();
                }
                set_suggestion_log_enabled(
                    &refresh_log,
                    &refresh_tracker,
                    &refresh_hidden,
                    refresh_llm_settings.borrow().suggestion_log,
                );
            }
            Err(error) => {
                let now = Instant::now();
                let silent_since = *parent_silent_since.get_or_insert(now);
                // Only the first timeout of a silence waits for the full response timeout and
                // is reported; later refreshes fail at once while the late responses are missing.
                if silent_since == now {
                    eprintln!("failed to refresh highlighter config: {error}");
                }
                if parent_is_gone(&error, now.duration_since(silent_since)) {
                    eprintln!("the parent app is gone; exiting highlighter");
                    std::process::exit(1);
                }
            }
        }
    };

    // PROTOTYPE: "Fix all" in the popup. Each poll uses the latest LLM results for the text.
    let start_fix_all = move |text: &str, visible: Vec<VisibleLint>| -> PendingFixAll {
        let mut check = fix_llm_worker.borrow().start_fix_all();
        let text = text.to_owned();
        let settings = fix_llm_settings.clone();
        let worker = fix_llm_worker.clone();
        let snapshot = fix_snapshot.clone();
        let dictionary = fix_dictionary.clone();
        let ignored_lints = fix_ignored_lints.clone();

        Box::new(move || {
            let settings = settings.borrow();
            let dialect = snapshot.borrow().dialect;
            let llm = worker.borrow().fix_all_state(
                &mut check,
                &settings,
                dialect,
                &ignored_lints.borrow(),
                || Document::new_markdown_default(&text, &*dictionary.borrow()),
            )?;
            let llm =
                without_user_dictionary_words(llm, &text, &snapshot.borrow().mutable_dictionary);

            match choose_fixes(&text, &visible, &llm) {
                Choice::Wait(missing) => {
                    worker.borrow().check_now(&settings, dialect, missing);
                    None
                }
                Choice::Ready(fixes) => Some(line_edits(&text, &fixes)),
            }
        })
    };

    // PROTOTYPE: the popup of the LLM-only mode. Each poll uses the latest LLM results for the
    // text and does not wait for the sentences that the LLM has not checked yet.
    let preview_llm_settings = llm_settings.clone();
    let preview_llm_worker = llm_worker.clone();
    let preview_snapshot = config_snapshot.clone();
    let preview_dictionary = dictionary.clone();
    let preview_ignored_lints = ignored_lints.clone();
    let start_llm_only_preview = move |text: &str,
                                       visible: Vec<VisibleLint>|
          -> PendingLlmOnlyPreview {
        let mut check = preview_llm_worker.borrow().start_fix_all();
        let text = text.to_owned();
        let settings = preview_llm_settings.clone();
        let worker = preview_llm_worker.clone();
        let snapshot = preview_snapshot.clone();
        let dictionary = preview_dictionary.clone();
        let ignored_lints = preview_ignored_lints.clone();
        // The LLM lints of the last available state. They stay fixed when the LLM stops
        // being available.
        let mut last_llm_lints: Vec<VisibleLint> = Vec::new();
        let mut sent = false;

        Box::new(move || {
            let settings = settings.borrow();
            let dialect = snapshot.borrow().dialect;
            let llm = worker.borrow().fix_all_state(
                &mut check,
                &settings,
                dialect,
                &ignored_lints.borrow(),
                || Document::new_markdown_default(&text, &*dictionary.borrow()),
            )?;
            let llm = filter_llm_lints(llm, |lints| {
                drop_dictionary_word_changes(lints, &text, &snapshot.borrow().mutable_dictionary)
            });

            let fixes = match &llm {
                LlmState::Available { lints, .. } => {
                    last_llm_lints = lints
                        .iter()
                        .map(|lint| VisibleLint {
                            rule_name: harper_llm::LLM_ORIGIN_TAG.to_owned(),
                            lint: lint.clone(),
                        })
                        .collect();
                    llm_only_fixes(&text, &visible, &llm)
                }
                LlmState::Unavailable => {
                    let known: Vec<VisibleLint> =
                        visible.iter().chain(&last_llm_lints).cloned().collect();
                    llm_only_fixes(&text, &known, &llm)
                }
            };
            // The user waits for the other sentences now: check them at once.
            if !sent && !fixes.missing.is_empty() {
                worker
                    .borrow()
                    .check_now(&settings, dialect, fixes.missing.clone());
                sent = true;
            }

            Some(LlmOnlyEdits {
                edits: line_edits(&text, &fixes.fixes),
                checking: fixes.missing.len(),
            })
        })
    };
    let llm_only_hooks = LlmOnlyHooks {
        is_active: Box::new(move || current_mode.get() == Some(LintMode::LlmOnly)),
        start_preview: Box::new(start_llm_only_preview),
    };

    // PROTOTYPE: the popup actions for the suggestion log.
    let report_action = move |action: &UserAction| {
        if action_log.is_enabled() {
            if let UserAction::Diagnostic { stage, data } = action {
                action_log.trace(stage, || data.clone());
                return;
            }
            let events = action_tracker.borrow_mut().action(action, Instant::now());
            action_log.write(events);
        }
    };

    if let Err(error) = Highlighter::new(
        broker,
        lint_text,
        ignore_lint,
        add_to_dictionary,
        disable_rule,
        refresh_config,
        open_settings,
        start_fix_all,
        report_action,
        llm_only_hooks,
    )
    .and_then(Highlighter::run_window_for_each_monitor)
    {
        eprintln!("failed to run highlighter: {error}");
    }
}

/// PROTOTYPE: the LLM lints that a Harper lint hid in the last linted text (see
/// [`merge_llm_lints`]), for the suggestion log.
#[derive(Default)]
struct HiddenLlmLints {
    text: String,
    lints: Vec<Lint>,
}

impl HiddenLlmLints {
    fn set(&mut self, text: &str, lints: Vec<Lint>) {
        if self.text != text {
            self.text = text.to_owned();
        }
        self.lints = lints;
    }

    /// The hidden lints of `text`, or none when the last linted text is another one.
    fn of(&self, text: &str) -> &[Lint] {
        if self.text == text { &self.lints } else { &[] }
    }
}

/// PROTOTYPE: turns the suggestion log on or off. Off forgets all tracked text, so that no
/// text of the user stays in memory for the log.
fn set_suggestion_log_enabled(
    log: &SuggestionLog,
    tracker: &RefCell<Tracker>,
    hidden_llm_lints: &RefCell<HiddenLlmLints>,
    enabled: bool,
) {
    log.set_enabled(enabled);
    if !enabled {
        tracker.borrow_mut().clear();
        *hidden_llm_lints.borrow_mut() = HiddenLlmLints::default();
    }
}

/// Returns Harper's lints of `text` without the ignored lints. While the debounce delay runs,
/// returns the cached lints instead (see [`DebounceState`]).
fn harper_lints(
    text: &str,
    debounce_ms: u64,
    debounce_state: &mut DebounceState,
    linter: &mut LintGroup,
    ignored_lints: &IgnoredLints,
    make_document: impl FnOnce() -> Document,
) -> BTreeMap<String, Vec<Lint>> {
    match debounce_state.status(text, debounce_ms) {
        DebounceStatus::Cached(lints) => lints,
        DebounceStatus::Ready => {
            let doc = make_document();
            let mut organized_lints = linter.organized_lints(&doc);

            for lints in organized_lints.values_mut() {
                ignored_lints.remove_ignored(lints, &doc);
            }

            debounce_state.store_lints(text, debounce_ms, &organized_lints);
            organized_lints
        }
    }
}

/// Adds `word` to the user dictionary and builds the linter and the dictionary again with it.
/// The debounce cache is invalidated, so the unchanged text is linted again at once and the
/// underline of the word goes away without an edit. The LLM check gets the word too, so it
/// checks the sentences with the word again and keeps the word unchanged.
fn add_word_to_dictionary(
    word: &str,
    config: &mut Config,
    linter: &mut LintGroup,
    dictionary: &mut Arc<MergedDictionary>,
    debounce_state: &mut DebounceState,
    llm_settings: &mut LlmSettings,
) {
    config
        .mutable_dictionary
        .append_word_str(word, DictWordMetadata::default());
    config.lint_config = linter.config.clone();
    *linter = config.create_linter();
    *dictionary = config.create_dictionary();
    llm_settings.check.user_words = config.llm_user_words();
    debounce_state.invalidate();
}

/// Ignores `lint` in the highlighter. The debounce cache is invalidated, so the underline goes
/// away without an edit.
fn ignore_lint_locally(
    lint: &Lint,
    document: &Document,
    ignored_lints: &mut IgnoredLints,
    debounce_state: &mut DebounceState,
) {
    ignored_lints.ignore_lint(lint, document);
    debounce_state.invalidate();
}

/// Applies the lint config that the parent app returned after a rule was turned off. The
/// debounce cache is invalidated, so the lints of the rule go away without an edit.
fn apply_lint_config(
    config: FlatConfig,
    linter: &mut LintGroup,
    debounce_state: &mut DebounceState,
) {
    linter.config.merge_from(config);
    debounce_state.invalidate();
}

/// Adds the LLM lints to Harper's lints, without the LLM lints on user dictionary words.
/// Returns the LLM lints that a Harper lint hides (see [`merge_llm_lints`]).
fn add_llm_lints(
    organized_lints: &mut BTreeMap<String, Vec<Lint>>,
    llm_lints: Vec<Lint>,
    text: &str,
    user_dictionary: &MutableDictionary,
) -> Vec<Lint> {
    let llm_lints = drop_user_dictionary_words(llm_lints, text, user_dictionary);
    merge_llm_lints(organized_lints, llm_lints)
}

/// PROTOTYPE: the lints of `text` in `mode`, and the LLM lints that a Harper lint hides. In the
/// LLM-only mode, `rule_lints` (Harper's rules) does not run, so only the LLM lints of
/// `llm_lints` are shown, without the fixes that change a user dictionary word (see
/// [`drop_dictionary_word_changes`]).
fn lints_for_mode(
    mode: LintMode,
    rule_lints: impl FnOnce() -> BTreeMap<String, Vec<Lint>>,
    llm_lints: impl FnOnce() -> Vec<Lint>,
    text: &str,
    user_dictionary: &MutableDictionary,
) -> (BTreeMap<String, Vec<Lint>>, Vec<Lint>) {
    match mode {
        LintMode::Rules => {
            let mut organized_lints = rule_lints();
            let hidden = add_llm_lints(&mut organized_lints, llm_lints(), text, user_dictionary);
            (organized_lints, hidden)
        }
        LintMode::LlmOnly => {
            let mut organized_lints = BTreeMap::new();
            let llm_lints = drop_dictionary_word_changes(llm_lints(), text, user_dictionary);
            let hidden = merge_llm_lints(&mut organized_lints, llm_lints);
            (organized_lints, hidden)
        }
    }
}

/// PROTOTYPE: the LLM state with its lints passed through `filter`.
fn filter_llm_lints(llm: LlmState, filter: impl FnOnce(Vec<Lint>) -> Vec<Lint>) -> LlmState {
    match llm {
        LlmState::Unavailable => LlmState::Unavailable,
        LlmState::Available { sentences, lints } => LlmState::Available {
            sentences,
            lints: filter(lints),
        },
    }
}

/// PROTOTYPE: removes the LLM lints on user dictionary words for "Fix all", like
/// [`add_llm_lints`] does for the display.
fn without_user_dictionary_words(
    llm: LlmState,
    text: &str,
    user_dictionary: &MutableDictionary,
) -> LlmState {
    filter_llm_lints(llm, |lints| {
        drop_user_dictionary_words(lints, text, user_dictionary)
    })
}

/// Highlighter-local app policy snapshot, replaced on each config poll.
/// Also caches discovery decisions (including denials) until the next poll to avoid per-frame IPC.
struct IntegrationState {
    integrations: Vec<Integration>,
    auto_enable_new_apps: bool,
}

/// Builds the broker's policy callback. Known apps are checked locally; only unknown apps with
/// automatic enablement on reach `resolve`, which persists registration in the parent process.
/// Harper itself is excluded from discovery, but explicitly configured entries are respected.
/// Standalone callers can approve registration locally without IPC.
fn integration_callback(
    state: Arc<StdMutex<IntegrationState>>,
    mut resolve: impl FnMut(&str) -> bool + Send + Sync + 'static,
) -> impl FnMut(&str) -> bool + Send + Sync + 'static {
    move |bundle_id| {
        let bundle_id = bundle_id.trim();
        if bundle_id.is_empty() {
            return false;
        }
        let mut state = state.lock().expect("integration state lock poisoned");
        if let Some(integration) = state
            .integrations
            .iter()
            .find(|item| item.bundle_id == bundle_id)
        {
            return integration.enabled;
        }
        if !state.auto_enable_new_apps || PlatformBroker::is_harper_desktop(bundle_id) {
            return false;
        }
        let enabled = resolve(bundle_id);
        state.integrations.push(Integration {
            bundle_id: bundle_id.to_owned(),
            enabled,
        });
        enabled
    }
}

/// How long the parent app can leave the config refreshes unanswered before the highlighter takes
/// it as hung and exits. The time does not include system sleep.
const MAX_PARENT_SILENCE: Duration = Duration::from_secs(60);

/// Whether the highlighter must exit after a failed config refresh.
///
/// A closed or broken protocol stream means that the parent app is gone. A timeout only means
/// that the parent is slow, for example while the Mac wakes from sleep or while the screen is
/// locked, so the highlighter keeps running until the parent has been silent for
/// [`MAX_PARENT_SILENCE`].
fn parent_is_gone(error: &ProtocolError, silent_for: Duration) -> bool {
    match error {
        ProtocolError::Timeout => silent_for >= MAX_PARENT_SILENCE,
        ProtocolError::Io(_)
        | ProtocolError::Json(_)
        | ProtocolError::UnexpectedEof
        | ProtocolError::UnexpectedResponse { .. } => true,
    }
}

fn fetch_highlighter_config(
    client: &mut Client<Stdin, Stdout>,
    runtime: &Runtime,
) -> Result<Config, ProtocolError> {
    runtime.block_on(async {
        let dialect = client.get_dialect().await?;
        let mutable_dictionary = client.get_dictionary().await?;
        let ignored_lints = client.get_ignored_lints().await?;
        let lint_config = client.get_lint_config().await?;
        let integrations = client.get_integrations().await?;
        let auto_enable_new_apps = client.get_auto_enable_new_apps().await?;
        let debounce_ms = client.get_debounce_ms().await?;
        let llm = client.get_llm_settings().await?;

        Ok(Config {
            weirpacks: client.get_weirpacks().await?,
            dialect,
            mutable_dictionary,
            ignored_lints,
            lint_config,
            integrations,
            auto_enable_new_apps,
            onboarding_state: OnboardingState::Welcome,
            debounce_ms,
            auto_update: true,
            last_update_check: None,
            highlighter_service_enabled: true,
            llm,
        })
    })
}

/// Refresh lint resources only when their inputs change; signal when cached lints must be cleared.
// PROTOTYPE: `llm_settings` is the eighth argument. Group the settings in one struct before merging.
#[allow(clippy::too_many_arguments)]
fn apply_highlighter_config(
    config: Config,
    ignored_lints: &Rc<RefCell<IgnoredLints>>,
    snapshot: &Rc<RefCell<Config>>,
    dictionary: &Rc<RefCell<Arc<MergedDictionary>>>,
    integrations: &Arc<StdMutex<IntegrationState>>,
    debounce_ms: &Rc<RefCell<u64>>,
    llm_settings: &Rc<RefCell<LlmSettings>>,
    linter: &Rc<RefCell<LintGroup>>,
) -> bool {
    let changed = {
        let previous = snapshot.borrow();
        config.mutable_dictionary != previous.mutable_dictionary
            || config.dialect != previous.dialect
            || config.lint_config != previous.lint_config
            || config.weirpacks != previous.weirpacks
    };
    if changed {
        *linter.borrow_mut() = config.create_linter();
        *dictionary.borrow_mut() = config.create_dictionary();
    }
    *ignored_lints.borrow_mut() = config.ignored_lints.clone();
    match integrations.lock() {
        Ok(mut integrations) => {
            *integrations = IntegrationState {
                integrations: config.integrations.clone(),
                auto_enable_new_apps: config.auto_enable_new_apps,
            }
        }
        Err(error) => eprintln!("failed to update integrations: {error}"),
    }
    *debounce_ms.borrow_mut() = config.debounce_ms;
    *llm_settings.borrow_mut() = config.llm_settings();
    *snapshot.borrow_mut() = config;
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Returns a listener that accepts connections but never answers, and LLM settings
    /// that point to it.
    fn silent_server(enabled: bool) -> (TcpListener, LlmSettings) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();

        let mut settings = LlmSettings::default();
        settings.check.enabled = enabled;
        settings.check.endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        settings.check.timeout_ms = 500;

        (listener, settings)
    }

    const DEBOUNCE_MS: u64 = 20;

    /// The parts of the highlighter state that `harper_lints` and the popup actions use.
    struct LintState {
        config: Config,
        linter: LintGroup,
        dictionary: Arc<MergedDictionary>,
        ignored_lints: IgnoredLints,
        debounce_state: DebounceState,
    }

    impl LintState {
        fn new() -> Self {
            let config = Config {
                dialect: harper_core::Dialect::American,
                ..Config::new()
            };
            Self {
                linter: config.create_linter(),
                dictionary: config.create_dictionary(),
                ignored_lints: IgnoredLints::new(),
                debounce_state: DebounceState::default(),
                config,
            }
        }

        fn document(&self, text: &str) -> Document {
            Document::new_markdown_default(text, &*self.dictionary)
        }

        /// One poll of the highlighter.
        fn poll(&mut self, text: &str) -> BTreeMap<String, Vec<Lint>> {
            let document = self.document(text);
            harper_lints(
                text,
                DEBOUNCE_MS,
                &mut self.debounce_state,
                &mut self.linter,
                &self.ignored_lints,
                || document,
            )
        }

        /// Polls `text` until the debounce delay ends and the text is linted.
        fn poll_until_linted(&mut self, text: &str) -> BTreeMap<String, Vec<Lint>> {
            let _ = self.poll(text);
            std::thread::sleep(Duration::from_millis(DEBOUNCE_MS + 10));
            self.poll(text)
        }
    }

    /// Returns the text of each lint, sorted.
    fn linted_words(text: &str, lints: &BTreeMap<String, Vec<Lint>>) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let mut words: Vec<String> = lints
            .values()
            .flatten()
            .map(|lint| lint.span.get_content_string(&chars))
            .collect();
        words.sort();
        words
    }

    /// Returns the name of the rule and the lint of the first lint on `word`.
    fn lint_on(text: &str, lints: &BTreeMap<String, Vec<Lint>>, word: &str) -> (String, Lint) {
        let chars: Vec<char> = text.chars().collect();
        lints
            .iter()
            .flat_map(|(rule_name, lints)| lints.iter().map(move |lint| (rule_name, lint)))
            .find(|(_, lint)| lint.span.get_content_string(&chars) == word)
            .map(|(rule_name, lint)| (rule_name.clone(), lint.clone()))
            .unwrap()
    }

    /// Two errors of two rules: a spelling error and a wrong article.
    const TEXT: &str = "I met Zorblax and Zorblax at a apple stand.";

    /// The lints of [`TEXT`] that are not on "Zorblax".
    fn other_words() -> Vec<String> {
        let mut state = LintState::new();
        let lints = state.poll_until_linted(TEXT);
        let mut words = linted_words(TEXT, &lints);
        words.retain(|word| word != "Zorblax");
        assert!(!words.is_empty());
        words
    }

    #[test]
    fn added_dictionary_word_is_linted_again_without_an_edit() {
        let mut state = LintState::new();

        let lints = state.poll_until_linted(TEXT);
        let words = linted_words(TEXT, &lints);
        assert_eq!(words.iter().filter(|word| *word == "Zorblax").count(), 2);
        // The unchanged text keeps the cached lints.
        assert_eq!(linted_words(TEXT, &state.poll(TEXT)), words);

        let mut llm_settings = LlmSettings::default();
        add_word_to_dictionary(
            "Zorblax",
            &mut state.config,
            &mut state.linter,
            &mut state.dictionary,
            &mut state.debounce_state,
            &mut llm_settings,
        );

        assert_eq!(linted_words(TEXT, &state.poll(TEXT)), other_words());
        assert!(llm_settings.check.user_words.contains("zorblax"));
    }

    #[test]
    fn ignored_lint_goes_away_without_an_edit() {
        let text = "I met Zorblax at a apple stand.";
        let mut state = LintState::new();

        let lints = state.poll_until_linted(text);
        let (_, lint) = lint_on(text, &lints, "Zorblax");
        let others: Vec<_> = linted_words(text, &lints)
            .into_iter()
            .filter(|word| word != "Zorblax")
            .collect();
        assert!(!others.is_empty());

        let document = state.document(text);
        ignore_lint_locally(
            &lint,
            &document,
            &mut state.ignored_lints,
            &mut state.debounce_state,
        );

        assert_eq!(linted_words(text, &state.poll(text)), others);
    }

    #[test]
    fn disabled_rule_goes_away_without_an_edit() {
        let mut state = LintState::new();

        let lints = state.poll_until_linted(TEXT);
        let (rule_name, _) = lint_on(TEXT, &lints, "Zorblax");

        let mut config = FlatConfig::default();
        config.set_rule_enabled(&rule_name, false);
        apply_lint_config(config, &mut state.linter, &mut state.debounce_state);

        assert_eq!(linted_words(TEXT, &state.poll(TEXT)), other_words());
    }

    #[test]
    fn llm_lints_on_user_dictionary_words_are_not_added() {
        let text = "I met Zorblax at the stand.";
        let llm_lint = |start, end| Lint {
            span: harper_core::Span::new(start, end),
            ..Lint::default()
        };
        let mut user_dictionary = MutableDictionary::new();
        user_dictionary.append_word_str("Zorblax", DictWordMetadata::default());

        let mut organized_lints = BTreeMap::new();
        add_llm_lints(
            &mut organized_lints,
            vec![llm_lint(6, 13), llm_lint(17, 20)],
            text,
            &user_dictionary,
        );

        assert_eq!(linted_words(text, &organized_lints), ["the"]);
    }

    /// LLM lints on "Zorblax", "at" and "stand" of `MODE_TEXT`.
    const MODE_TEXT: &str = "I met Zorblax at a apple stand.";

    fn mode_llm_lints() -> Vec<Lint> {
        [(6, 13), (14, 16), (25, 30)]
            .into_iter()
            .map(|(start, end)| Lint {
                span: harper_core::Span::new(start, end),
                ..Lint::default()
            })
            .collect()
    }

    #[test]
    fn llm_only_mode_shows_only_llm_lints_and_runs_no_rules() {
        let (lints, hidden) = lints_for_mode(
            LintMode::LlmOnly,
            || panic!("Harper's rules must not run"),
            mode_llm_lints,
            MODE_TEXT,
            &MutableDictionary::new(),
        );

        assert_eq!(
            lints.keys().collect::<Vec<_>>(),
            [harper_llm::LLM_ORIGIN_TAG]
        );
        assert_eq!(linted_words(MODE_TEXT, &lints), ["Zorblax", "at", "stand"]);
        assert!(hidden.is_empty());
    }

    #[test]
    fn llm_only_mode_drops_lints_on_user_dictionary_words() {
        let mut user_dictionary = MutableDictionary::new();
        user_dictionary.append_word_str("Zorblax", DictWordMetadata::default());

        let (lints, _) = lints_for_mode(
            LintMode::LlmOnly,
            || panic!("Harper's rules must not run"),
            mode_llm_lints,
            MODE_TEXT,
            &user_dictionary,
        );

        assert_eq!(linted_words(MODE_TEXT, &lints), ["at", "stand"]);
    }

    #[test]
    fn llm_only_mode_keeps_insertions_next_to_user_dictionary_words() {
        let text = "We need book now.";
        let mut user_dictionary = MutableDictionary::new();
        user_dictionary.append_word_str("book", DictWordMetadata::default());
        let insertion = Lint {
            span: harper_core::Span::new(8, 12),
            suggestions: vec![harper_core::linting::Suggestion::ReplaceWith(
                "a book".chars().collect(),
            )],
            ..Lint::default()
        };

        let (lints, _) = lints_for_mode(
            LintMode::LlmOnly,
            || panic!("Harper's rules must not run"),
            || vec![insertion],
            text,
            &user_dictionary,
        );

        assert_eq!(linted_words(text, &lints), ["book"]);
    }

    #[test]
    fn rules_mode_merges_the_llm_lints_into_harper_lints_as_before() {
        let mut state = LintState::new();
        let rule_lints = state.poll_until_linted(MODE_TEXT);
        let mut expected = rule_lints.clone();
        let expected_hidden = add_llm_lints(
            &mut expected,
            mode_llm_lints(),
            MODE_TEXT,
            &MutableDictionary::new(),
        );

        let (lints, hidden) = lints_for_mode(
            LintMode::Rules,
            || rule_lints,
            mode_llm_lints,
            MODE_TEXT,
            &MutableDictionary::new(),
        );

        assert_eq!(lints, expected);
        assert_eq!(hidden, expected_hidden);
        assert!(
            !hidden.is_empty(),
            "Harper's lint on Zorblax hides the LLM lint"
        );
    }

    #[test]
    fn fix_all_drops_llm_lints_on_user_dictionary_words() {
        let text = "I met Zorblax at the stor.";
        let llm_lint = |start, end| Lint {
            span: harper_core::Span::new(start, end),
            ..Lint::default()
        };
        let mut dictionary = MutableDictionary::new();
        dictionary.append_word_str("Zorblax", DictWordMetadata::default());
        let llm = LlmState::Available {
            sentences: Vec::new(),
            lints: vec![llm_lint(6, 13), llm_lint(21, 25)],
        };

        let LlmState::Available { lints, .. } =
            without_user_dictionary_words(llm, text, &dictionary)
        else {
            panic!("the state must stay available");
        };

        assert_eq!(lints, vec![llm_lint(21, 25)]);
        assert_eq!(
            without_user_dictionary_words(LlmState::Unavailable, text, &dictionary),
            LlmState::Unavailable
        );
    }

    #[tokio::test]
    async fn llm_warm_up_sends_one_request_when_the_check_is_on() {
        let (listener, settings) = silent_server(true);

        // The server does not answer, so the request times out. A timeout is not retried,
        // and the failure is only logged.
        warm_up_llm(&settings, &Handle::current())
            .unwrap()
            .await
            .unwrap();

        assert!(listener.accept().is_ok());
        assert!(listener.accept().is_err());
    }

    #[tokio::test]
    async fn llm_warm_up_sends_nothing_when_the_check_is_off() {
        let (listener, settings) = silent_server(false);

        assert!(warm_up_llm(&settings, &Handle::current()).is_none());

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(listener.accept().is_err());
    }

    #[test]
    fn slow_parent_is_not_gone_after_one_timeout() {
        assert!(!parent_is_gone(&ProtocolError::Timeout, Duration::ZERO));
        assert!(!parent_is_gone(
            &ProtocolError::Timeout,
            MAX_PARENT_SILENCE - Duration::from_secs(1)
        ));
    }

    #[test]
    fn parent_is_gone_after_a_long_silence() {
        assert!(parent_is_gone(&ProtocolError::Timeout, MAX_PARENT_SILENCE));
    }

    #[test]
    fn closed_or_broken_stream_means_the_parent_is_gone() {
        assert!(parent_is_gone(
            &ProtocolError::UnexpectedEof,
            Duration::ZERO
        ));
        assert!(parent_is_gone(
            &ProtocolError::Io(std::io::ErrorKind::BrokenPipe.into()),
            Duration::ZERO
        ));
        assert!(parent_is_gone(
            &ProtocolError::UnexpectedResponse {
                expected: "GetDialect"
            },
            Duration::ZERO
        ));
    }
}
