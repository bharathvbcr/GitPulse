# Waylode logs

Waylode keeps its own plain-text log on disk so a problem can be looked into
after the fact, by you, by a maintainer, or by an agent, without Waylode running.
Files are kept for **7 days**, under a size cap, and are never uploaded.

This page is the reader's guide. In the app, **Diagnostics → Log files** shows the
folder, its size and what was last cleaned up, and opens it for you.

## Where the logs are

| OS | Folder |
| --- | --- |
| macOS | `~/Library/Logs/Waylode/` |
| Windows | `%LOCALAPPDATA%\Waylode\logs\` |
| Linux | `$XDG_STATE_HOME/waylode/`, or `~/.local/state/waylode/` when that is unset |

`WAYLODE_LOG_DIR` points every Waylode process at another folder. The
transition-era `gitpulse*` binaries still write to a `GitPulse` folder in the same
place (and `GITPULSE_LOG_DIR`); the same retention applies to it.

On macOS and Linux, Waylode run as root keeps no log file and no crash record when
this folder is among another user's files, as with `sudo wl` on macOS: files that
root made there would stop that user's Waylode from writing its own logs. Its
warnings and errors still go to the terminal, and a folder named with
`WAYLODE_LOG_DIR` is used.

**Diagnostics → Log files → Copy folder path** gives the exact folder on your
machine, and **Open logs folder** opens it.

DevCouncil's own background processes (`devmap`, `devcouncil`) keep a separate
log in a DevCouncil log directory (`~/Library/Logs/DevCouncil` on macOS), not in
the folder above. A problem that is really in code intelligence or verification
may need that folder as well.

## What is in the folder

One log per Waylode program, named after its binary:

| Binary | What it is |
| --- | --- |
| `waylode` | The app |
| `wayloded` | The background daemon |
| `waylode-mcp` | The MCP server agents talk to |
| `waylode-hook` | The agent hook |
| `waylode-ptyd` | The terminal host |
| `waylode-worktree` | The worktree command line |
| `wl` | The command line |

For each binary there is:

- `<binary>.log`: the **live** file the running process appends to.
- `<binary>.<YYYY-MM-DD>T<HHMMSS>Z.log`: an **archive**. The live file rotates
  into an archive when it reaches about 2 MB or when the UTC day changes, so one
  file never mixes two days.
- `<binary>.log.1`: a **legacy** archive from before dated rotation. It is read
  and pruned like any other, and sorts oldest.

A `.lock` file beside a log is bookkeeping for rotation; leave it alone.

## Line format

One entry per line, UTC time:

```text
2026-11-28T09:14:03Z WARN [git] fetch timed out for origin
<ISO UTC> <LEVEL> [target] message
```

- `LEVEL` is `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`.
- `target` names the part of the program that wrote it. UI errors, warnings
  and uncaught exceptions arrive as `frontend:<source>` (for example
  `frontend:uncaught-error`, `frontend:ipc`). The frontend sends only warnings and
  errors, at most 120 lines a minute; if lines were lost, an `INFO` line from
  `frontend:forwarder` says how many.
- Each process writes a **session marker** when it starts, so you can tell runs
  apart:

  ```text
  --- waylode start pid 4821 at 2026-11-28T09:12:40Z (v0.0.9, macos aarch64) ---
  ```

- A message is one line: newlines in it are escaped, and an entry longer than
  32 KB is cut with a marker saying so.

## What is redacted

Credentials are redacted before a line is written, not afterwards: bearer tokens
and `Authorization` headers, API keys and tokens, private-key blocks, secret-named
fields in JSON and in command lines (`--password`, and similar). A redacted value
reads `<redacted>`. Frontend messages are redacted in the app and again by the
backend.

Redaction is pattern-based. It does not remove repository names, branch names,
file paths or commit messages, which the log needs in order to be useful. The
report that **Report an issue** copies replaces your home folder with `~`, but you
should still read it before you post it.

## Retention

- Files older than **7 days** (by last modification) are deleted.
- The folder also has a **size cap** (128 MB across all binaries, shown in
  Diagnostics). When it is exceeded the oldest archives go first. If that removes
  a file newer than 7 days, Diagnostics says the record covers less than the
  full window.
- The **app** (`waylode`) and the **daemon** (`wayloded`) run the cleanup at
  startup and then daily. Nothing else deletes from the folder, and it only
  touches files named for a Waylode binary, never a link, a lock file or a
  folder. A running process's live file is left alone.
- If a file could not be removed, Diagnostics shows why under the last cleanup.

## How much is recorded

A release build starts at `INFO` (a development build at `DEBUG`). Two ways to get more:

- **Diagnostics → Log files → Detailed logging until restart** records `DEBUG`
  lines from Waylode's own code in the running app. It resets when Waylode quits.
  Turn it on, reproduce the problem, then report it.
- `WAYLODE_LOG_LEVEL=error|warn|info|debug|trace` sets the level a process starts
  at, for every binary (`GITPULSE_LOG_LEVEL` is still read). Turning Detailed
  logging off returns to this level, not to a fixed one.

Debug logs are larger. The size cap still applies.

## Reporting an issue

1. Open **Diagnostics** (the bug button in the title bar, or the command palette).
2. Expand **Log files** and choose **Report an issue**.
3. Waylode copies a report to your clipboard (app version, OS, log folder and
   retention, then the diagnostics and the recent log) and opens the new-issue
   page. Paste the report into the issue.

The report goes on the clipboard, never into a URL. Read it first: it is
redacted and shortened (`~` for your home folder), but it can still name private
repositories or branches. If you would rather not paste something, delete the
lines.

If Waylode will not start, attach the newest `waylode.log` (and the
`waylode.<date>.log` archive from the same day) from the folder above by hand.

## Ask your agent

An agent that can read your files can read these logs. A prompt you can paste:

> Read docs/LOGS.md in the Waylode repository, then look at the newest files in
> my Waylode log folder (macOS: `~/Library/Logs/Waylode`). Find the last
> `--- waylode start` session marker, read the `WARN` and `ERROR` lines after it,
> including any `frontend:` ones, and tell me what went wrong and what to try.
> Do not edit or delete anything in the log folder.

Useful commands for the same job:

```sh
ls -lt ~/Library/Logs/Waylode | head
rg -n '^\S+ (ERROR|WARN) ' ~/Library/Logs/Waylode/waylode.log | tail -50
rg -n -- '^--- ' ~/Library/Logs/Waylode/waylode.log | tail
```

## For contributors

- The writer, rotation and pruning live in `src-tauri/src/logging.rs` and
  `src-tauri/src/logging/` (`retention.rs`, `forward.rs`).
- The frontend's contract is `src/lib/diagnostics/logFiles.ts`: the four
  `cmd_diagnostic_log_*` commands. `src/lib/diagnostics/forward.ts` queues
  warnings and errors from the Diagnostics store (flushing every 2 s or at 20
  entries, at most 50 per call, one call in flight, a bounded queue). It calls
  Tauri directly, not through `ipc/invoke`, and swallows its own failures, so a
  failed forward can never become a diagnostic that is forwarded again. It is
  active only in the Tauri runtime.
- The modal's report text is built by `src/lib/diagnostics/logReport.ts`.
- A check that could not run must never read like one that passed: when the log
  folder cannot be read, the report says so rather than omitting the section.
