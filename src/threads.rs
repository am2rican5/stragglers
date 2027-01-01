//! Finds threads that outlive the test that started them.
//!
//! [`watch!`](crate::watch) makes the test binary use the `pthread_create` below, which notes where each
//! thread comes from. The test harness gives every test a thread of its own, so the thread at the
//! root of a chain of spawns names the test. When the process ends, the threads whose test is over
//! are listed.
//!
//! That turns the exit code into a failure if two or more tests left threads from the same place,
//! since those pile up. A pool shared by the whole process is started once, by the test that comes
//! first, so threads left by a single test are only mentioned.
//!
//! nextest gives each test a process. There the tests of a run share a list of places, and once two
//! tests are on it for the same place, both run again in one process to see whether both leave
//! threads.
//!
//! Works on Unix, except with a statically linked glibc. Without line numbers in the test binary (`debug = 0`) threads are mentioned by
//! the function that started them, but never fail the run.

use std::backtrace::Backtrace;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(not(target_feature = "crt-static"))]
use std::ffi::{CStr, c_char};
use std::ffi::{OsStr, OsString, c_int, c_void};
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::panics;
use crate::report::{LOG, lock, log, log_path, test_name};
use crate::source::{ignored_paths, is_listed, is_test_code};

/// How long threads may take to end before they count as a failure. Idle threads of a pool often
/// end after 5 or 10 s. Only a run that is about to fail waits for this.
const GRACE: Duration = Duration::from_secs(12);
/// The same if that only decides what to mention. Under nextest every test ends a process.
const SHORT_GRACE: Duration = Duration::from_millis(100);

#[derive(Clone)]
enum Place {
    Line(String, u32),
    /// All there is without line numbers.
    Function(String),
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Line(file, line) => write!(f, "{file}:{line}"),
            Self::Function(name) => write!(f, "{name}"),
        }
    }
}

type Start = unsafe extern "C-unwind" fn(*mut c_void) -> *mut c_void;
type Create = unsafe extern "C" fn(*mut c_void, *const c_void, Start, *mut c_void) -> c_int;
/// Takes a `pthread_t`, which is a pointer or an integer of the same size.
type Join = unsafe extern "C" fn(usize, *mut *mut c_void) -> c_int;

unsafe extern "C" {
    #[cfg(not(target_feature = "crt-static"))]
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn atexit(callback: extern "C" fn()) -> c_int;
    fn _exit(code: c_int) -> !;
}

/// Same value on Linux and macOS.
#[cfg(not(target_feature = "crt-static"))]
const RTLD_NEXT: *mut c_void = -1_isize as *mut c_void;

struct Thread {
    /// The thread of the test this one belongs to.
    test: u64,
    parent: u64,
    trace: Backtrace,
}

#[derive(Default)]
struct State {
    /// Running threads that a test, or one of its threads, started.
    threads: HashMap<u64, Thread>,
    /// Names of the tests that started threads.
    names: HashMap<u64, String>,
    running_tests: HashSet<u64>,
    /// By `pthread_t`, which may be used again once its thread was joined or detached.
    natives: HashMap<usize, u64>,
    joined: HashSet<u64>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    unsafe { atexit(report) };
    Mutex::default()
});

/// Whether this is a forked child. It has the state of its parent but none of the threads, and a lock
/// that one of them held stays locked for ever. So nothing here may be used.
pub(crate) fn is_forked() -> bool {
    /// Set when the first test starts.
    static PROCESS: LazyLock<u32> = LazyLock::new(std::process::id);
    *PROCESS != std::process::id()
}

/// The functions of the C library that the ones below replace.
#[cfg(not(target_feature = "crt-static"))]
mod real {
    use super::{CStr, Create, Join, LazyLock, RTLD_NEXT, c_void, dlsym};

    pub static CREATE: LazyLock<Create> = LazyLock::new(|| unsafe {
        std::mem::transmute::<*mut c_void, Create>(find(c"pthread_create"))
    });
    pub static JOIN: LazyLock<Join> = LazyLock::new(|| unsafe {
        std::mem::transmute::<*mut c_void, Join>(find(c"pthread_join"))
    });

