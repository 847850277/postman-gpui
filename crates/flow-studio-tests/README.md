# Portable Flow Studio source tests

Run `cargo test --locked -p flow-studio-tests` and
`cargo clippy --locked -p flow-studio-tests --all-targets -- -D warnings`.

This test-only workspace package compiles the actual document, model, event
projection, worker and shared regression sources under `src/app/postman_app/flows`.
The build script generates module paths for the current checkout; it does not
copy implementations, rewrite assertions or substitute a mock execution engine.
It needs no GPUI native window-system dependencies. Native interaction/rendering
tests remain in the desktop application's test suite.

The shared `execution/tests/results.rs` suite also runs here, covering typed
values, HTTP checks, nested loops, polling, bounded evidence retention and safe
copying. Its native keyboard/rendering tests live in `tests/native_results.rs`
and remain registered in the application suite. Common execution fixtures belong
in `tests/support.rs` so sibling test modules compile in both test targets.

Worker tests cover v1 cancellation, polling waits, a full mailbox, v2 cleanup,
SQL disposal, result classifications and sensitive inspection. During cooperative
cancellation the worker drains execution independently of UI capacity, retains at
most 64 additional projection messages, and drops resources before waiting to
deliver the completion acknowledgement. Cancelled runs retain partial evidence;
full cleanup execution does not depend on retaining every UI projection.
