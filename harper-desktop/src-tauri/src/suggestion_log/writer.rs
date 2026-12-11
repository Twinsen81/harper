//! Writes the log events to the log files on a background thread.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use chrono::{Local, NaiveDate, SecondsFormat};

use super::cleanup::{expired_files, file_name};
use super::event::{Event, Record};
use crate::llm_only::LintMode;

/// The number of records that can wait for the writer thread. When it is full, new records
/// are dropped, so that the highlighter never waits.
const QUEUE_CAPACITY: usize = 1024;

/// The handle of the suggestion log. Clones share the same writer thread and the same
/// enabled flag.
///
/// [`Self::write`] never blocks and never fails: the records go to a bounded queue, and a
/// background thread appends them to `<folder>/YYYY-MM-DD.jsonl` (the local date of each
/// record). The thread opens the file for each batch, so a deleted folder is created again.
/// The first write error and the first dropped record are written to stderr once.
#[derive(Clone)]
pub struct SuggestionLog {
    shared: Arc<Shared>,
}

struct Shared {
    enabled: AtomicBool,
    /// PROTOTYPE: the highlighter is in the LLM-only mode (see [`crate::llm_only`]).
    llm_only: AtomicBool,
    /// `None` when the log has no folder.
    sender: Option<SyncSender<Message>>,
    drop_reported: AtomicBool,
    dropped_records: AtomicU64,
    next_seq: AtomicU64,
    run: String,
    #[cfg(target_os = "macos")]
    activity: std::sync::Mutex<super::resources::RequestActivity>,
    #[cfg(target_os = "macos")]
    resource_epoch: AtomicU64,
}

enum Message {
    Record {
        date: NaiveDate,
        record: Box<Record>,
    },
    /// Sent back when all earlier records are written.
    #[cfg(test)]
    Flush(SyncSender<()>),
}

impl SuggestionLog {
    /// Starts the writer thread for `folder`. The thread first deletes the expired log files
    /// (see [`expired_files`]). It does not create the folder before the first record.
    /// The log starts disabled.
    pub fn start(folder: PathBuf) -> Self {
        let (sender, receiver) = sync_channel(QUEUE_CAPACITY);

        let spawned = std::thread::Builder::new()
            .name("suggestion-log".to_owned())
            .spawn(move || {
                remove_expired_files(&folder, Local::now().date_naive());
                write_records(&folder, receiver);
            });
        if let Err(error) = spawned {
            eprintln!("Suggestion log: cannot start the writer thread: {error}");
        }

        let log = Self::new(Some(sender));
        #[cfg(all(target_os = "macos", not(test)))]
        log.start_resource_sampler();
        log
    }

    /// A log without a folder. It writes nothing.
    pub fn inactive() -> Self {
        Self::new(None)
    }

