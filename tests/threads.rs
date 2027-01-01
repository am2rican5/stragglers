//! The report comes when a test process ends, so each case runs in a process of its own.
#![cfg(unix)]

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::thread;
use std::time::Duration;

stragglers::watch!();

/// Runs ignored tests of this file. Returns whether that failed, and the report if there was one.
fn report_of(tests: &[&str], ignore: &str) -> (bool, Option<String>) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--ignored", "--exact", "--test-threads=4"])
        .args(tests);
    let output = command.env("STRAGGLERS_IGNORE", ignore).output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains(&format!("{} passed; 0 failed", tests.len())),
        "{stdout}"
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    let report = stderr.split_once("threads still running after their tests:");
    (
        output.status.code() == Some(101),
        report.map(|(_, sites)| sites.trim().to_owned()),
    )
}

#[test]
#[ignore = "leaks"]
fn leaves_a_library_thread() {
    fixture::start_thread();
}

#[test]
#[ignore = "leaks"]
fn leaves_another_library_thread() {
    fixture::start_thread();
}

#[test]
fn names_the_place_and_every_test() {
    let tests = ["leaves_a_library_thread", "leaves_another_library_thread"];
    let expected = "2 spawned at fixture/src/lib.rs:10 by leaves_a_library_thread, leaves_another_library_thread";
    let (failed, report) = report_of(&tests, "");
    let report = report.unwrap();
    assert!(failed && report.ends_with(expected), "{report}");
}

/// A pool for the whole process looks like this, whichever test comes first.
#[test]
fn only_mentions_what_a_single_test_left() {
    let (failed, report) = report_of(&["leaves_a_library_thread"], "");
    let report = report.unwrap();
    assert!(
        !failed && report.ends_with("by leaves_a_library_thread alone, maybe to share them"),
        "{report}"
    );
}

/// Runs each test in a process of its own, and returns which of them failed.
fn failures_under_nextest(tests: &[&str]) -> Vec<bool> {
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let run = format!("test-{}-{}", std::process::id(), RUNS.fetch_add(1, Relaxed));
    let failed = |test: &&str| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", test])
            .env("NEXTEST_RUN_ID", &run);
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
        !output.status.success()
    };
    let failures = tests.iter().map(failed).collect();
    let _ = std::fs::remove_file(std::env::temp_dir().join(format!("stragglers-{run}")));
    failures
}

#[test]
fn fails_from_the_second_leaking_test_under_nextest() {
    let tests = [
        "leaves_a_library_thread",
        "leaves_another_library_thread",
        "starts_a_library_thread_from_its_own",
    ];
    assert_eq!(failures_under_nextest(&tests), [false, true, true]);
    assert_eq!(
        failures_under_nextest(&["drops_a_client", "drops_another_client"]),
        [false, true]
    );
}

#[test]
#[ignore = "its name is part of another one"]
fn uses_the_pool() {
    fixture::use_pool();
}

#[test]
fn accepts_a_shared_pool_under_nextest() {
    let tests = ["uses_the_pool", "uses_the_pool_again", "uses_a_pool"];
    assert_eq!(failures_under_nextest(&tests), [false, false, false]);
}

#[test]
#[ignore = "starts a shared pool"]
fn uses_a_pool() {
    fixture::use_pool();
}

#[test]
#[ignore = "uses a shared pool"]
fn uses_the_pool_again() {
    fixture::use_pool();
}

#[test]
fn only_mentions_a_pool_of_the_process() {
    let (failed, report) = report_of(&["uses_a_pool", "uses_the_pool_again"], "");
    let report = report.unwrap();
    assert!(
        !failed && report.starts_with("1 ") && report.ends_with(" alone, maybe to share them"),
        "{report}"
    );
}

#[test]
#[ignore = "leaks"]
fn drops_a_client() {
    fixture::Client::default().send();
}

#[test]
#[ignore = "leaks"]
fn drops_another_client() {
    fixture::Client::default().send();
}

/// The `OnceLock` belongs to the client, so there is a thread for each.
#[test]
fn fails_when_initialized_more_than_once() {
    let (failed, report) = report_of(&["drops_a_client", "drops_another_client"], "");
    let report = report.unwrap();
    assert!(
        failed && report.ends_with("by drops_a_client, drops_another_client"),
        "{report}"
    );
}

