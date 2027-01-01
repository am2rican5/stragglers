//! Helpers that both checks share.

use std::ffi::OsString;
use std::io::Write as _;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(crate) const LOG: &str = "STRAGGLERS_LOG";

pub(crate) fn log_path() -> Option<OsString> {
    std::env::var_os(LOG).filter(|path| !path.is_empty())
}

/// Adds a finding to the log. Returns false if there is none.
pub(crate) fn log(name: &str, text: &str) -> bool {
    let Some(path) = log_path() else { return false };
    let line = format!("{name}\t{}\n", text.replace('\n', " |"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path);
    file.and_then(|mut file| file.write_all(line.as_bytes()))
        .expect(LOG);
    true
}

/// The test harness names the thread of a test after it.
pub(crate) fn test_name() -> String {
    std::thread::current().name().unwrap_or("?").to_owned()
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