    fn find(name: &CStr) -> *mut c_void {
        let found = unsafe { dlsym(RTLD_NEXT, name.as_ptr()) };
        assert!(!found.is_null(), "the C library is not linked dynamically");
        found
    }
}
/// The names without underscores are weak aliases in musl, so these are left when it is linked in.
#[cfg(target_feature = "crt-static")]
mod real {
    use super::{Create, Join, Start, c_int, c_void};

    unsafe extern "C" {
        fn __pthread_create(
            native: *mut c_void,
            attributes: *const c_void,
            start: Start,
            arg: *mut c_void,
        ) -> c_int;
        fn __pthread_join(native: usize, result: *mut *mut c_void) -> c_int;
    }
    pub static CREATE: &Create = &(__pthread_create as Create);
    pub static JOIN: &Join = &(__pthread_join as Join);
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// This thread and the thread of its test; zero on the main thread.
    static CURRENT: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// This thread and the thread of its test; zero on the main thread.
pub(crate) fn current() -> (u64, u64) {
    CURRENT.get()
}

pub(crate) fn is_joined(id: u64) -> bool {
    lock(&STATE).joined.contains(&id)
}

pub(crate) fn name_of(test: u64) -> String {
    lock(&STATE)
        .names
        .get(&test)
        .cloned()
        .unwrap_or("?".to_owned())
}

struct Launch {
    start: Start,
    arg: *mut c_void,
    id: u64,
    test: u64,
}

/// Marks the thread as ended, also when it unwinds.
struct Running(u64);

impl Drop for Running {
    fn drop(&mut self) {
        let mut state = lock(&STATE);
        state.threads.remove(&self.0);
        state.running_tests.remove(&self.0);
    }
}

unsafe extern "C-unwind" fn launch(launch: *mut c_void) -> *mut c_void {
    let Launch {
        start,
        arg,
        id,
        test,
    } = *unsafe { Box::from_raw(launch.cast::<Launch>()) };
    CURRENT.set((id, test));
    let _running = Running(id);
    unsafe { start(arg) }
}

/// Replaces the C library's function in the test binary, and calls it.
///
/// # Safety
/// As for `pthread_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_create(
    native: *mut c_void,
    attributes: *const c_void,
    start: Start,
    arg: *mut c_void,
) -> c_int {
    if is_forked() {
        return unsafe { real::CREATE(native, attributes, start, arg) };
    }
    let id = NEXT_ID.fetch_add(1, Relaxed);
    let (parent, mut test) = CURRENT.get();
    if test == 0 {
        // Started by the test harness: this is the thread of a test.
        panics::install();
        test = id;
        lock(&STATE).running_tests.insert(id);
    } else {
        // Taken before the lock, as it may start threads or allocate a lot.
        let trace = Backtrace::force_capture();
        let mut state = lock(&STATE);
        if parent == test && !state.names.contains_key(&test) {
            state.names.insert(test, test_name());
        }
        state.threads.insert(
            id,
            Thread {
                test,
                parent,
                trace,
            },
        );
    }
    let arg = Box::into_raw(Box::new(Launch {
        start,
        arg,
        id,
        test,
    }))
    .cast();
    let error = unsafe { real::CREATE(native, attributes, launch, arg) };
    if error != 0 {
        drop(unsafe { Box::from_raw(arg.cast::<Launch>()) });
        drop(Running(id));
    } else {
        // Only the caller can join the thread, and it does not have the handle yet.
        lock(&STATE)
            .natives
            .insert(unsafe { *native.cast::<usize>() }, id);
    }
    error
}

/// Replaces the C library's function in the test binary, and calls it.
///
/// # Safety
/// As for `pthread_join`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pthread_join(native: usize, result: *mut *mut c_void) -> c_int {
    if !is_forked() {
        let mut state = lock(&STATE);
        if let Some(id) = state.natives.remove(&native) {
            state.joined.insert(id);
        }
    }
    unsafe { real::JOIN(native, result) }
}

/// A function in a backtrace, and its file and line if these are known.
pub(crate) struct Frame<'a> {
    pub function: &'a str,
    pub at: Option<(&'a str, u32)>,
}

