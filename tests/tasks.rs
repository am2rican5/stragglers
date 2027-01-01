#![cfg(feature = "tokio")]

use std::sync::Arc;
use std::time::Duration;

use stragglers::__private::{Options, run};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::sleep;

#[stragglers::test]
#[should_panic(expected = "1 spawned at fixture/src/lib.rs:")]
async fn fails_when_a_library_task_outlives_the_test() {
    fixture::start();
}

#[stragglers::test]
async fn passes_when_the_test_leaves_its_own_server_running() {
    tokio::spawn(async {
        fixture::start();
        std::future::pending::<()>().await;
    });
    tokio::task::yield_now().await;
}

/// nodedb-cluster: the test's own task owns what a task of the library works for.
#[stragglers::test]
async fn passes_when_the_tests_own_server_keeps_a_library_task_alive() {
    let owner = fixture::start_owned();
    tokio::spawn(async move {
        std::future::pending::<()>().await;
        drop(owner);
    });
}

#[stragglers::test]
async fn passes_when_a_library_task_ends_with_its_owner() {
    drop(fixture::start_owned());
}

/// lambda_runtime: the mock server only runs on because of the connection that the library leaves.
#[stragglers::test]
#[should_panic(expected = "1 spawned at fixture/src/lib.rs:5:5, started from tests/tasks.rs:")]
async fn reports_an_orphan_next_to_a_running_server() {
    tokio::spawn(std::future::pending::<()>());
    let client = tokio::spawn(async {
        fixture::start();
        std::future::pending::<()>().await;
    });
    tokio::task::yield_now().await;
    client.abort();
}

/// The test's own task is about to end, and then nothing excuses the other one.
#[stragglers::test]
#[should_panic(expected = "1 spawned at fixture/src/lib.rs:")]
async fn waits_for_the_tests_own_tasks_to_end() {
    tokio::spawn(sleep(Duration::from_millis(20)));
    fixture::start();
}

#[stragglers::test(check_test_tasks = true)]
#[should_panic(expected = "1 spawned at fixture/src/lib.rs:")]
async fn reports_library_tasks_next_to_a_running_server_on_request() {
    tokio::spawn(std::future::pending::<()>());
    fixture::start();
}

/// madsim: the test's own task has ended, but not what the library started for it.
#[stragglers::test]
#[should_panic(expected = "1 spawned at fixture/src/lib.rs:5:5, started from tests/tasks.rs:")]
async fn fails_when_a_library_task_outlives_the_tests_own_task() {
    tokio::spawn(async { fixture::start() }).await.unwrap();
}

#[stragglers::test(ignore = "fixture/")]
async fn passes_when_the_library_is_listed() {
    fixture::start();
}

#[stragglers::test(check_test_tasks = true)]
#[should_panic(expected = "1 spawned at tests/tasks.rs:")]
async fn fails_when_a_cleanup_loop_never_ends() {
    tokio::spawn(async {
        let mut tick = tokio::time::interval(Duration::from_millis(5));
        loop {
            tick.tick().await;
        }
    });
}

/// ROCm/spur#491: cleanup removes the job but the accept loop keeps the listener open.
#[stragglers::test(check_test_tasks = true)]
#[should_panic(expected = "1 spawned at tests/tasks.rs:")]
async fn fails_when_an_accept_loop_outlives_its_job() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    tokio::spawn(async move { while listener.accept().await.is_ok() {} });
}

/// zeroclaw-labs/zeroclaw#5822: the consumer is gone, but the producer only notices on send.
#[test]
#[should_panic(expected = "1 spawned at tests/tasks.rs:")]
fn fails_when_a_producer_waits_for_a_response_nobody_wants() {
    let (_response, body) = oneshot::channel::<u8>();
    run(Options::default().check_test_tasks(true), async {
        let (tx, rx) = mpsc::channel(100);
        tokio::spawn(async move { tx.send(body.await).await });
        drop(rx);
    });
}