    fn new(sender: Option<SyncSender<Message>>) -> Self {
        Self {
            shared: Arc::new(Shared {
                enabled: AtomicBool::new(false),
                llm_only: AtomicBool::new(false),
                sender,
                drop_reported: AtomicBool::new(false),
                dropped_records: AtomicU64::new(0),
                next_seq: AtomicU64::new(0),
                run: format!("{}-{:016x}", std::process::id(), fastrand::u64(..)),
                #[cfg(target_os = "macos")]
                activity: Default::default(),
                #[cfg(target_os = "macos")]
                resource_epoch: AtomicU64::new(0),
            }),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        let previous = self.shared.enabled.swap(enabled, Ordering::Relaxed);
        #[cfg(target_os = "macos")]
        if previous != enabled {
            *self.shared.activity.lock().unwrap() = Default::default();
            self.shared.resource_epoch.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = previous;
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    /// Constructs payloads only while enabled. The writer thread serializes them to disk.
    pub fn trace(&self, stage: &str, data: impl FnOnce() -> serde_json::Value) -> Option<u64> {
        if !self.is_enabled() || self.shared.sender.is_none() {
            return None;
        }
        let seq = self.shared.next_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let data = data();
        #[cfg(target_os = "macos")]
        if matches!(
            stage,
            "request_queued" | "request_started" | "request_finished" | "request_failed"
        ) {
            self.shared.activity.lock().unwrap().observe(stage, &data);
        }
        self.write(vec![Event::Flow {
            run: self.shared.run.clone(),
            seq,
            dropped_records: self.shared.dropped_records.load(Ordering::Relaxed),
            stage: stage.to_owned(),
            data,
        }]);
        Some(seq)
    }

    #[cfg(all(target_os = "macos", not(test)))]
    fn start_resource_sampler(&self) {
        let weak = Arc::downgrade(&self.shared);
        let result = std::thread::Builder::new()
            .name("resource-sampler".to_owned())
            .spawn(move || {
                let mut sampler = super::resources::ResourceSampler::default();
                let mut epoch = None;
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    let Some(shared) = weak.upgrade() else {
                        break;
                    };
                    let log = Self { shared };
                    let current = log.shared.resource_epoch.load(Ordering::Relaxed);
                    if !log.is_enabled() || epoch != Some(current) {
                        sampler.reset();
                    }
                    epoch = Some(current);
                    if !log.is_enabled() {
                        continue;
                    }
                    let activity = log.shared.activity.lock().unwrap().clone();
                    match sampler.sample(activity) {
                        Ok(data) => {
                            log.trace("resource_sample", || data);
                        }
                        Err(error) => {
                            log.trace(
                                "resource_sample_failed",
                                || serde_json::json!({"error": error}),
                            );
                        }
                    }
                    // Only a Weak handle survives the sleep, so the sampler cannot keep the
                    // logger or the application alive after its other owners are gone.
                }
            });
        if let Err(error) = result {
            eprintln!("Resource sampler could not start: {error}");
        }
    }

    /// PROTOTYPE: sets the mode that the next records get in their `mode` field.
    pub fn set_mode(&self, mode: LintMode) {
        self.shared
            .llm_only
            .store(mode == LintMode::LlmOnly, Ordering::Relaxed);
    }

    /// The `mode` field of a new record: only the LLM-only mode is written.
    fn record_mode(&self) -> Option<LintMode> {
        self.shared
            .llm_only
            .load(Ordering::Relaxed)
            .then_some(LintMode::LlmOnly)
    }

    /// Adds the local time to each event and queues the records. Does nothing when the log is
    /// disabled.
    pub fn write(&self, events: Vec<Event>) {
        if events.is_empty() || !self.is_enabled() {
            return;
        }
        let Some(sender) = &self.shared.sender else {
            return;
        };

        let mode = self.record_mode();
        for event in events {
            let now = Local::now();
            let message = Message::Record {
                date: now.date_naive(),
                record: Box::new(Record {
                    time: now.to_rfc3339_opts(SecondsFormat::Millis, false),
                    mode,
                    event,
                }),
            };

            match sender.try_send(message) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    self.shared.dropped_records.fetch_add(1, Ordering::Relaxed);
                    if !self.shared.drop_reported.swap(true, Ordering::Relaxed) {
                        eprintln!("Suggestion log: the queue is full, events are dropped");
                    }
                }
                // The writer thread is gone. Its start error was reported.
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
    }

    /// Waits until the writer thread has written all queued records.
    #[cfg(test)]
    pub fn flush(&self) {
        let (done, wait) = sync_channel(1);
        if let Some(sender) = &self.shared.sender
            && sender.send(Message::Flush(done)).is_ok()
        {
            let _ = wait.recv();
        }
    }
}

/// Deletes the expired log files in `folder`. A missing folder is not an error.
fn remove_expired_files(folder: &Path, today: NaiveDate) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    let names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();

    for name in expired_files(names.iter().map(String::as_str), today) {
        if let Err(error) = fs::remove_file(folder.join(name)) {
            eprintln!("Suggestion log: cannot delete the old file {name}: {error}");
        }
    }
}

/// Writes the records of `receiver` until all senders are dropped. Each batch is the records
/// that wait at the same time.
fn write_records(folder: &Path, receiver: Receiver<Message>) {
    let mut error_reported = false;

    while let Ok(first) = receiver.recv() {
        let mut lines: BTreeMap<NaiveDate, String> = BTreeMap::new();
        #[cfg(test)]
        let mut flushes = Vec::new();

        for message in std::iter::once(first).chain(receiver.try_iter()) {
            match message {
                Message::Record { date, record } => match serde_json::to_string(&record) {
                    Ok(line) => {
                        let text = lines.entry(date).or_default();
                        text.push_str(&line);
                        text.push('\n');
                    }
                    Err(error) => eprintln!("Suggestion log: cannot serialize an event: {error}"),
                },
                #[cfg(test)]
                Message::Flush(done) => flushes.push(done),
            }
        }

        if let Err(error) = append_lines(folder, &lines)
            && !error_reported
        {
            error_reported = true;
            eprintln!(
                "Suggestion log: cannot write to {}: {error}",
                folder.display()
            );
        }

        #[cfg(test)]
        for done in flushes {
            let _ = done.send(());
        }
    }
}

/// Appends the lines of each date to the file of the date.
fn append_lines(folder: &Path, lines: &BTreeMap<NaiveDate, String>) -> std::io::Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    }

    for (date, text) in lines {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(folder.join(file_name(*date)))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(text.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suggestion_log::event::{FixAllOutcome, LlmResult};
    use std::time::{Duration, Instant};

    /// An empty folder in the temporary directory for one test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!(
                "harper-suggestion-log-tests-{}",
                std::process::id()
            ))
            .join(name);
        let _ = fs::remove_dir_all(&folder);
        folder
    }

    fn event(outcome: FixAllOutcome) -> Event {
        Event::FixAll {
            app: "app".to_owned(),
            outcome,
            edits: Vec::new(),
            error: None,
        }
    }

    fn today_file(folder: &Path) -> PathBuf {
        folder.join(file_name(Local::now().date_naive()))
    }

    #[test]
    fn writes_one_json_line_per_event_in_the_file_of_the_day() {
        let folder = temp_folder("lines").join("suggestion-log");
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);

        log.write(vec![
            event(FixAllOutcome::Busy),
            event(FixAllOutcome::Cancelled),
        ]);
        log.write(vec![Event::LlmCheck {
            sentence: "We go home.".to_owned(),
            result: LlmResult::Correct,
            duration_ms: 12,
            fixes: Vec::new(),
            rejected: None,
            error: None,
        }]);
        log.flush();

        let text = fs::read_to_string(today_file(&folder)).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["event"], "fix_all");
        assert_eq!(lines[0]["outcome"], "busy");
        assert_eq!(lines[1]["outcome"], "cancelled");
        assert_eq!(lines[2]["event"], "llm_check");
        let time = lines[0]["time"].as_str().unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(time).is_ok(), "{time}");
        assert!(time.starts_with(&Local::now().date_naive().to_string()));
    }

    #[test]
    fn records_have_the_llm_only_mode_only_in_that_mode() {
        let folder = temp_folder("mode").join("suggestion-log");
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);

        log.write(vec![event(FixAllOutcome::Busy)]);
        log.set_mode(LintMode::LlmOnly);
        log.write(vec![event(FixAllOutcome::Busy)]);
        log.set_mode(LintMode::Rules);
        log.write(vec![event(FixAllOutcome::Busy)]);
        log.flush();

        let modes: Vec<Option<String>> = fs::read_to_string(today_file(&folder))
            .unwrap()
            .lines()
            .map(|line| {
                let value: serde_json::Value = serde_json::from_str(line).unwrap();
                value
                    .get("mode")
                    .map(|mode| mode.as_str().unwrap().to_owned())
            })
            .collect();
        assert_eq!(modes, [None, Some("llm_only".to_owned()), None]);
    }

    #[test]
    fn a_disabled_log_creates_no_folder() {
        let folder = temp_folder("disabled").join("suggestion-log");
        let log = SuggestionLog::start(folder.clone());

        log.trace("disabled", || {
            panic!("a disabled log must not collect text")
        });

        log.write(vec![event(FixAllOutcome::Busy)]);
        log.set_enabled(true);
        log.set_enabled(false);
        log.write(vec![event(FixAllOutcome::Busy)]);
        log.flush();

        assert!(!folder.exists());
    }

    #[test]
    fn a_file_in_place_of_the_folder_does_not_stop_the_log() {
        let parent = temp_folder("blocked");
        fs::create_dir_all(&parent).unwrap();
        let folder = parent.join("suggestion-log");
        fs::write(&folder, "not a folder").unwrap();
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);

        for _ in 0..3 {
            let started = Instant::now();
            log.write(vec![event(FixAllOutcome::Busy)]);
            assert!(started.elapsed() < Duration::from_millis(100));
            log.flush();
        }

        assert_eq!(fs::read_to_string(&folder).unwrap(), "not a folder");
    }

    #[test]
    fn a_deleted_folder_is_created_again() {
        let folder = temp_folder("deleted").join("suggestion-log");
        let log = SuggestionLog::start(folder.clone());
        log.set_enabled(true);
        log.write(vec![event(FixAllOutcome::Busy)]);
        log.flush();

        fs::remove_dir_all(&folder).unwrap();
        log.write(vec![event(FixAllOutcome::Cancelled)]);
        log.flush();

        let text = fs::read_to_string(today_file(&folder)).unwrap();
        assert_eq!(text.lines().count(), 1);
    }

    #[test]
    fn the_start_deletes_expired_files_only() {
        let folder = temp_folder("cleanup").join("suggestion-log");
        fs::create_dir_all(&folder).unwrap();
        for name in ["2001-01-01.jsonl", "notes.txt"] {
            fs::write(folder.join(name), "").unwrap();
        }
        fs::write(today_file(&folder), "").unwrap();

        let log = SuggestionLog::start(folder.clone());
        log.flush();

        assert!(!folder.join("2001-01-01.jsonl").exists());
        assert!(folder.join("notes.txt").exists());
        assert!(today_file(&folder).exists());
    }

    #[test]
    fn an_inactive_log_writes_nothing() {
        let log = SuggestionLog::inactive();
        log.set_enabled(true);

        log.write(vec![event(FixAllOutcome::Busy)]);
        log.flush();

        assert!(log.is_enabled());
    }
}
