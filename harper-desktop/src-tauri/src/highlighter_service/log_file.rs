//! The highlighter log: the stderr of the highlighter process and the service's notes about
//! exits and restarts, in a file with a size limit.
//!
//! The highlighter must not write the user's text to stderr (see [`crate::log_text`]).

use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The size limit of the log file. A full file becomes `<name>.1`, which replaces the older one,
/// so the log takes at most twice this size.
pub const MAX_BYTES: u64 = 1024 * 1024;

/// The longest line that the log keeps, in characters.
const MAX_LINE_CHARS: usize = 1000;

/// An append-only log file that one or more threads write whole lines to.
pub struct LogFile {
    path: PathBuf,
    max_bytes: u64,
    /// Keeps the lines of two threads apart and the size check before a write correct.
    write_lock: Mutex<()>,
}

impl LogFile {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes,
            write_lock: Mutex::new(()),
        }
    }

    /// `~/Library/Logs/Harper/highlighter.log` on macOS.
    #[cfg(all(not(test), target_os = "macos"))]
    pub fn system_path() -> Option<PathBuf> {
        dirs::home_dir().map(|home| home.join("Library/Logs/Harper/highlighter.log"))
    }

    /// The `logs` folder next to the app data on other platforms.
    #[cfg(all(not(test), not(target_os = "macos")))]
    pub fn system_path() -> Option<PathBuf> {
        dirs::data_local_dir().map(|data| data.join("harper-desktop/logs/highlighter.log"))
    }

    /// Tests must not write to the user's log folder.
    #[cfg(test)]
    pub fn system_path() -> Option<PathBuf> {
        Some(
            std::env::temp_dir()
                .join(format!("harper-desktop-tests-{}", std::process::id()))
                .join("logs/highlighter.log"),
        )
    }

    /// Appends `line` with the local time in front of it.
    pub fn write_line(&self, line: &str) {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = format!(
            "{} {}\n",
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            shortened(line.trim_end())
        );

        if let Err(error) = self.append(&entry) {
            eprintln!(
                "cannot write to the highlighter log {}: {error}",
                self.path.display()
            );
        }
    }

    fn append(&self, entry: &str) -> io::Result<()> {
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }

        let size = fs::metadata(&self.path).map_or(0, |metadata| metadata.len());
        if needs_rotation(size, entry.len() as u64, self.max_bytes) {
            fs::rename(&self.path, rotated_path(&self.path))?;
        }

        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?
            .write_all(entry.as_bytes())
    }
}

/// Whether a file of `size` bytes must move away before an entry of `entry` bytes is added. An
/// empty file takes any entry, so that one long entry cannot make a new file each time.
pub fn needs_rotation(size: u64, entry: u64, max_bytes: u64) -> bool {
    size > 0 && size + entry > max_bytes
}

/// The path of the older log file: `<name>.1`.
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// The start of `line`, at most [`MAX_LINE_CHARS`] characters.
fn shortened(line: &str) -> &str {
    line.char_indices()
        .nth(MAX_LINE_CHARS)
        .map_or(line, |(end, _)| &line[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_log(name: &str) -> PathBuf {
        let folder = std::env::temp_dir()
            .join(format!("harper-desktop-log-tests-{}", std::process::id()))
            .join(name);
        let _ = fs::remove_dir_all(&folder);
        folder.join("highlighter.log")
    }

    #[test]
    fn rotation_starts_when_the_entry_does_not_fit() {
        assert!(!needs_rotation(0, 500, 100));
        assert!(!needs_rotation(50, 50, 100));
        assert!(needs_rotation(50, 51, 100));
    }

    #[test]
    fn rotated_file_has_a_number_suffix() {
        assert_eq!(
            rotated_path(Path::new("/logs/highlighter.log")),
            PathBuf::from("/logs/highlighter.log.1")
        );
    }

    #[test]
    fn lines_are_appended_with_a_time() {
        let path = temp_log("append");
        let log = LogFile::new(path.clone(), MAX_BYTES);

        log.write_line("first");
        log.write_line("second\n");

        let text = fs::read_to_string(&path).unwrap();
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" first"));
        assert!(lines[1].ends_with(" second"));
    }

    #[test]
    fn full_file_moves_to_the_older_file() {
        let path = temp_log("rotate");
        let log = LogFile::new(path.clone(), 60);

        log.write_line("one one one one one one");
        log.write_line("two two two two two two");
        log.write_line("three three three");

        let current = fs::read_to_string(&path).unwrap();
        let older = fs::read_to_string(rotated_path(&path)).unwrap();
        assert!(current.contains("three") && !current.contains("one"));
        assert!(older.contains("two") && !older.contains("one"));
    }

    #[test]
    fn long_line_is_shortened() {
        let line = "x".repeat(MAX_LINE_CHARS + 10);

        assert_eq!(shortened(&line).len(), MAX_LINE_CHARS);
        assert_eq!(shortened("short"), "short");
    }
}