pub(crate) fn frames(trace: &str) -> Vec<Frame<'_>> {
    let mut frames = Vec::<Frame>::new();
    for line in trace.lines().map(str::trim) {
        if let Some(at) = line.strip_prefix("at ") {
            let mut parts = at.rsplitn(3, ':');
            let (_column, line, file) = (parts.next(), parts.next(), parts.next());
            if let (Some(frame), Some(line), Some(file)) = (frames.last_mut(), line, file) {
                frame.at = line
                    .parse()
                    .ok()
                    .map(|line| (file.trim_start_matches("./"), line));
            }
        } else {
            // Functions that were inlined have no number.
            let numbered = line
                .split_once(": ")
                .filter(|(number, _)| number.parse::<u32>().is_ok());
            frames.push(Frame {
                function: numbered.map_or(line, |(_, function)| function),
                at: None,
            });
        }
    }
    frames
}

/// The place in the source that started the thread, below the frames of the standard library.
fn spawned_at(trace: &Backtrace) -> Option<Place> {
    let trace = trace.to_string();
    let frames = frames(&trace);
    let own = frames
        .iter()
        .rposition(|frame| frame.function.contains("pthread_create"))?;
    let is_std = |frame: &&Frame| {
        let crates = ["std", "core", "alloc", "test"];
        let name = frame.function.trim_start_matches(['<', '&', '_']);
        frame.at.is_some_and(|(file, _)| {
            crates
                .iter()
                .any(|name| file.contains(&format!("/library/{name}/")))
        }) || crates.iter().any(|krate| {
            name.strip_prefix(krate)
                .is_some_and(|rest| rest.starts_with("::"))
        }) || name.starts_with("rust_")
    };
    let mut callers = frames[own + 1..]
        .iter()
        .filter(|frame| !is_std(frame))
        .peekable();
    let nearest = *callers.peek()?;
    // A C library in between often has no lines.
    let frame = callers.find(|frame| frame.at.is_some()).unwrap_or(nearest);
    Some(match frame.at {
        Some((file, line)) => Place::Line(file.to_owned(), line),
        None => Place::Function(frame.function.to_owned()),
    })
}

/// Threads left from one place.
#[derive(Default)]
struct Left {
    count: usize,
    tests: BTreeSet<String>,
    /// Whether the place is exact. If not, threads that have nothing in common may share it.
    is_exact: bool,
}

impl Left {
    fn piles_up(&self) -> bool {
        self.is_exact && self.tests.len() > 1
    }
}

fn leftovers(places: &mut HashMap<u64, Option<Place>>) -> BTreeMap<String, Left> {
    let state = lock(&STATE);
    let ignored = ignored_paths();
    let mut expected = HashMap::new();
    for (id, thread) in &state.threads {
        let place = places
            .entry(*id)
            .or_insert_with(|| spawned_at(&thread.trace));
        let is_expected = match place {
            Some(Place::Line(file, line)) => is_listed(&ignored, file) || is_test_code(file, *line),
            _ => false,
        };
        expected.insert(*id, is_expected);
    }
    let may_stay = |mut id: u64| {
        while let (Some(thread), Some(is_expected)) = (state.threads.get(&id), expected.get(&id)) {
            if *is_expected {
                return true;
            }
            id = thread.parent;
        }
        false
    };
    let mut found = BTreeMap::<String, Left>::new();
    for (id, thread) in &state.threads {
        if state.running_tests.contains(&thread.test) || may_stay(*id) {
            continue;
        }
        let place = &places[id];
        let left = found
            .entry(
                place
                    .as_ref()
                    .map_or("an unknown place".to_owned(), Place::to_string),
            )
            .or_default();
        left.count += 1;
        left.is_exact = matches!(place, Some(Place::Line(..)));
        left.tests.insert(
            state
                .names
                .get(&thread.test)
                .map_or("?", String::as_str)
                .to_owned(),
        );
    }
    found
}

/// Runs so late that thread-locals with a destructor, like `thread::current()`, are gone.
extern "C" fn report() {
    if is_forked() {
        return;
    }
    let mut failed = false;
    if let Some(text) = panics::unnoticed()
        && !log("exit", &text)
    {
        eprintln!("\n{text}\n");
        failed = true;
    }
    if let Some(text) = panics::unclear()
        && !log("exit", &text)
    {
        eprintln!("\n{text}\n");
    }
    failed |= report_threads();
    if failed {
        // `exit` must not be called from here.
        unsafe { _exit(101) };
    }
}

