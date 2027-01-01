//! Finds what a test leaves behind: threads and tokio tasks that still run after the test that
//! started them, and panics in them that the test did not notice.
//!
//! Neither changes the result of a test on its own. A thread that nothing stops, a task that
//! outlives the server it belongs to, or a failed assertion in a task whose `JoinHandle` was
//! dropped all leave the test green.
//!
//! # Threads and panics
//!
//! Add one line to the crate root of each test binary: at the end of `src/lib.rs`, and in each
//! file in `tests/`. The tests stay as they are.
//!
//! ```
//! #[cfg(test)]
//! stragglers::watch!();
//! ```
//!
//! When the test binary is done, it lists what it found and exits with a failure:
//!
//! ```text
//! threads still running after their tests:
//!   2 spawned at src/pool.rs:41 by tests::resizes, tests::runs_a_job
//!
//! panics in threads and tasks that their tests did not notice:
//!   1 at src/worker.rs:88 in tests::retries: assertion `left == right` failed
//! ```
//!
//! What counts as a failure:
//!
//! - **Threads** of the same origin that **two or more tests** left. Threads left by a single test
//!   are only mentioned, since a pool that the whole process shares looks the same.
//! - **Panics** that ended a thread nobody joined, or a task. A plain `panic!` in test code is taken
//!   as intended, and nothing is reported for a test that panics itself.
//!
//! This works on Unix, with `cargo test` and with nextest. On other platforms, and with a statically
//! linked glibc, an ignored test named `stragglers_is_off` says that nothing is checked.
//!
//! # Tokio tasks
//!
//! With the feature `tokio`, `#[stragglers::test]` takes the place of `#[tokio::test]` and fails a
//! test whose tasks outlive it. This works on every platform. It builds on unstable parts of tokio,
//! so it needs this in `.cargo/config.toml`:
//!
//! ```toml
//! [build]
//! rustflags = ["--cfg", "tokio_unstable"]
//! ```
//!
#![cfg_attr(feature = "tokio", doc = "```no_run")]
#![cfg_attr(not(feature = "tokio"), doc = "```ignore")]
//! #[stragglers::test]
//! async fn stops_its_workers() {
//!     // ...
//! }
//! ```
//!
//! It knows `flavor`, `worker_threads` and `start_paused` from `#[tokio::test]`, and also:
//!
//! - `ignore = "some/path"` accepts tasks spawned from files whose path contains this.
//! - `check_test_tasks = true` also reports tasks that the test itself spawned. These are accepted
//!   otherwise, such as a mock server that runs until the end.
//!
//! Tasks that end a little later are fine. With a `current_thread` runtime, an hour of paused time
//! passes after the test, so a task that only notices at its next tick that it should stop is not
//! reported. That also means that **timers of leftover tasks do fire** after the test.
//!
//! # Settings
//!
//! These environment variables apply to all tests. `[env]` in `.cargo/config.toml` is a good place.
//!
//! - `STRAGGLERS_IGNORE`: parts of paths, separated by commas. Threads, tasks and panics from files
//!   whose path contains one of them are accepted.
//! - `STRAGGLERS_LOG`: a file to which findings are added. Nothing fails because of them then.
//!
//! # Limits
//!
//! - Places come from debug information. Without it (`debug = 0`, `strip`) threads are mentioned
//!   but never fail the run.
//! - Only tasks on the runtime of the test are seen, not those on a runtime that the library creates.
//! - Whether somebody awaited the `JoinHandle` of a task cannot be seen. A test that provokes a panic
//!   in a task and checks the `JoinError` is reported, unless the panic is a plain `panic!` in test
//!   code or the test panics as well.
//! - Panics are not seen while a test has replaced the panic hook.
//! - Threads started by dynamically linked C libraries may not be seen.

#![cfg_attr(
    not(any(
        feature = "tokio",
        all(unix, any(target_env = "musl", not(target_feature = "crt-static")))
    )),
    allow(dead_code)
)]

#[cfg(all(feature = "tokio", not(tokio_unstable)))]
compile_error!(
    "the feature `tokio` of stragglers needs `--cfg tokio_unstable`, see its documentation"
);

#[cfg(test)]
mod helper;
#[cfg(all(unix, any(target_env = "musl", not(target_feature = "crt-static"))))]
mod panics;
mod report;
mod source;
#[cfg(all(feature = "tokio", tokio_unstable))]
mod tasks;
#[cfg(all(unix, any(target_env = "musl", not(target_feature = "crt-static"))))]
mod threads;

#[cfg(feature = "tokio")]
pub use stragglers_macros::test;

/// For the macros of this crate only.
#[doc(hidden)]
pub mod __private {
    #[cfg(all(feature = "tokio", tokio_unstable))]
    pub use crate::tasks::{Options, run};
    #[cfg(all(unix, any(target_env = "musl", not(target_feature = "crt-static"))))]
    pub use crate::threads::{pthread_create, pthread_join};
}

/// Reports threads that outlive their test, and panics that it did not notice.
///
/// Put it once into the crate root of each test binary: at the end of `src/lib.rs` below
/// `#[cfg(test)]`, and into each file in `tests/`.
#[cfg(all(unix, any(target_env = "musl", not(target_feature = "crt-static"))))]
#[macro_export]
macro_rules! watch {
    () => {
        const _: () = {
            // Without a reference the linker would take the functions of the C library.
            #[used]
            static KEEP_CREATE: unsafe extern "C" fn(
                *mut ::core::ffi::c_void,
                *const ::core::ffi::c_void,
                unsafe extern "C-unwind" fn(*mut ::core::ffi::c_void) -> *mut ::core::ffi::c_void,
                *mut ::core::ffi::c_void,
            ) -> ::core::ffi::c_int = $crate::__private::pthread_create;
            #[used]
            static KEEP_JOIN: unsafe extern "C" fn(
                usize,
                *mut *mut ::core::ffi::c_void,
            ) -> ::core::ffi::c_int = $crate::__private::pthread_join;
        };
    };
}

/// Would report threads that outlive their test, and panics that it did not notice, but does not
/// support this platform. It leaves an ignored test that says so.
#[cfg(not(all(unix, any(target_env = "musl", not(target_feature = "crt-static")))))]
#[macro_export]
macro_rules! watch {
    () => {
        #[::core::prelude::v1::test]
        #[ignore = "threads and unnoticed panics are not checked on this platform"]
        fn stragglers_is_off() {}
    };
}
