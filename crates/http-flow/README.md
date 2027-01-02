# http-flow

For HTTP workflows, start with [Flow DSL v2](../postman-flow/README.md#http-workflows-in-v2).
Use `schema_version: 2` and put `kind: http` on the step alongside `method` and
`url` or `api` and `bindings`. Check the [HTTPBingo examples](../postman-flow/examples/flows/)
from the repository root without configuring SQL.

```sh
postman-g check crates/postman-flow/examples/flows/
```

## Rust API

Use [postman_flow::multi](../postman-flow/README.md) with `DomainSet::HTTP` to
parse, compile and run a document. The [editor schema](../postman-flow/flow.schema.json)
covers the complete Flow v2 language. MCP `schema {"domains":["http"]}` returns
the HTTP-only schema.

This crate supplies the HTTP primitives shared by the compiler and Flow Studio.

- `http_step_schema_json` describes HTTP steps. `decode_http_step` and
  `encode_http_step` convert an inline request between its flat step object and
  `HttpStepDefinition`. Field codecs let the inspector edit expressions without
  resolving inputs or sending a request.
- The protocol module handles signing, JSONPath extraction, response checks and
  bounded inspection. `HttpEvent` carries only `RequestPrepared`, `ResponseReceived`
  and `CheckFinished`. The kernel owns step outcomes, cancellation and loop progress.
- Use sanitized inspection values for reports. Original HTTP data is opt-in for
  local inspection and must stay out of logs and saved documents.
