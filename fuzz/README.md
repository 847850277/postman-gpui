# Flow parser fuzzing

The `smoke` target parses versioned documents with HTTP and SQL enabled.
`versioned_document` also checks canonical YAML, static compilation and
editor schemas. `file_includes` composes a virtual workspace before parsing
and compiling the result. The expression targets work directly on individual fields.
`sql_policy` compiles SQL against metadata. `sensitive_values` runs a fixed
in-memory kernel fixture to inspect sanitized outputs and events. No target
executes SQL, opens files referenced by a body, sends requests or connects
to a database. Invalid UTF-8 is skipped. The differential targets fail on
unexpected errors as well as wrong answers. Panics and failed assertions
reach libFuzzer.

## Setup

Run these commands from the repository root. The main workspace uses the
stable toolchain pinned in [rust-toolchain.toml](../rust-toolchain.toml).
The `+nightly` override applies only to the commands that specify it.
The standalone `fuzz/` workspace uses its own manifest, lockfile and build
outputs. Commit fuzz dependency updates in `fuzz/Cargo.lock`.

```sh
rustup toolchain install nightly
cargo +nightly install cargo-fuzz --version 0.13.2 --locked
cargo +nightly fuzz list
```

## On-demand fuzzing CI

Open **Actions → Fuzzing → Run workflow**. Set `target` to one name below
or leave `all` to run every `[[bin]]` in [Cargo.toml](Cargo.toml). Set
`seconds` to an integer from 1 to 900 **per target** (default 300).
For a quick check, select `smoke` and 30 seconds. Check the discovery job's
matrix, then look for `-max_total_time=30`, the dictionary size, the seed
corpus count and the final run count in the target job.

The [workflow](../.github/workflows/fuzz.yml) also supports an opt-in nightly
run. Set the repository Actions variable `FUZZ_NIGHTLY` to `true` for the full
matrix at 01:00 UTC (09:00 UTC+8) daily with the default budget. Unset it to
skip scheduled jobs. Pull requests, pushes and releases never trigger or depend
on fuzzing.

Each Ubuntu job builds one target in `fuzz/` using `nightly-2026-10-01` and
`cargo-fuzz` 0.13.2. The 60-minute job limit includes installation and build.
libFuzzer writes mutations to `fuzz/target/corpus/<target>/` and reads seeds
from `fuzz/corpus/<target>/`. `versioned_document` also reads `corpus/smoke/`.
Time limits below are in seconds and input lengths are in bytes.

| Target | Default `-max_total_time` | `-max_len` | `-timeout` | `-rss_limit_mb` | Dictionary in `fuzz/dict/` |
| --- | ---: | ---: | ---: | ---: | --- |
| `smoke` | 300 | 65536 | 5 | 2048 | `flow.dict` |
| `versioned_document` | 300 | 2097153 | 10 | 2048 | `flow.dict` |
| `file_includes` | 300 | 2162688 | 10 | 2048 | `flow.dict` |
| `sql_policy` | 300 | 256 | 10 | 2048 | `sql.dict` |
| `sensitive_values` | 300 | 512 | 10 | 2048 | `sensitive.dict` |
| `calc` | 300 | 65537 | 5 | 2048 | — |
| `calc_differential` | 300 | 256 | 5 | 2048 | — |
| `typed_expression` | 300 | 8192 | 5 | 2048 | — |
| `http_condition` | 300 | 4096 | 5 | 2048 | — |
| `http_body` | 300 | 4096 | 5 | 2048 | — |
| `http_text` | 300 | 4096 | 5 | 2048 | — |
| `json_path` | 300 | 4096 | 5 | 2048 | — |
| `json_path_differential` | 300 | 256 | 5 | 2048 | — |

