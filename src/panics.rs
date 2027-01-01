//! Finds panics that no test noticed.
//!
//! A panic in a thread or a task ends only that. Its `JoinHandle` holds the panic, so dropping the
//! handle, or the results of `join_all`, loses it, and a failed assertion leaves the test green.
//!
//! The backtrace tells who catches a panic. Code that catches its own panics is left alone, and so
//! is a thread that somebody joined. Whether a task's handle was awaited cannot be seen, so a
//! panic that a test provokes there has to be a plain `panic!` in test code to count as intended.
//!
//! Nothing is reported for a test that also panics itself: it failed, or it is about panics.
//!
//! Optimized builds without debug information do not show who catches a panic. Other versions of Rust
//! or tokio may name their internals differently, so the check first tries itself. Either is mentioned.
//!
//! Nothing is seen while a test has replaced the panic hook.

use std::backtrace::Backtrace;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{Location, PanicHookInfo};
use std::path::Path;
use std::sync::{LazyLock, Mutex, Once};

use crate::report::{lock, test_name};
use crate::source::{ignored_paths, is_listed, is_test_code, read_source};
use crate::threads::{Frame, current, frames, is_forked, is_joined};

struct Panic {
    /// The thread it ended, or `None` for a task.
    thread: Option<u64>,
    /// The thread of the test.
    test: u64,
    name: Option<String>,
    at: String,
    message: String,
}

#[derive(Default)]
struct Seen {
    panics: Vec<Panic>,
    /// Tests that panicked themselves.
    tests: BTreeSet<u64>,
    /// How many panics of other threads the backtrace says too little about.
    unclear: usize,
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
    panics: Vec::new(),
    tests: BTreeSet::new(),
    unclear: 0,
});

#[derive(Debug, PartialEq)]
enum Catcher {
    Thread,
    Task,
    Other,
    Unknown,
}

/// Runs before the first test, after the test harness has set its own hook.
pub(crate) fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            note(info);
            hook(info);
        }));
    });
}

fn note(info: &PanicHookInfo) {
    let (id, test) = current();
    if test == 0 || is_forked() {
        return;
    }
    let is_the_tests_own = || {
        lock(&SEEN).tests.insert(test);
    };
    let may_be_the_tests_own = id == test && in_task() != Some(true);
    // Common in tests about panics, and does not need the backtrace, which takes a while to read.
    if may_be_the_tests_own && in_task() == Some(false) {
        return is_the_tests_own();
    }
    let thread = match caught_by(&Backtrace::force_capture().to_string()) {
        Catcher::Thread => Some(id),
        Catcher::Task => None,
        Catcher::Other | Catcher::Unknown if may_be_the_tests_own => return is_the_tests_own(),
        Catcher::Other if *KNOWS_NAMES => return,
        Catcher::Other | Catcher::Unknown => return lock(&SEEN).unclear += 1,
    };
    let Some(at) = info.location().filter(|at| !is_intended(at)) else {
        return;
    };
    let payload = info.payload();
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    let message = text
        .unwrap_or("a value")
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    let name = (id == test).then(test_name);
    let at = format!("{}:{}", at.file(), at.line());
    lock(&SEEN).panics.push(Panic {
        thread,
        test,
        name,
        at,
        message,
    });
}

/// Whether this runs in a task of tokio, if that can be told.
fn in_task() -> Option<bool> {
    #[cfg(feature = "tokio")]
    return Some(tokio::task::try_id().is_some());
    #[cfg(not(feature = "tokio"))]
    None
}

/// Whether a thread, and a task if tokio is there to try, are recognized by the names in their
/// backtraces.
static KNOWS_NAMES: LazyLock<bool> = LazyLock::new(|| {
    let here = || caught_by(&Backtrace::force_capture().to_string());
    #[cfg(feature = "tokio")]
    let knows_tasks = move || {
        let runtime = tokio::runtime::Builder::new_current_thread().build().ok()?;
        let task = runtime
            .block_on(async { tokio::spawn(async move { here() }).await })
            .ok()?;
        Some(task == Catcher::Task)
    };
    #[cfg(not(feature = "tokio"))]
    let knows_tasks = || Some(true);
    let try_both = move || Some(here() == Catcher::Thread && knows_tasks()?);
    // `thread::spawn` would panic if there can be no more threads, and this runs in a panic hook.
    let thread = std::thread::Builder::new().spawn(try_both).ok();
    thread
        .and_then(|thread| thread.join().ok())
        .flatten()
        .unwrap_or(false)
});

/// Who calls the innermost `catch_unwind` around the panic.
fn caught_by(trace: &str) -> Catcher {
    let is_catch = |frame: &Frame| {
        frame.function.contains("__rust_try") || frame.function.contains("catch_unwind")
    };
    // Up to Rust 1.88 a function in between was called `try`.
    let is_part = |frame: &Frame| {
        is_catch(frame)
            || frame.function.contains("std::panicking::try")
            || frame
                .at
                .is_some_and(|(file, _)| file.ends_with("/library/std/src/panicking.rs"))
    };
    let frames = frames(trace);
    let Some(catcher) = frames
        .iter()
        .skip_while(|frame| !is_catch(frame))
        .find(|frame| !is_part(frame))
    else {
        return Catcher::Unknown;
    };
    // Some build settings leave names without their path, others no files.
    let file = catcher.at.map_or("", |(file, _)| file);
    let function = catcher.function.trim_start_matches('<');
    if function.starts_with("std::thread::") || file.contains("/library/std/src/thread/") {
        Catcher::Thread
    } else if function.starts_with("tokio::runtime::task::")
        || file.contains("/tokio-") && file.contains("/src/runtime/task/")
    {
        Catcher::Task
    } else {
        Catcher::Other
    }
}

