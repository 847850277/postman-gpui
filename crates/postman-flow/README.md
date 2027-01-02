# postman-flow

Use **Flow DSL v2** (`schema_version: 2`) for HTTP workflows, including flows that never
use SQL. The desktop editor, [CLI](../postman-cli/README.md) and
[MCP server](../postman-flow-mcp/README.md) share the versioned compiler.

## HTTP workflows in v2

A request is a step with `kind: http`. This flow checks the response status, extracts a UUID
and returns it to the caller. It needs no datasource configuration.

```yaml
schema_version: 2
flow:
  name: uuid
  inputs:
    - {name: host, default: https://httpbingo.org}
  steps:
    - id: seed
      kind: http
      method: GET
      url: {concat: [{input: host}, /uuid]}
      checks: [{kind: status, equals: 200}]
      exports: [{name: id, path: $.uuid}]
  outputs:
    - {name: id, value: {step: seed, output: id}}
```

Save as `uuid.flow.yml` and run `postman-g check uuid.flow.yml` to parse and compile offline.
Use `postman-g run uuid.flow.yml` to send the request. The file suffix controls discovery.
The `schema_version` field selects the DSL, including in `.http.yml` files.

See [HTTP steps and inputs](#http-steps-and-inputs), [JSON bodies](#structured-json-bodies),
[loops](#bounded-iteration-and-polling) and [catalog calls](#api-catalog) for more examples.

## Running workflows

Check all eight [HTTPBingo examples](examples/flows/) from the repository root.
Only the last command contacts HTTPBingo. Use sample inputs only.

```sh
postman-g check crates/postman-flow/examples/flows/
cargo run --locked -p postman-flow --example run_yaml -- \
  crates/postman-flow/examples/flows/httpbingo_minimal.http.yml --check
postman-g run crates/postman-flow/examples/flows/httpbingo_catalog.http.yml --input client=hello
```

| v2 example | What it demonstrates |
| --- | --- |
| [httpbingo_minimal.http.yml](examples/flows/httpbingo_minimal.http.yml) | Extract a UUID and reuse it in a URL and JSON body. |
| [httpbingo_order_chain.http.yml](examples/flows/httpbingo_order_chain.http.yml) | Pass a token and order ID between requests. |
| [httpbingo_multi_hop.http.yml](examples/flows/httpbingo_multi_hop.http.yml) | Combine exports across five steps. |
| [httpbingo_dynamic_chain.http.yml](examples/flows/httpbingo_dynamic_chain.http.yml) | Generate independent IDs across eight steps. |
| [httpbingo_json_values.http.yml](examples/flows/httpbingo_json_values.http.yml) | Check escaping, Decimal strings, integers, nulls and nested values. |
| [httpbingo_catalog.http.yml](examples/flows/httpbingo_catalog.http.yml) | Bind an API parameter, return named outputs and save node positions. |
| [httpbingo_loops.http.yml](examples/flows/httpbingo_loops.http.yml) | Collect results and poll an idempotent endpoint. |
| [httpbingo_branching.http.yml](examples/flows/httpbingo_branching.http.yml) | Select a branch with `when` and combine results with `coalesce`. |

In the CLI, `--input` and `--var` are aliases. Ordinary JSON values keep their types and
`00123` remains text. In v2, an input default or override with `literal` or `typed` as its
only key is a wrapper. To pass the object `{"literal":42}`, use
`--input 'data={"literal":{"literal":42}}'` for an input named `data`.
Undeclared inputs are ignored. The outer CLI JSON field
`SuiteReport.schema_version` is **1** for the report format. Keep **2** in the Flow document.

In Rust, use `postman_flow::multi` like the [example runner](examples/support/run.rs).
Both HTTP and SQL are enabled by default. Select `DomainSet::HTTP` in `CompileOptions` to
check an HTTP-only document, or build with `--no-default-features --features http`.
Domain selection can only narrow the compiled features.

## Upgrading HTTP flows from v1 to v2

The planned v0.1.9 cutover retires v1. Upgrade existing YAML manually. The CLI has no
`migrate` subcommand. Keep the same step IDs and move the request fields up one
level, including inside loops. These two documents send the same request.

<table>
<tr><th>v1 (legacy)</th><th>v2</th></tr>
<tr>
<td valign="top"><pre>schema_version: 1
flow:
  name: uuid
  steps:
    - id: seed
      request:
        kind: http
        method: GET
        url: {literal: https://httpbingo.org/uuid}</pre></td>
<td valign="top"><pre>schema_version: 2
flow:
  name: uuid
  steps:
    - id: seed
      kind: http
      method: GET
      url: https://httpbingo.org/uuid</pre></td>
</tr>
</table>

| Review | v1 | v2 |
| --- | --- | --- |
| Document | `schema_version: 1` | Set `schema_version: 2` on the entry and any versioned fragments. |
| Inline HTTP | `request.kind: http` | Put `kind: http`, `method`, `url`, headers, body, auth and options on the step. Keep `checks` and `exports` there. |
| Catalog call | `request.kind: api` | Use step-level `kind: http`, `api` and `bindings`. Keep the template under `apis.<id>.request`. |
| Loop limits | Omitted values used defaults. | Set `max_iterations` on both loops. To keep the old defaults use 100 for `for_each`, and 20 plus `interval_ms: 1000` and `timeout_ms: 60000` for `repeat_until`. |
| Input defaults and overrides | `{literal: 42}` and `{typed: hi}` were ordinary objects. | With a single key, `{literal: 42}` unwraps to integer `42` and `{typed: hi}` fails typed-value validation. Preserve the objects with `{literal: {literal: 42}}` and `{literal: {typed: hi}}`. |
| Arithmetic | `calc` used `f64` and `round(x)` rounded ties away from zero. | Decimal arithmetic defaults to half-even rounding. Check precision and use `round(x, scale)` where needed. |
| HTTP JSON | Decimal numbers were JSON numbers. | Structured bodies encode Decimal as a JSON string and integers as numbers. Use `{calc: price}` to send either numeric input as a Decimal string and compare the echo with `{string: {input: price}}`. |
| Numeric strings | `calc` accepted numeric text. | Supply Int or Decimal operands. Keep IDs like `"00123"` quoted. JSONPath checks distinguish strings from numbers. |
| Sensitivity | Execution used explicit flags. | Keep `sensitive: true` for secrets. Credential names, guards and dependencies also propagate sensitivity. Recheck redacted exports and outputs. |
| Built-ins | Inputs could shadow built-ins. | Rename bindings that shadow `$timestamp`, `$timestamp_ms`, `$uuid`, `$guid` or `$randomInt`. |
| `on_error: continue` | A failed item skipped its remaining steps and the batch could succeed. | Later steps in the same iteration run. Guard side effects, handle missing exports and expect `completed_with_errors` if failures were recorded. |

For the old skip-on-failure behavior, guard each later action with
`when: {eq: [{iteration_failures: true}, {literal: []}]}`. Use `iteration_outcome` for
recovery logic. Recheck the result and exit code even when recovery succeeds.

Ask MCP for `schema {}`, edit the file, then run `postman-g check` on the entry and
fix the reported fields. Static checks cannot predict response types or side effects.
Review those against a test service before running against a live target.

## Editor schema and MCP discovery

Point the editor at [flow-v1.schema.json](flow-v1.schema.json). Its historical filename
is stable. This Draft 2020-12 `oneOf` schema selects the **v2** branch for
`schema_version: 2`, with HTTP, SQL, includes and typed expressions. It also contains
the legacy HTTP branch. For YAML language servers, add this comment above the version.

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/847850277/postman-gpui/main/crates/postman-flow/flow-v1.schema.json
```

Pin a release tag or commit in place of `main` for reproducible validation, or use
the local file. The schema checks document structure. Use `postman-g check` for
reference resolution, bindings and scope errors. An editable draft with empty steps
can fail the executable schema. Runtime inputs and responses are checked separately.

The [MCP server](../postman-flow-mcp/README.md) exposes three tools. `schema {}`
returns the v2 schema for enabled domains. Use `schema {"domains":["http"]}` for
HTTP alone. `check` compiles offline and returns diagnostics. `run` executes the flow.

In Rust, `VERSIONED_FLOW_DOCUMENT_SCHEMA_JSON` embeds the editor schema.
`multi_flow_schema_json(DomainSet::HTTP)` generates the HTTP-only v2 schema.
`FLOW_DOCUMENT_SCHEMA_JSON` is the [legacy HTTP schema](../http-flow/flow-v1.schema.json).
The [schema tests](tests/versioned_schema.rs) check both branches against their generators
and validate the examples. Keep all references under the root `$defs` and synchronize
the editor schema when changing the generator. The checked-in `max_items` bounds use
64-bit `usize::MAX`. Only those two bounds may differ on 32-bit hosts.

## Local file composition (v1 and v2)

`files::FileLoader::new(root)?.load("entry.flow.yml")` performs a static file merge.
Pass its `yaml` to the existing `multi::parse_document` → `compile` → execute pipeline.
Use `merged.diagnostics(&problem)` to map compiler fields back to their source files.
Field paths escape literal dots and brackets in map keys. For example,
`editor.nodes.a.x` addresses the x coordinate of node `a`, while
`editor.nodes.a\.x` addresses the node named `a.x`. This notation also
applies to exact lookups with `merged.field_origin(path)`.
No import syntax or file reads reach the runtime. Single files without imports retain
their original source bytes.

For an in-memory workspace, pass a `BTreeMap<String, String>` of relative paths
and UTF-8 sources to `files::FileLoader::from_memory(files)`. It applies the same
path checks and composition limits. Missing names never fall back to disk.

```yaml
# entry.flow.yml (all paths below are relative to the workspace root)
schema_version: 2
includes: [common.yml, a.yml, b.yml]
flow:
  name: composed
  steps:
    - include: steps.yml
    - include: steps.yml
      prefix: again
```

`includes` also accepts a single string (`includes: common.yml`) or ordered entries
such as `{path: steps.yml, prefix: first}`. Nested imports expand before their owner's
content, in list order. A step-position `include` inserts the fragment's `flow.steps`
exactly there, including inside `for_each.steps` and `repeat_until.steps`.
See the runnable [split example](examples/includes/entry.flow.yml).

Fragments may contain just `apis` / `datasources`, or a partial `flow` with `inputs`,
`steps` and `outputs`. Their optional `schema_version` must match the entry's version.
The entry owns `flow.name`. Named APIs, datasources, inputs and outputs deduplicate
when structurally equal; differing definitions report both files and the field,
never their values. Steps concatenate and are never deduplicated.

Without `prefix`, IDs and references are unchanged: duplicate step IDs remain
ordinary compiler errors. An explicit prefix matching `[A-Za-z_][A-Za-z0-9_]*` renames
local step IDs to `<prefix>_<id>`. Only references to steps defined in that expanded
fragment change: output references, `calc` tokens (including backtick references),
loop `collect` / `carry`, and `editor.nodes` keys. Caller references and literal
values stay unchanged. Prefixes compose after nested expansion; API, datasource,
input and output names are not namespaced. Named outputs with different rewritten
definitions therefore still conflict. Conflicting editor node positions also fail.
Exact `calc` input names take precedence over step references, including dotted
names declared in later fragments, loop locals and API parameters in their scope.
Prefix rewriting uses the calculation parser's lexer and its 64 KiB / 4096-token
limits, so scientific notation, subtraction and escaped backticks retain their
original meaning. If a rewritten step symbol would become an exact input/local
name, expansion reports `IncludeConflict`; use a different binding name or prefix.

Paths must be workspace-root-relative `.yml` / `.yaml` files. Absolute paths, dot
components, platform prefixes and symlinks are rejected. Unix reads walk each
component relative to a pinned directory descriptor using `O_NOFOLLOW`. Other
platforms check ancestors and canonical containment. Cycles report the include chain.
Limits are 16 nested files, 64 total file loads (including repeated references),
2 MiB per source and 2 MiB after merging; intermediate and prefix expansion are
also bounded. The ordinary parser still validates YAML nesting and the compiler
still validates steps and domain restrictions.

```sh
postman-g check entry.flow.yml --root crates/postman-flow/examples/includes
postman-g check entry.flow.yml --root crates/postman-flow/examples/includes --print-merged > merged.flow.yml
postman-g run entry.flow.yml --root crates/postman-flow/examples/includes
```

An explicit CLI root accepts explicit relative file paths and constrains the entry
through the same reader. Without `--root`, the entry's parent is the import root.
`--print-merged` requires one YAML file and a successful static check; it cannot be
combined with `--json`. It exports authored source literals to stdout and never
resolves runtime inputs or secrets. Normal errors and reports remain sanitized.
The MCP tools `check` and `run` resolve path, YAML and JSON drafts under the host's
`--root` and leave source files untouched. Desktop preserves include-bearing YAML as read-only
source and directs Check/Run to CLI or MCP without reading imports.

This is file composition only: no new runtime step kinds, binding/type system,
cleanup/control-flow constructs, implicit directory scanning, or remote imports.

## Multi-domain documents

Call `multi::parse_document(source)?.compile(&options)` to check a document. For v2, every step, expression, condition and export is lowered to a typed kernel plan before execution. Compilation checks API bindings in their local parameter scope, SQL syntax and write permissions, and the visibility of outputs across domain and loop boundaries. `CompileOptions::catalog` can supply credential-free runtime metadata for comparison with every declared datasource. Flows can share a profile with the same dialect, at least their declared write operations and tables, and any required sensitivity. Each flow still enforces its own write policy.

`multi::execute_document(plan, transport, session)` returns a lazy stream. HTTP protocol events contain bounded, sanitized inspection values. Kernel events describe step and loop progress and end with the typed run report. A session accepts inputs, a clock, a random provider, request options and an SQL runtime. With HTTP disabled, the execution signature is `execute_document(plan, session)`. Both versions expose a cancellation token. Polling after cancellation awaits transaction cleanup and yields the terminal report. Dropping the stream discards any dirty database lease synchronously. The transport can borrow caller-owned state.

Session inputs marked sensitive retain that protection when executing either document version, including v1 request inspections and returned outputs.

`multi_flow_schema_json(domains)` returns a Draft 2020-12 schema with local references, including SQL projections and write policies when selected. The document accepts `schema_version: 2`, `flow`, optional `editor.nodes` positions and the enabled domains’ `apis` and `datasources` sections. The YAML codec checks duplicate and non-string keys, tags, non-finite numbers, the 2 MiB input limit and nesting depth.

For authoring tools, `Document::summary()` reports the version, inputs, ordered nested steps and outputs. `multi::write_document_yaml(&document)` writes canonical YAML and preserves typed values. `CompileOptions::max_steps` bounds the total number of step definitions across loop bodies for both versions. `FlowProblem::diagnostics()` provides a stable code, a field location (with step, API or source coordinates when available), a sanitized message and a repair hint. Structural schema validation and compilation are complementary. Compilation checks references, numeric conversions, consistency of legacy typed-value metadata and SQL guardrails.

### Expressions and steps

| Form | Example and meaning |
| --- | --- |
| Literal | `{literal: [1, false, null]}` supplies ordinary JSON. A bare string is shorthand for literal text. |
| Typed value | `{typed: {sensitive: false, value: {type: decimal, value: {coefficient: '123450', scale: 4}}}}` supplies exact Decimal 12.3450. Input defaults and v2 CLI overrides accept the same wrapper. |
| Reference | `{input: customer}`, `{step: lookup, output: id}` or `{output: {step: lookup, name: id}}`. The step reference accepts either `name` or `output`. |
| Composition | `coalesce` selects the first available expression, including a resolved null. `concat` joins an expression list, `string` converts one expression, and `array` and `object` construct typed collections. |
| Field access (v2) | `{get: {value: {step: cart, output: data}, path: [items, 0, skuId]}}` reads a typed object/array path. An optional `default` expression handles missing keys or out-of-bounds indices. |
| Calculation | `{calc: "round(window.max_price / window.current_price, 4)"}` uses the kernel's exact Decimal evaluator and default decimal context. Referenced operands must be Int or Decimal. |
| Condition | `{gt: [{calc: "round(window.max_price / window.current_price, 4)"}, {calc: "1.02"}]}`. Other operators include `eq`, `ne`, `gte`, `lt`, `lte`, `in`, `and`, `or` and `not`. |
| Iteration failures | `{iteration_failures: true}` returns the current iteration's sanitized failure array. It can be used in output expressions, guards, JSON bodies and SQL assertions. |

`http` accepts an inline method and URL, ordered headers, body, HMAC auth and options, or an `api` and named `bindings`. Response checks and JSONPath exports sit on the calling step. At the HTTP boundary, Decimal uses a decimal string and Timestamp uses RFC 3339. JSON arrays, objects, booleans, nulls and ordinary integers keep their JSON types. For long decimal quotes, the price API supplies strings and SQL `column_types: {price: decimal}` performs the explicit lossless conversion. Kernel report JSON uses its tagged representation for Decimal and Timestamp.

JSONPath assertions compare numeric JSON values with Int or Decimal expectations numerically, including values nested in arrays and objects. Numeric strings remain distinct from numbers. Constant `json_template` bodies are validated during compilation, including constant API bindings; bodies depending on session values are validated before their request is sent.

`sql` accepts parameter expressions, assertions, projections and column types. SQLite and MySQL support named and positional parameters. PostgreSQL requires a map keyed by parameter name. `sql_transaction` provides explicit begin, commit and rollback actions. A query enlists by naming its transaction. Every document datasource declares a dialect, an optional write policy and sensitivity. Connection details come from the session. [SQL domain reference](../sql-flow/README.md)

`for_each` declares `items`, `as`, optional `index_as`, an explicit iteration bound, child steps and optional collection exports. `repeat_until` declares its bound, interval, timeout and condition, and can carry a child output into the next iteration. Loops can nest three levels. Each step accepts a `when` guard. With `on_error: continue`, later steps can record business progress for an item whose earlier step failed. `iteration_outcome` exposes `has_failure`, `failure_count`, the most recent `failed_step`, `failure_code` and `failure_message`, and the complete `failures` array. The three detail fields are null before a failure. Bind the scalar fields as SQL parameters. The terminal report retains every failure and its zero-based iteration path.

### Reading JSON fields with `get` (v2)

```yaml
get:
  value: {input: order_defaults}
  path: [delivery, addressId]
  default: {literal: null}
```

`value` accepts any v2 value expression. `path` is a static array: strings name
object keys and nonnegative integers (through `u64::MAX`) address array elements
from zero. `"0"` and `0` are distinct; keys containing `.` or `/` are read verbatim.
An empty path returns the original value. Selection preserves Int (including
large integers), Decimal, Bool, Null and compound values without a JSON/text
conversion. HTTP encoding and SQL parameter constraints still apply at their
respective boundaries.

A missing key or out-of-bounds index fails unless `default` is supplied. Only
then is the default evaluated. A present null remains null. A type mismatch
(including traversing through null) always fails; the default does not catch
it. A default null must be written as `{literal: null}`. `coalesce` still selects
the first available value, including null.

The compiler validates both `value` and `default`, including unused branches,
API parameter scopes and empty loop bodies. Both count toward the existing
64-level expression nesting limit. Static include prefixes rewrite step
references inside either expression, preserving object keys, path segments and
literals. `get` propagates sensitivity conservatively from the source and the
default, even when a sensitive sibling is not selected or the default is unused.
Errors identify the read binding, nested expression, static path and expected /
actual types without printing runtime values. Loop failures retain the input
iteration index. Failed HTTP body or SQL parameter expressions prevent that
operation from executing.

This syntax is available throughout the shared **v2** expressions used by CLI,
MCP and the desktop YAML editor, including API bindings, requests, conditions,
loop inputs, SQL parameters and flow outputs. Response exports use JSONPath. For
iteration, see [array and object filtering and mapping](#array-and-object-filtering-and-mapping-v2).

The [cart example](examples/multi_domain/json_get.flow.yaml) reads a cart response
and constructs an order through API bindings. It uses a fixture hostname;
[the offline test](tests/get_expression.rs) supplies the response and verifies
the exact order JSON and two HTTP requests.

### Shallow object merge (v2)

Use `merge` to reuse a shared object and override selected fields:

```yaml
body:
  kind: json
  value:
    merge:
      - {input: order_defaults}
      - object:
          addressId: {step: address, output: id}
          couponId: {literal: null}
```

Operands are value expressions that must evaluate to objects. They are evaluated
from left to right, with later fields replacing earlier fields. Nested objects
and arrays are replaced in full; `null` retains the field with a null value.
For example, merging `{delivery: {city: 成都, zip: '610000'}}` with
`{delivery: {city: 重庆}}` yields `{delivery: {city: 重庆}}`. To preserve `zip`,
explicitly merge the nested object read with `get`. There is no implicit deep
merge, array concatenation, merging arrays by ID or field-deletion marker.
`merge: []` returns `{}`; one operand produces an equal, independent object.

The operation preserves native types and leaves source values unchanged. Any
sensitive operand taints the result even when its fields are replaced, nulled
or removed by replacing an entire nested object. All operands are statically
checked, including overwritten fields and expressions in unused defaults or
empty loop bodies. Include prefixes rewrite their step references, preserving
literal data and object keys. Runtime errors identify `merge[index]` and expected
/ actual types without printing values; loop failures also retain their index.

The shared 64-level expression depth limit applies. Each expression or condition
containing `merge`, `map` or `filter` shares a cumulative budget across its nested expressions and
scope bindings: 100,000 operations, 1,000,000 result nodes and 16 MiB of result
payload, including intermediate/overwritten results. The operation budget also
counts analysis of unused branches and dependency/sensitivity work. Structural
analysis is cached per evaluation, shared by all elements and nested transforms,
and has separate limits of 1,000,000 analysis nodes/reference entries and 16 MiB
of accounted storage. See the
[kernel budget accounting](../common-flow/README.md) for the precise units.
Exhaustion fails the whole expression and cannot be hidden by `coalesce`.
HTTP body or SQL parameter failures prevent the corresponding operation.

`merge` works in all v2 value-expression positions, including API bindings,
conditions, SQL parameters and flow outputs, through CLI, MCP and the desktop
YAML editor. The
[order example](examples/multi_domain/json_merge.flow.yaml) demonstrates shallow
overrides and explicit nested merging; its [offline test](tests/merge_expression.rs)
checks the exact request JSON, unchanged defaults and exactly two requests
(address lookup and order creation), with none added by data transformation.

### Array and object filtering and mapping (v2)

Use `filter` to select array elements with existing conditions, and `map` to
construct a value for each element:

```yaml
map:
  items:
    filter:
      items: {step: cart, output: items}
      as: candidate
      max_items: 1000
      where:
        and:
          - eq:
              - {get: {value: {input: candidate}, path: [selected]}}
              - {literal: true}
          - gte:
              - {get: {value: {input: candidate}, path: [stock]}}
              - {get: {value: {input: candidate}, path: [quantity]}}
  as: item
  index_as: item_index
  max_items: 1000
  value:
    object:
      skuId: {get: {value: {input: item}, path: [skuId]}}
      quantity: {get: {value: {input: item}, path: [quantity]}}
```

Both sources must evaluate to an array or an object. Filtering preserves order, duplicates and
the original elements; mapping preserves order and length, including `null`
results. A map body can return any value, including an array, object or scalar.
Empty sources and filters with no matches return `[]`. No implicit sorting,
deduplication, string conversion or domain execution occurs. Conditions retain
their existing comparison semantics.

Each transform requires a positive integer `max_items`, checked against its
input length **before** filtering. Exceeding it fails rather than truncating.
`as` is required; `index_as` is optional and supported by `map` only, producing
a zero-based Int. These bindings follow `for_each` scope rules: names must be
nonempty, distinct within a transform and cannot shadow built-ins. They may
shadow enclosing inputs or transform locals. `items` uses the enclosing scope;
only `where` / `value` sees the new bindings. Outer locals remain visible in
nested transforms, and no binding leaks into sibling or outer expressions.
API expressions still see only declared parameters and built-ins, plus their
own transform locals. Static checks visit all bodies and branches, even when
the source is empty or a condition/default is never evaluated.

`max_items` accepts exact positive integer numbers, including `1.0` and `1e2`,
up to the host's `usize::MAX`. Both document parsing and public JSON
deserialization validate the original spelling without floating-point rounding;
fractions, nonpositive numbers, overflow, strings, booleans and null are invalid.
The JSON Schema describes the same integer range; validators must preserve
numeric precision when checking values near the range or integer boundaries.

The shared transform budget above applies across nested transforms, iterations,
conditions and parameter bindings. Any element error fails the entire transform;
errors include `map.value[index]` or `filter.where[index]`, nested indices, and
the inner field/path or expected/actual type, without element values. A failed
HTTP body or SQL parameter prevents that operation. Sensitive sources or body
dependencies taint the result even when a map drops sensitive fields, returns
`null`, or the final array is empty.

These expressions work in all v2 value slots, including API bindings, request
bodies, conditions, SQL parameters and flow outputs, through CLI, MCP and the
desktop YAML editor. Include prefixes rewrite source/body step references while
preserving local names, object keys and literals.
The [shopping-cart example](examples/multi_domain/json_transform.flow.yaml)
combines `filter`, `map`, `get` and `merge`. Its [offline test](tests/array_transform.rs)
checks the exact order JSON, retained duplicates, unchanged defaults, two source
reads and exactly one order request; predicate or mapping failures send no order.

An object source binds each member to `as` as `{key, value}`. Keys stay literal
strings and follow `BTreeMap` order, so `"10"` comes before `"2"`; values keep
their native type, including `null`. `map` returns the evaluated values and
`filter` returns the matching pairs, always as arrays. `index_as` is the
zero-based position in that order. `max_items` counts the object's members
before filtering. A source that is neither an array nor an object fails with
`expected Array or Object` and the actual type, and diagnostics never include
runtime keys or values.

```yaml
map:
  items:
    get:
      value:
        filter:
          items: {input: rules}
          as: entry
          max_items: 1000
          where:
            eq:
              - {get: {value: {input: entry}, path: [key]}}
              - {input: selector_id}
      path: [0, value]
      default: {literal: []}
  as: rule
  max_items: 1000
  value: {get: {value: {input: rule}, path: [id]}}
```

The [object example](examples/multi_domain/object_transform.flow.yaml) runs this
selection offline with default inputs and one `iteration_outcome` step. With
`rules` grouped by selector ID, it returns `["r3"]` for `sel-202` and `[]` for a
missing selector, and mapping the keys returns `["sel-101", "sel-202"]`. Its
[offline test](tests/array_transform.rs) checks those results, and the CLI and
MCP tests run the same file and compare public and redacted outputs.

### Reference flows

- **Keep leading zeros through SQLite.** A standalone SQL-only flow takes the input `code`, defaulting to `A17`, binds it to `SELECT :code AS code` as a read-only query, and exports the cell as the output `code`. Pass `--input code=00123` to see the value survive the round trip as the JSON string `"00123"`. Point `--datasource` at a temporary file outside the checkout; SQLite may create an empty database file. [SQLite code flow](examples/multi_domain/sqlite_code.flow.yaml)
- **Verify a newly registered account.** The registration API creates an account and returns an ID and a sensitive token. A read-only SQL step checks the row count, name and state. The verification request combines those persisted fields with the authorization token. The report returns the public fields and a redacted token. [SQLite account verification](examples/multi_domain/api_db_verification.flow.yaml) and [PostgreSQL account verification](examples/multi_domain/accounts.flow.yaml) share this contract. The latter declares `datasources: {accounts: {dialect: postgres}}` and binds the ID as `:id::bigint`. Keep `url_env` or `url` in a [separate host file](../postman-flow-mcp/examples/postgres.yml). Both `check` and the v2 schema work without a live connection.
- **Record one price sample.** The first step captures the run timestamp. All four inserts share its minute bucket. The primary key on `prices(symbol, minute_bucket)` and `ON CONFLICT DO NOTHING` retain the first sample. Store `price` as SQLite TEXT containing a canonical positive decimal with no leading integer zeros. The BTC query ranks integer-part lengths and then decimal digits over the current and previous fourteen buckets. It compares that maximum with the live quote even on a rerun. A rounded ratio of 1.0200 skips Bark. A ratio of 1.0206 sends the notification. [Price monitor flow](examples/multi_domain/binance_price_monitor.flow.yaml)
- **Reconcile renewal grants.** The roster database holds the work status and failure reason. The service database holds entities and grants with a unique business key on `grants.entity_id`. Each pending or failed item checks the service table before requesting a grant. The roster update records either the returned or existing grant ID, or the sanitized failure. If the grant succeeds and a roster update aborts, the grant remains committed and the item remains pending. On the next run the lookup finds that grant, skips the HTTP call and marks the roster item completed with the existing ID. SQL rollback affects only enlisted operations. The durable grant in the business table is the evidence the next run needs after an HTTP side effect. [Controlled renewal flow](examples/multi_domain/controlled_batch_renewal.flow.yaml)

The reference tests provision temporary file-backed databases for each run. They inject a SQLite `BEFORE UPDATE` trigger to exercise the interrupted write-back, remove it, and verify both databases and the HTTP call count on retry. [Business fixtures and assertions](tests/multi_domain_support/mod.rs)

### Running the monitor periodically

Each invocation records one sample. Periodic scheduling stays outside `common-flow`. The commands below assume you have copied the [monitor](examples/multi_domain/binance_price_monitor.flow.yaml)
to `/srv/flows/` and put the [quotes profile](../postman-cli/README.md#datasource-profiles-and-reports)
in `/srv/flows/profiles.yaml`. Provision the quotes database once with `CREATE TABLE prices(symbol TEXT, minute_bucket INTEGER, price TEXT NOT NULL, PRIMARY KEY(symbol, minute_bucket))`. With the binary on the cron PATH, `BARK_URL` supplied by the job environment and absolute file paths, this crontab entry uses a non-overlapping lock.

```cron
* * * * * flock -n /var/lock/spot-monitor.lock postman-g run /srv/flows/binance_price_monitor.flow.yaml --datasources /srv/flows/profiles.yaml --input "bark_url=$BARK_URL" --json
```

A single foreground shell or container worker can also run the command sequentially.

```sh
while :; do
  postman-g run /srv/flows/binance_price_monitor.flow.yaml \
    --datasources /srv/flows/profiles.yaml --input "bark_url=$BARK_URL" --json
  sleep 60
done
```

## Observing a run in Rust

The [in-memory recording example](examples/execution_trace.rs) implements both
`multi::TraceSink` and `multi::TraceExporter`. Run it without external services.

```sh
cargo run --locked -p postman-flow --example execution_trace
```

Create one `multi::ExecutionTraceBuilder` from the compiled plan and
`TraceOptions`. For live kernel evidence, call `builder.attach(&run)` before
the first poll. It returns false for a disabled builder, a second attachment
or a run that has started. Event-only observation remains available offline.
After each poll, iterate over `builder.observe_updates(&item, Some(&run))`.
Cancellation can close several child timers before the final root update.
Use `builder.observe` if you only need the primary update for each item.
Each returned update replaces the snapshot for that span ID. Call a sink
explicitly and keep it fast. Handle sink errors independently and continue
driving the stream through cleanup. Call `builder.finish()` for the retained
trace, including any observations missed by the sink. Dropping the builder
has no effect on the run.

The trace uses one root, one span per step invocation (including loops), and
one child span per iteration. Resolve a numeric `flow.step.id` locally with
`plan.steps().keys().nth(id)`. The ordinal stays the same across iterations.
Trace records omit user labels, diagnostic text and execution values.
`multi::trace::TraceInspection::OutputTypes` opts into small categorical
previews. HTTP method, status and transport elapsed time come from the
redacted inspection. Missing or protected fields stay absent.

With attachment, v1 and v2 spans include engine start offsets and elapsed
milliseconds. Decision and wait offsets are relative to run start. Pausing
between polls adds elapsed time to open operations. A `flow.loop.wait` event
records the configured `flow.loop.interval_ms` and measured `flow.loop.wait_ms`
when the wait ends. A deadline can shorten the wait.

A `flow.decision` event identifies the field role, operator and result.
Repeat predicates and collection decisions on the loop span carry the
responsible iteration index. Parent IDs describe execution nesting. Links
on a consumer point to actual producer invocations, including skipped or
failed producers for missing collections. A loop or root can consume a
descendant. Binding metadata uses numeric positions in declarations or
ordered contracts. Input and built-in reads use `flow.read` without a
producer. Protected expressions omit private branch detail.

`TraceLimits` budgets retained records and cumulative updates separately.
`retained_bytes` includes a fixed 768-byte reserve for the outcome, failure
count, first failure location and omission counters. Smaller requests use
this minimum, exposed by `TraceLimits::effective_max_bytes()`. Check
`summary.omitted` for detail lost to limits. Ignored events and repeated
failure reports consume no update budget. The live adapter stages up to
256 detail records between observations with 16 additional slots for
operation boundaries. `summary.omitted.observations` also includes detail
lost to the kernel's independent [observation limits](../common-flow/README.md#optional-execution-observations).

An absent outcome means observation ended without a terminal event.
Check `summary.stream_error` to distinguish an error from an incomplete
stream. Pass the live run to `observe` for the v1 kernel outcome. Offline
v1 events alone can identify cancellation only from a cancelled loop.

## HTTP steps and inputs

For a standalone HTTP flow, set `schema_version: 2` and define `flow.name` and `flow.steps`.
Add `flow.inputs` and `flow.outputs` as needed. Use `apis` for reusable requests and
`editor` for canvas layout. Step `name` defaults to `id`. Steps execute in declaration order.
Output references must point to exports declared by earlier steps. Headers are defined as a list of `{name, value}` pairs, preserving
order and duplicate keys.

Inputs without a `default` are required; `default: null` sets the default to JSON null. Session
inputs override defaults at runtime, including explicit nulls. `sensitive: true` can be set on
inputs and exports; returned flow outputs inherit sensitivity, and debug formatting redacts their
values. Re-serializing a document preserves declared defaults; runtime inputs are never persisted
into the file.

`editor.nodes` maps step IDs to `{x, y}` canvas coordinates and is ignored by the compiler.
Drafts can be saved with incomplete steps or unresolved references, but must compile before
execution. Document files store definitions, catalogs, and layout, not compiled plans, run outputs,
selection state, or undo history.

## References and JSON Expressions

Text templates use explicit branches without recursive interpolation:

```yaml
literal: ordinary text
```

```yaml
input: host
```

```yaml
output: { step: seed, name: id }
```

```yaml
concat:
  - literal: 'Bearer '
  - output: { step: login, name: token }
```

String literals do not evaluate `{{...}}` or other embedded template syntax. `concat` combines
explicit text parts without URL-encoding; encoded values must be supplied directly.

### Dynamic variables and calculations

Built-ins do not need input declarations. Use `{input: $timestamp_ms}` for Unix milliseconds,
`{input: $timestamp}` for Unix seconds, `{input: $uuid}` / `{input: $guid}` for UUID v4, and
`{input: $randomInt}` for an integer from 0 through 999. Each reference is evaluated when used;
export a returned value if it must be reused across steps. These names are reserved.
For deterministic Rust tests, supply a clock and random provider in `MultiSession`.
Plain `.http` files use their own interpolation syntax, such as `{{$timestamp_ms}}`.

Text and JSON expressions both accept `calc`:

```yaml
calc: 'floor((step-1.balance * 0.9 * 3) / step-2.price)'
```

Calculations support `+`, `-`, `*`, `/`, unary signs, parentheses, scientific notation, and the
functions `floor`, `ceil`, `round` and `abs`. Use `round(value, scale)` for a specific scale.
Supply Int or Decimal inputs and exports. Numeric strings must be converted before
use in `calc`. Bare input names use letters, digits, `_`, and `$`;
hyphenated step names retain the `step-1.balance` syntax. Subtraction such as `balance-1` and
`step-1.balance-1` works without spaces. Wrap unusual references in backticks, e.g.
`` `risk-factor`-1 ``. When a subtraction could also be a hyphenated step reference, use spaces
(`balance - step.price`) or quote each reference. Declared input names take precedence over
step-output notation with the same name.

Syntax, function names and references are checked before execution. Expressions are limited to
64 nested levels, 4096 tokens and 64 KiB. The [Decimal context](../common-flow/README.md)
defaults to 38 significant digits, division at scale 18 and half-even rounding.
Division by zero and precision overflow fail the expression.

### HMAC-SHA256 signing

```yaml
- id: signed-account
  kind: http
  method: GET
  url:
    concat:
      - literal: 'https://httpbingo.org/anything/account?timestamp='
      - input: $timestamp_ms
  auth:
    type: hmac_sha256
    secret: {input: api_secret}
    param: signature  # optional, defaults to signature
```

This is Binance-style parameter signing: HMAC-SHA256 over the serialized URL query followed
directly by the optional `url_encoded` body, with no extra separator. The digest is lowercase
hex. Query order, duplicate parameters, `+` and existing percent escapes are preserved; URL
fragments are excluded. With no body, the signature is appended to the query; with a form body,
it is appended to the body and a form Content-Type is supplied unless one is already set.
All templates, including the secret, are resolved before signing. The secret is not sent.

The signature parameter must be a nonempty URL-unreserved name and must not already exist in
the query or form. Other body kinds are rejected for this signing mode. This is not a general
OAuth2, AWS or arbitrary-body signing implementation. Mark secret inputs `sensitive: true` as
with other credentials.

### Structured JSON bodies

```yaml
body:
  kind: json
  value:
    object:
      order_id: { output: { step: order, name: id } }
      quantity: { input: quantity }
      enabled: { literal: true }
      optional: { literal: null }
      label:
        string:
          concat:
            - literal: 'Order: '
            - output: { step: order, name: id }
      items:
        array:
          - literal: 1
          - literal: "00123"
      ordinary_data:
        literal: { input: this-is-data-not-a-reference }
```

References preserve typed values until HTTP encoding. Use `string` to convert a value to
text and `literal` for ordinary data that resembles an expression. Object keys stay literal.
In a structured JSON body, Decimal values become strings, including inside objects and arrays.
See [JSON values](examples/flows/httpbingo_json_values.http.yml) for matching echo assertions.

Other body modes:

```yaml
body:
  kind: json_template  # also supports raw, url_encoded
  value:
    literal: '{"client":"already escaped"}'
```

`json_template` preserves raw template interpolation without automatic JSON quoting or escaping.
Invalid literal JSON is rejected at compile time; runtime rendering errors fail the step before
sending the HTTP request. `body` can be omitted or set to `kind: none`.

## Conditional Execution (`when` and `coalesce`)

Steps can declare an execution guard using `when`. If the condition evaluates to `false`,
the step is skipped without sending an HTTP request, its checks and exports are bypassed,
and a `StepSkipped` event is emitted.

```yaml
- id: branch-paid
  name: Paid branch (status == 2)
  when:
    eq:
      - output: { step: query-status, name: status }
      - literal: 2
  kind: http
  method: POST
  url: https://httpbingo.org/anything/fulfill
```

Supported condition operators:
- `eq`, `ne`: `[left, right]` (equality / inequality)
- `gt`, `gte`, `lt`, `lte`: `[left, right]` (numeric and lexicographic ordering)
- `in`: `[item, collection]` (array element membership or substring check)
- `and`: list of sub-conditions (all must evaluate to true)
- `or`: list of sub-conditions (at least one must evaluate to true)
- `not`: negates an inner condition

Numeric strings in ordering comparisons are parsed as exact decimals, including scientific
notation. Quote large amounts and high-precision decimals (for example,
`{ literal: "100000000000000000001" }`) so YAML/JSON floating-point parsing does not round them
before the condition runs. A string compared with a JSON number uses the number's serialized
decimal representation. Equality between two strings remains textual; ordering between
non-numeric strings remains lexicographic.

`and` and `or` short-circuit. A missing output is an evaluation error unless a short-circuited
branch avoids it or `coalesce` supplies a fallback. Invalid type comparisons report type names
without including operand values.

### Result Convergence with `coalesce`

When downstream steps or flow `outputs` need to consume a value produced across mutually exclusive
conditional branches, use `coalesce` to select the first available candidate:

```yaml
invoice:
  coalesce:
    - output: { step: branch-paid, name: invoice }
    - output: { step: branch-unpaid, name: invoice }
    - literal: "INV-DEFAULT"
```

## Bounded Iteration and Polling

`for_each` resolves a JSON array once, binds each item and optional zero-based index inside its
body, and can collect selected child exports for later steps:

```yaml
- id: process-orders
  kind: for_each
  items: { output: { step: list-orders, name: orders } }
  as: current_order
  index_as: order_index
  max_iterations: 100
  on_error: fail_fast # or continue
  steps:
    - id: fetch-order
      kind: http
      method: GET
      url: {concat: [{input: host}, /orders/, {input: current_order}]}
      exports:
        - { name: detail, path: $.data }
  exports:
    - name: details
      collect: { step: fetch-order, name: detail }
```

When a collected source step is skipped by `when`, that collection omits the value and the
iteration can still succeed. No `null` placeholder is inserted. Each collection preserves the
order of its executed sources, so collections from different conditional branches may have
different lengths. If all sources for a collection are skipped, its result is an empty array.
Actual request, check, or export failures still follow the loop's error policy.

With `on_error: continue`, the remaining steps in the **same item** can recover and
their successful outputs can be collected. A failed step has no exports. Use
`coalesce` for a fallback or inspect `{iteration_failures: true}` before reading them.
A completed batch with failures reports `completed_with_errors`. Cancellation and
enclosing loop deadlines still stop execution. The default `fail_fast` stops at the
first failure. Item/index bindings are local to the loop. Sensitivity propagates
to the collected array.

`repeat_until` executes its body immediately and evaluates `fail_when` after each successful
iteration. If it matches, the loop ends with `FailureCondition` without evaluating `until` or
updating `carry`. Otherwise it evaluates `until`, then waits before the next attempt if needed.
The first body execution counts toward
`max_iterations`; exhausting the iteration or time limit fails the flow.

```yaml
- id: wait-for-receipt
  kind: repeat_until
  max_iterations: 20
  interval_ms: 3000
  timeout_ms: 60000
  until:
    eq:
      - { output: { step: query-receipt, name: status } }
      - { literal: success }
  fail_when:
    eq:
      - { output: { step: query-receipt, name: status } }
      - { literal: failed }
  steps:
    - id: query-receipt
      kind: http
      method: GET
      url: { input: receipt_url }
      exports:
        - { name: status, path: $.status }
```

Cross-iteration state must be explicit. `carry` initializes a loop-local binding before the first
iteration and updates it from a child export only when another iteration will run. This supports
cursor pagination without making stale child outputs implicitly visible:

```yaml
carry:
  - name: cursor
    initial: { literal: start }
    from: { step: fetch-page, name: next_cursor }
```

Loops may nest three levels. Both kinds require `max_iterations` (1–10,000).
Polling also requires `interval_ms` (1–60,000) and `timeout_ms` (1–86,400,000).
Dropping the execution stream cancels an active wait or request and prevents later iterations. Use polling only for idempotent reads such as receipt/status
queries; the runtime never implicitly retries approval, signing, or transaction broadcast.

A request's `options.timeout_ms: 0` disables its own timeout. Inside a loop, the remaining loop
budget still caps that request, including requests in nested loops. A positive request timeout
uses the smaller of that timeout and the remaining loop budget.

## Assertions and Outputs

```yaml
checks:
  - kind: status
    equals: 200
  - kind: jsonpath
    path: $.json.quantity
    equals: { input: quantity }
```

The `equals` field in `jsonpath` is a typed JSON expression; string `"123"` does not match integer
`123`. For a Decimal sent as a JSON string, check the echoed string explicitly.

JSONPath selectors support root `$`, dot-separated object keys, and array indices (e.g.
`$.items[0].id`), excluding wildcards and filters. Step `exports` extract values from responses,
and flow `outputs` declare which inputs or step exports are returned to the caller.

An HTTP step publishes exports only if all checks and extractions succeed. A failure
stops execution unless the surrounding loop handles it. In v2 the terminal kernel
event is `FlowFinished { report }`. Read `report.outcome`, `report.failures` and
`report.outputs` to distinguish success, partial completion, failure and cancellation.

## API Catalog

Declare reusable operations in `apis`. The template keeps its `request` key. Put
`kind: http`, `api` and `bindings` directly on the calling step, as in the
[catalog example](examples/flows/httpbingo_catalog.http.yml).

```yaml
schema_version: 2
apis:
  uuid:
    parameters: [host]
    request:
      method: GET
      url: {concat: [{input: host}, /uuid]}
flow:
  name: catalog
  inputs: [{name: host, default: https://httpbingo.org}]
  steps:
    - id: seed
      kind: http
      api: uuid
      bindings: {host: {input: host}}
      checks: [{kind: status, equals: 200}]
```

Catalog `parameters` define local names referenced via `input` within the definition.
Compilation snapshots and validates both scopes. Bindings resolve in the caller's scope,
while all expressions in the API request, including `calc` and `auth.secret`, resolve against
the API parameters and built-ins. Direct input/output bindings preserve their JSON types;
text bindings render as strings. The request cannot implicitly capture unrelated flow inputs.
Missing or extra arguments, unknown API IDs, and cross-step references inside definitions produce
compile diagnostics.

Compiled plans own request and binding snapshots; modifying the source definition, catalog, or layout
leaves existing plans unchanged. A single plan can be cloned and executed across multiple sessions
with isolated variable state.

## Diagnostics, Persistence, and Limits

Use `multi::parse_document` and `Document::compile`. Both report errors through
`FlowProblem::diagnostics()` with a code, location, message and hint. For includes,
use the merged document's source map to identify the file to edit.

Inline HTTP steps require `method` and `url`. Catalog steps use `api` and must bind
every declared parameter. HTTP exports require `path` and collection exports require
`collect`. The compiler checks references and scopes even in skipped branches.

Unknown fields, unsupported versions, duplicate mapping keys, custom YAML tags, non-string mapping keys,
and non-finite numbers are rejected. YAML merge keys (`<<`) are not expanded and remain ordinary keys in
literal JSON objects. Document size is limited to 2 MiB and 96 nesting levels; JSON expressions are
limited to 64 levels. Set `CompileOptions::max_steps` to bound step definitions.

`multi::write_document_yaml` emits canonical YAML. It preserves definition and layout
semantics but can change comments, whitespace, key order and number representations.
Dropping the `multi::execute_document` stream stops subsequent steps. HTTP operations
that have already completed cannot be rolled back.

## HTTP v1 compatibility

The crate root reexports the HTTP v1 document codecs, diagnostics, inspection API, compiler and streaming runtime when the `http` feature is enabled. V1 retains its canonical YAML, legacy f64 calculations and per-expression depth/token limits; the v2 aggregate expression-analysis budgets do not apply to legacy compilation. [HTTP adapter and compatibility](../http-flow/README.md#compatibility)

The [original v1 fixtures](tests/fixtures/v1/) are kept outside the executable example
directory for codec and Rust plan parity tests.

## Verification

```bash
cargo test --locked -p postman-flow --all-targets
cargo test --locked -p postman-flow --no-default-features --features http --all-targets
cargo clippy --locked -p postman-flow --all-targets -- -D warnings
cargo fmt -p postman-flow -- --check
```

The HTTPBingo examples run against a mock transport in tests. The two tests in
`tests/transport.rs` require loopback sockets. Use `run_yaml FILE --check` to check
a standalone document offline. Running HTTPBingo examples live sends real requests.

### Safe interactive inspection

V2 emits kernel `OutputExported` events with typed values. Use `FlowValue::inspection()`
for a safe projection. HTTP `CheckFinished.inspection` provides categorical and numeric
detail independently of CLI assertion text.

Inspection preserves JSON types and explicit redacted JSON pointers (empty pointer means whole-value
redaction). No value means size/depth/node limit, not JSON null. It removes annotated secrets, sensitive
field names and known credential echoes from input/request/response bindings, including encoded strings.
Credential-budget exhaustion redacts whole values.

`RequestPrepared.inspection` provides sanitized, bounded resolved method/URL/query/headers/body
before the transport is polled. Dropping the stream at that point sends no request.
`ResponseReceived.inspection` includes terminal status/timing/headers/body even if later checks or
extractions fail. Sensitive exports are registered before projecting that response. These snapshots
are not raw wire captures: automatic transport headers/cookies and intermediate redirect requests are
not captured. Userinfo/fragments, file paths and binary/file contents are omitted. Duplicate parameter
and header names keep their order. Body previews use at most 8 KiB of source text; parameter collections
use at most 64 entries / 4 KiB. Oversized sections carry an omission reason; the complete snapshot still
obeys the 16 KiB inspection limit. Local callers that set `MultiSession::retain_local_http_originals`
can access an unredacted preview through `InspectionValue::original_json()` for explicit local
reveal or copy. Originals independently obey the 16 KiB / 2,048-node / depth-32 limits and keep the same content omissions; an unavailable
original returns `None`. `value()`, `json()` and `Debug` remain sanitized. Non-HTTP inspection
values never retain originals. GUI consumers keep request/response evidence session-only and use
`retained_byte_len()` to count both JSON representations against their separate HTTP retention
budget. Do not persist originals or include them in logs/reports. CLI report contents/schema are unchanged.

Credential names are matched as words (including snake/kebab/camel case), so `token_count` and
`secretary` are ordinary data. `Access-Control-Allow-Credentials` is a standard CORS policy header,
not a credential; its value must not become an echo-redaction pattern.
Only credential-named URL query parameters are automatically
registered as secrets; ordinary parameters such as `page` and `q` are not. Use `sensitive: true`
for custom secret inputs/exports. URL credentials retain raw, decoded and encoded match patterns.
Formatted JSON is prepared once; consumers additionally bound per-run retention. UI inspection is transient
and must not be persisted with the Flow document. Existing CLI report schema remains version 1.