/// GreptimeDB: a frequently built struct starts a task and never stops it.
#[stragglers::test(flavor = "multi_thread", check_test_tasks = true)]
#[should_panic(expected = "3 spawned at tests/tasks.rs:")]
async fn counts_leaks_from_a_constructor() {
    for _ in 0..3 {
        tokio::spawn(std::future::pending::<()>());
    }
}

#[stragglers::test(flavor = "multi_thread", check_test_tasks = true)]
async fn passes_for_many_tasks_and_an_aborted_join_set() {
    let mut set = JoinSet::new();
    set.spawn(std::future::pending::<()>());
    for _ in 0..5_000 {
        tokio::spawn(async { tokio::spawn(tokio::task::yield_now()).await });
    }
}

/// bb8 and others: the task notices at its next tick that its owner is gone.
#[stragglers::test(check_test_tasks = true)]
async fn passes_when_a_task_ends_at_its_next_tick() {
    let owner = Arc::new(());
    let weak = Arc::downgrade(&owner);
    tokio::spawn(async move {
        while weak.upgrade().is_some() {
            sleep(Duration::from_secs(999)).await;
        }
    });
}

#[stragglers::test(start_paused = true, check_test_tasks = true)]
async fn passes_when_a_late_task_ends_with_time_already_paused() {
    tokio::spawn(sleep(Duration::from_secs(30)));
}

/// Paused time stands still while a blocking task runs; the check must not wait for it.
#[stragglers::test(check_test_tasks = true)]
#[should_panic(expected = "1 spawned at tests/tasks.rs:")]
async fn reports_in_time_while_a_blocking_task_runs() {
    tokio::spawn(sleep(Duration::from_secs(30)));
    tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(1500)));
}

#[stragglers::test]
async fn passes_test_results_through() -> Result<(), std::num::ParseIntError> {
    let n: u8 = tokio::spawn(async { "7".parse() }).await.unwrap()?;
    assert_eq!(n, 7);
    Ok(())
}

#[stragglers::test]
#[rstest::rstest]
#[case(1)]
#[case(2)]
async fn works_with_rstest_below_it(#[case] n: u64) {
    sleep(Duration::from_millis(n)).await;
}

#[stragglers::test(flavor = "local", check_test_tasks = true)]
#[should_panic(expected = "1 spawned at tests/tasks.rs:")]
async fn finds_leaks_on_a_local_runtime() {
    let shared = std::rc::Rc::new(());
    tokio::task::spawn_local(async move {
        std::future::pending::<()>().await;
        drop(shared);
    });
}

/// The server is left running on purpose, and so is everything it started.
#[stragglers::test(ignore = "tests/", check_test_tasks = true)]
async fn ignores_listed_tasks_and_their_children() {
    tokio::spawn(async {
        tokio::spawn(std::future::pending::<()>());
        std::future::pending::<()>().await;
    });
}

#[test]
fn names_the_task_that_started_a_leaked_one() {
    let report = std::panic::catch_unwind(|| {
        run(Options::default().check_test_tasks(true), async {
            tokio::spawn(async { drop(tokio::spawn(std::future::pending::<()>())) });
        });
    });
    let report = *report.unwrap_err().downcast::<String>().unwrap();
    let at = format!("tests/tasks.rs:{}", line!() - 4);
    assert!(
        report.ends_with(&format!("1 spawned at {at}:39, started from {at}:13")),
        "{report}"
    );
}

/// As for `#[tokio::test]`, which takes as many as there are processors.
#[stragglers::test(flavor = "multi_thread")]
async fn has_as_many_workers_as_tokio() {
    let tokio = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    assert_eq!(
        tokio::runtime::Handle::current().metrics().num_workers(),
        tokio.metrics().num_workers()
    );
    tokio.shutdown_background();
}

#[stragglers::test(flavor = "multi_thread", worker_threads = 3)]
async fn has_as_many_workers_as_asked_for() {
    assert_eq!(tokio::runtime::Handle::current().metrics().num_workers(), 3);
}
