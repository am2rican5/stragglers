//! Runs a test and finds the tokio tasks that outlive it.
//!
//! Tasks that test code spawned itself, such as a mock server, are not reported, and neither is
//! what they started while they still run. A task whose parent has ended is on its own. What the
//! test body started through the library is not reported while a task of the test runs, as that
//! may own what the other one works for.
//!
//! Many tasks end on their own, only later: at the next tick of a 30 s timer, say. On a
//! `current_thread` runtime those are told from leaks by letting an hour of paused time pass
//! after the test body. That is quick, but timers of leftover tasks do fire. A `multi_thread`
//! runtime cannot pause its clock, so there the leftover tasks have to keep ending: the check
//! gives up once none has ended for the real grace period.
//! Tasks that mix tokio's timers with `std::time::Instant` see two clocks that disagree, and can
//! be reported although they would end.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::panic::Location;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::runtime::{Builder, LocalOptions, LocalRuntime, Runtime};
use tokio::sync::Notify;
use tokio::task::Id;
use tokio::time::Instant;

use crate::report::{lock, log, test_name};
use crate::source::{ignored_paths, is_listed, is_test_code};

/// What the arguments of the attribute set.
#[derive(Clone, Debug)]
pub struct Options {
    multi_thread: bool,
    workers: Option<usize>,
    local: bool,
    start_paused: bool,
    check_test_tasks: bool,
    ignored: Vec<String>,
}

/// How much paused time leftover tasks get to end on their own.
const HORIZON: Duration = Duration::from_secs(3600);
/// How long that may take, for tasks that keep themselves busy or block.
const HORIZON_REAL: Duration = Duration::from_secs(1);

impl Default for Options {
    fn default() -> Self {
        Self {
            multi_thread: false,
            workers: None,
            local: false,
            start_paused: false,
            check_test_tasks: false,
            ignored: ignored_paths(),
        }
    }
}

impl Options {
    pub fn multi_thread(mut self) -> Self {
        self.multi_thread = true;
        self
    }

    /// Runs on a `LocalRuntime`, where `spawn_local` works without a `LocalSet`.
    pub fn local(mut self) -> Self {
        self.local = true;
        self
    }

    pub fn worker_threads(mut self, count: usize) -> Self {
        self.workers = Some(count);
        self
    }

    pub fn start_paused(mut self, paused: bool) -> Self {
        self.start_paused = paused;
        self
    }

    /// Accepts leftover tasks spawned from a file whose path contains `path`, and what they
    /// started while they still run.
    pub fn ignore(mut self, path: &str) -> Self {
        self.ignored.push(path.to_owned());
        self
    }

    /// Also reports tasks that test code spawned itself, for a test of how a server shuts down, and
    /// what is left while they run.
    pub fn check_test_tasks(mut self, check: bool) -> Self {
        self.check_test_tasks = check;
        self
    }
}

enum AnyRuntime {
    Shared(Runtime),
    Local(LocalRuntime),
}

impl AnyRuntime {
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        match self {
            Self::Shared(runtime) => runtime.block_on(future),
            Self::Local(runtime) => runtime.block_on(future),
        }
    }
}

struct Tracked {
    at: &'static Location<'static>,
    /// Where the first task of this chain of spawns was started.
    origin: &'static Location<'static>,
    parent: Option<Id>,
}

type Tasks = Mutex<HashMap<Id, Tracked>>;

/// Tells the leftover tasks to report from those that may stay.
struct Leftovers<'a> {
    tasks: &'a Tasks,
    options: &'a Options,
    test_code: RefCell<HashMap<&'static Location<'static>, bool>>,
}

impl Leftovers<'_> {
    /// Stops at the first task that may be one to report: tasks cannot end while this holds the lock.
    fn exist(&self) -> bool {
        let tasks = lock(self.tasks);
        tasks.values().any(|task| !self.is_expected(&tasks, task))
    }

    /// How many tasks to report per place that spawned them.
    fn sites(&self) -> BTreeMap<String, usize> {
        let tasks = lock(self.tasks);
        let mut sites = BTreeMap::new();
        let test_runs = tasks.values().any(|task| self.is_the_tests_own(task));
        let may_be_owned = |task| test_runs && oldest_running(&tasks, task).parent.is_none();
        for task in tasks
            .values()
            .filter(|task| !self.is_expected(&tasks, task) && !may_be_owned(task))
        {
            let Tracked { at, origin, .. } = task;
            let from = if at == origin {
                String::new()
            } else {
                format!(", started from {origin}")
            };
            *sites.entry(format!("{at}{from}")).or_insert(0) += 1;
        }
        sites
    }

    /// A task may stay if its spawn location says so, or if a running task that may stay started it.
    fn is_expected<'a>(&self, tasks: &'a HashMap<Id, Tracked>, mut task: &'a Tracked) -> bool {
        loop {
            if is_listed(&self.options.ignored, task.at.file()) || self.is_the_tests_own(task) {
                return true;
            }
            let Some(parent) = task.parent.and_then(|id| tasks.get(&id)) else {
                return false;
            };
            task = parent;
        }
    }

    fn is_the_tests_own(&self, task: &Tracked) -> bool {
        let mut known = self.test_code.borrow_mut();
        let is_test_code = || is_test_code(task.at.file(), task.at.line());
        !self.options.check_test_tasks && *known.entry(task.at).or_insert_with(is_test_code)
    }
}