/// Returns whether that is a failure.
fn report_threads() -> bool {
    let mut places = HashMap::new();
    let mut found = leftovers(&mut places);
    let (mut progress, mut fewest) = (Instant::now(), usize::MAX);
    while !found.is_empty() {
        let count = found.values().map(|left| left.count).sum();
        if count < fewest {
            (progress, fewest) = (Instant::now(), count);
        }
        let grace = if found.values().any(Left::piles_up) {
            GRACE
        } else {
            SHORT_GRACE
        };
        if progress.elapsed() >= grace {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        found = leftovers(&mut places);
    }
    if found.is_empty() {
        return false;
    }
    if log_path().is_none()
        && let Some(run) = std::env::var_os("NEXTEST_RUN_ID")
    {
        for (place, left) in found.iter_mut().filter(|(_, left)| left.is_exact) {
            left.tests.extend(other_test(&run, place, &left.tests));
        }
    }
    let is_leak = found.values().any(Left::piles_up);
    let mut text = String::from("threads still running after their tests:");
    for (place, left) in found {
        let note = match left {
            _ if left.piles_up() => "",
            Left {
                is_exact: false, ..
            } => " (cannot be judged without line numbers, see `debug` in Cargo's profiles)",
            _ => " alone, maybe to share them",
        };
        let tests = Vec::from_iter(left.tests).join(", ");
        text += &format!("\n  {} spawned at {place} by {tests}{note}", left.count);
    }
    if log("exit", &text) {
        return false;
    }
    eprintln!("\n{text}\n");
    is_leak
}

/// Another test of this nextest run whose threads pile up with those of `tests` at `place`.
fn other_test(run: &OsStr, place: &str, tests: &BTreeSet<String>) -> Option<String> {
    let test = tests.first()?;
    let binary = std::env::current_exe().ok()?;
    let mut list = OsString::from("stragglers-");
    list.push(run);
    let list = std::env::temp_dir().join(list);
    let entry = |verdict: &str| format!("{}\t{place}\t{verdict}\t{test}\n", binary.display());
    let add = |line: String| {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&list);
        file.and_then(|mut file| file.write_all(line.as_bytes()))
    };
    // Added before the list is read, so that of two tests at least one sees the other.
    add(entry("left")).ok()?;
    let known = std::fs::read_to_string(&list).ok()?;
    let known = known
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{}\t{place}\t", binary.display())));
    let known: Vec<_> = known.filter_map(|entry| entry.split_once('\t')).collect();
    if known.iter().any(|(verdict, _)| *verdict == "shared") {
        return None;
    }
    let (_, other) = known
        .iter()
        .find(|(verdict, other)| *verdict == "left" && other != test)?;
    if !known.iter().any(|(verdict, _)| *verdict == "piles up") {
        let verdict = if both_leave_threads(&binary, place, [test, other])? {
            "piles up"
        } else {
            "shared"
        };
        add(entry(verdict)).ok()?;
        if verdict == "shared" {
            return None;
        }
    }
    Some((*other).to_owned())
}

/// Runs both tests in one process of their own, whose log tells what they left.
fn both_leave_threads(binary: &Path, place: &str, tests: [&str; 2]) -> Option<bool> {
    let log = std::env::temp_dir().join(format!("stragglers-{}", std::process::id()));
    let mut command = Command::new(binary);
    command
        .args(["--exact", "--include-ignored", "--test-threads=2"])
        .args(tests)
        .env(LOG, &log);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    let found = std::fs::read_to_string(&log);
    let _ = std::fs::remove_file(&log);
    // Without a file there were no leftover threads this time.
    let found = found.unwrap_or_default();
    let place = format!(" spawned at {place} by ");
    let left = found
        .lines()
        .flat_map(|line| line.split(" |"))
        .find_map(|line| line.split_once(&place));
    let left: Vec<_> = left.map_or(Vec::new(), |(_, names)| names.split(", ").collect());
    Some(tests.iter().all(|test| left.contains(test)))
}