fn is_intended(at: &Location) -> bool {
    let (file, line) = (at.file(), at.line());
    if is_listed(&ignored_paths(), file) {
        return true;
    }
    let source = is_test_code(file, line)
        .then(|| read_source(Path::new(file)))
        .flatten();
    let call = source.as_deref().and_then(|source| {
        source
            .lines()
            .nth(line as usize - 1)?
            .get(at.column() as usize - 1..)
    });
    let call = call.unwrap_or_default();
    let call = call
        .trim_start_matches("std::")
        .trim_start_matches("panic::");
    call.starts_with("panic!") || call.starts_with("panic_any")
}

/// A remark if some panics could not be judged.
pub(crate) fn unclear() -> Option<String> {
    let count = lock(&SEEN).unclear;
    let text = "could not be judged, as the backtrace does not show who caught them. This takes debug information, \
        see `debug` in Cargo's profiles, and versions of Rust and tokio that this crate knows.";
    (count > 0).then(|| format!("Some panics ({count}) {text}"))
}

/// The report, if there is something to report.
pub(crate) fn unnoticed() -> Option<String> {
    let seen = lock(&SEEN);
    let mut found = BTreeMap::<(&str, &str), (usize, Vec<String>)>::new();
    for panic in &seen.panics {
        if seen.tests.contains(&panic.test) || panic.thread.is_some_and(is_joined) {
            continue;
        }
        let (count, tests) = found.entry((&panic.at, &panic.message)).or_default();
        *count += 1;
        let name = panic
            .name
            .clone()
            .unwrap_or_else(|| crate::threads::name_of(panic.test));
        if !tests.contains(&name) {
            tests.push(name);
        }
    }
    if found.is_empty() {
        return None;
    }
    let mut text = String::from("panics in threads and tasks that their tests did not notice:");
    for ((at, message), (count, mut tests)) in found {
        tests.sort();
        text += &format!("\n  {count} at {at} in {}: {message}", tests.join(", "));
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::{Catcher, KNOWS_NAMES, caught_by};

    /// Fails first when a new version of Rust or tokio has renamed what `caught_by` looks for.
    #[test]
    fn knows_the_names_of_these_versions() {
        assert!(*KNOWS_NAMES);
    }

    #[test]
    fn reads_who_catches_a_panic() {
        let thread = "
   9: core::panicking::panic_fmt
             at /rustc/59807616e1fa/library/core/src/panicking.rs:80:14
  13: std::sys::backtrace::__rust_begin_short_backtrace
  16: std::panicking::catch_unwind::do_call
  17: ___rust_try
  19: std::panic::catch_unwind
  20: std::thread::lifecycle::spawn_unchecked::{{closure}}";
        assert_eq!(caught_by(thread), Catcher::Thread);
        let task = "
  19: ___rust_try
  21: std::panic::catch_unwind
  22: tokio::runtime::task::harness::poll_future
  40: ___rust_try
  41: std::thread::lifecycle::spawn_unchecked::{{closure}}";
        assert_eq!(caught_by(task), Catcher::Task);
        let own = "
  12: ___rust_try
  13: std::panic::catch_unwind
  14: rayon_core::unwind::halt_unwinding
  20: ___rust_try
  21: std::thread::lifecycle::spawn_unchecked::{{closure}}";
        assert_eq!(caught_by(own), Catcher::Other);
        let rust_1_88 = "
  16: std::panicking::try::do_call
  17: ___rust_try
  18: std::panicking::try
  19: std::panic::catch_unwind
  20: std::thread::Builder::spawn_unchecked_::{{closure}}";
        assert_eq!(caught_by(rust_1_88), Catcher::Thread);
    }

    /// Names have no path on macOS with `debug = "line-tables-only"`, but arguments have.
    #[test]
    fn reads_short_names() {
        let thread = "
  17: ___rust_try
  19: catch_unwind<core::panic::unwind_safe::AssertUnwindSafe<std::thread::lifecycle::spawn_unchecked>>
             at /rustc/59807616e1fa/library/std/src/panic.rs:359:14
  20: {closure#1}<trace::shows::{closure_env#1}, ()>
             at /rustc/59807616e1fa/library/std/src/thread/lifecycle.rs:70:30";
        assert_eq!(caught_by(thread), Catcher::Thread);
        let task = "
  19: ___rust_try
  22: poll_future<trace::task::{async_block_env#1}, alloc::sync::Arc<Handle>>
             at /home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.2/src/runtime/task/harness.rs:535:18";
        assert_eq!(caught_by(task), Catcher::Task);
        let own = "
  19: ___rust_try
  22: guarded<std::thread::lifecycle::spawn_unchecked>
             at ./src/pool.rs:12:5";
        assert_eq!(caught_by(own), Catcher::Other);
    }

    /// Optimized without debug information: the same text whether the thread caught it or not.
    #[test]
    fn does_not_guess() {
        let trace = "
   8: core::panicking::assert_failed::<i32, i32>
   9: std::sys::backtrace::__rust_begin_short_backtrace
  10: core::ops::function::FnOnce::call_once{{vtable.shim}}
  11: <std::sys::thread::unix::Thread>::new::thread_start";
        assert_eq!(caught_by(trace), Catcher::Unknown);
        assert_eq!(caught_by(""), Catcher::Unknown);
    }
}
