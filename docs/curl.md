# cURL import and export

On the HTTP rail choose **Import**, or use **Code → Import cURL**. Paste one literal POSIX
command, review the live preview and select **Import request**. This opens a new unsent,
unsaved tab with the pasted URL. It leaves the selected environment and other tabs alone.
Enter inserts a newline. Cancel, Escape, close or click outside to discard the import.

**Code** captures the current request with Send's normalization and validation, including
focused edits. **Copy code** copies the displayed text. Invalid drafts disable Copy.
The command includes explicit credentials and excludes the session cookie jar. Neither dialog
runs cURL, sends traffic, reads files or saves the request. See [saved requests](saved-requests.md)
before storing credentials.

Choose **Try example**, import the request and click **Send**. HTTPBingo echoes the object
in the response's `json` field.

```sh
curl 'https://httpbingo.org/post' \
  --header 'Accept: application/json' \
  --json '{"name":"Maya Chen"}'
```

## Supported commands

Use `curl`, `curl.exe` or a path ending in either, with POSIX syntax throughout. Commands
may use up to 256 KiB, single or double quotes, adjacent quoted segments, backslash escapes,
backslash-LF/CRLF continuations, grouped short flags, attached values, `--option=value` and `--`.

| Area | Accepted syntax and behavior |
| --- | --- |
| URL | One absolute HTTP(S) URL, positional or `--url`. Keep query order, duplicates, escapes and fragment. Percent-encode spaces and controls. |
| Globbing | Quote shell metacharacters. Use `-g/--globoff` for literal braces or brackets in paths or queries. IPv6 host brackets are allowed. |
| Method | `-X/--request` with uppercase GET, POST, PUT, PATCH, DELETE, HEAD or OPTIONS. Default GET, POST with data, `-I/--head` for HEAD. |
| Headers | Ordered `-H/--header` rows including duplicates, `-A/--user-agent`, literal `-e/--referer` and inline `-b/--cookie name=value`. |
| Auth | `-u/--user username:password` or `--oauth2-bearer`. Explicit Authorization takes precedence. Duplicate Authorization fields remain separate. |
| Inline data | `-d/--data`, `--data-raw`, `--data-binary` and `--data-urlencode` join with `&`. Repeated `--json` fragments concatenate. Do not mix JSON and data flags. |
| Query | `-G/--get` appends data after the existing query and before the fragment. Use `-X GET` to send a GET body. |
| Limits | `-m/--max-time` accepts 0–86400 seconds with up to three decimal places. Zero disables timeout. `--max-redirs` accepts 1–100. |
| Compression | `--compressed` maps to automatic decoding. A `Range` header disables decoding and conflicts with `--compressed`. |
| Presentation only | `-s/--silent`, `-S/--show-error`, `-v/--verbose`, `-i/--include` and `--no-progress-meter` leave the request unchanged. |

All seven methods accept data. An explicit empty body (`--data-raw ''`) differs from None.
`--data-raw '@literal'` keeps the leading `@`. Valid JSON retains its original bytes.
Form data uses URL encoded mode only if it round-trips exactly. Other text, including
malformed `--json`, stays Raw with its content type.

Data bodies default to `application/x-www-form-urlencoded` and Accept defaults to `*/*`.
`--json` supplies JSON Content-Type and Accept even with `--get`. Explicit headers win.
`Content-Type:` and `Accept:` suppress defaults. Suppression conflicts with an explicit value
for the same name. Managed auth may change casing or move one field past differently named
headers. Repeated values retain their order.

## Explicit boundaries and native adaptations

Import errors disable confirmation. Paste resolved values. Shell expansion, substitution,
ANSI-C quoting, pipes, redirection, chaining, unmatched quotes, unescaped command line breaks,
null bytes and CMD/PowerShell syntax are unsupported. Single-quote literal `$` characters.

Import rejects multiple URLs, URL credentials, custom verbs, conflicting modes, interactive
passwords, header or cookie files, stdin, file bodies, multipart, automatic Referer, forced
empty `Name;` headers and suppression of other fields. Proxy and certificate flags including
`-k/--insecure` are unsupported. TLS verification stays enabled. Send uses the app's session
cookies, User-Agent and decoding policy.

## Redirects

Import defaults to **Do not follow** and a limit of 50 hops. Enable redirects with
`-L/--location` or [`--follow`](https://curl.se/docs/manpage.html#--follow).
**`--follow` requires cURL 8.16+**. With no body, cURL can keep a forced method across a
redirect where the native client switches to GET. Export includes the hop limit and any
enabled timeout.

| Request with redirects | Required behavior |
| --- | --- |
| GET or HEAD without a body | `--location` works. Bodyless HEAD exports as `--head`. |
| POST with a body or form | Let data imply POST with `--location`. Explicit `-X POST` requires `--follow`. Omit `--post301`, `--post302` and `--post303`. |
| GET with a body | Use `-X GET` with `--location` or `--follow` and both `--post301 --post302`. Omit `--post303`. |
| HEAD with a body | Use `-X HEAD` with `--location` or `--follow` and `--post301 --post302 --post303`. `--head` conflicts with body data. |
| PUT, PATCH, DELETE or OPTIONS with a body | Use `--follow --post301 --post302`. Omit `--post303`. `--location` would force the custom method. |
| POST, PUT, PATCH, DELETE or OPTIONS without a body | Both import and export reject this even with `--follow`. Disable redirects or supply an explicit empty body. `--get` data is query-only. |

On 301/302, POST becomes bodyless GET. On 303, every method except HEAD becomes bodyless
GET. Other cases, including 307/308, retain method and body. Empty bodies follow the same
rules. With `-X HEAD` and data, cURL may wait for response bytes if Content-Length is nonzero.
See the [real cURL comparison](release-smoke-test.md#repeatable-controlled-checks).

## File export

**Code** supports None, JSON, Raw, URL encoded, Form-data and Binary. Disabled rows are
omitted. Binary exports as `--data-binary '@path'`. Multipart text uses `--form-string` and
files use `--form` with quoted paths and optional filenames. Relative paths get `./` so a
file named `-` stays a file. Running the command needs access to those files.

Use nonempty UTF-8 paths and an explicit, valid media type without parameters for every
multipart file, since cURL guesses an omitted type. Empty multipart bodies, empty field names,
names containing `=`, double quotes, CR, LF or NUL, and multipart paths or filenames containing
CR, LF or NUL disable Copy. File and multipart commands cannot be imported.