/// Goes from a task to the one that started it, as long as that still runs.
fn oldest_running<'a>(tasks: &'a HashMap<Id, Tracked>, mut task: &'a Tracked) -> &'a Tracked {
    while let Some(parent) = task.parent.and_then(|id| tasks.get(&id)) {
        task = parent;
    }
    task
}

/// Runs a test body. Panics if tasks outlive it, unless findings are logged.
pub fn run<F: Future>(options: Options, future: F) -> F::Output {
    let tasks = Arc::new(Tasks::default());
    let mut builder = if options.multi_thread {
        Builder::new_multi_thread()
    } else {
        let mut builder = Builder::new_current_thread();
        builder.start_paused(options.start_paused);
        builder
    };
    if let Some(count) = options.workers {
        builder.worker_threads(count);
    }
    let (spawned, ended) = (tasks.clone(), tasks.clone());
    builder
        .enable_all()
        .on_task_spawn(move |task| {
            let at = task.spawned_at();
            let mut tasks = lock(&spawned);
            let parent = tokio::task::try_id();
            let origin = parent
                .and_then(|id| tasks.get(&id))
                .map_or(at, |parent| parent.origin);
            tasks.insert(task.id(), Tracked { at, origin, parent });
        })
        .on_task_terminate(move |task| {
            lock(&ended).remove(&task.id());
        });
    let runtime = if options.local {
        builder
            .build_local(LocalOptions::default())
            .map(AnyRuntime::Local)
    } else {
        builder.build().map(AnyRuntime::Shared)
    };
    let runtime = runtime.expect("runtime");

    let output = runtime.block_on(future);
    let leaks = runtime.block_on(leaks(&tasks, &options));
    if let Some(leaks) = leaks
        && !log(&test_name(), &leaks)
    {
        panic!("{leaks}");
    }
    output
}

async fn leaks(tasks: &Tasks, options: &Options) -> Option<String> {
    let leftovers = Leftovers {
        tasks,
        options,
        test_code: RefCell::default(),
    };
    // A task that was just aborted has to run once more, and until then excuses what it started.
    if !lock(tasks).is_empty() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    // Many tasks on a busy machine take long to end, so only a lack of progress counts.
    // Paused time comes on top for one thread. The workers of several may not get to run for a
    // while, and only a test that is about to fail waits for all of this.
    let grace = Duration::from_millis(if options.multi_thread { 1000 } else { 100 });
    let (mut progress, mut fewest) = (std::time::Instant::now(), usize::MAX);
    // The clock is read first, as the first look at the sites may have to parse large files.
    while progress.elapsed() < grace && leftovers.exist() {
        let alive = lock(tasks).len();
        if alive < fewest {
            (progress, fewest) = (std::time::Instant::now(), alive);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    if leftovers.exist() && !options.multi_thread {
        let time_up = Arc::new(Notify::new());
        let (cancel, cancelled) = std::sync::mpsc::channel::<()>();
        let alarm = time_up.clone();
        // A real clock: paused time stands still while a blocking task runs.
        std::thread::spawn(move || {
            let _ = cancelled.recv_timeout(HORIZON_REAL);
            alarm.notify_one();
        });
        let pass_time = async {
            if !is_paused() {
                tokio::time::pause();
            }
            let end = Instant::now() + HORIZON;
            while leftovers.exist() && Instant::now() < end {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            () = pass_time => {}
            () = time_up.notified() => {}
        }
        drop(cancel);
    }
    let sites = leftovers.sites();
    let mut text = String::from("tasks still running after the test:");
    for (at, count) in &sites {
        let _ = write!(text, "\n  {count} spawned at {at}");
    }
    (!sites.is_empty()).then_some(text)
}

/// Tokio has no way to ask, and `pause` panics if time is paused already.
fn is_paused() -> bool {
    let before = Instant::now();
    std::thread::sleep(Duration::from_millis(1));
    Instant::now() == before
}
