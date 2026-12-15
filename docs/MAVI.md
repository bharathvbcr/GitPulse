# Mavi: agent conversations

Mavi is Waylode's chat-first surface for coding agents. Every other agent
Waylode hosts is a terminal; Mavi runs Claude Code in its structured mode and
renders what the agent does as a timeline, with permission requests answered in
place and a live view of what each turn changed. It runs on this computer or on
another machine over SSH.

Mavi is not Manvi. Manvi is the policy tool; Mavi is a view.

## Using it

Open **Mavi** in the header (⌥⌘4 on macOS, Ctrl+Shift+4 elsewhere).

- **New thread**: choose where the agent runs (this repository, or an SSH host
  and a directory on it), what it may do (the same permission modes as agent
  terminals, least authority first; **Ask first** is the default), and the
  first message.
- **The conversation**: your messages are boxed; the agent's prose is not.
  Runs of tool calls collapse into one row that says what they did
  ("Read 3 files · Edited 2 files · Ran 1 command"). Failed or denied calls
  are counted on the row even when it is collapsed, and edited files are always
  shown as chips. The call running now is shown live.
- **Permission requests & `AskUserQuestion` cards** appear where they happen, with what the agent wants
  to run: the command, or for an edit the change itself, built from the
  request. **Allow** or **Deny** (with an optional note for the agent). When an agent invokes `AskUserQuestion`, Mavi renders the structured question choices directly (`MaviQuestion.svelte`); an unanswered or declined question returns an explicit refusal (`QUESTION_DECLINED`) telling the agent it is **not consent** and must not pick a recommended option or continue as if agreed, and `--append-system-prompt` (`AGENT_GUIDANCE`) also instructs agents spawning terminal children (`waylode_terminal_spawn`) to wait via `waylode_terminal_wait` and report `needs_input` rather than answering prompts themselves. There is
  no single-key shortcut: someone who lands on the card and starts typing must
  never allow a command by accident. A subagent's request is shown in the main
  flow, marked as a subagent's, never folded away under its Task row. A
  subagent's own prose stays with its Task (whose result reports it), and its
  streamed output is kept apart from the main agent's. A request
  whose input the host withheld (too large to show safely) says so, with its
  size; Allow still runs exactly what the agent sent. A request whose tool has
  already finished, or that the agent cancels, closes by itself. Only when a
  card is off screen does a bar above the composer say the agent is waiting;
  **Review** scrolls to the card.
- **The composer**: Enter sends, Shift+Enter is a new line. While a turn runs,
  what you send waits in a visible queue and goes as one turn when the agent is
  free. A queued turn the host could not take goes back to the front of the
  queue, and messages still queued when the agent ends come back to the
  composer as a draft instead of being sent after a resume. Each thread keeps
  its own unsent draft, saved across a quit; the quit question names threads
  with queued messages, which come back as that draft. **Stop** (or Esc from an empty composer) interrupts the
  turn; **End agent** in the header ends the agent's process (asking first
  while a turn runs), and the conversation can be resumed.
- **Threads & spawned child terminal tabs**: Threads can be renamed in place (the pencil, or a double-click on the
  title). Local threads pass `threadKey` on start, setting `WAYLODE_ORCHESTRATE_CALLER` (and legacy `GITPULSE_ORCHESTRATE_CALLER`) to `ext-mavi-<uuid>` so `waylode-mcp` and `waylode-hook` keep stable ownership across resumed turns and render live spawned terminal tabs as cards inside the thread (`MaviChildTabs.svelte`, `mavi-child-state` events including `needs_input`, `cleared`, `done`, and `ended`). Removing/forgetting a thread asks first, says that its agent ends, gives the
  conversation id that still resumes it in a terminal, and invokes `cmd_mavi_close_thread_children({ threadKey })` to stop unprotected child terminals owned by that thread while skipping and counting protected tabs.
- **Changes** (right column): what the selected turn, or the whole thread,
  changed, file by file. See below.
- **Resume**: quitting Waylode ends every agent. A thread keeps the
  conversation id, and **Resume** continues the conversation with
  `--resume`, and shows the earlier turns read from Claude Code's transcript (see
  below).

