# Terminal

The **Dock** is the panel beneath the active view. **Shell** is its workspace,
**Agents** and **Console** are lenses that take Shell's place, and **Explorer** is a
toggle for the file tree beside Shell's panes. Toggle the dock with **Ctrl+`** (⌃` on
macOS) and use **⌥⇧⌘1–4** (**Ctrl+Alt+Shift+1–4** on Windows and Linux) for Shell,
Agents, Explorer and Console. Each session inside the Dock is a terminal, and the rest
of this page is about those.

Open the dock with **Ctrl+`**. Its header is one row: the Shell / Agents / Console
track, the Explorer toggle beside it, and
the checkout on the left (with a single status chip when the checkout has
conflicts or cross-worktree collisions, or "Collisions unverified" when not every
worktree could be checked for them, or the check failed), and **Find**, **⋯ Dock options**,
**Expand** and **Hide** on the right. Less frequent actions — clear scrollback,
all sessions, float or dock, tab options, find a session — live under **⋯**.

- **Shell** — the workspace: every tab (shells, agents, browser and file tabs) and
  every split.
- **Agents** — agent sessions here and in other repositories, launchers for new
  agents and *Follow edits*. Picking one opens it in Shell.
- **Explorer** — not a place but a toggle: it shows or hides the file tree beside
  Shell's panes (from Agents or Console it brings Shell forward first). Clicked files
  open as a tab, a split, or in the Code view. There is one file tree per checkout:
  while the sidebar's Explorer shows the same checkout, the dock's Explorer takes you
  to that tree instead of opening a second one, and the sidebar's **Move Explorer to
  the dock** button moves the tree here.
- **Console** — single commands with capped output and per-run policy verdicts. It is
  not a terminal: use Shell for an interactive session.

The dock remembers the last section you used.

The dock stays below the current view; **Expand the dock**
gives it as much of the window as will fit (up to 2400px) and **Restore dock
size** returns to its previous height. When expanded, the dock hides and marks `inert`
the underlying view, ensuring focus remains strictly inside the terminal and preventing
accidental background mouse or keyboard interactions. Dragging the splitter can also grow past
the old 900px cap.

**The dock belongs to one repository tab.** Opening a terminal in one repository
does not open it in the others, and switching to a repository whose terminal you
have not opened shows that repository whole. Because hosting a terminal panel
starts a shell, this is also what stops a walk through several repositories from
spawning a shell in each. Each repository remembers whether its dock was showing,
including across a restart, and its dock reappears when you return to it.

Hiding the dock or switching repositories preserves its shells. Closing a terminal
tab terminates that session. Closing a repository tab closes its terminal sessions,
and Waylode asks first when there are any — **Close Other Tabs** and **Close Tabs
to the Right** count every repository they would discard.

A Manvi session is the wrap around DevCouncil components (policy, agent hosting). Waylode uses it here without requiring the rest of the DevCouncil suite.

Choose a session type in **New session type** (searchable), then press **+**. The
command palette also names each one directly — *New Terminal Session*, *New Claude
Session*, and so on — which opens this repository's dock if it is hidden and starts
the session in one step. Each repository keeps its own tabs. The tab strip scrolls
horizontally — including with a vertical wheel — and compresses labels once more
than four tabs are open.

Terminal launchers saved in **Settings → Agents → Custom CLI Launchers** are listed
after the built-in types: in **New session type**, in **New Split With…** and in the
status bar's terminal pill. One starts the saved program with exactly the saved
arguments and environment, at the repository root, with none of the flags Waylode adds
to its own agents. Under Contained isolation it runs in Waylode's OS sandbox, whatever
the program is called. Under Container isolation it does not start.

**Find terminal session** searches this repository's tabs. **All terminal sessions**
searches across repositories and shows each session's repository, launcher, and
status. **Go to** brings a session on screen wherever it is running, switching
repository tabs and opening that repository's dock when the session lives in
another one. A session working on a task — a task terminal, or one adopted after a
reload — also offers **Task**, which opens that task on the Tasks board; an ended
task tab offers **Open task** beside its disabled Restart, since a new attempt
starts from the task. The link reads the task from the attempt's run record, the
one place that names it. **Close session** frees capacity. A failed close stays
listed with an explicit retry; it does not silently release a live process.

A repository tab carries a terminal glyph while it holds live sessions, with a count
past the first, so a shell running in a repository you are not looking at is still
visible — and so the answer to "what is using every slot" is on screen.

How many sessions may be open at once across repositories, including starts
and closes still in flight, is **Settings → Agents → Terminal sessions open at
once**: 32 until you change it, up to 128. The toolbar's session count shows
it (`12/32`). A change applies to the next session; lowering it closes
nothing, and new sessions wait until enough close. The ceiling bounds each
session's PTY pair, reader thread and 512 KiB output window, and stays well
inside macOS's system-wide PTY allowance, which other terminals share.

Use **Terminal tab options** to rename a tab, move it left or right, copy selected
text, copy retained output, or export retained output through a native save dialog.
An empty custom name restores the program's automatic title. Program tab titles route
through `sessionActivity.clean()`, which sanitizes escape sequences, non-printable controls,
and split Unicode surrogate pairs. Inactive tabs mark
unread output; ended and failed sessions remain inspectable and can be restarted.
Terminal input write operations measure timeouts as an idle stall bound rather than a
cumulative total duration, preventing high-volume writes from prematurely aborting.

**Split terminal** displays two sessions without restarting them. Wide panels put
them side by side; narrow panels stack them. Short docks scroll their panes so
Find and the terminal grid remain usable. **Close split view** preserves both
sessions. Selecting a third tab replaces the second pane.

**Find** searches the active session's retained output, including wrapped lines and
Unicode text. It supports next/previous matches and case sensitivity. Search is
literal, limited to 256 characters, and searches whatever scrollback the session keeps
(see **Scrollback** below).
At 1,000 highlighted results the UI reports **1000+ matches**, not an exact total.

Use **Latest output** to return from scrollback. Scrolling back while a session
prints keeps your place; the view does not return to the bottom until you press
**Latest output** or type. A mouse-wheel notch glides over about 150 ms instead of
jumping several rows at once, and with a wheel or a trackpad the text moves by
pixels rather than whole rows, coming to rest on a whole row (**Settings →
Terminal → Smooth mouse-wheel scrolling in terminals** turns off both; on by
default; a system "reduce motion" setting turns them off too). A trackpad scrolls
directly, without the glide. Full-screen programs, and programs that have turned on
mouse reporting, keep the wheel and are never shifted. **Clear scrollback** retains the
current prompt and session. Text-size controls in the footer change that terminal
from 10px to 24px; click the size to reset it to 12px. The chosen size becomes the
default for future sessions. The new-session launcher and dock height are also
saved. Shell processes, tab names, and scrollback are not restored after app exit.

From **Coverage**, select **Claude Code** or **Codex** and use **Generate coverage**
or **Improve coverage** to open a new agent session in that repository. **Preview
prompt** shows the exact task, detected languages, accepted report paths and
current coverage snapshot; **Copy agent prompt** lets you use an existing session.
These actions remain available without coverage or after a scan failure. The
agent uses its configured permissions and may ask for login or approval in the
terminal. **View agent session** returns to that tab, including its finished
transcript; **Rescan results** checks the artifacts after the run.
See [coverage generation](COVERAGE.md) for details and verification.

Saved tasks can also launch a dedicated terminal session from their run controls.
Waylode binds the launch to the saved brief, selected checkout and a single run
attempt. Reconnecting a tab keeps the same live process and its scrollback; ended attempts
need an explicit new launch from task details. Process exit does not accept the
task; the agent marks it Done or Review itself through the Waylode MCP server.

A task's agent gets the same notification flags as an agent tab (*Configure
agent CLIs Waylode launches* in the session notification settings), so one waiting on a permission prompt in a
hidden tab still raises an alert. The same notice also reaches the task's
Agents pane, as `gitpulse-session-attention`: every agent notice is announced
there within a second, whether or not a banner was shown (you were looking,
banners are off, quiet hours), so the pane can say "Needs your permission"
and what was asked.

With the Waylode plugin installed, Claude Code's hooks say more than its bell
can. `PermissionRequest` shows "Needs your permission · Bash: cargo test" on
the board the moment the dialog opens — the `Notification` that raises the
banner comes about six seconds later, and only if the dialog is still up, so a
call another hook approves never banners. `Stop` shows the turn as finished.
And a request ends when it is answered, wherever it was answered: typing into
the terminal, a prompt submitted from anywhere (`UserPromptSubmit`), the
approved tool running (`PostToolUse`, matched to the exact call it was asked
for, so another call in the same batch finishing does not end it), or the
session ending — including a process killed before its own hooks could run.
An answered request's banner is taken down from Notification Center. The
terminal's own automatic replies (focus, cursor reports, mouse) answer
nothing. A bell rung for the same moment as a hook report is folded into it
rather than becoming a second, reasonless banner, and the rate limit delays a
banner rather than discarding it, most urgent first. The setting **Count a terminal
bell as waiting for you** in **Settings → Agents** (default off, `asksForReader`)
controls whether bells count as waiting prompts; when enabled, terminal bells from hook-less agents count as waiting prompts, and while off (default), terminal bells ring
without updating the attention badge. A window that reloads
reads what stood while it was not listening, with its real age. The tray shows
the attention mark while an agent is waiting on you. Which of Claude Code's settings files an
agent loads is **Settings → Agents → Claude Code settings files** (user,
project, local; all three — Claude Code's own default — until you change it).
It applies to task attempts and new Claude tabs alike, as `--setting-sources`.
It does not cover Claude Code threads in Manvi or sessions on a remote runner,
which always load the project's files.
Turning off project and local stops a repository's `.claude/settings*.json`
from widening an agent's permissions, and also drops that repository's
allow-lists and hooks, its own `deny` and `ask` rules, and the project's
`CLAUDE.md`, rules, skills, subagents, commands and MCP servers. The choice
holds at the `Contained` level too: a Contained Claude Code session loads the
project's settings files unless you turn them off, and programs named there, such
as hooks, a status line command or an `apiKeyHelper` script, run outside Claude
Code's Bash sandbox. So do local MCP servers that the project's `.mcp.json`
names. The settings files can also allow commands without asking, and add folders
and web addresses for Claude Code's own file and web tools; the paths and tools Waylode denies stay denied. [Security](SECURITY.md)
says what the sandbox itself takes from them. Managed task runs, which
are not Manvi threads, always load your user settings only; that is Manvi's rule, since project settings could answer the approvals the
managed lane exists to show you.

**Settings → Agents → Agent models** chooses which model each agent starts
with, for task attempts and new agent tabs alike; empty means the CLI's own
choice. Claude Code takes a model (an alias such as `opus`, `opusplan` or
`sonnet[1m]`, or a full model name), an effort level, up to four fallback
models (`--fallback-model`) and an advisor model (the `advisorModel` setting,
passed in the same session-only `--settings` object as the notification
channel — Claude Code's `--advisor` flag is hidden from its `--help`, and a
task launch only passes what the installed build can be shown to support).
Antigravity takes a model (a slug from `agy models`) and an effort level;
Codex and Grok take a model only, because neither lists the effort values it
accepts. A task attempt checks that the installed CLI advertises each control
and the chosen effort level before starting. Waylode checks that a model name
is well-formed, not that it exists: the CLI reports one it cannot use, except
Antigravity, which falls back to its default model with a warning. Managed
sessions are not affected; Manvi starts those with the CLI's own model.

The model fields suggest names from each CLI where it has them.
**List models** on the Antigravity row runs `agy models` (from the temporary
directory, never the repository; it asks Antigravity's service under your
sign-in, so it is only run when you press the button) and offers that account's
models; the answer is reused for ten minutes unless you press **Refresh
models**, and a stored model the list does not contain is flagged. Claude Code
publishes no model list — it has no command for one, and the API's list needs
credentials Waylode does not read — so the Claude row offers its built-in
aliases plus the models your `~/.claude/settings.json` names (`model`,
`advisorModel`, `availableModels`). Codex has no model list, and `grok models`
talks to a background process it may start, so neither is asked. A listing
that fails says why and keeps the last list it had.

Claude Code is also given the attempt's id as
its session id and the brief's private folder as a readable directory. An ended
Claude Code attempt offers **Resume conversation**: Waylode looks for the
transcript Claude Code saved for that session and, if it is there, opens a new
Claude Code tab in the attempt's checkout with `claude --resume`, in the
attempt's own permission mode. If there is no saved conversation (attempts
launched before this, or one Claude never got as far as saving), or its checkout
has been removed, it says so instead of opening a tab. These handoffs remain user-controlled CLI sessions; structured managed-run
questions and approvals use the separate Manvi protocol. See
[Tasks and workspaces](TASKS_AND_WORKSPACES.md) for copying, permissions and
verification limits.

A plain Claude Code tab gets the same treatment. A fresh launch is given a
session id Waylode records; a tab that takes over a running session (after a
reload, or from Sessions) keeps the record already made for it and never makes
a new one. When a signal from outside ends the session, the tab — and, for a
burst of them, the incident's **Resume N** — offers **Resume** only if Claude
Code saved a transcript for it. If it saved none, nothing is offered; if the
transcript could not be checked, the tab says so instead of guessing. A Close
from Waylode, from the tab or from Sessions, never offers Resume, and neither
does the program ending on its own; a tab's view closing while the agent keeps
running does not end its record. "Resume N" reports what each relaunch did:
started, waiting for a free terminal slot, or failed.

Not verified against the Claude Code CLI, and relied on only as stated: whether
`/clear` or `/resume` inside a session moves it to another session id (the
transcript Waylode looks for would then be the old one), and whether a session
killed before its first message ever has a transcript (if not, it is correctly
not offered).

If the window reloads, the terminal processes it started keep running: they are
detached rather than stopped, so one that prints a lot is no longer killed for
lack of a page to show it. The reloaded window lists them under **Sessions** as
still running, counts them against the session limit, and can stop them or
show one again with **Go to**, which takes the same process over in a new tab
(a task attempt's comes back as its own task tab). Output printed while the
window was reloading is not kept, so the new tab starts empty; a full-screen
program such as Claude Code is made to repaint, and a shell shows its next
prompt.

If the terminals of a split ended with the app or the computer, the dock opens
one fresh shell and the split is offered instead: a dot on the split layouts
button, and **Reopen last split** at the top of its menu, with **Forget** beside
it. Reopening starts new sessions. Agents start fresh, nothing is typed into
them, and pages, snippets and working folders do not come back. It opens every
pane or, when there is no room for all of them, none. Waylode keeps the kinds of
session, the names you typed and the file paths, on this computer, for 14 days.
**Settings → Terminal → Splits after a restart** can reopen splits made only of
shells and files by itself; a split with an agent or a saved launcher always
waits for you.

| Shortcut | Action |
| --- | --- |
| Ctrl+Shift+T / Ctrl+Shift+W | New shell / close current session |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous terminal tab |
| Left / Right / Home / End on a focused tab | Navigate the tab strip |
| Command+F or Ctrl+Shift+F | Find in active terminal |
| Enter / Shift+Enter in Find | Next / previous result |
| Escape in Find | Close Find and focus the terminal |
| Command+C / Ctrl+Shift+C (with selection) | Copy normalized terminal selection |
| Command+Shift+C / Ctrl+Alt+C | Copy last completed OSC 133 command output |
| Command + / − / 0 (Ctrl+Shift on Windows/Linux) | Increase / decrease / reset text size |
| Up / Down on the dock separator | Resize the dock |

## Copy, Select-to-Copy, and multi-shell execution

- **Select-to-Copy (`terminalCopyOnSelect`):** Enabled by default (`true`), copying non-whitespace selections on pointer release (or double/triple-click / Select All) without spamming the clipboard mid-drag. Toggleable in Settings -> Terminal, tab options, and the viewport context menu.
- **Normalized copy & empty-selection guard:** Trailing padding before newlines and at selection end is stripped; `Copy` with no selection preserves the existing clipboard instead of overwriting it with empty text.
- **OSC 52 (write-only):** Programs running inside the PTY can write UTF-8 text to the clipboard via `OSC 52` (capped at ~1 MiB UTF-8); clipboard read queries (`?`) are ignored.
- **Command blocks & viewport context menu:** Right-click on the terminal canvas (or hold `Shift`/`Alt` in mouse-tracking TUI apps) opens Copy, Copy as Markdown, Paste, Last Command / Output, Insert into New Split Shell (one line, which you read and send with Enter), and Send to Agent actions. Completed `OSC 133` command blocks also show inline `Copy` (`Shift+Click` includes `$ command`) and `↻ Shell` buttons in the gutter badge, and successful copies flash briefly in the fixed-height status row.
- **Agent shell execution & opt-in shell reads:** Both MCP callers (`waylode_terminal_exec`, `waylode_terminal_spawn`, `waylode_terminal_list`, `waylode_terminal_wait`, `waylode_terminal_read`, `waylode_terminal_send`, `waylode_terminal_close`, `waylode_terminal_open_file` — legacy `gitpulse_terminal_*` names also accepted) and `waylode-hook term` support caller-scoped standalone multi-shell orchestration as well as in-PTY `WAYLODE_TERMINAL_SESSION` + `WAYLODE_SESSION_TOKEN` (legacy `GITPULSE_*` fallbacks) callers. `waylode_terminal_spawn` accepts optional `model`, `mode` (`inspect`, `ask`, `edit`, `auto_review`, `preapproved` — `bypass` is never selectable over MCP), and `settings` (a JSON settings file of at most 64 KiB, named relative to `repo_path`, for `claude`) for agent children rather than hand-typed shell commands. The file may hold only `$schema`, `model`, `effortLevel`, `fallbackModel`, `advisorModel`, `alwaysThinkingEnabled`, `autoCompactEnabled`, `includeCoAuthoredBy`, `showThinkingSummaries`, `verbose`, and in `permissions` the lists `deny` and `ask` and `disableBypassPermissionsMode: "disable"`. Any other key is refused by name, and so are `allow` rules, because Waylode cannot tell whether they stay within what the starting agent may do. Claude Code gets the checked content, not the path, and the 64 KiB limit also holds after the folders of rules such as `Read(/keys/**)` are written out. Every other launcher refuses `settings`; choose the model and permission mode of `agy`, `codex` and `grok` with `model` and `mode`. With `isolate_worktree` or `worktree_branch` the file is read in `repo_path` before the worktree is made, so a refused file leaves no worktree or branch behind. When a spawned child raises a permission prompt (`permission_prompt` hook report via `note_prompt_notice`, or an `agy` dialog detected off screen), `waylode_terminal_wait` wakes with `matched_reason: "needs_input"` and surfaces `agent_prompt` so the caller can name the tab instead of guessing consent. `waylode_terminal_read` supports up to `1000` lines (`64 KiB`), `offset_lines` paging over `2000`-row scrollback, `grep`, and `last_command_only`. Enabling `allow_agent_shell_reads` in Settings -> Agents grants read-only `list(include_repo_shells=true)` / `wait` / `read` access (`owned: false`) to user `"shell"` tabs while keeping `send`, `close`, and targeted `exec` strictly scoped to caller-spawned shells. Port probing (`cmd_terminal_listening_ports`) excludes ports opened directly by an agent CLI (`agy`, `claude`, `codex`, `grok`, `manvi`), while stopping agent ownership at interactive/command shells (`SHELL_PROCESS_NAMES`) so dev servers started by an agent's shell tool remain visible.

Holding the new/close shortcut does not repeatedly create or terminate shells.
IME composition and the shell's ordinary Ctrl+F binding are preserved. On Windows
and Linux so are Ctrl+R and Ctrl+O; outside a terminal those three search, refresh
and open a repository.

## Browser sessions

On macOS, **Browser** is also a session type: a tab that shows a web page, for
looking at the UI you (or an agent) are building next to its terminal, or at the
documentation for it. Choose it in **New session type** and press **+**, use **New browser**
in an empty dock, or run *New Browser Session* from the command palette. Type an
address — `localhost:5173`, a bare port such as `3000`, a website such as
`example.com` (taken as `https://`), or a full URL — and press **Open**; **Back**, **Forward** and
**Reload** sit beside it, and the page's title names the tab.

- **Any website, or local addresses only.** Any `http` or `https` address opens.
  Turn on **Settings → Terminal → Browser → Only open local addresses** to refuse
  anything that is not `localhost`, `127.0.0.0/8` or `::1`, including a remote
  frame inside a local page; the session says which address it blocked. The
  setting is on every plan and applies to the next
  page loaded.
- **What a website cannot do here.** Links that open a new window, downloads, and
  the camera and microphone are refused, and sign-ins are gone when the session
  closes. Use **↗** for those.
- **No access to Waylode.** The page runs in its own webview with no route to
  Waylode's commands and its own non-persistent storage
  ([Security](SECURITY.md#browser-sessions-pages-with-no-route-to-waylode)).
- **The page is a native view over the tab.** It follows the tab's area as the
  dock moves or resizes and with the interface size, and it is hidden while the
  tab is not on screen (another tab, Console, a hidden dock or repository) and
  while a menu, dialog or toast of Waylode's is drawn over it — a native view
  would otherwise cover them. Overlays portaled to the page body (every menu,
  dialog and toast) are detected at any size; any other overlay is found by
  hit-testing a grid at most 64px apart (a ninth of the page on a larger
  one), so one smaller than that can be missed. The page hides a frame or two after an overlay appears.
- **Localhost links open here.** Clicking a `localhost`, `127.x` or `[::1]`
  address in terminal output opens it in a browser session in this dock
  (another link, or a session that cannot open, still goes to your system
  browser). **↗** in the address bar opens the current address in your system
  browser.
- **The Preview chip names a server this terminal runs.** When the terminal's
  own processes listen on a local port (a dev server it started), its status
  strip shows **Preview :port**, which opens that page in a browser session
  beside it; **×** hides it for that address. An address printed in the output
  only chooses which port and path to offer: no chip appears until the session
  is listening there, so an agent quoting `localhost:5173`, a log line or a
  server that has stopped puts none up. The port is checked as soon as the output
  names it, so the chip follows the line that announced the server. A shown chip
  comes down when the command that ends (a server stopped with Ctrl-C) leaves
  its port closed, or after two checks in a row, every 15 seconds and not while
  dismissed, find it closed. Output replayed when you reopen a session is not
  read for addresses. A server outside the terminal's processes (a container,
  a tmux server) gets no chip; type its address instead.
- **Nothing answering is said.** A page opened or loaded at an address nothing
  listens on, or a website whose name is not found, says so instead of staying
  blank (the web view reports no failed load, so the session checks first; a
  website that takes over 2 seconds to check is simply loaded); **Try again** (or **Reload**)
  loads the address again once the server is up. A server that answers with an error page shows
  that page.
- **Agents can open one.** An agent calls the `waylode_browser_open` (legacy alias `gitpulse_browser_open`) MCP tool
  with a trusted repository and a local address; Waylode comes to the front,
  opens that repository and its dock, and shows the page — reusing, and
  reloading, a session already on that address, so an agent that edits and
  asks again shows the change. Requests from several agents wait their turn,
  and one that cannot be carried out is shown as a notice. The tool only
  opens pages: an agent cannot read, drive or close them. Agents open local addresses only; open any other page yourself.
- **Keys go to the page while it has focus,** so the dock's shortcuts work again
  once you click the address bar or the tab strip.
- A browser tab runs no process: it does not count against the terminal session
  limit (at most 8 browser sessions are open at once), closing it asks nothing,
  and Find, Clear scrollback and the output actions do not apply. Browser
  sessions are not restored after a restart or a window reload; the reload
  closes them.

## Input, output, and recovery

Typing and paste are delivered in order in chunks of at most 16 KiB. The pending
input limit is 1 MiB; a paste that would exceed it is refused in full with a visible
message. Invalid Unicode is also refused before any portion is sent. Failed or
timed-out writes are not retried, since part of a command may already have arrived;
restart the session before entering more input.

On Unix (`#[cfg(unix)]`), PTY sessions live in `waylode-ptyd` (protocol 6), survive a quit or a crash,
and a quit with sessions running asks whether to leave them or stop them. **Settings →
Agents → Keep managed agent runs running when Waylode quits** (`keep_terminals_running`,
on by default) governs the detached `manvi serve --listen` process that hosts managed
Codex and Claude runs. A session taken over by a new view — after a reload, a crash, or
from Sessions — is first shown its newest 512 KiB of output, kept whether or not anything
was showing it, and is told when output printed while it was detached is no longer kept.
See [Terminal host](TERMINAL_HOST.md).

The native PTY pauses after 512 KiB of output awaiting renderer acknowledgements.
If the renderer stops acknowledging for 30 seconds, the session closes with a
delivery error. This bounds output in transit; retained history is limited
to the session's scrollback (5,000 lines for a shell and 1,000 for an agent by
default). Copy/export includes that retained buffer, not output
already evicted. Exports are limited to 16 MiB.

Listener attachment, input, resize, and close requests have five-second frontend
deadlines. Before an agent starts, its tab checks other worktrees for conflicting
work for about 8 seconds at most. A check that runs out of time refuses the launch
and says so, and **Override & launch anyway** starts the agent without checking again.
A spawn still unresolved after 30 seconds retains its capacity slot;
a late process is closed before another can start, but a session taken over from
Sessions is shown when it answers. Restart waits for confirmed
native cleanup and drains the old renderer before showing the replacement. While a
process is still held, Restart and **Try again** ask first, as closing the tab does,
unless the shell is known to be idle; not knowing counts as busy.

A live session reports what it is running: its foreground program, whether that
program is a job under the shell, and its working directory. Paste and erase guards
use that report instead of predicting what the terminal handled, and a new terminal
can start in a chosen directory. Ctrl+K typed into a terminal is the shell's
kill-line; the command palette leaves it alone there.

Interactive shells remain user-controlled and run outside the Manvi wrap.
Console uses the existing direct-command execution path, with bounded output,
timeouts, and Manvi gating for Git commands. It retains up to 100 commands and
100 results / 8 MiB, and discloses removed results. Completion preserves the
reader's scroll position and does not steal focus from another control.

## Links in output

URLs and repository file references in terminal output are clickable. Hovering
one names its target in the session footer before you commit to the click, so
the text on screen is never the only evidence of where it goes.

Two rules bound what a click can do, and both fail closed. A URL opens in your
browser only when its scheme is `http` or `https`; every other scheme —
`file:`, `javascript:`, `data:`, or an app handler such as `vscode:` — is not
underlined, not hoverable and not openable. A file reference opens in the code
viewer only when it resolves inside the session's repository; an absolute path
elsewhere on disk, or one that climbs out with `..`, is not a link either.
Terminal output is untrusted text, so a span Waylode will not open is never
decorated as though it would.

`path:line:column` opens the file in the code viewer and lands on that line,
with the line selected. A reference naming a line past the end of the file
opens near the end rather than refusing. The request is dropped if nothing
collects it within 30 seconds, so it cannot fire later when the same file is
opened for an unrelated reason.

The status row names where the link under the pointer goes. Hyperlinks a program
embeds itself (OSC 8), whose text can say anything, are named there too. A web address
is named as the browser reads it, with letters that only look like others spelled out
(`xn--`), and the end of its host is always in sight. They obey
the same allowlist, checked against the escape sequence's target rather than its
display text.

## Checking how the wheel is read

Waylode decides per gesture whether the input is a mouse-wheel notch (it glides)
or a trackpad (it does not). To see what your mouse or trackpad sends and what
Waylode took it for:

1. In the app's Web Inspector console run
   `localStorage.setItem("gitpulse.debug.wheel", "1")`, then open a new terminal
   (the flag is read when a terminal opens).
2. Scroll with the mouse wheel, then with the trackpad. Run `__gitpulseWheelLog()`
   to read the last 50 events, or set the console to the Verbose level to see each
   one as `[gitpulse-terminal] wheel deltaY=… wheelDeltaY=… deltaMode=… notch=…
   gesture=…`.
3. A wheel notch should read `notch=true gesture=notch (glide)`: `wheelDeltaY` a
   multiple of 120, or `deltaMode=1`. Trackpad events should read `notch=false`
   and `gesture=direct`. If a mouse reads `direct`, its notches are not multiples
   of 120 and it gets the ordinary jump; report the logged `deltaY` and
   `wheelDeltaY`. `localStorage.removeItem("gitpulse.debug.wheel")` turns it off.

## Scrollback

**Settings → Terminal → Terminal scrollback** sets how many rows of history a
terminal keeps, separately for shells (default 5,000) and for agent CLIs and
task runs (default 1,000). The value is read when a terminal starts, and changing
it applies to terminals already open: lowering it trims their oldest rows at
once. Accepted values are 100 to 50,000.

xterm allocates twelve bytes per column for every row of history whether or not
the row holds text, so a filled 5,000-row session 200 columns wide holds about
11.6 MB (measured against the bundled xterm 6.0.0: 11.56 MB of cell storage plus
about 2.4 MB of JavaScript objects). The terminals of every repository tab you
have visited stay open, which is why agents, whose useful history is the
transcript the CLI keeps itself, default lower.

## Option as Meta (macOS)

On macOS, Option is Meta in the terminal by default: Option+B and Option+F send
`ESC b` and `ESC f` (word motion in readline and zle) rather than composing a
glyph, and Option-click still selects text in a program that has mouse reporting
on. The cost is that a layout which types a character with Option (for example
`@` on a German keyboard) cannot type it inside a terminal.

**Settings → Terminal → Option as Meta in terminals** turns it off, for that
trade-off. The change applies to terminals already open. The setting is not
shown, and does nothing, off macOS.

## The two engines

A terminal runs on the Rust engine (`crates/waylode-term`, compiled to
WebAssembly) by default. A worker (`src/lib/terminal/rust/worker.ts`) parses the
output, keeps the history and draws with WebGL2 on an `OffscreenCanvas`, for four
terminals at most: Chromium and WebKit let a worker have four WebGL contexts, and
a fifth would take the first one's away. `connection.ts` starts another worker for
the next. A place is given once in a worker's life, because WebKit goes on counting the
context of a terminal that is closed; a worker whose four are used up ends with its
last terminal. The page forwards keys, pointer and output
(`rustTerminal.ts`) and mirrors what the rest of the app reads. xterm.js is the
standard engine, and the one a terminal gets when

- **Settings → Terminal → Rust terminal engine** is off (it applies to
  terminals opened afterwards);
- the screen-reader tree is on, or GPU terminal rendering is off. Both also move
  terminals that are already open;
- the web view has no worker, `OffscreenCanvas` or WebGL2 inside one;
- the browser would draw WebGL without a graphics card, as on some virtual machines
  and remote desktops, or with a driver it blocks. Chromium says so when it is asked,
  WebKit does not;
- the engine failed.

The same settings row says how many open terminals each engine draws and why Rust
was given up. **Copy report** in Diagnostics has the same line, and no terminal
content. `data-engine` on
`[data-terminal-session]` names the engine of one terminal.

**When the engine fails.** An engine that can still answer hands over its screen
and whole history. One that crashed cannot, nor one that stopped answering. The
page asks each worker once a second while it is used (`answerWatch.ts`), and counts
only silence while the window is visible and the page itself is running. A worker
that is given up takes its own terminals with it; the others go on, and a terminal
opened later gets another worker. After three that failed, or if none ever ran,
terminals opened later get xterm.js until the window is reloaded:

- never a word since it was started: given up after 4 seconds. Nothing is lost;
- silent for 3 seconds after it had worked: the terminal says so and offers
  **Switch engine**. A terminal opened meanwhile gets another worker;
- silent for 15 seconds: given up.

A terminal whose WebGL context is taken away and does not come back within 5 seconds
of being shown hands over as well, with its screen, history and input.

After a crash or silence the view detaches and attaches again, and the terminal host replays what it
keeps, the newest 512 KiB of output. Older history is gone. Two sessions get
nothing back, and the terminal says that earlier output is gone: one that has
ended, which the host has forgotten, and one on a runner
(`attach_remote_ptyd_session`), which the local host does not hold. The remote one
is not detached: it stays connected and what it prints next is shown. The program
is not told, and nothing is typed at it. A note in the terminal says that the engine
stopped, and how many keystrokes and pastes may not have reached the program:
every one is numbered and answered, and none is sent a second time. Clipboard writes
(OSC 52) and frame probes (OSC 7700) in replayed output, here and after a reload,
are not done again, except in the Rust engine in an update the replay ends in the
middle of. A trap in the WebAssembly module gives up every terminal of that worker,
because the module's stack is not unwound by one.

**What one terminal may cost the others.** Up to four share a worker and the module's
memory. Output that asks for much work, such as a character repeated over the whole
screen, is taken in steps, and keys, pastes and the other terminals have their turn
in between; what depends on all output (reading rows,
finding, resizing) waits. A link address with its name may have 8 KiB; text with a
longer one is printed without the link. Rows are read in answers of about 4 MiB, each
address once. Of a terminal handed over at most 32 MiB are kept, 8 MiB of it links;
the oldest rows, and before them the oldest links, are left out. The rows on screen
are always kept: their number is the window's, not the program's.

Not yet bounded, or not yet told (known limits):

- Scrolling by many rows at once (`ESC[99S`), inserting and deleting lines, and line
  feeds on a coloured background do not count as much work. By reading the code, 64 KiB
  of them take about 0.1 s in one step.
- Resizing, finding and restarting a terminal wait until the output that arrived
  before them is taken.
- If you had scrolled up before a full-screen program opened, its end brings you back to
  the same rows. Not so if meanwhile the width changed: then you are as far from the bottom
  as before. And you are at the bottom, although the history is still there, if the width
  changed and changed back, if you used **Clear**, or if the window became lower while the
  history was full.
- The line the cursor is on is not wrapped anew, as in xterm.js. If it is a very long one
  and you read far up in it, making the window narrower can move you towards the bottom.
- A prompt of one line from the composer is not followed like a paste: if the engine
  dies in that moment, Return may reach the program without the text.
- If you switch the engine yourself and the old one does not hand over its screen
  within 3 seconds, older output may be gone without a note that says so.

**A paste is planned for what the page knows** about the program's bracketed-paste
mode, and the worker may have read on since. The paste carries what was assumed; if
that is no longer so, nothing is sent, and it is planned, and asked about, again.

**The module is committed** (`src/lib/terminal/rust/waylode_term.wasm`), so
building the app needs no WebAssembly toolchain. `bun run build:term-wasm` builds
it. `bun run check:term-wasm` compares a hash of its sources with the one recorded
at the build; with `--rebuild` it builds the module again and compares the bytes,
which CI does on macOS.

**The page's `script-src 'self'` stays as it is.** It refuses WebAssembly in the
page. The worker's script is a response of its own, without that policy, and may
compile it. That was checked in WKWebView on macOS, not yet in WebKitGTK or
WebView2. `scripts/terminal-worker-csp-contract.test.ts` fails if the vendored
framework starts to send the policy with scripts; if a web view refuses anyway,
the refusal is the fallback reason.

### Known differences from xterm.js

- Alt+click does not move the shell's cursor to the pointer.
- On Linux, a middle click does not paste the primary selection.
- The number of matches in Find is counted when you search or step, and does not
  follow output that arrives afterwards.
- A tab whose session has ended keeps its own history; the picture that is saved for
  an ended tab under xterm.js is not used.
- The screen-reader tree is xterm.js's: turning it on moves terminals to that engine.
- Links longer than 8 KiB are plain text.
- If you have scrolled up and the width changes, the text you were reading stays at the
  top. xterm.js keeps the number of the row, and the text moves when lines above it wrap
  anew.
- In both engines an agent that redraws a picture taller than the window can leave a copy of its upper part in
  the history after a resize. The terminal cannot tell those rows from output

### A prompt after a resize

On a new width a shell draws its prompt and the typed text again. It goes up as many rows as they took at the
old width, which the terminal has laid out anew by then. In both engines those first moves count the old rows, so
the new prompt covers the first copy: in bash, zsh and fish, also with a text of several lines, and without cutting
what other programs printed. This needs the shell integration, whose mark says that a prompt is open.

What remains:

- If the width changes again before a slow shell has answered the last change, its late answer can leave a copy.
  The app sends a drag's last size only, so this takes a shell that is slower than your next drag
- After a background job has printed into the prompt, the shell starts its prompt anew below that, as in any terminal

### Comparing the engines

`node scripts/terminal-engines-bench.mjs` runs both in Chrome and WebKit, in turns,
and prints the delay of a typed letter, the longest time the picture stood still in
a scroll, and how even the movement is, with the spread and the number of rounds
each engine won. It prints nothing on a busy machine. The keyboard, the compositor
and the display are not in these times; `scripts/terminal-motion-bench.swift` films
windows and has the last two, and with `--keys` the time from a key to its letter
on the display. Numbers are in [PERFORMANCE.md](PERFORMANCE.md).

### Looking at it by hand

What the automated checks cannot judge is how it feels. In the app, with
**Settings → Terminal → Rust terminal engine** open once to see that the
terminals are "on the Rust engine":

1. `seq 1 20000`, then scroll with the trackpad: slowly, fast, and letting it
   coast to a stop. Text moves by pixels, never by jumps of a row, and does not
   shake when it stops.
2. The same while `while true; do date; sleep 0.05; done` runs. The rows you read
   stay where they are. Type a letter: the view returns to the prompt.
3. Work in Claude Code or Codex for a few minutes. No flicker, no half-drawn
   frame, no blank pane; typing shows at once while it streams.
4. `vim` or `less` on a long file: scrolling, a mouse click, leaving it brings the
   shell's screen back.
5. Drag the window's edge and a split's divider: lines rewrap without a blank frame.
6. Cmd+F for a word far up; open a link and a `path:line`; double-click a word and
   copy it; paste several lines.
7. Any input method you use, and accents (Option+E, E) with **Option as Meta** off.
8. Reload the window: the tab in front still has its output.

Then switch the setting off and open a new terminal to compare with the standard
engine.

The rest of this page describes xterm.js where it names it.

## GPU rendering

A terminal you can see draws through xterm's WebGL renderer (`@xterm/addon-webgl`).
When a terminal session is hidden (such as switching tabs or collapsing the dock),
its WebGL context is held for up to `GPU_HIDE_GRACE_MS` (5 minutes) rather than
immediately destroyed (`src/lib/terminal/gpuRenderer.ts`); a held context keeps its
slot. Switching back
to a recently hidden session restores GPU acceleration instantly without re-allocating
the WebGL context or rebuilding the glyph atlas. When the hold expires or the context
capacity is reached, the context is released via `loseContext()` and falls back to
the DOM renderer. At most `MAX_VISIBLE_SESSIONS` (8) live contexts exist at once.

Context loss (e.g. from GPU resets or device sleep) is managed under a bounded recovery
budget (`GPU_LOSS_BUDGET = 3` losses within `GPU_LOSS_WINDOW_MS`, 10 minutes). If an
active session experiences context loss, the addon is re-initialized cleanly up to the
budget limit before permanently falling back to DOM
rendering (`data-renderer="dom"`). If a held hidden context is lost, the hold simply ends
without consuming the session's active recovery budget.

On device pixel ratio (DPR) changes (e.g. dragging a window between Retina and non-Retina
displays), Waylode invokes `clearAtlas()` to regenerate crisp glyphs and avoid atlas
corruption. When drawing without WebGL acceleration, the terminal footer displays an
unobtrusive indicator.

**Settings → Terminal → GPU terminal rendering** turns WebGL off for every
session at once, for hardware that draws terminal text wrongly. It is on by
default. Whether the renderer ships at all is decided by the TUI-redraw A/B in
`docs/PERFORMANCE.md`.

## DEC 2026 synchronized output

Modern CLIs and agents (including Claude Code) emit DEC 2026 synchronized output
sequences (`CSI ? 2026 h` to begin, `CSI ? 2026 l` to end) to batch redraws into atomic
visual frames. If a stream ends or pauses mid-block, xterm can freeze the output buffer
until the next write arrives (xterm.js #6071).

Waylode intercepts stream writes via `syncFrames.ts` and `eraseGuard.ts` to ensure
every write chunk delivered to xterm concludes outside an open DEC 2026 block, appending
an un-sync escape code if necessary. Continuous synchronized frames paint smoothly at
native display rates without frame buffer stalls.

## Unicode 11 character widths

Terminal sessions incorporate `@xterm/addon-unicode11` (`src/lib/components/TerminalSession.svelte`, verified by `src/lib/terminal/unicodeWidth.test.ts`).
Emojis, variation selectors, and wide symbols are assigned full double-cell widths (2 grid
columns), preventing wide glyphs from overlapping adjacent terminal text or misaligning
TUI borders and status bars.

## Resize and fitting schedule

Hidden and collapsed terminals are never fitted (`fitSchedule.ts`). Fitting is deferred
until a session's tab or pane is shown and has non-zero DOM dimensions. When displayed,
every visible pane performs an exact geometry refit, coalesced with shared device pixel
ratio updates (`devicePixelRatio.ts`) to avoid resize event storms.

### Frame probe (OSC 7700)

A program in a session can ask for the page's frame pacing:

* `ESC ] 7700 ; frames-start [; period=<ms>] BEL` starts recording the
  interval between animation frames.
* `ESC ] 7700 ; frames-stop BEL` stops it. The terminal answers through the
  PTY, as it answers a cursor-position report:
  `ESC ] 7700 ; frames ; n= ; dropped= ; fraction= ; period= ; p50= ; p95= ; ms= BEL`.

A dropped frame is one longer than 1.5× `period`, or 1.5× the run's median
when no period is given. `scripts/tui-redraw-bench.mjs` uses the probe. It
reveals the page's frame timing only, stops itself after 120 s, and its
sequences draw nothing. The answer is classed as a terminal reply, so it
never counts as the reader answering an agent. A probe in replayed output is not
answered. In new output it is, so a file you print can have an answer typed for
it: always in this format, without a Return, and without text the file could choose.

## Screen reader support

**Settings → Terminal → Screen reader mode** offers three settings: **Auto**
(default), **On**, and **Off**. In **Auto**, Waylode queries macOS AppKit
(`NSWorkspace.isVoiceOverEnabled`) and activates app-wide screen reader mode
automatically when VoiceOver is running. A change to VoiceOver is picked up when
the window next gets focus. The GPUI shell does not report VoiceOver, so choose
**On** there. **On** forces screen reader mode on any
platform, and **Off** keeps it disabled even when an OS screen reader is active.

When screen reader mode is active:

* Live terminal sessions switch from the Rust WebGL canvas engine to `xterm.js`
  with `screenReaderMode: true`, building `xterm.js`'s accessible row tree and
  announcing new terminal output. Turning the mode on applies to sessions
  already running.
* Plain shell sessions display an **accessible command input bar** (`Shell command
  input`) paired with the `xterm.js` output viewport. Because `xterm.js`'s own
  helper textarea stays empty by design, this real `<input>` control lets
  VoiceOver cursor navigation and text-expansion utilities review, edit, and
  submit shell commands (with `Up`/`Down` command history and `Enter` to send
  to the PTY). While an agent started inside that shell is waiting for an
  answer, the bar keeps the text and does not send it.
* Agent sessions and saved launchers do not get the command bar. For an agent,
  turn on **Prompt box under agent terminals** in the same card: that field also
  waits while the agent is asking a question.
* Type passwords with **Direct input**, not in the command bar. The bar shows
  what you type and remembers it for `Up`, in memory, for as long as the pane
  is open. A line that starts with a space is not remembered.
* Full-screen interactive PTY programs (such as `vim`, `less`, `htop`, or
  interactive prompts) remain usable via the **Direct input** toggle or by
  pressing `Escape` inside the command input bar, which hands focus directly to
  `xterm.js` so raw keystrokes go straight to the PTY. Full-screen TUI cell
  grids still depend on `xterm.js`'s row tree rather than native form controls.

With the mode on or off, staging, unstaging, committing and saving a conflict
resolution are announced through the app's shared live regions, and a Manvi
thread announces its own changes of state (working, waiting for your answer,
finished). Neither narrates terminal output or streamed tokens.

## Frontend verification

`bun run test:browser -- --harness terminal` runs the harness in headless
Chrome and fails the run on any failed or missing assertion; `--all` derives
the list from `BROWSER_HARNESSES`, and `--webkit` runs the same page in
WKWebView. For local work, `bun run dev` and `/harness/terminal.html` still
offer **Run terminal checks** and **Run input stress checks** as buttons.

The harness mounts the real dock, panels, sessions,
and xterm renderer with Tauri's official mock transport. It checks link
detection, hover targets, refused schemes and paths, search,
keyboard focus, global tab limits, session preservation, split panes, resizing,
narrow/light layout, and exact large-paste delivery.
The displayed counters make shell writes, spawns, kills, and runtime errors visible.
This does not validate native PTY execution; no commands execute in the harness.
See [the archived terminal audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/TERMINAL_AUDIT.md) for real-PTY tests, failure evidence,
ownership contracts, and remaining platform verification limits.
