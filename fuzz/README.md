# Flow parser fuzzing

The `smoke` target parses versioned documents with HTTP and SQL enabled.
`versioned_document` also checks canonical YAML, static compilation and
editor schemas. `file_includes` composes a virtual workspace before parsing
and compiling the result. The expression targets work directly on individual fields.
`sql_policy` compiles SQL against metadata. `sensitive_values` runs a fixed
in-memory kernel fixture to inspect sanitized outputs and events. No target
executes SQL, opens files referenced by a body, sends requests or connects
to a database. Invalid UTF-8 is skipped. Ordinary parse and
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

## SQL policy and sensitive values

`sql_policy` takes up to 256 UTF-8 bytes of SQL. The optional first line
`-- named`, `-- one` or `-- two` supplies a named `id` or one or two positional
bindings. Each input goes through both SQLite and MySQL compilation. A
rejection is normal. Tightening the catalog or step policy must never admit
a previously denied operation. Read-only mode and default-deny write mode
must agree on query acceptance.

The first byte also selects a known write, quoting style, qualification,
identifier case and predicate. A checksum selects permissions on `Items`
and `App.Items`. The expected result follows from those choices before the
SQL is rendered. Checks include upserts, missing predicates, the intersection
of step and catalog policies and a second statement appended to each write.
Stable tests pin diagnostic codes for the named seeds.

`sensitive_values` takes up to 512 UTF-8 bytes. Its optional first line selects
an SQL result case (`public`, `alias`, `credential`, `export_assert`, `profile`,
`expectation`, `empty`, `missing`, `projection`, `assert`) or forces a partial
kernel report (`partial`).
The payload varies a synthetic canary, up to six expression transformations,
input sensitivity sources, parameter style, dialect and projection. Unrecognized
labels still exercise the default sensitive binding. In-memory rows pass
through SQL assertions and exports. The `alias` case marks a scalar export as
sensitive and `credential` relies on the name `access_token` alone. Both check
that echoes are masked while counts stay visible. The `export_assert` case
checks failure redaction with public bindings and a private export. The
`public` case checks that every projection stays visible. Successful cases
verify the full set of outputs and their raw values.
The fixed v2 flow uses only the kernel's
`iteration_outcome` step and an HTTP transport that panics on use.

The canary must stay out of diagnostics, inspection snapshots, debug text
and sanitized event and output JSON. A public label must stay visible. The
explicit raw accessors `to_json()` and `to_typed_json()` confirm the underlying
value survived. A fallback can retain sensitivity even when its raw text is
public. Use synthetic data only.

```sh
(
  set -e
  cargo test --locked --manifest-path fuzz/Cargo.toml --lib
  cargo test --locked -p sql-flow --lib -- compiler::tests values::tests
  for target in sql_policy sensitive_values; do
    case "$target" in
      sql_policy) limit=256; dict=sql ;;
      sensitive_values) limit=512; dict=sensitive ;;
    esac
    mkdir -p "fuzz/target/corpus/$target"
    cargo +nightly fuzz run "$target" "fuzz/corpus/$target/"* -- \
      -dict="fuzz/dict/$dict.dict" -runs=1 -max_len="$limit" -timeout=10 -rss_limit_mb=2048
    cargo +nightly fuzz run "$target" "fuzz/target/corpus/$target" "fuzz/corpus/$target" -- \
      -dict="fuzz/dict/$dict.dict" -seed=302 -runs=1000 -max_total_time=60 \
      -max_len="$limit" -timeout=10 -rss_limit_mb=2048
  done
)
```

## Bounded document runs

### Versioned documents

`versioned_document` reads a complete UTF-8 YAML or JSON document. It writes
even unfinished drafts and re-parses every successful write. It compares
schema versions, ordered nested steps, typed values and editor layout.
It compiles both forms under `ALL`, `HTTP`, `SQL` and `NONE`, comparing
success or failure and the public plan metadata. SQL metadata comes from
credential-free document declarations. The target never expands includes.

The target checks canonical documents against the HTTP v1 schema or the
selected v2 schemas from `multi_flow_schema_json`. It compares all-domain
validation with the checked-in editor union, following
[`versioned_schema.rs`](../crates/postman-flow/tests/versioned_schema.rs).
Validators are cached, with file and network resolution disabled.

