//! The report comes when a test process ends, so each case runs in a process of its own.
#![cfg(unix)]

use std::process::Command;
use std::thread;
use std::time::Duration;

stragglers::watch!();

/// Runs one ignored test of this file. Returns the report if the run failed because of one.
fn report_of(test: &str) -> Option<String> {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--ignored", "--exact", "--test-threads=2", test]);
    // As a script would leave it that passes the variable on.
    let output = command.env("STRAGGLERS_LOG", "").output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("1 passed; 0 failed"), "{stdout}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    let report = stderr.split_once("panics in threads and tasks that their tests did not notice:");
    assert_eq!(
        output.status.code() == Some(101),
        report.is_some(),
        "{stderr}"
    );
    report.map(|(_, panics)| panics.trim().to_owned())
}

/// The location of the panic in the test of that name, which is on a line with `assert_eq!`.
fn panic_in(test: &str) -> String {
    let source = include_str!("panics.rs").lines().enumerate();
    let mut body = source.skip_while(|(_, line)| !line.contains(&format!("fn {test}(")));
    let (index, _) = body.find(|(_, line)| line.contains("assert_eq!")).unwrap();
    format!("tests/panics.rs:{} in {test}: assertion", index + 1)
}

fn one() -> i32 {
    std::hint::black_box(1)
}

#[test]
#[ignore = "hides a panic"]
fn drops_the_handle() {
    thread::spawn(|| assert_eq!(one(), 2, "wrong number"));
    thread::sleep(Duration::from_millis(100));
}

#[test]
fn reports_a_dropped_thread() {
    let report = report_of("drops_the_handle").unwrap();
    assert_eq!(
        report,
        format!(
            "1 at {} `left == right` failed: wrong number",
            panic_in("drops_the_handle")
        )
    );
}

/// `join_all` returns a `Vec`, which nobody has to look at.
#[tokio::test]
#[ignore = "hides a panic"]
async fn drops_the_results() {
    let tasks = (0..3).map(|_| tokio::spawn(async { assert_eq!(one(), 2) }));
    futures::future::join_all(tasks).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "hides a panic"]
async fn drops_the_results_of_workers() {
    let tasks = (0..3).map(|_| tokio::spawn(async { assert_eq!(one(), 2) }));
    futures::future::join_all(tasks).await;
}

#[test]
fn reports_dropped_task_results() {
    for test in ["drops_the_results", "drops_the_results_of_workers"] {
        let report = report_of(test).unwrap();
        assert!(
            report.starts_with(&format!("3 at {}", panic_in(test))),
            "{report}"
        );
    }
}

#[tokio::test]
#[ignore = "hides a panic"]
async fn breaks_a_library_task() {
    fixture::start_broken();
    tokio::task::yield_now().await;
}

#[test]
fn reports_a_library_task_that_calls_panic() {
    let report = report_of("breaks_a_library_task").unwrap();
    assert!(
        report.ends_with("in breaks_a_library_task: the worker is broken"),
        "{report}"
    );
}

/// Tests silence the panics they expect like this. Without the last line nothing is seen afterwards.
#[test]
#[ignore = "hides a panic"]
fn silences_panics_for_a_while() {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    std::panic::catch_unwind(|| assert_eq!(one() + 1, 1)).unwrap_err();
    std::panic::set_hook(hook);
    thread::spawn(|| assert_eq!(one(), 2)).thread().unpark();
    thread::sleep(Duration::from_millis(100));
}

#[test]
fn works_again_once_the_hook_is_restored() {
    let report = report_of("silences_panics_for_a_while").unwrap();
    assert!(
        report.starts_with("1 at ")
            && report.contains(" in silences_panics_for_a_while: assertion"),
        "{report}"
    );
}

#[test]
#[ignore = "provokes a panic"]
fn joins_the_thread() {
    thread::spawn(|| assert_eq!(one(), 2)).join().unwrap_err();
}

#[test]
#[ignore = "provokes a panic"]
fn catches_in_the_thread() {
    thread::spawn(|| assert!(std::panic::catch_unwind(|| assert_eq!(one(), 2)).is_err()));
    thread::sleep(Duration::from_millis(100));
}

#[tokio::test]
#[ignore = "provokes a panic"]
async fn panics_on_purpose() {
    tokio::spawn(async { panic!("on purpose") });
    thread::spawn(|| std::panic::panic_any(5));
    tokio::time::sleep(Duration::from_millis(100)).await;
}

#[test]
#[ignore = "provokes a panic"]
#[should_panic = "a scoped thread panicked"]
fn expects_a_panic_in_a_scope() {
    thread::scope(|scope| drop(scope.spawn(|| assert_eq!(one(), 2))));
}

#[tokio::test]
#[ignore = "provokes a panic"]
#[should_panic = "assertion"]
async fn expects_a_panic_of_a_task() {
    tokio::spawn(async { assert_eq!(one(), 2) }).await.unwrap();
}

#[test]
fn accepts_panics_that_somebody_handles() {
    let tests = [
        "joins_the_thread",
        "catches_in_the_thread",
        "panics_on_purpose",
        "expects_a_panic_in_a_scope",
        "expects_a_panic_of_a_task",
    ];
    for test in tests {
        assert_eq!(report_of(test), None, "{test}");
    }
}