## The live changes view

Each file in the Changes column says where its change came from:

| State | Source | What is shown |
| --- | --- | --- |
| **Waiting for you** | an edit the agent is asking to make | the proposed change, built from the request's own input, before it lands |
| **Applying** | an edit call that has not returned | the change from its input |
| (applied) | an edit the agent made with its own tools | the exact hunks Claude Code reported (`structuredPatch`), per call, with line numbers |
| **Denied** / **Failed** | a refused or failed edit | listed so a refusal is visible; not counted in +/− |
| **Other** | a path that moved during the turn that no edit tool names | its patch against `HEAD`, read when opened |

"Other" catches what an agent's edit tools never report: a command it ran, a
formatter, a code generator, a test run updating a snapshot, or another program.
The view never claims those were the agent's.

**How "Other" is found.** When a turn starts the host takes a fingerprint of
the worktree (the porcelain status of every changed path plus each file's size
and modification time) and takes another when the turn ends (or the agent
exits). Paths whose state moved are the turn's changes. A fingerprint is
read-only and kept in memory: no commit, no ref, no file contents. This is
deliberately not a turn checkpoint (`engine::turn_checkpoint`), which writes
file contents under a hidden ref and is off unless the person turns it on.

Limits: two edits within one filesystem timestamp tick that leave the size
unchanged read as one state (git's own racy-clean caveat); a worktree with more
than 5,000 changed paths is compared partially and the turn says so; changes
made after a turn's `result` by a background task the agent left running land in
the next turn.

**In Explorer.** The Live pulse column now shows which Mavi thread is editing
this repository, badges the files it touched ("Agent editing"), lists those
first while it works, and warns before **Discard** on a file an agent is
editing right now.

## Mavi and the rest of Waylode

Mavi starts with the app (after the first paint), so these work before the
Mavi view is ever opened.

| Where | What it does |
| --- | --- |
| Header | The Mavi view tab carries an amber count of threads waiting for your answer, or a red dot for one that failed and that you have not looked at. |
| Toasts | A thread that starts waiting for an answer, or fails, says so with **Open**, unless it is on screen in a focused window. Only changes seen while Waylode runs are announced (a reload is quiet), a finished turn is not announced, and the same request is not repeated within a minute. |
| Command palette | **New Mavi thread**, **Ask about the open file in Mavi** (starts a thread with `@path`), and **Open Mavi thread: …** for up to 12 threads, most urgent first. |
| Settings → Agents | A new thread starts with Claude Code's default permission mode and model from Settings. Bypass still needs its acknowledgement in the form. |
| Worktrees | **Run in a new worktree** creates a sibling `<repo>.wt-<slug>` on a `mavi/<slug>` branch, the same way the dock's isolated-agent preset does. It is ticked for you when this repository already has a live thread, which the host would refuse. The form warns when an agent terminal already works in the checkout, since its edits would show as Other changes. |
| Explorer | Live pulse shows which thread is editing the repository (see above). |
| Quit | Threads in the middle of a turn are listed in the same "Quit while agents are running?" question as terminal agents, whatever the terminal backend keeps running, because Mavi agents always end with the app. |

### The terminal dock

- **New Mavi thread** in the dock's **+** menu. Mavi is not a session kind; nothing starts in the dock.
- **The terminal pill's menu lists live Mavi threads** beside terminal sessions, with the same status words as the rail.
- **Files a Mavi agent changes reach the dock** the way a terminal agent's do (`agentEvents.dispatchTouchedFile`): open file panes showing them reload, and **Follow agent** can show them. This covers each applied edit and, at the end of a turn, the Other changes.
- **Open a terminal here** (thread header): a shell in the thread's worktree, in the dock.
- **Continue in terminal** (thread header, local threads with a saved conversation): moves the conversation to a Claude Code tab in the dock, resuming it with the thread's permission mode. **Bring back to Mavi** moves it back once the terminal session has ended.

**One process per conversation.** A Mavi agent and a terminal tab resuming the
same conversation would both write to one Claude Code transcript. So:

- the move is offered only between turns, with nothing queued, so there is no interrupt to race and no queued message to lose;
- before anything is stopped it checks that the agent saved the conversation, that no terminal tab already has it (if one does, it shows that tab), that the dock has room, and that the repository opens as a tab;
- then the Mavi agent ends and the move waits until it has exited (up to 5 s) before the terminal tab starts. A failure after that point says the conversation is intact and can be resumed in Mavi;
- Mavi refuses to resume a conversation a terminal tab is still running (and shows that tab), and the host refuses to start a second Mavi thread on a conversation another thread already runs;
- the moved state is saved with the thread, so a reload still shows "This conversation continues in a terminal tab".

- **Continue in Mavi** (a Claude Code tab's menu in the dock): moves the tab's conversation into a Mavi thread, with its earlier turns. Before the tab's session ends it checks that the conversation is saved for this checkout (not a subdirectory or another worktree, where Claude Code alone can resume it), that no Mavi thread already works in that worktree, and that Mavi has room; then it asks (Bypass is named in the question), ends the tab's process, waits until it has exited, and only then starts the Mavi agent. A conversation that was a Mavi thread before it moved goes back to that thread.

SSH threads cannot move to the local dock.

### The Agents window

Mavi threads are listed under the plane's rows (checkouts, terminals, task
runs), in the same columns, and counted in the headline ("3 Mavi threads, 2
running, 1 waiting for you"). They follow the window's filter and repository
scope: **Needs action** keeps threads waiting for an answer, failed, or ready
for review; **Live** keeps threads whose agent is running; **Parallel** never
lists one (a worktree holds one live thread), and its column reads "—". Each row says where it runs
(the repository or the SSH host), its presence (Working, Waiting for you,
Running idle, In a terminal tab, Not running), what it asks of you, and how
many files the agent edited, with **Open** and, while it runs, **End**.

They are rows of their own rather than plane rows: the plane's projection is
built from processes Waylode hosts in a terminal and from worktrees, and a
thread is neither. With Mavi threads present the window still says when the
plane is still reading or could not read, but no longer says "No agent work".

### Earlier turns, from the transcript

Whenever Mavi resumes a conversation (Resume after a quit, Bring back to Mavi,
Continue in Mavi) the host reads Claude Code's own transcript for it and seeds
the thread with the earlier turns, so they render exactly like live ones: your
prompts, the agent's prose and thinking, tool rows, edits with their exact
hunks (the Changes column's Thread scope includes them), interruptions, and a
note where a background task reported back. A marker says how many turns came
from the transcript and where Mavi takes over. What a transcript does not
record per turn (duration, cost, the turn-end summary) is not invented: those
turns read "Earlier turn".

- Read from `<config>/projects/<encoded cwd>/<id>.jsonl`, found by the same
  locator Waylode uses for terminal resumes, across every Claude Code config
  directory it knows.
- Bounded: the last 16 MiB of the file and the last 4,000 timeline lines; a
  cut is announced.
- Each line is slimmed and redacted exactly as a live line is.
- Dropped: subagent side-chains, attachments, queue and cost bookkeeping,
  slash-command plumbing. A turn Claude Code started itself (a background task
  reporting back) is shown as a note, not as your message.
- A conversation saved for another directory is refused rather than resumed
  empty: Claude Code resumes a conversation only from where it was saved.
- On an SSH host the transcript is found and read over ssh: one read lists the
  candidate files under every config directory Claude Code reads there
  (`CLAUDE_CONFIG_DIR` after the host's profile, `~/.claude`,
  `$XDG_CONFIG_HOME/claude`, `~/.claude-*`) with the directory's physical and
  logical paths, Waylode picks the one in the directory's own project with the
  same locator rule as a local resume, and a second read takes its last 16 MiB.
  A conversation saved for another directory on the host is refused, as it is
  locally. If the host cannot be read, the thread says why and starts at the
  resume.

## How it works

```
Mavi view (Svelte)                       Rust host (src-tauri/src/mavi)
  store.svelte.ts ── cmd_mavi_* ──────▶  Session: child process, 4 threads
  reduce.ts ◀── mavi-event (batched) ──    writer  ─ stdin  ─▶ claude -p --input-format stream-json
  rows.ts / changes.ts                     reader  ◀ stdout ─  --output-format stream-json
  ◀── mavi-status (summary) ─────────     processor: prepare → ring → emit (40 ms batches)
                                           local:  claude in the worktree
                                           ssh:    ssh -T … -- 'exec sh -c "cd DIR && exec claude …"'
```

- **Wire.** Claude Code 2.1.330's bidirectional NDJSON mode with
  `--permission-prompt-tool stdio`: permission requests arrive as
  `control_request/can_use_tool` and are answered with `control_response`;
  interrupts are `control_request/interrupt`. Fixtures captured from the real
  CLI live in `src/lib/mavi/__fixtures__/`.
- **Host lines.** The host adds its own lines (`type: mavi_*`): the user's
  turn, answers, interrupts, the turn's moved paths, stderr, exit, and markers
  for cut or withheld lines.
- **Replay.** Finished lines are kept in a bounded, memory-only ring
  (24 MiB / 20,000 lines). Streaming deltas are not kept: each block also
  arrives whole. A page that mounts or reloads replays from a sequence cursor
  (`cmd_mavi_events`) and then follows live.
- **Slimming and redaction.** Before a line reaches the page or the ring, the
  host drops what the page never reads (the 35 KB tool catalogue `init`
  repeats every turn, an edit's whole `originalFile`, a Read's duplicate
  content), cuts tool output at 32 KiB, and redacts credential shapes with the
  same detector the commit leak scan uses.
- **Status without replay.** The host keeps a summary per thread (phase,
  pending approvals, cost, files touched, background tasks) and emits it on
  change, so the rail and Live pulse never replay threads they are not showing.

## Safety

- **Permission mode** is expanded only by the shared policy table
  (`apply_permission_mode`), so **Bypass** needs the same acknowledgement as an
  agent terminal and the default is **Ask first**.
- **Answers are the host's.** The page sends a request id and allow or deny.
  The host echoes back the input the agent proposed, from the request it
  received, so what was shown is what runs. There is no "allow for the session":
  the rule Claude Code suggests with a request can raise the whole session's mode
  (an Edit suggests `acceptEdits`), and that choice belongs to the thread's
  mode.
- **Repository trust** is required for a local thread. **One live local thread
  per worktree**: two agents in one checkout would make every "what this turn
  changed" answer a mix of both; use a worktree. The host checks this, the
  one-process-per-conversation rule and the live-thread limit under one lock
  and holds a claim until the new thread is registered, so two quick starts
  cannot both pass.
- **Windows paths.** File paths are matched to the worktree with `\` and `/`
  as one separator, and a drive-letter root without letter case, so edit
  chips, the Changes column and file reloads work on Windows checkouts. The
  agent runs in the ordinary spelling of the checkout (no `\\?\` prefix);
  repository trust is still judged on the canonical one.
- **"Seen" means seen.** A thread counts as seen only while the Mavi view is
  on screen: not while an expanded terminal dock covers it, and not while the
  window is hidden.
- **An SSH thread's file diff** reads only paths relative to the thread's
  directory; an absolute path is refused, so a diff request cannot read other
  files on the host. A tracked file with no difference reads as unchanged,
  never as a wholly new file.
- **Process lifetime.** Each agent runs in its own process group; ending a
  thread (or quitting) terminates the group, then kills it after 3 s.

### SSH

The system `ssh` binary, so your `~/.ssh/config` (aliases, users, ports, jump
hosts, `ControlMaster`), agent and `known_hosts` apply. No daemon, port or token:
the agent's stdio *is* the transport.

- `BatchMode=yes`: ssh never prompts. A host that needs a password says so
  instead of hanging.
- `StrictHostKeyChecking=yes`: an unknown or changed host key is refused, never
  accepted for you. Connect once from a terminal to confirm a new host.
- `ClearAllForwardings=yes`, `ServerAliveInterval=15`, `ConnectTimeout=10`.
- The destination is validated (letters, digits, `.`, `_`, `-`, one `@`; never
  a leading `-`) and placed after `--`, so it can never be read as an option.
  The directory and every argument are single-quoted, and the login shell only
  ever sees `exec sh -c '<script>'`, so fish or csh quoting rules do not apply.
- **Check connection** returns a typed answer: ready, sign-in failed, host key
  unknown or changed, unreachable, no such directory, Claude Code missing, not a
  Git repository, or timed out.

**Other changes on an SSH host.** A remote thread is fingerprinted over ssh at
each turn boundary: one read runs the same `git status` the local fingerprint
runs, from the repository's top level (a thread may start in a subdirectory),
then `stat` on each changed path, so Other changes, and their patches read over
ssh when opened, work as they do locally. Paths are named by their absolute path
on the host, as the agent's own edit tools name them, so a file the agent edited
is listed once. A patch is read only for a path inside that top level (the
thread's directory outside Git); the host refuses any other, including one whose
directory leads outside through a symbolic link. GNU and uutils `stat` give nanosecond times; a host with busybox or BSD
`stat` gives whole seconds, so two edits in one second that keep a file's size
read as one state there. The read finds `git` the way the probe does (the
host's profile, then the user-local install directories). A remote directory
outside Git has no fingerprint (the probe says so once, not at every turn). A
host that cannot be read at a boundary, a `git` that is missing or refuses the
repository, or a `stat` that reads no file leaves that turn's Other changes
unlisted, and the thread says so; none of them is taken for a directory outside
Git or a worktree with nothing changed. A directory reached through a symbolic
link is tracked by its resolved path, as Claude Code names its files.

Limits of the SSH path today: the agent stops when the connection drops (resume
continues the conversation from the host's transcript), and each fingerprint is
one more ssh connection unless `ControlMaster` is set for the host. The SSH path
is covered by unit tests, a shell round trip of each remote script (the remote
fingerprint is checked against the local one on the same worktree), and an
opt-in test against a real host
(`WAYLODE_TEST_MAVI_SSH_HOST=<alias> cargo test --lib -- --ignored a_live_host_fingerprints`);
CI runs no sshd.

## Not yet

Codex (`codex app-server`), image attachments, restoring files to a turn,
and a remote daemon that keeps the agent alive across disconnects.

## Chat parity: Mavi & Manvi vs. T3 Code and Orca

The design follows an audit of [T3 Code](https://github.com/pingdotgg/t3code) (MIT), [Orca](https://github.com/stablyai/orca), and Herdr (Apache-2.0; its reviewer and sidebar plugins are MIT) for their chat and SSH models; no code was copied. Patterns adopted: one typed item model behind the timeline, tool runs collapsed by verb with failures surviving collapse, approvals as items answered in place, a snapshot-plus-cursor replay, a priority-ordered thread status, a per-turn baseline taken at the host's own turn start, attribution per tool call with an explicit bucket for everything else, and gating any send-back on the agent's state.

<!-- parity-matrix:manvi-chat:start -->
_Generated from [`docs/perf-data/parity-matrix.json`](perf-data/parity-matrix.json) · verified `2026-12-15` against Waylode `583b6408a`. Legend: ✅ verified yes · ◐ partial · ❌ verified no · **?** unverified (never rendered as ✅ or ❌) · n/a._

| Dimension | **Waylode** (`583b6408a`) | [T3 Code](https://github.com/pingdotgg/t3code) | [Orca](https://github.com/stablyai/orca) |
| --- | --- | --- | --- |
| **Structured turn timeline** | ✅ Typed Mavi timeline collapses tool runs by verb with failure counts and file chips ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Typed turn timeline for coding-agent tool calls and messages ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Tool-run collapsing semantics not verified in official Orca docs |
| **Inline permission approvals** | ✅ In-place Allow/Deny cards with proposed diff/command, host-echoed input, and no single-key allow ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Inline approval prompts inside agent threads ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Inline approval behavior not verified in official Orca docs |
| **Structured AskUserQuestion cards** | ✅ `MaviQuestion.svelte` choice cards; declined/unanswered returns explicit `QUESTION_DECLINED` refusal ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Explicit refusal contract for declined `AskUserQuestion` not verified in T3 Code docs | ? Not verified in official Orca docs |
| **Live per-turn diffs and Other attribution** | ✅ Read-only worktree fingerprint per turn separates agent `structuredPatch` edits from 'Other' changes ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Diff panel for thread changes; separate 'Other' non-tool attribution not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Per-turn diff attribution not verified in official Orca docs |
| **Subagent stream and approval isolation** | ✅ Subagent prose stays with its Task row while its permission requests surface in the main flow ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Supports `delegate_task` subagents; main-flow approval surfacing not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Subagent stream/approval isolation not verified in official Orca docs |
| **Queued turns and persistent drafts** | ✅ Visible turn queue with rollback to composer draft on failure/exit and per-thread saved drafts ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Queue-to-draft recovery across quit not verified in official T3 Code docs | ? Not verified in official Orca docs |
| **Transcript-backed session resume** | ✅ Seeds earlier turns from local or SSH Claude Code JSONL transcripts (bounded 16 MiB / 4,000 lines) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Persistent threads and background service scrollback ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Transcript resume behavior not verified in official Orca docs |
| **Bidirectional chat to terminal handoff** | ✅ Continue in terminal / Bring back to Mavi / Continue in Mavi with one-process-per-conversation lock ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Per-thread handoff documented; one-process-per-conversation chat↔dock lock not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Chat-to-terminal handoff not verified in official Orca docs |
| **Spawned child terminal cards** | ✅ `MaviChildTabs.svelte` tracks `needs_input`/`done` child tabs and cleans up unprotected children on forget ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Spawned child terminal cards not verified in official T3 Code docs | ? Not verified in official Orca docs |
| **Remote SSH execution** | ◐ System `ssh` stdio transport with remote fingerprinting and transcript resume; stops on disconnect (no remote daemon yet) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ T3 Connect over LAN/Tailscale with web and mobile access ([2026-12-15](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)) | ? Remote SSH execution not verified in official Orca docs |
| **Multi-provider chat backends** | ◐ Claude Code structured stream-json only today; Codex (`codex app-server`) listed in Not yet ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Broad multi-provider support via ACP and provider adapters ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Exact chat provider adapter matrix not verified in official Orca docs |
| **Worktree-scoped chat threads** | ✅ One live local Mavi thread per worktree with automatic sibling `mavi/<slug>` worktree creation ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ✅ Per-thread Git worktrees ([2026-12-15](https://github.com/pingdotgg/t3code)) | ✅ Git worktree isolation per workspace/agent session ([2026-12-15](https://github.com/stablyai/orca)) |
| **Policy command gate and stream redaction** | ✅ Manvi 8-status command gate, repo trust, host-echoed approvals, and `dc-redact` before ring/UI ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ◐ Approval prompts; write-time credential redaction and deterministic 8-status policy verdicts not verified ([2026-12-15](https://github.com/pingdotgg/t3code)) | ? Policy guard and stream redaction not verified in official Orca docs |
| **Image attachments and turn file restore** | ❌ Explicitly listed under Not yet in `docs/MAVI.md` (no image attachments or turn-restore button) ([2026-12-15](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)) | ? Not verified in official T3 Code docs | ? Not verified in official Orca docs |

**Sources (official documentation and repositories):**

- **Waylode:** [github.com/bharathvbcr/GitPulse](https://github.com/bharathvbcr/GitPulse) · [github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md](https://github.com/bharathvbcr/GitPulse/blob/main/docs/MAVI.md)
- **T3 Code:** [github.com/pingdotgg/t3code](https://github.com/pingdotgg/t3code) · [www.mintlify.com/pingdotgg/t3code/guides/desktop-app](https://www.mintlify.com/pingdotgg/t3code/guides/desktop-app)
- **Orca:** [github.com/stablyai/orca](https://github.com/stablyai/orca)
<!-- parity-matrix:manvi-chat:end -->
