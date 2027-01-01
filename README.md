# stragglers

Finds what a Rust test leaves behind:

- **threads** that still run after the test that started them,
- **tokio tasks** that outlive their test,
- **panics** in threads and tasks that the test did not notice.

None of these fails a test on its own. A worker thread that nothing stops, or a failed `assert_eq!` in
a task whose `JoinHandle` was dropped, leaves the test green.

## Threads and panics

```sh
cargo add --dev stragglers
```

Add one line to the crate root of each test binary, at the end of `src/lib.rs` and in each file in
`tests/`. The tests stay as they are.

```rust
#[cfg(test)]
stragglers::watch!();
```

Once its tests are done, the test binary lists what it found and fails:

```text
threads still running after their tests:
  2 spawned at src/pool.rs:41 by tests::resizes, tests::runs_a_job

panics in threads and tasks that their tests did not notice:
  1 at src/worker.rs:88 in tests::retries: assertion `left == right` failed
```

| Finding | Fails the run |
|---|---|
| Threads from the same place, left by two or more tests | Yes, they pile up |
| Threads left by a single test | No, only mentioned: a pool that the process shares looks the same |
| Threads that test code started itself | No, not mentioned |
| A panic in a thread that was not joined, or in a task | Yes, unless it is a plain `panic!` in test code |
| Threads in a test binary without debug information | No, only mentioned |

Works with `cargo test` and with nextest, on Linux, macOS and other Unix systems. On Windows, and with
a statically linked glibc, an ignored test named `stragglers_is_off` shows that nothing is checked.

## Tokio tasks

```sh
cargo add --dev stragglers --features tokio
```

`#[stragglers::test]` takes the place of `#[tokio::test]` and fails a test whose tasks outlive it, on
every platform:

```rust
#[stragglers::test]
async fn stops_its_workers() {
    // ...
}
```

```text
tasks still running after the test:
  1 spawned at src/server.rs:120:9
```

This uses unstable parts of tokio, so it needs the following in `.cargo/config.toml`. Without the
feature it does not.

```toml
[build]
rustflags = ["--cfg", "tokio_unstable"]
```

It knows `flavor`, `worker_threads` and `start_paused` from `#[tokio::test]`, and two more arguments:

- `ignore = "some/path"` accepts tasks spawned from files whose path contains this.
- `check_test_tasks = true` also reports tasks that the test itself spawned, such as a mock server.

Tasks that end a little later are fine. On a `current_thread` runtime an hour of paused time passes
after the test, so a task that only notices at its next tick that it should stop is not reported. That
also means that **timers of leftover tasks fire** after the test.

## Settings

Environment variables for all tests. `[env]` in `.cargo/config.toml` is a good place for them.

- `STRAGGLERS_IGNORE`: parts of paths, separated by commas. Findings from files whose path contains one
  of them are accepted.
- `STRAGGLERS_LOG`: a file to which findings are added. Nothing fails because of them then, which helps
  to get an overview of a large project first.

## Limits

- Only tasks on the runtime of the test are seen, not those on a runtime that the library creates.
- Whether somebody awaited the `JoinHandle` of a task cannot be seen. A test that provokes a panic in a
  task of the library and checks the `JoinError` is reported. List the file in `STRAGGLERS_IGNORE`.
- Panics are not seen while a test has replaced the panic hook.
- Threads started by dynamically linked C libraries may not be seen.
- `watch!` puts its own `pthread_create` and `pthread_join` in front of those of the C library, in the
  test binary only. Starting a thread takes some tens of microseconds longer.
- A run that is about to fail because of threads first gives them 12 seconds to end.
- It reads backtraces, whose format Rust does not guarantee. The crate tests itself for that, and
  mentions panics that it cannot judge instead of guessing.

## Related

- `tokio::runtime::UnhandledPanic` ends a `current_thread` runtime when one of its tasks panics.
- [tokio-console](https://github.com/tokio-rs/console) shows the tasks of a running program.
- [goleak](https://github.com/uber-go/goleak) does for Go what this does for Rust.

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Contributions are licensed the same
way unless stated otherwise.
