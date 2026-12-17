# Saved requests

In **HTTP**, choose **Save** or press Cmd+S on macOS or Ctrl+S on Windows/Linux.
On first save, enter a nonblank name of up to 120 characters without control characters.
Use the pencil button to rename it. Later saves update the same document. You can save
an unfinished URL or incomplete JSON.

Reopen a request from **Home → Saved requests**, **Browse…** or global search (Cmd/Ctrl+K).
Search lists saved documents separately from open tabs and History. Opening an existing
tab focuses it. Closing a tab leaves its saved document on disk. The app starts on Home
after a restart and lets you choose which requests to reopen.

## What is retained

| Part | Saved content |
| --- | --- |
| Request | Method, raw URL and ordered parameter/header rows, including duplicates, notes, disabled and unfinished rows |
| Body | Current and inactive body drafts, raw format, form fields and file references |
| Settings | Automatic or manual managed headers, authorization fields, timeout and redirect options |
| Scripts and Tests | Pre-request and response test source |

Save and Open never send requests, run scripts or upload files. Responses, generated runtime
values and the session cookie jar stay out of the document.

**Files** are stored by reference. Save resolves nonempty relative paths against the process
working directory without opening the files. Empty references stay editable. Cached sizes are
omitted. Replacing a file changes the next upload. Missing or unreadable files can prevent Send.

**Environments** are separate. Open preserves the saved URL even if a different environment
is active. Later [environment changes](guide.md#environments) can rebase matching open drafts
and mark them unsaved.

## Local storage and sensitive values

**Saved requests and History are unencrypted.** Keep both databases private. They live in
the [local application data directory](installation.md#local-application-data).

- `requests.sqlite3` stores all explicitly saved values, including passwords, tokens,
  Authorization and Cookie headers, query values and body content. New files are readable
  and writable only by their owner on Unix.
- `request-history.sqlite3` automatically stores completed HTTP sends, including explicit
  credentials, even without Save. History restores the sent snapshot and a limited,
  sanitized response preview where available. Later edits never change that snapshot.

SQLite transactions and revision checks protect the last saved version. A conflicting or
unreadable revision blocks overwriting. Preserve your edits separately and reopen the saved
version in a new session before retrying. If the database is inaccessible or incompatible,
restore access or a compatible backup and choose **Home → Saved requests → Reload**.
Malformed records are skipped with a warning and left intact. Valid records remain available.

## Unsaved changes and closing

A dot indicates unsaved editable content. Sending never saves it. [cURL imports](curl.md)
and History replays start unsaved. Replay opens another tab when needed to protect a draft.

Closing a modified tab, closing the window or using Quit offers three choices.

- **Save** waits for the write. A failure keeps the draft available for retry. Changes made
  during the write remain unsaved.
- **Discard changes** leaves the last saved document untouched.
- **Cancel** stops closing. Quit handles modified requests in turn. Cancelling a later
  decision leaves the remaining session open.

An untouched empty tab closes without prompting. Saving is explicit. Crashes, force quits
and shutdowns that bypass normal close or Quit can lose unsaved drafts.
