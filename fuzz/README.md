# Flow parser fuzzing

The `smoke` target calls `postman_flow::multi::parse_versioned_document`
with HTTP and SQL enabled. The expression targets below work directly on
individual fields in memory.
No target executes a flow, opens files referenced by a body, sends requests
or connects to a database. Invalid UTF-8 is skipped. Ordinary parse and
evaluation errors are expected. Panics and failed assertions reach libFuzzer.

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

## Expression targets

Each target reads one complete UTF-8 input from its own `fuzz/corpus/<target>/`
directory. Inputs over the listed byte cap are skipped without truncation.

| Target | Bytes | Examples and checks |
| --- | ---: | --- |
| `calc` | 65537 | Legacy f64 and exact decimal arithmetic, UTF-8 identifier spans, escaped backticks, scale limits, division by zero and overflow |
| `typed_expression` | 8192 | Map a text template over local values, evaluate it with `ValueReference::constant_value` and round-trip the typed result |
| `http_condition` | 4096 | Optional conditions, nested Boolean operators and malformed operands |
| `http_body` | 4096 | Absent bodies, structured JSON and raw text with references |
| `http_text` | 4096 | Escaped Unicode literals, concatenation, coalescing and incomplete references |
| `json_path` | 4096 | Resolve compiled paths against a small object and array, including `$.茶.🍵[1]`, missing elements and oversized indices |

The three HTTP targets compare the parsed value with the result of writing
and parsing it again. This allows formatting changes and preserves types.
Blank text removes a condition or body. The field cap leaves room for
indentation in the pretty-printed JSON.

`calc` uses the default decimal context (38 significant digits, division
scale 18, half-even rounding). It binds `price` to 7, `zero` to 0 and other
names to −2, except that `missing` returns a lookup error. The cap admits
one byte beyond the parser's 64 KiB limit. The `depth.txt` and
`token_limit.txt` seeds reach 64 levels and 4096 tokens respectively.

For `typed_expression`, a single line is a literal row. With multiple lines
the first is a formula over `index` and `item`, followed by up to 32 rows
sharing the 100,000-operation budget. For example, `rows.txt` uses
`index+1` to number three Unicode strings.

Run the deterministic boundary checks on stable, then run each target
independently with a small input budget. The first corpus directory receives
generated inputs and the second supplies the checked-in examples.

```sh
(
  set -e
  cargo test --manifest-path fuzz/Cargo.toml --locked --lib
  for target in calc typed_expression http_condition http_body http_text json_path; do
    case "$target" in
      calc) limit=65537 ;;
      typed_expression) limit=8192 ;;
      *) limit=4096 ;;
    esac
    mkdir -p "fuzz/target/corpus/$target"
    cargo +nightly fuzz run "$target" "fuzz/target/corpus/$target" "fuzz/corpus/$target" -- \
      -runs=100 -max_len="$limit" -timeout=5 -rss_limit_mb=2048
  done
)
```

## Bounded document runs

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
