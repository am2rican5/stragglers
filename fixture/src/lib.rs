//! Stands in for a library under test: its code is outside of `tests/`.

/// Leaves a task running that nothing can stop.
pub fn start() {
    tokio::spawn(std::future::pending::<()>());
}

/// Leaves a thread running that nothing can stop.
pub fn start_thread() {
    std::thread::spawn(|| std::thread::park_timeout(std::time::Duration::MAX));
}

/// Uses a thread that all of the process shares.
pub fn use_pool() {
    static POOL: std::sync::LazyLock<std::thread::Thread> = std::sync::LazyLock::new(|| {
        std::thread::spawn(|| std::thread::park_timeout(std::time::Duration::MAX))
            .thread()
            .clone()
    });
    std::hint::black_box(&*POOL);
}

/// Starts its thread on first use, and never stops it.
#[derive(Default)]
pub struct Client(std::sync::OnceLock<()>);

impl Client {
    pub fn send(&self) {
        *self.0.get_or_init(start_thread)
    }
}

/// Stops its thread when dropped, but does not wait for it.
pub struct Worker {
    _alive: std::sync::mpsc::Sender<()>,
}

impl Worker {
    pub fn start() -> Self {
        let (_alive, dropped) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = dropped.recv();
            std::thread::sleep(std::time::Duration::from_millis(50));
        });
        Self { _alive }
    }
}

/// Starts a task that fails at once.
pub fn start_broken() {
    tokio::spawn(async { panic!("the worker is broken") });
}

/// Runs a task until the returned owner is dropped.
pub fn start_owned() -> tokio::sync::oneshot::Sender<()> {
    let (owner, dropped) = tokio::sync::oneshot::channel();
    tokio::spawn(dropped);
    owner
}