An empty step list or numeric URL can be saved as a draft but fails
structural validation. Missing inputs, invalid constant JSON templates
and writes denied by SQL policy can pass structural validation and still
fail compilation. The v1 schema checks the entire API catalog, while the
compiler checks only referenced APIs. A v1 flow with a blank parameter
name in an unused API can therefore compile when HTTP is enabled. For v2
flows that compile with all domains, the restricted schemas and compiler
must agree on which domain selections support them.

```sh
cargo test --manifest-path fuzz/Cargo.toml --locked --lib
mkdir -p fuzz/target/corpus/versioned_document
cargo +nightly fuzz run versioned_document fuzz/target/corpus/versioned_document \
  fuzz/corpus/versioned_document fuzz/corpus/smoke -- \
  -dict=fuzz/dict/flow.dict -runs=100 -max_total_time=60 \
  -max_len=2097153 -timeout=10 -rss_limit_mb=2048
```

The first directory collects generated inputs. The next two supply the
HTTPBingo examples, the mixed API/SQL verification flow and smaller fixtures
for loops, expressions, YAML tags, aliases, duplicates and numeric limits.
The byte cap admits the first byte beyond 2 MiB. Larger inputs are skipped
intact. The run allows 60 seconds overall, 10 seconds per input and 2 GiB
of resident memory. Stable tests generate the full-size boundary cases
and check the 96-level nesting limit, including expansion during writing.

### File includes

`file_includes` takes a UTF-8 graph. The first line selects the entry by
name. Each `--- file <name>` line starts a file whose contents extend up to
the newline before the next header or the end of the input. File order is
independent of include order. For example, this graph produces step `p_check`.

```text
entry.yml
--- file part.yml
flow: {steps: [{id: check, kind: iteration_outcome}]}
--- file entry.yml
schema_version: 2
flow: {name: demo, steps: [{include: part.yml, prefix: p}]}
```

The framing belongs only to the fuzz target. Without a file header the
entire input becomes `entry.yml`. Adjacent headers represent an empty
file. Each header ends with LF or CRLF, including the last header.
The target accepts up to 64 unique files, 512 bytes per name and
2 MiB plus 64 KiB for the whole input. The extra space allows framing
and over-limit sources. The target skips malformed headers, control
characters in names, duplicate keys and oversized inputs. Paths reach
`FileLoader::from_memory` unchanged, so the production path checks run
before any lookup.

The target uses the regular loader, versioned parser and static compiler.
It checks the reported file and field against the original location of
the parser or compiler path. For compiler-only subfields it checks the
nearest recorded parent and preserves the remaining path. A compiled merge
must load unchanged without access to the original fragments. Stable tests
exercise both sides of the 16-file depth, 64-load and 2 MiB source limits.
They generate large inputs in memory to check the 2 MiB merge limit,
inline expansion and prefix growth.

The [graph corpus](corpus/file_includes/) includes `diamond.graph` from
the [split example](../crates/postman-flow/examples/includes/), nested
prefixes, loop bindings and v1 API templates. Error cases cover cycles,
invalid paths, schema conflicts, name collisions and diagnostics inside
prefixed steps. The `dotted_layout.graph` regression checks that adding a
node named `p_a.x` preserves the original file and field for the invalid
x coordinate of `p_a`. Replay the fixed graphs first, then use an ignored output
directory for mutations.

```sh
cargo test --locked --manifest-path fuzz/Cargo.toml --lib includes::
cargo test --locked -p postman-flow --all-features --test file_includes
cargo +nightly fuzz run file_includes fuzz/corpus/file_includes/*.graph -- \
  -dict=fuzz/dict/flow.dict -runs=1 -max_len=2162688 -timeout=10 -rss_limit_mb=2048
mkdir -p fuzz/target/corpus/file_includes
cargo +nightly fuzz run file_includes fuzz/target/corpus/file_includes \
  fuzz/corpus/file_includes -- -dict=fuzz/dict/flow.dict -seed=301 \
  -runs=1000 -max_total_time=60 -max_len=2162688 -timeout=10 -rss_limit_mb=2048
```

### Parser smoke test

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
