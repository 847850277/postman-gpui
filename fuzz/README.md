# Flow parser fuzzing

The `smoke` target passes valid UTF-8 to `postman_flow::multi::parse_versioned_document`
with HTTP and SQL enabled. It skips invalid UTF-8 and accepts ordinary parse
errors. Panics and resource failures reach libFuzzer. No flow is executed.

## Setup

Run these commands from the repository root. The main workspace uses the
stable toolchain pinned in [rust-toolchain.toml](../rust-toolchain.toml).
The `+nightly` override applies only to the commands that specify it.
The standalone `fuzz/` workspace uses its own manifest, lockfile and build
outputs. Commit fuzz dependency updates in `fuzz/Cargo.lock`.

```sh
rustup toolchain install nightly
cargo install cargo-fuzz --locked
cargo +nightly fuzz list
```

## Bounded runs

libFuzzer writes new inputs to the first corpus directory. Both examples
put the ignored `fuzz/target/corpus/smoke/` directory first and read the
checked-in seeds from `fuzz/corpus/smoke/` without writing to it.

```sh
mkdir -p fuzz/target/corpus/smoke
cargo +nightly fuzz run smoke fuzz/target/corpus/smoke fuzz/corpus/smoke -- \
  -runs=1000
cargo +nightly fuzz run smoke fuzz/target/corpus/smoke fuzz/corpus/smoke -- \
  -dict=fuzz/dict/flow.dict -max_total_time=60 \
  -max_len=65536 -timeout=5 -rss_limit_mb=2048
```

The second run budgets 60 seconds overall, 64 KiB per input, 5 seconds per
input and 2 GiB of resident memory. Adjust these limits to suit the machine.

The checked-in corpus includes two HTTPBingo v1 examples
from `crates/postman-flow/examples/flows/`, a mixed HTTP/SQL v2 document, a
Unicode `get` expression and a deliberately truncated YAML sequence.

Review `git status --short --untracked-files=all fuzz/` before staging.
Commit only small, named seeds that exercise distinct cases. Leave generated
hash-named files and crash artifacts out of commits.

## Replay and minimize a crash

Replace the example path with the artifact reported by libFuzzer.

```sh
artifact=fuzz/artifacts/smoke/crash-EXAMPLE
cargo +nightly fuzz run smoke "$artifact"
cargo +nightly fuzz tmin smoke "$artifact"
```

Replay the minimized input to confirm the same failure. Add a deterministic
`#[test]` under the owning crate's `tests/` directory and verify it fails before
the fix and passes afterward with stable `cargo test`. Regression tests should
run without nightly or libFuzzer.
