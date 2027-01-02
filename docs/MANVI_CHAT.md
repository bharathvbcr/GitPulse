# Manvi: agent conversations

Manvi is Waylode's chat-first surface for coding agents. Elsewhere in Waylode an
agent is a terminal; Manvi runs Claude Code, Codex or a custom ACP agent in its
structured mode and renders what the agent does as a timeline, with permission
requests answered in place and a live view of what each turn changed. It runs on
this computer or on another machine over SSH. An agent can also
hand work to other agents, each in a worktree of its own.

Two things carry the name. **Manvi** in the header is this view, also called Manvi
chat. **Manvi policy** is the separate `manvi` program that checks commands
([how Waylode uses it](MODULE_INTEGRATION.md)). That program can also run a chat
thread itself ([experimental](#manvi-run-threads-experimental), off by default).
The view was called Mavi during development, and the code still uses `mavi` for it.

## Using it

Open **Manvi** in the header (⌥⌘4 on macOS, Ctrl+Shift+4 elsewhere).

- **New thread**: choose the agent (see [Agents you can run](#agents-you-can-run)),
  where it runs (this repository, or an SSH host
  and a directory on it), what it may do (the same permission modes as agent
  terminals, least authority first; **Ask first** is the default), and the
  first message. The agent pill chooses who runs the thread: Claude Code,
  **Codex** (`codex app-server`), or a custom launcher set to ACP in
  Settings. A Codex or ACP thread runs on an SSH host only once you
  [turn that on](#ssh), and both
  take attachments. An ACP
  launcher is not held to a Manvi mode: it asks through its own permission
  requests, and resuming it continues the conversation only where the agent
  says it can load one. A resumed Codex thread continues its conversation, with the
  earlier turns shown only as this page kept them.
- **The conversation**: your messages are boxed; the agent's prose is not.
  Runs of tool calls collapse into one row that says what they did
  ("Read 3 files · Edited 2 files · Ran 1 command"). Failed or denied calls
  are counted on the row even when it is collapsed, and edited files are always
  shown as chips. The call running now is shown live.
- **Permission requests & `AskUserQuestion` cards** appear where they happen, with what the agent wants
  to run: the command, or for an edit the change itself, built from the
  request. **Allow** or **Deny** (with an optional note for the agent). When an agent invokes `AskUserQuestion`, Manvi renders the structured question choices directly (`MaviQuestion.svelte`); an unanswered or declined question returns an explicit refusal (`QUESTION_DECLINED`) telling the agent it is **not consent** and must not pick a recommended option or continue as if agreed, and `--append-system-prompt` (`AGENT_GUIDANCE`) also instructs agents spawning terminal children (`waylode_terminal_spawn`) to wait via `waylode_terminal_wait` and report `needs_input` rather than answering prompts themselves. There is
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
- **The `/` menu**: after Manvi's own commands, a message that starts with `/`
  offers the ones Claude Code runs itself: the skills and commands under the
  repository's `.claude` folder, and what the running agent said it has. They
  are only read and listed; picking one types its name, and nothing runs until
  you send. For a thread on an SSH host the list is what its agent named.
  Commands the agent says need a terminal of their own are left out. **Settings →
  Agents → List your own commands and skills in Manvi**, off by default, adds the
  ones in your home folder's `.claude`.
- **The MCP panel** (`/mcp`, for Claude Code threads): the MCP servers the agent
  reported with their status, and the ones the repository's `.mcp.json` declares.
  Those are only listed: the agent decides whether one may run. The header shows
  **MCP** when a server failed or needs you to sign in. **Settings → Agents →
  Reconnect MCP servers from Manvi**, off by default, lets the panel reconnect a
  server or reload the plugins, which starts their programs. The host checks that
  setting and, for a local thread, that the repository is still trusted; it
  reconnects only a server the agent reported and that is not turned off. If the
  agent cannot do it, the panel offers to restart the agent between turns.
- **Threads & spawned child terminal tabs**: Threads can be renamed in place (the pencil, or a double-click on the
  title). Local threads pass `threadKey` on start, setting `WAYLODE_ORCHESTRATE_CALLER` (and legacy `GITPULSE_ORCHESTRATE_CALLER`) to `ext-mavi-<uuid>` so `waylode-mcp` and `waylode-hook` keep stable ownership across resumed turns and render live spawned terminal tabs as cards inside the thread (`MaviChildTabs.svelte`, `mavi-child-state` events including `needs_input`, `cleared`, `done`, and `ended`). Removing/forgetting a thread asks first, says that its agent ends, gives the
  conversation id that still resumes it in a terminal, and invokes `cmd_mavi_close_thread_children({ threadKey })` to stop unprotected child terminals owned by that thread while skipping and counting protected tabs.
- **Changes** (right column): what the selected turn, or the whole thread,
  changed, file by file. See below.
- **Resume**: quitting Waylode ends every agent. A thread keeps the
  conversation id, and **Resume** continues the conversation with
  `--resume`, and shows the earlier turns read from Claude Code's transcript (see
  below). A stopped thread shows those turns, read-only, before you resume it.
- **Find in the conversation**: the magnifier in the thread's header, or ⌘F
  (Ctrl+F elsewhere) while the pane is in use. Enter and Shift+Enter step
  through the matching rows; Esc closes it. It searches the loaded timeline:
  a match inside a collapsed row marks that row.

## Agents you can run

Pick the agent in the new-thread form's **Agent and model** menu.

| | Claude Code | Codex | Custom ACP agent |
| --- | --- | --- | --- |
| How it runs | `claude -p` with stream-json | `codex app-server` | the command of a custom launcher in ACP mode (**Settings → Agents**) |
| Where | this computer or an SSH host | this computer, or an SSH host once turned on | this computer, or an SSH host once turned on |
| Model | from Claude Code's list | from Codex's list | set by the launcher |
| Change the permission mode or model while it runs | yes | yes, from its next turn on; a tighter mode only between turns | a model or a mode of the same name, where the agent offers it |
| Attach files and images | yes | yes | files; images where the agent takes them |
| Send a message into a running turn | no, it waits in the queue | yes, **Send now** (text only) | no, it waits in the queue |
| Resume after it ends | yes, with its earlier turns | yes, without its earlier turns | where the agent can load a conversation |

What the permission modes mean to Codex:

| Mode | Approval policy | Sandbox | Who reviews a request |
| --- | --- | --- | --- |
| Inspect | never asks | read-only | nobody |
| Ask first | on request | read-only | you |
| Edit | on request | workspace-write | you |
| Auto review | on request | workspace-write | whoever your Codex configuration names |
| Preapproved | on request | workspace-write | you |
| Bypass | never asks | full access | nobody |

On an SSH host, Edit uses the approval policy `untrusted` instead: Codex asks you
before each edit, and before every command it does not already trust or its rules
on the host allow.

In every mode but Auto review, Waylode names you as the reviewer of Codex's
approvals. In Auto review your Codex configuration picks the reviewer, which may
be Codex's classifier. Your configuration file is not changed. So between Codex
threads, Auto counts as more than Edit files and Preapproved only: neither may
start an Auto thread.

When Codex asks to run a command or change a file, you answer in the thread. Manvi
does not show any other kind of request from it: a thread waiting on one stays at
Working until you stop it.

**Settings → Agents → Check races, campaigns and Codex threads against other
agents' work** is off by default. With it on, a Codex thread tells you when an edit
it asks about is claimed by another agent, or could not be checked, and its pushes
pass the check a Codex terminal's pass. Codex asks only about edits its sandbox does
not allow by itself, so most edits in the worktree are not announced this way, and
it may not name the files of an edit it asks about: that edit is then not checked. The
agents of races and campaigns are checked before they start, and what nobody can
answer for them is refused. Agents of the same race or campaign do not count against
each other.

An ACP agent applies its own rules for when to ask. Waylode runs its process at
your isolation level, and refuses to start it if it cannot.

**Antigravity** in the same menu starts a terminal tab in the dock, not a thread.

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
**Settings → Agents → Also capture Manvi threads** takes one at the start and end
of each turn of a local thread: the turn waits for it for up to 3 seconds, and a
slower one is not kept.

Limits: two edits within one filesystem timestamp tick that leave the size
unchanged read as one state (git's own racy-clean caveat); a worktree with more
than 5,000 changed paths is compared partially and the turn says so; changes
made after a turn's `result` by a background task the agent left running land in
the next turn.

**In Explorer.** The Live pulse column now shows which Manvi thread is editing
this repository, badges the files it touched ("Agent editing"), lists those
first while it works, and warns before **Discard** on a file an agent is
editing right now.

## Manvi and the rest of Waylode

Manvi starts with the app (after the first paint), so these work before the
Manvi view is ever opened.

| Where | What it does |
| --- | --- |
| Header | The Manvi view tab carries an amber count of threads waiting for your answer, or a red dot for one that failed and that you have not looked at. |
| Toasts | A thread that starts waiting for an answer, or fails, says so with **Open**, unless it is on screen in a focused window. Only changes seen while Waylode runs are announced (a reload is quiet), a finished turn is not announced, and the same request is not repeated within a minute. |
| Command palette | **New Manvi thread**, **Ask about the open file in Manvi** (starts a thread with `@path`), and **Open Manvi thread: …** for up to 12 threads, most urgent first. |
| Settings → Agents | A new thread starts with Claude Code's default permission mode and model from Settings. Bypass still needs its acknowledgement in the form. |
| New thread, agent menu | A Claude Code thread can start with a reasoning effort, the levels a terminal agent offers. It keeps that effort when it is resumed or an ssh host reconnects. Unset, Claude Code uses its own default: the effort saved in Settings for terminal agents is not applied. |
| Thread composer, model menu | Changes a running Claude Code thread's model from its next request on, without restarting it; the timeline says so. The thread keeps the model when it is resumed or an ssh host reconnects. A refusal is shown and leaves the model as it was. A Codex thread changes from its next turn on, and an ACP thread where its agent offers models. |
| Worktrees | **Run in a new worktree** creates a sibling `<repo>.wt-<slug>` on a `mavi/<slug>` branch, the same way the dock's isolated-agent preset does. It is ticked for you when this repository already has a live thread, which the host would refuse. The form warns when an agent terminal already works in the checkout, since its edits would show as Other changes. |
| Explorer | Live pulse shows which thread is editing the repository (see above). |
| Quit | Threads in the middle of a turn are listed in the same "Quit while agents are running?" question as terminal agents, whatever the terminal backend keeps running, because Manvi agents always end with the app. |

### The terminal dock

- **New Manvi thread** in the dock's **+** menu. Manvi is not a session kind; nothing starts in the dock.
- **The terminal pill's menu lists live Manvi threads** beside terminal sessions, with the same status words as the rail.
- **Files a Manvi agent changes reach the dock** the way a terminal agent's do (`agentEvents.dispatchTouchedFile`): open file panes showing them reload, and **Follow agent** can show them. This covers each applied edit and, at the end of a turn, the Other changes.
- **Open a terminal here** (thread header): a shell in the thread's worktree, in the dock.
- **Continue in terminal** (thread header, local threads with a saved conversation): moves the conversation to a Claude Code tab in the dock, resuming it with the thread's permission mode. **Bring back to Manvi** moves it back once the terminal session has ended.

**One process per conversation.** A Manvi agent and a terminal tab resuming the
same conversation would both write to one Claude Code transcript. So:

- the move is offered only between turns, with nothing queued, so there is no interrupt to race and no queued message to lose;
- before anything is stopped it checks that the agent saved the conversation, that no terminal tab already has it (if one does, it shows that tab), that the dock has room, and that the repository opens as a tab;
- then the Manvi agent ends and the move waits until it has exited (up to 5 s) before the terminal tab starts. A failure after that point says the conversation is intact and can be resumed in Manvi;
- Manvi refuses to resume a conversation a terminal tab is still running (and shows that tab), and the host refuses to start a second Manvi thread on a conversation another thread already runs;
- the moved state is saved with the thread, so a reload still shows "This conversation continues in a terminal tab".

- **Continue in Manvi** (a Claude Code tab's menu in the dock): moves the tab's conversation into a Manvi thread, with its earlier turns. Before the tab's session ends it checks that the conversation is saved for this checkout (not a subdirectory or another worktree, where Claude Code alone can resume it), that no Manvi thread already works in that worktree, and that Manvi has room; then it asks (Bypass is named in the question), ends the tab's process, waits until it has exited, and only then starts the Manvi agent. A conversation that was a Manvi thread before it moved goes back to that thread.

SSH threads cannot move to the local dock.

### Continue with another agent

**Continue with another agent** in a thread's header, or `/continue`, moves the
work to a different agent in the same worktree. It is offered on a local thread
between turns, with nothing queued, no unfinished delegations, and no terminal
tab holding the conversation.

- The current agent ends first, and the new one starts once it has exited.
- The conversation does not move: agents cannot read each other's. The new
  thread gets a short recap instead (worktree, branch, changed files, a summary
  of the work and the newest turns). It waits beside the composer and goes with
  your next message.
- Your unsent draft moves too. Attachments move only to Claude Code.
- Both threads stay in the list and link to each other.

### Manvi-run threads (experimental)

**Settings → Agents → Let the manvi program run chat threads** adds Manvi to the
agents a new thread can run. It is off by default, and off means that the program
is neither started nor asked for the chat. It follows Manvi's published contract (`work.mavi.*`) and has not
been tested against a real Manvi.

- Manvi runs the agent on the model it is set to use (`manvi use`). A cloud model
  bills your account, so every start shows the provider and model and asks. If
  that changed in between, or Manvi reports another model, nothing runs.
- A Manvi that does not offer these operations is listed but can't be chosen. A
  start it refuses shows its reason, and is not tried another way.
- Only in a trusted worktree on this computer, as **Plan only**, **Ask first** or
  **Edit files**, and not when your isolation level asks for a sandbox: Waylode
  can't put one around what Manvi runs. Nor while agents are kept running after
  Waylode quits.
- It takes text only and its conversation can't be resumed. It neither delegates
  nor is delegated to, and races and campaigns don't use it.
- What it asks for is checked as for Codex, then shown to you. Stopping the
  thread or quitting stops its agent. If its Manvi ends, the thread ends with the
  reason and nothing starts it again.

### After a usage limit

When a turn fails at a usage limit and the agent says when that resets, the
thread shows the time. **Continue then** sends "Continue from where you left
off." a minute after the reset, this once. **Settings → Agents → Continue Manvi
threads after a usage limit resets** does it for every thread; it is off by
default.

- It runs with nobody present, in the thread's own permission mode, and uses
  your quota. A thread in a mode that does not ask acts with nobody watching.
- At most 3 times in a row, only for a limit that resets within 6 hours, and
  threads go one after the other, 30 seconds apart.
- It stops at the caps under **Spend circuit breakers**, whether or not agents
  are stopped at them, and when what was spent can't be worked out. Your own
  messages, **Continue now** among them, are not held to that.
- Sending a message, **Cancel**, stopping the thread or turning the setting off
  calls it off. So does more than 30 minutes of delay, as when the computer
  slept, and quitting Waylode.
- Only local Claude Code and Codex threads, and not ones another thread
  delegated.

### The Agents window

Manvi threads are listed under the plane's rows (checkouts, terminals, task
runs), in the same columns, and counted in the headline ("3 Manvi threads, 2
running, 1 waiting for you"). They follow the window's filter and repository
scope: **Needs action** keeps threads waiting for an answer, failed, or ready
for review; **Live** keeps threads whose agent is running; **Parallel** never
lists one (a worktree holds one live thread), and its column reads "—". Each row says where it runs
(the repository or the SSH host), its presence (Working, Waiting for you,
Running idle, In a terminal tab, Not running), what it asks of you, and how
many files the agent edited, with **Open** and, while it runs, **End**.

They are rows of their own rather than plane rows: the plane's projection is
built from processes Waylode hosts in a terminal and from worktrees, and a
thread is neither. With Manvi threads present the window still says when the
plane is still reading or could not read, but no longer says "No agent work".

### Earlier turns, from the transcript

Whenever Manvi resumes a conversation (Resume after a quit, Bring back to Manvi,
Continue in Manvi) the host reads Claude Code's own transcript for it and seeds
the thread with the earlier turns, so they render exactly like live ones: your
prompts, the agent's prose and thinking, tool rows, edits with their exact
hunks (the Changes column's Thread scope includes them), interruptions, and a
note where a background task reported back. A marker says how many turns came
from the transcript and where Manvi takes over. What a transcript does not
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

**Reading a stopped thread.** Opening a thread whose agent is not running, or
sharing or summarizing one, reads the same transcript with the same bounds and
redaction (`cmd_mavi_history`) and starts no agent. A thread on an SSH host is
read over ssh, so opening it connects to that host. When there is nothing to
show, the thread says why (saved for another directory, not saved, or not
readable; the last is tried again the next time the thread is opened).

**Searching messages.** With six or more threads the list has a filter, and
under what it finds **Search messages for "…"**. Nothing is read until you
choose it. Conversations already loaded are searched in the app, whichever agent
they belong to; the saved transcripts of your other local Claude Code threads
are read with the bounds and redaction above (`cmd_mavi_search_messages`). Only
your prompts and the agent's answers are searched, not tool output or thinking.
A search shows the three newest matches of a thread, stops after five seconds or
128 MiB, and says so when it stopped early. It keeps no index and writes
nothing; the index below is a separate choice. Threads on SSH hosts, and Codex or ACP threads that are not loaded, are
counted as not searched. Choosing a match opens the thread with its find field
on the same words.

**Saved sessions.** **Settings → Agents → Index saved agent conversations**, off
by default, adds a list of the Claude Code and Codex conversations saved for the
open repository, those you started in a terminal included. They are read when you
open the list, never at start or while you type: Claude Code's from `~/.claude`
(or `CLAUDE_CONFIG_DIR`; other account folders are left out) and Codex's from its
sessions folder, where the first line of each file is read to tell which
repository it is of. Waylode keeps a redacted copy of your prompts and the
agents' answers, up to 512 KB a conversation, in
`mavi-transcript-index.sqlite` in its state folder, which only you can read. A
pass stops after 30 seconds and says when there is more. The thread filter's
**Search messages** then also finds conversations in that copy, as it was when you
last opened the list. The host refuses both commands
(`cmd_mavi_discover_sessions`, `cmd_mavi_search_sessions`) while the setting is
off. Turning it off in Settings, or **Delete index**, deletes the copy. If you turn
it off by editing `tools.json` yourself, the copy stays, unread, until you press
**Delete index**.

Opening a saved session makes it a stopped thread and starts no agent; **Resume**
does, in **Ask first**. Codex's earlier turns are not shown. End the conversation
where it ran before you resume it: Waylode refuses while one of its own Claude Code
tabs runs it, but does not see a terminal outside Waylode.

A transcript shared into another thread, or given to the work summary, is cut
at 24,000 characters. A longer one keeps its first message and its newest
turns, and says that earlier turns were left out.

## Delegating to other agents

A thread can hand a separate piece of work, or a review of finished work, to
other agents. Any agent above can be the parent or the child. Each child is an
ordinary Manvi thread that you can open, read and message.

**You** start one with **Delegated** beside the composer, or by typing
`/delegate`. The form takes the task, agent, model, permission mode, role, files
and a name. The same panel lists the thread's children, with **Message**,
**Stop**, **Send result to agent**, **Ask another agent to review**, and
**Open request** when a child waits for you.

**The agent** starts one with `waylode_thread_delegate`, so it needs Waylode's
MCP server, and only once you turn on **Settings → Agents → Let agents start
other agent threads** (`"mcp": {"delegation": true}` in `tools.json`). It is off
by default, and an organization's policy can lock it. There is no money limit:
each thread spends on your account until it finishes or you stop it. See
[the agents guide](AGENTS_GUIDE.md#delegating-to-other-mavi-threads).

While it is off, the `waylode_thread_*` tools are not listed, the app refuses the
agent's requests, threads are not told about delegating, and what an agent asked
for and has not started does not start. Your own delegations work as before; a
result is shown and waits for you to send it on, rather than starting a turn by
itself.

### What a child may do

- **Its own worktree.** A child gets a new worktree and a `mavi/<title>-<id>`
  branch at the parent's last commit. Uncommitted changes are not included, and
  the delegation says so. Waylode never deletes work it made.
- **Threads, not terminals.** These rules apply to threads. What an agent may do
  with Waylode's terminals is decided by the terminal tools' own switch
  (`"mcp": {"terminal": false}` in `tools.json` turns them off) and by the
  command check.
- **What a thread may start by itself.** Only a thread of its own agent (for a
  custom ACP agent, the same one), in a mode that allows nothing more than its
  own. Two different agents' modes are not compared, since what each allows
  depends on its own settings. A parent in Bypass may start any agent. A child is
  never in Bypass and cannot delegate further.
- **What you may start.** In the delegation form you may choose another agent,
  in any mode but Bypass; the form shows both before you start it. The parent's
  own agent stays within the parent there too. A thread of another agent that you
  started takes no messages from the parent's agent, unless the parent is in
  Bypass.
- **Which mode.** A child given no mode takes the parent's, or the most that
  agent may have within it. Claude Code's Plan only still asks before a command,
  so under Preapproved only, which refuses instead of asking, a Claude Code child
  is Preapproved only and cannot review.
- **Each agent's own settings apply.** A child of the same agent has the allow
  lists and rules that agent reads from its own configuration.
  `.worktreeinclude` copies no agent settings into a delegated worktree
  (`.claude/settings*.json`, `.codex`, `.mcp.json`, hook and grant files). What
  the parent committed is in the child's worktree like any other file.
- **Isolation.** A child is refused where the isolation level is now weaker than
  the one the parent started under. Reopen the parent to delegate again.
- **Lowering the parent.** When you lower the parent's mode, or resume the parent
  in a lower one, running Claude Code children are lowered with it. A Codex child would keep its mode
  until its turn ends, and a custom ACP agent's modes are its own, so they are stopped,
  with the reason in the list; their worktrees stay. When the parent's agent goes
  into plan mode by itself, its running children keep their mode. A child you had
  let do more than its parent, or started as another agent, stays as you set it.
  A child you lowered stays lowered when it is sent more.
- **A custom ACP agent.** Waylode cannot tell when one asks, and cannot hold it
  to Plan only or Ask first, so it is refused as a child in those modes and as a
  reviewer.
- **What Plan only is on each agent.** Codex reads in a read-only sandbox and
  asks nobody. Claude Code asks you before a command outside its read-only set
  that your settings do not allow. Waylode starts Claude Code with
  [`useAutoModeDuringPlan`](https://code.claude.com/docs/en/settings-reference#useautomodeduringplan)
  off, because with it on the auto mode classifier approves commands, which can
  change files. Use Claude Code 2.1.212 or newer: with an older version Waylode
  cannot rely on Plan only asking before every such command. Waylode does not
  check the version.
- **You answer for it.** Its permission requests and questions wait for you. No
  tool lets the parent agent answer them, and it cannot interrupt a child that
  waits for you. A child is told which messages came from the parent agent.
- **Files are checked first.** Work that edits is refused when the files it will
  touch are unknown, or when other work is in the way. A worktree with nothing
  the parent's last commit does not have is not in the way. Uncommitted changes
  to the very files are, the parent's own included: commit those first, because
  the child would start without them. When you may overrule the refusal, the form
  offers **Delegate anyway**.
- **Threads on another machine** cannot delegate.

### What comes back

When a child settles, its result goes to the parent as a new message between
turns, marked as output to check: the child's last message, what it changed, and
the tests its changes may affect. Credentials are redacted and the text is cut at
16,000 bytes. A result the parent already read with a tool is not sent again.

After five such messages without one from you, after you interrupt the parent,
when the parent is not running, when its agent refused the message, or while
delegation by agents is off, results are held until you send them.

When you message a finished child whose result the parent has not had, or whose
result the parent's agent then refuses, that result goes to the parent together
with the next one. A message of the parent agent that is still waiting is dropped,
and the child's end says so, when the child may do more than the parent by then,
or when the parent's agent has ended. The first happens when you let the child do
more, and when the parent's agent goes into plan mode by itself.

**A review** gives the reviewer the finished child's commit, read-only. The child
must have committed its work and left nothing uncommitted. The reviewer ends with
`VERDICT: PASS <commit>` or `VERDICT: FAIL <commit>`; anything else counts as not
verified, and so does a verdict on work that got another commit meanwhile.

### Limits

| What | Limit |
| --- | --- |
| Running at once for one parent | 4, the rest queue |
| Unfinished for one parent | 16 |
| Live threads always kept free for you | 2 of 12 |
| Messages waiting for one child | 8 |
| Task / follow-up message | 32 KiB / 16 KiB |
| Files named in one delegation | 32 |
| One `waylode_thread_wait` call | 45 seconds |

Ending the parent ends its children; interrupting its turn does not. Their
worktrees and branches stay. A finished child that you opened again yourself is
your own thread: ending the parent leaves it running. After Waylode restarts, children are ordinary
threads and no longer report to a parent.

### What DevCouncil does here

The host uses the DevCouncil modules it already carries. Each part can be
missing without stopping the work, except the launch check.

| Part | Module | Used for |
| --- | --- | --- |
| Launch check | Waylode's launch gate, `devmap-query` | refuses a child whose files other work holds or its changes reach |
| Brief | `devmap-query` | a short code-context section in the child's first message |
| Claims | Waylode's lane claims | tells other agents which files the child holds, until it ends |
| Outcome | `devmap-query` | the tests a child's changes may affect |
| Work board | `dc-store` | a run of kind `mavi` on the task board, for a Claude Code or Codex child in a repository already on the board |
| Redaction | `dc-redact` | removes credentials from results |

Without a DevMap index the brief and the affected tests say they are unknown.
Waylode does not build an index for this.

## How it works

```
Manvi view (Svelte)                       Rust host (src-tauri/src/mavi)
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
  repeats every turn, but for the names of its commands, skills and plugins and the names, status and
  errors of its MCP servers, sent again only when they change; how a server is started; an edit's whole `originalFile`, a Read's duplicate
  content), cuts tool output at 32 KiB, and redacts credential shapes with the
  same detector the commit leak scan uses.
- **Status without replay.** The host keeps a summary per thread (phase,
  pending approvals, cost, files touched, background tasks) and emits it on
  change, so the rail and Live pulse never replay threads they are not showing.

## Safety

- **Permission mode** is expanded only by the shared policy table
  (`apply_permission_mode`), so **Bypass** needs the same acknowledgement as an
  agent terminal and the default is **Ask first**.
- **The command gate.** A Claude Code thread on this computer is started with
  Waylode's command gate, as an agent terminal is, in every permission mode and
  whether or not the Waylode plugin is on. The `waylode-hook` binary counts only
  at an absolute path and once it has said what it is. If there is no such
  binary the thread starts only as Plan only, Ask first or Edit
  files, says in the thread that its commands are not checked, and refuses a
  switch to a wider mode; Best-of-N candidates and campaign steps, which run
  unattended, fail with that reason. SSH threads have no gate, which is why they
  refuse the unattended modes. Codex
  and ACP threads run no hook, so Waylode judges each permission request of a
  local one itself (`mavi/approval_gate.rs`), with the hooks' own code: a
  command, or every file an edit names. A refusal is sent as the denial, with
  the reason in the thread. Anything else is shown on the request and left to
  the person, and Allow waits until the check is done. A check that could not
  run, and a request that names no command or file, say so. Only what the agent
  asks about is judged: in a mode where it does not ask, nothing is.
- **Spend caps.** With **Settings → Agents → Stop agents at these caps** on (off by
  default), a thread's next turn is refused once its repository's daily cap or the
  thread's per-session cap is reached, and the thread says why; what you wrote stays
  in the composer. A running turn is not cut off here. The cost the agent itself
  reports counts too. An SSH thread is held only to the per-session cap, by that
  cost, and says that the daily cap isn't checked. A Codex or ACP agent may report
  no cost.
- **Answers are the host's.** The page sends a request id and an answer: allow,
  allow matching requests in this session, or deny. The host echoes back the
  input the agent proposed, from the request it received, so what was shown is
  what runs. The rule Claude Code suggests with a request is never used: it can
  be wider than the call or raise the whole session's mode (an Edit suggests
  `acceptEdits`), and that choice belongs to the thread's mode.
- **Session rules.** **Allow matching in session** on a request saves the rule
  shown there (`mavi/allowlist.rs`): a build, test or read-only Git command, or a
  script the project names, with ordinary options; or one editing tool in one
  folder. There are none until you choose one, they are kept in memory, and they
  end with the thread. **Rules** in the thread's header lists and revokes them. A
  request a rule matches still goes through Waylode's own checks, for every
  agent, and the rule answers only what they pass; otherwise you are asked, as you
  are when Claude Code asks because of a rule, a hook or a safety check, or when
  Codex gives a reason with a command. Rules
  leave out compound commands, other folders, links and dot files, and do not
  apply in **Plan only** or over SSH.
- **Files other agents hold.** A local Claude thread runs the same collision
  guard as an agent terminal before each file edit. When another worktree holds
  the file, **Plan only**, **Ask first** and **Edit files** ask you in the thread.
  The modes that act without approval (**Bypass** included) refuse the edit and
  tell the agent which file is held and by whom, because nobody may be there to
  answer. If the task bound to the worktree does not cover a file, the edit is
  refused, as in a terminal; **Bypass** lets it through with a notice, unless
  another worktree holds the file. A thread that starts without Waylode's hook says so.
  Not covered: threads over SSH, Codex and ACP threads, edits made by shell
  commands, and the candidates of a best-of-N race or the steps of a campaign,
  which change the same files on purpose or in turn.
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
- **"Seen" means seen.** A thread counts as seen only while the Manvi view is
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
hosts), agent and `known_hosts` apply. A connection you share yourself through
`ControlMaster` is not used: Waylode shares its own (see **Saved runners** below for
a host that asks for a password or a second factor). No daemon, port or token:
the agent's stdio *is* the transport. The host field suggests the concrete hosts
in that config and in the files it `Include`s.

- `BatchMode=yes`: ssh never prompts. A host that needs a password says so
  instead of hanging.
- `StrictHostKeyChecking=yes`: an unknown or changed host key is refused, never
  accepted for you. Connect once from a terminal to confirm a new host.
- `ClearAllForwardings=yes`, `ServerAliveInterval=15`, `ConnectTimeout=10`.
- The destination is validated (letters, digits, `.`, `_`, `-`, one `@`; never
  a leading `-`) and placed after `--`, so it can never be read as an option.
  The directory and every argument are single-quoted, and the login shell only
  ever sees `exec sh -c '<script>'`. What fish or csh would still read inside
  single quotes (a backslash, a `!`) stands outside them, so a file name with a
  quote or a backslash runs nothing there.
- **Check connection** returns a typed answer: ready, sign-in failed, host key
  unknown or changed, unreachable, no such directory, the picked agent missing, not a
  Git repository, or timed out.
- ssh is given only the variables it needs, so a `SendEnv` in your ssh config
  cannot send the others there.

**Saved runners.** A host saved under **Runners** is reached with its pinned host
key and ssh config. A container runner is not offered and is refused: a thread
there would run on the machine around the container. On a host that asks for a
password or a second factor, sign in from the Runners panel first (a runner is saved
by its alias in `~/.ssh/config`, not as `user@host`): the agent then
runs over that connection, and ends when it closes. A thread follows its host: if
the runner is removed, the thread goes on over your own ssh settings, without the
Mac's sign-in, and says so. If the host is saved again, the thread uses it. **Save
this host** in the new-thread form saves one; a chat does not need it. If the
host's key is no longer the pinned one, verify the new key, then remove the runner
under Runners and add it again. A Cloud VM cannot be added again: Teardown there
destroys it. A jump host's key is not pinned: it is checked against your own
`known_hosts`.

**The Mac's Claude sign-in.** A saved runner set to use it gets it for a Claude Code
thread under the same approval as a runner session, asked for again each time an
agent starts there, also after a dropped connection. If it does not reach the host,
the agent does not start and the thread says why. Before the sign-in is taken, the
`claude` that is about to start there is asked for its version: an older one than can
keep the sign-in from the commands the agent runs, or one that does not say, does not
get it and is not started.

**Codex and custom agents.** Off by default: **Settings → Agents → Run Codex and
custom agents on SSH hosts**. The agent must be installed on the host. Codex
follows [the table above](#agents-you-can-run), with the stricter Edit for SSH. A
custom agent is not told the thread's mode there: it decides itself what it asks
you. The variables saved with a custom launcher are not sent there. If the
connection drops, the thread ends; it does not reconnect. An agent the lost
connection left running there is ended when you resume the thread, or start a new
agent in it. What the host says when it refuses a start is shown in the thread.

**Files on the host.** Off by default: **Settings → Agents → Read files from SSH
hosts in chats**. `@` then lists the files of the thread's folder there, named from
that folder, and **Preview remote file** in the changes panel opens one, read only,
with its diff. Only files below the thread's folder can be opened, and a stopped
thread is resumed first. Turning on this setting or the one above asks you in a
system dialog.
At most 256 KiB is read, and what looks like a secret is hidden.

**Attachments on an SSH host.** Images go inline, as they do locally. Any other
file, and an image too large to go inline, is copied over ssh to a directory
`mktemp` makes on the host for that thread, readable by your account only, and
the agent is told the path it has there. A file may be 20 MiB and one message
copies at most 50 MiB. A folder, a larger file or one that cannot be read is not
copied: the agent is told its name and that it is not there, and the message
shows why. If the copy itself fails, the message is not sent. The directory is
removed when the thread ends (not when Waylode quits first, or the host cannot
be reached), so a resumed thread needs its files attached again.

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

A Claude Code thread outlives a dropped connection where the host has `mkfifo`: a
relay under `~/.waylode-mavi/sessions/` keeps the agent running for up to 3 hours
without a connection, holds its output (16 MiB at most), and hands it over when
Waylode reconnects. What you sent into a connection that was already gone is sent
again then. If another thread took the conversation over meanwhile, this one ends and
says so. After the quick retries the thread waits, and reconnects when the
window is shown again, the network returns, or you press **Reconnect**. Ending the
thread ends the relay.

Limits of the SSH path today: on other hosts, and for Codex and ACP, the agent stops
when the connection drops (resume continues the conversation from the host's
transcript), and each fingerprint is
one more ssh call, over a connection Waylode shares between its own short calls
where it can. The SSH path
is covered by unit tests, a shell round trip of each remote script (the remote
fingerprint is checked against the local one on the same worktree), and an
opt-in test against a real host
(`WAYLODE_TEST_MAVI_SSH_HOST=<alias> cargo test --lib -- --ignored a_live_host_fingerprints`);
CI runs no sshd.

### CI on a thread's branch

**Settings → Agents → Tell me when CI finishes on a Manvi thread's branch**, off by
default, notifies you when a GitHub Actions run settles on the `mavi/` branch of a
thread on this computer that is running or was busy in the last two hours. Waylode
asks GitHub through your `gh` sign-in, only for repositories you trust, at most every
30 seconds while a run is moving, within the CI watch's limits. It needs **CI watch**
on in **Settings → Features**. A thread whose worktree is gone is no longer followed.

## Not yet

Restoring files to a turn from the conversation, and delegations that survive a
restart of Waylode.

## Design sources

The design follows an audit of T3 Code (MIT) and Herdr (Apache-2.0; its
reviewer and sidebar plugins are MIT) for their chat and SSH models; no code
was copied. Patterns adopted: one typed item model behind the timeline, tool
runs collapsed by verb with failures surviving collapse, approvals as items
answered in place, a snapshot-plus-cursor replay, a priority-ordered thread
status, a per-turn baseline taken at the host's own turn start, attribution
per tool call with an explicit bucket for everything else, and gating any
send-back on the agent's state.