#[test]
fn leaves_a_forked_child_alone() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", "--test-threads=1"]);
    let output = command
        .args(["drops_a_worker", "drops_another_worker", "forks_meanwhile"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("3 passed; 0 failed"), "{stdout}");
}

#[test]
fn lets_a_forked_child_start_threads() {
    assert_eq!(
        report_of(&["forks_children_that_start_threads"], ""),
        (false, None)
    );
}

#[test]
fn logs_instead_of_failing() {
    let path = std::env::temp_dir().join(format!("stragglers-{}", std::process::id()));
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", "leaves_a_library_thread"]);
    let status = command
        .env("STRAGGLERS_LOG", &path)
        .output()
        .unwrap()
        .status;
    let log = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(status.success());
    assert!(
        log.starts_with("exit\t") && log.contains("fixture/src/lib.rs:10"),
        "{log}"
    );
}

#[test]
fn accepts_listed_paths() {
    let tests = ["leaves_a_library_thread", "leaves_another_library_thread"];
    assert_eq!(report_of(&tests, "fixture/"), (false, None));
}

#[test]
#[ignore = "leaves its own thread running"]
fn leaves_its_own_thread() {
    thread::spawn(|| {
        fixture::start_thread();
        thread::sleep(Duration::from_secs(60));
    });
    thread::sleep(Duration::from_millis(50));
}

#[test]
fn accepts_threads_of_the_test_and_what_they_started() {
    assert_eq!(report_of(&["leaves_its_own_thread"], ""), (false, None));
}

#[test]
#[ignore = "leaks"]
fn starts_a_library_thread_from_its_own() {
    thread::spawn(fixture::start_thread).join().unwrap();
}

#[test]
fn reports_a_library_thread_whose_parent_has_ended() {
    let report = report_of(&["starts_a_library_thread_from_its_own"], "")
        .1
        .unwrap();
    assert!(
        report.contains("fixture/src/lib.rs:10 by starts_a_library_thread_from_its_own"),
        "{report}"
    );
}

#[test]
#[ignore = "drops a worker"]
fn drops_a_worker() {
    drop(fixture::Worker::start());
}

#[test]
#[ignore = "drops a worker"]
fn drops_another_worker() {
    drop(fixture::Worker::start());
}

unsafe extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn alarm(seconds: u32) -> u32;
    fn exit(code: i32) -> !;
}

/// Runs right after the two above, whose threads are about to end. The child has only this thread.
#[test]
#[ignore = "forks"]
fn forks_meanwhile() {
    let mut status = 0;
    unsafe {
        let child = fork();
        if child == 0 {
            exit(7);
        }
        assert_eq!(waitpid(child, &mut status, 0), child);
    }
    assert_eq!(status >> 8, 7);
}

/// Another thread is likely to be inside of `pthread_create` whenever this one forks.
#[test]
#[ignore = "forks"]
fn forks_children_that_start_threads() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let busy = thread::spawn(|| {
        while !DONE.load(Relaxed) {
            thread::spawn(|| {}).join().unwrap();
        }
    });
    for _ in 0..300 {
        let mut status = 0;
        unsafe {
            let child = fork();
            if child == 0 {
                alarm(5);
                exit(if thread::spawn(|| 7).join().is_ok_and(|code| code == 7) {
                    7
                } else {
                    1
                });
            }
            assert_eq!(waitpid(child, &mut status, 0), child);
        }
        assert_eq!(status, 7 << 8, "14 is the alarm");
    }
    DONE.store(true, Relaxed);
    busy.join().unwrap();
}

#[test]
#[ignore = "drops a runtime"]
fn drops_a_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    runtime.block_on(async { tokio::task::spawn_blocking(|| {}).await.unwrap() });
}

#[test]
#[ignore = "panics in a thread"]
fn joins_a_thread_that_panics() {
    thread::spawn(|| panic!("on purpose")).join().unwrap_err();
}

#[test]
fn accepts_threads_that_end_with_the_test() {
    assert_eq!(
        report_of(&["drops_a_runtime", "joins_a_thread_that_panics"], ""),
        (false, None)
    );
}

/// On a busy machine the last of them may still be mentioned, but it must not fail the run.
#[test]
fn waits_for_threads_that_end_soon() {
    assert!(!report_of(&["drops_a_worker", "drops_another_worker"], "").0);
}