A failing job stays red while the rest of the matrix finishes. After a
campaign fails, CI uploads `fuzz-<target>-<run_attempt>` for 14 days.
Anyone signed in with read access to this public repository can download
the artifact. Its public files are a short `summary.txt` and
`reproduction.json` with the revision, tool versions, command, seed, budgets,
exit status, watchdog details, failure category and reproduction commands.
If version detection fails, check `version_errors`, `toolchain` and
`expected_cargo_fuzz_version` against the workflow at that revision.

Preview the matrix and run the offline checks on Linux with Python 3.11+
and OpenSSL 3. The checks create a disposable encryption key and use simulated
Rust tools. They run separately from release tests.

```sh
python3 scripts/fuzz_ci.py matrix
python3 scripts/fuzz_ci.py matrix --target smoke --seconds 30
python3 -m unittest discover -s scripts/tests -p fuzz_ci_checks.py -v
```

### Protecting failure evidence

No key is needed to start a campaign. Check `evidence_mode` before replaying.

- `metadata_only` is the CI default. Without a certificate, or if encryption
  fails, CI uploads only the two public files. `evidence_note` explains why.
  Use the seeded campaign command to try to regenerate the failure locally.
  Timing, scheduling and the starting corpus can affect reproduction.
- `encrypted` adds `evidence.tar.gz.enc` with a bounded `fuzz.log` and
  selected inputs from this invocation. CI assigns names such as `crash-1`
  inside the archive so raw filenames stay private.
- `local` keeps plaintext in `fuzz/target/fuzz-ci/<target>/`. This directory
  is cleared on each run of that target. Save any evidence you need first.
  The helper leaves the original `fuzz/artifacts/<target>/` files intact.
  Pass `--ci` to exercise the public artifact policy locally. GitHub Actions
  always uses that policy.

Local staging and encrypted archives use the same limits. After the run the
helper reads at most 4 MiB of the log for classification and retention.
Longer logs keep the beginning and end with a truncation marker.
`log_bytes` records the original size and `log_truncated` indicates a gap.
The temporary log can grow larger on disk during execution.

The helper keeps up to 8 new or overwritten inputs totaling at most 16 MiB.
It considers `crash-*`, `timeout-*`, `oom-*` and `leak-*` before `slow-unit-*`.
It skips an input entirely if it exceeds the remaining budget.
`omitted_input_count` counts all detected inputs absent from the evidence,
including those withheld in `metadata_only` mode. If no confirmed input was
retained, use the seeded campaign command in `reproduction_commands`.

For a local 30-second run on Linux, install the pinned tools from the
[playbook](#crash-to-regression-test-playbook), then run from the repository root.

```sh
(
  cd fuzz &&
  cargo +nightly-2026-10-01 fuzz build --fuzz-dir . smoke &&
  python3 ../scripts/fuzz_ci.py run --target smoke --seconds 30 --toolchain nightly-2026-10-01
)
```

To enable encrypted evidence, generate an RSA key and a self-signed X.509
certificate on a maintainer machine in a private directory outside the
checkout. Choose a strong passphrase when prompted.

```sh
umask 077
openssl req -x509 -newkey rsa:3072 -days 365 -subj '/CN=Fuzz evidence' \
  -keyout maintainer.key -out recipient.pem
openssl x509 -in recipient.pem -noout -fingerprint -sha256
```

Verify the fingerprint with the intended recipient. Set the repository
Actions **variable** `FUZZ_ARTIFACT_PUBLIC_KEY` to the full multiline
contents of `recipient.pem`, including the certificate delimiters. Keep
`maintainer.key` and its passphrase off GitHub and the runners. Preserve old
keys until their artifacts expire. OpenSSL CMS uses AES-256-GCM for the
archive and RSA-OAEP with SHA-256 for its key.

After downloading and unzipping the artifact, decrypt in a fresh private
directory. Set the two paths to your own certificate and private key.

```sh
umask 077
openssl cms -decrypt -binary -inform DER -in evidence.tar.gz.enc \
  -recip /private/recipient.pem -inkey /private/maintainer.key \
  -out evidence.tar.gz && tar -tvzf evidence.tar.gz
```

Only extract after successful decryption. Inspect the listing for unexpected
paths, links or file types. For example, from a clean checkout of the recorded
revision, substitute the actual target and archive path.

```sh
target=smoke
mkdir -p "fuzz/artifacts/$target"
tar -xzf /private/evidence.tar.gz -C "fuzz/artifacts/$target" --keep-old-files
```

Treat inputs and logs as untrusted. Logs can include the input as text, hex
or Base64. Share potential security findings privately with maintainers
through an agreed confidential channel. Coordinate the fix and disclosure
before posting any sanitized reproducer or regression test publicly.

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

## Differential and metamorphic checks

Select `calc_differential` or `json_path_differential` in the on-demand
workflow. Both read at most 256 UTF-8 bytes. The harness skips malformed
instructions and out-of-domain cases before comparison. It checks the
original and each applicable transformation against the same independent
expectation. A parse failure on a generated input always fails the check.
Failure messages include the original UTF-8 instructions as an escaped
`input` string, including any trailing line endings.

### Arithmetic

The [arithmetic seeds](corpus/calc_differential/) are whitespace-separated
postfix programs. Each must produce one tree of at most 63 nodes and 10 levels.
Unsigned literals, variables, unary `pos` and `neg`, and binary `+`, `-` and
`*` render to infix expressions of at most 1024 bytes. The reference walks
the tree using checked `i128` arithmetic. It checks every intermediate,
including values later cancelled by subtraction or multiplication by zero.

- Legacy f64 admits only integers from −2⁵³ through 2⁵³. The
  `legacy_limit.txt` seed reaches the upper bound. The reference tracks
  the sign of zero at every operation and compares the final f64 bits.
  In `signed_zero.txt`, `x=0 x neg 0 + 1 neg *` gives `-0.0` even after
  swapping the operands of both addition and multiplication.
- Decimal uses precision 18 and division scale 6. The reference counts
  millionths, admits at most six fractional places and requires each scaled
  coefficient to have at most 18 digits. It rejects products that would
  require rounding. In `fixed.txt`, `0.1 0.2 +` must give exactly `0.3`.
- Default bindings are `x = 7`, `x1 = -2`, `茶 = 5` and `q` for the quoted name
  `` x`rate `` with value 3. An optional first token sets `x` to a signed 32-bit
  integer. In `binding.txt`, `x=-5 x 0.025 *` must give `-0.125` in decimal mode.
  The `?` instruction in `unbound.txt` must yield the lookup error for
  `missing` in both modes.

| Transformation | Precondition and example |
| --- | --- |
| Group and pad | Insert parentheses around existing subtrees and whitespace only at token boundaries. In `precedence.txt`, `2 + 3 * 4` and `(2 + (3 * 4))` must both give 14. |
| Swap operands | Only swap addition and multiplication on successful, exact trees with pure lookups. The same seed gives `4 * 3 + 2`. No reassociation is assumed. |
| Rename | When `x` occurs, move its binding and all its variable nodes to the unused name `fresh`. In `rename.txt` the quoted name, `x1` and `茶` stay intact and the result stays 47. |

Stable negative controls check for a wrong answer of 20 in the precedence
example, a lost negative zero and a parse error in place of a lookup error.

### JsonPath

The [path seeds](corpus/json_path_differential/) specify a leaf followed by
up to 12 slash-separated segments. Keys are nonempty and exclude
`.`, `[`, `]`, `*` and `?`. A leading `#` denotes an array index from 0 to 7.
The path renders to at most 257 bytes. The fixture wraps the leaf in
objects and arrays of at most nine elements. The leaves `object`, `array`,
`numeric_object` and `null` produce `{"id":42}`, `["a"]`, `{"0":"a"}` and
JSON null respectively. `missing` omits the last key or index used to
build the fixture and requires at least one such segment. Other text
produces a string.

An optional `//` starts a nonempty suffix used only for the query. The
12-segment limit covers both parts together. For example, `null/a//b`
queries `$.a.b` on `{"a":null}` and `text/a//#0` queries `$.a[0]` on
`{"a":"text"}`.

| Seed | Instructions | Query | Fixture |
| --- | --- | --- | --- |
| `key_on_array.txt` | `array//0` | `$.0` | `["a"]` |
| `index_on_object.txt` | `numeric_object//#0` | `$[0]` | `{"0":"a"}` |
| `missing_parent.txt` | `missing/a//b` | `$.a.b` | `{}` |

Direct traversal with `Value::get` determines the outcome before compilation.
At `$.茶.🍵[1]`, `null.txt` must resolve to null and `missing_index.txt`
must fail during resolution.

The sibling transformation needs an existing object at the first key's
parent and an unused sibling name distinct from the requested key, even
on a miss. In `nested.txt` this keeps `$[1].items[2].id` equal to `"hello"`
without moving any array elements. Stable tests check both documents
passed to the resolver and catch a wrong second answer or a mix-up
between a missing path and JSON null.

### Bounded runs and replay

Run the stable checks, replay all named inputs and then mutate them for up to
30 seconds or 100,000 executions per target. The first directory is disposable.

```sh
(
  set -e
  cargo test --locked --manifest-path fuzz/Cargo.toml --lib differential
  for target in calc_differential json_path_differential; do
    mkdir -p "fuzz/target/corpus/$target"
    cargo +nightly fuzz run "$target" "fuzz/corpus/$target/"*.txt -- \
      -runs=1 -max_len=256 -timeout=5 -rss_limit_mb=2048
    cargo +nightly fuzz run "$target" "fuzz/target/corpus/$target" "fuzz/corpus/$target" -- \
      -seed=308 -runs=100000 -max_total_time=30 -max_len=256 -timeout=5 -rss_limit_mb=2048
  done
)
```

Replay one case by passing its file directly. For a failure, replace the
seed with the matching file under `fuzz/artifacts/<target>/`.

```sh
cargo +nightly fuzz run calc_differential fuzz/corpus/calc_differential/precedence.txt
cargo +nightly fuzz run json_path_differential fuzz/corpus/json_path_differential/null.txt
```

Follow the [regression playbook](#crash-to-regression-test-playbook) for
confirmed engine discrepancies. Reduce the case to a stable test in
`common-flow` or `http-flow` without the generator or libFuzzer.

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

## Crash-to-regression-test playbook

These command templates run from the repository root. Substitute the target,
input path, package and integration test file stem. The short local run writes
to the default corpus, so use the scratch directories above for longer runs.

```sh
cargo +nightly fuzz run <target> -- -max_total_time=300
cargo +nightly fuzz run <target> <artifact>
cargo +nightly fuzz tmin <target> <artifact>
cargo test --locked -p <crate> --test <regression-test>
```

1. **Identify the finding.** Download the failed job's artifact. Read
   `target`, `commit_sha` and `evidence_mode` in `reproduction.json`. Use a
   clean checkout of that revision. For encrypted evidence, follow
   [the decryption instructions](#protecting-failure-evidence) and extract
   the inputs into `fuzz/artifacts/<target>/`.
2. **Reproduce it.** Install the recorded Rust toolchain and cargo-fuzz
   version. Review and run the matching `reproduction_commands` entry from
   the repository root in a subshell. If there is no confirmed input,
   the command builds the target first and then starts the timed Python
   runner with the recorded seed. A `slow-unit-*` file is a timing sample
   and may be unrelated to the failure. Compare the panic location, assertion
   or sanitizer report with `fuzz.log` when available. For the current CI pins,
   install with

   ```sh
   rustup toolchain install nightly-2026-10-01 --profile minimal
   cargo +nightly-2026-10-01 install cargo-fuzz --version 0.13.2 --locked
   ```

3. **Minimize the input.** Keep the original. For repeatable crashes, run
   `cargo +nightly fuzz tmin <target> <artifact>` with the recorded dated
   nightly in place of `+nightly`. Keep the same per-input limits. Use the
   minimized path reported by cargo-fuzz.
4. **Check the signature.** Replay the minimized file with the same flags.
   Check that it triggers the same invariant or stack trace on repeated runs.
   Discard reductions that only trigger a different panic or a parse error.
5. **Find the owner.** Follow the failing check in `fuzz/src/` to the
   production API. Strip away harness framing and rebuild the smallest
   deterministic call in the owning crate. For example, the
   [dotted layout graph](corpus/file_includes/dotted_layout.graph) reduces
   to two in-memory files and an assertion about diagnostic origins.
6. **Add a permanent test.** Put a named `#[test]` under
   `crates/<crate>/tests/`. Assert the expected result or diagnostic with a
   small inline value or a minimal fixture owned by the crate. See
   [file_includes.rs](../crates/postman-flow/tests/file_includes.rs).
   The test must run with ordinary stable `cargo test` without the fuzz
   package, nightly, libFuzzer, network services or generated files.
7. **Prove the fix.** Run the focused test on the pinned stable workspace
   before the fix and confirm it fails for the expected reason. Apply the
   fix and run the identical command again. For the example above, use

   ```sh
   cargo test --locked -p postman-flow --test file_includes -- \
     prefixed_coordinates_and_dotted_node_ids_have_distinct_origins
   ```

8. **Check for regressions.** Replay both inputs, repeat the affected
   bounded fuzz run with its seeds and dictionary, then run the relevant
   stable checks. For the example, run

   ```sh
   cargo test --locked -p postman-flow --all-features
   cargo clippy --locked -p postman-flow --all-targets --all-features -- -D warnings
   ```

### Timeouts and memory failures

- **Timeout.** Reaching `-max_total_time` normally ends a successful run.
  Replay a `timeout-*` input alone under the recorded `-timeout` on an idle
  machine. Repeat with a modestly higher limit to distinguish slow progress
  from a hang. On Linux the outer watchdog sends SIGTERM to the process
  group 60 seconds after the campaign budget, then SIGKILL if any member
  remains after 15 more seconds. Check `watchdog_triggered` and
  `watchdog_signal`. These interventions return 124 and 137 respectively.
  `process_returncode` records the leader's actual result, which can differ
  if only a descendant needed SIGKILL. An external 137 alone cannot identify
  a timeout or OOM.
- **Interrupted run.** Sending SIGINT (Ctrl+C) or SIGTERM to the Python
  launcher during a campaign starts the same group cleanup. The launcher
  records `interrupted_by` and exits with 130 or 143 respectively. These
  interruptions leave `watchdog_triggered` false.
- **Incomplete cleanup.** The helper waits up to 5 seconds after SIGKILL.
  If `cleanup_incomplete` is true, check for surviving processes before
  retrying. The helper skips log and input inspection and writes only
  metadata and a summary. Unavailable counts and the exit status of an
  unreaped leader are `null`. A Linux environment that denies
  `PR_SET_CHILD_SUBREAPER` stops the run before the target starts.
- **Out of memory.** Replay `oom-*` in a fresh process with the same
  `-rss_limit_mb` and sanitizer. Compare peak RSS for one input and a
  seeded run after building. Check whether a single expansion or growth
  across iterations drives memory use. A killed process may leave no input.
- **Manual reduction.** If `tmin` cannot preserve the failure, remove chunks,
  rows or nesting levels while measuring time or peak RSS under fixed limits.
  Encode a deterministic size, depth or work bound in the stable test.
  Avoid timing assertions and tests that deliberately exhaust memory.

Keep a seed in `fuzz/corpus/<target>/` only when it adds distinct coverage.
Use a descriptive name, replace private values with synthetic data and replay
the cleaned input. Stage only that file and the intended test and fix.
Exclude hash-named mutations, raw artifacts, logs, credentials and user data.
