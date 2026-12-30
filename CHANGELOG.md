# Changelog

All notable changes to GitPulse are documented here.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The release workflow reads the section matching the tag it is building, so every
released version needs a heading of the form `## [x.y.z] - YYYY-MM-DD` (or
`## [x.y.z-beta.n] - YYYY-MM-DD` for a beta) here before that tag is pushed.

## [Unreleased]

### Added

- **Agents of two clones can write to each other.** `wl a2a export` writes a packet of
  waiting messages for another clone and `wl a2a import` reads one, through `ssh`, a
  file or any other channel you have. Waylode opens no connection for it. After a
  first packet, `waylode_agent_peers` lists the other clone's agents under
  `remote_peers`, and a message goes to `<callsign>@<host>`. A send says it is queued
  until a packet is written, and read only when the other clone's receipt comes back.
  Imported messages are shown as untrusted, are delivered once, and never wake an idle
  agent. See [Agents](docs/AGENTS_GUIDE.md).
- **A message can say what its sender changed.** With `include_change_brief: true`,
  `waylode_agent_send` and `waylode_agent_handoff` have the server read the sender's
  checkout and store the head, branch, changed files, DevMap impact and freshness,
  and files other checkouts also changed. A part that was not read says so, names
  that look like credentials are left out and counted, and a brief from another host
  is marked as its claim.
- **Insights show the agents at work.** `waylode_insights` has a `coordination`
  section: live peers, jobs, open handoffs, messages waiting for the caller, and the
  agents of other hosts with the age of what is known of them.
  `waylode_active_changes` names the commit, branch and time it read.
- **Pushed branches count in conflict checks.** `waylode_merge_conflicts` compares
  worktrees with recent remote-tracking branches too, as last fetched, and says how
  long ago that was. It never fetches.
- **Inbox rows say whom to trust.** `waylode_agent_inbox`, `waylode_agent_peek` and
  `waylode_agent_wait` mark each message as a person's, the steward's, an agent's of
  this repository, or from another host.
- **The agent inbox names agents.** An agent with a callsign is shown by it, with the
  role and job it claims beside it and its id still on screen. A job, chosen from the
  toolbar or by clicking its chip, filters threads, peers and handoffs together. The
  search covers threads, and now also finds one by the callsign, role or job on it. An
  offer nobody accepted in time now reads as lapsed.
- **Agents have names, roles and jobs.** `waylode_agent_register` takes a `callsign`,
  `role` and `job_id`, and an empty string clears one. A callsign works wherever a
  peer is named, `role:<name>` and `job:<id>` reach a group, and the lists and
  inboxes filter by job. All of it is what an agent says of itself: a message still
  carries its sender's peer id, and shows the rest as claimed.
- **A post says whether it reached anyone.** Inbox posts, answers, coordination
  messages and kickoffs return a `delivery_outcome`, and a name that reaches nobody
  is reported instead of passing as sent. A broadcast counts only the copies that
  arrived. The app shows a warning when your own post was not delivered. A message to a
  session that has exited says `requires_resume`, not that a hook will show it.

### Changed

- **An answer goes to whoever asked, and only they or you can withdraw an ask.** An
  answer used to be posted for everyone. Withdrawing also takes back copies nobody
  has read yet, but not one that `wl a2a export` already put in a packet: that one still
  arrives. The asking agent's withdrawal follows it in the next packet, and one you make
  yourself stays in this clone. When several agents asked on one thread, it stays open
  until each of them is answered or takes its ask back. If an answer could be stored for
  only some of them, those still get it, and the note says that the rest are waiting.
  Your reply in the app does the same for every agent on the thread that waits for you, also
  on one you started. The agent it is addressed to gets it too. With nobody waiting, a reply
  on a thread you started goes to the last agent there, where it used to reach nobody. Your
  own ask, and what one agent asked another, stay open: a reply typed in the inbox used to
  end both. The answer form of a structured ask still ends what one agent asked another,
  and your own asks no longer show one. Resolving threads with a note ends every ask on
  them, your own included, and tells the agent you had asked. The inbox and a task's page
  name each agent that a reply or a note did not reach. A copy of an ask on a paired phone
  stays until the last ask of an agent on its thread ends, and your own asks are no longer
  copied there. The app also says whose session is over, since that agent reads a reply only
  once the session is resumed. The answer form is shown only for an ask that still waits, so
  a second click no longer answers an ended one or, instead, what an agent asked another.
- **An ask or handoff made under a role is yours to take back.** Waylode now keeps the
  id of the agent that wrote it, not the role it gave. One that an agent made under its
  role before this update cannot be told from another agent's with that name, so the agent
  is refused, with the reason. Withdraw or cancel it in the agent inbox.

### Fixed

- **A message from outside can no longer mark a local one as read.** A teammate message
  kept the id its sender chose, and reading one whose id matched a local message showed
  and acknowledged that message instead. It now has an id no local message can have.
- **An automatic fetch no longer opens a password window.** With the terminal question
  off, Git still started `core.askPass` or the system's `SSH_ASKPASS` program for a remote
  that wanted a credential. The timer's fetch now fails with the reason instead. A fetch
  you click can still ask. A `core.sshCommand` of your own keeps working, also one that sets
  a variable first, such as `SSH_AUTH_SOCK=... ssh -i ...`, or names its program with one,
  such as `${HOME}/bin/ssh`.
- **A handoff says when its base commit exists only here.** The offer now carries
  `base_on_remote`, as this clone last fetched it. A result that names a commit this clone
  does not have says to fetch the branch, and an unknown base no longer reads as a broken
  check.
- **A cloud session is told which `devmap` it has.** The session hook said that a
  default install had no install stamp. It now names the release, and says that its
  match to the repository's pin is unverified. An argument `scripts/cloud/setup.sh`
  does not know no longer stops the session from starting, but `devmap` is not
  installed then. With `--strict` or `DEVMAP_SETUP_STRICT=1` it still ends in an error.
- **A kickoff no longer gives a worker the claims of its last task.**
  `waylode_kickoff_agent` without `claimed_files` or `claimed_symbols` kept everything
  the name still held, even from another branch. It now keeps what another agent
  transferred to it and what it holds for the same branch, and says in `warnings` when
  others were dropped. An empty list now means none. Claims for a worker that has ended
  are no longer bound to its old process, which dropped them before the next one started,
  and the next one gets the name with them when it registers with its own session id,
  also a name the ended worker had before it took another. Until now the name stayed closed
  to it. It stays closed while the worker runs on in another repository, and while the
  running Claude Code sessions cannot be read, which is answered with
  `session_unverified`. It can stay closed where neither a hook nor its recorded process
  shows that it ended. The next one gets the name alone, also from a worker whose session
  was recorded and its process was not: until now the role, run id, terminal and wake mode
  came with it. A name recorded without a session is that of a worker still to come, so
  the first agent that registers under it gets what was recorded for it.
- **A Claude Code agent keeps its identity after `/clear` and `--resume`.** A cleared
  session, or a resumed one whose record no Waylode hook updated, was refused as an
  impostor of itself: it could not register, read its inbox or send. It can now, and its
  claims come with it. While its process runs, a kickoff does not replace those claims,
  also when a hook recorded the session as ended by `/clear` or `/resume`: the refusal
  says how the agent goes on with them, and how to free the name. An agent that took
  another name meanwhile gets the first one back by registering under it, and answers to
  both. A registration no longer shows an ended session as running unless its agent runs
  it again, and a session whose end no hook could record does not cost the agent its name
  while Claude Code's own session list shows what its process runs. A session that ended in
  another way is over, even if its process runs on for others. Only the process that runs a
  session now speaks for it, in whichever repository that is, and the session of another
  running Claude Code process, or the process of a running peer that cannot share it, is
  refused in a registration. A peer that gave no session id has no such protection: any agent can
  still remove its record. A Claude Code agent is also still known after a clock step on
  Linux, which moves the recorded start of every process.
- **One agent can no longer change what another has through a claim transfer, an inbox or
  a registration.** `waylode_claim_transfer` moved the receiver's lane to the
  `worktree_path` it was given, and one that did not exist dropped every claim that agent
  had. The path has to be a worktree of the repository now, and a lane the receiver has
  stays where it is. So it does when the receiver accepts a handoff, whatever worktree the
  offer names, and accepting one takes no claims that the offer did not give. A running
  agent holds what it is given in the worktree it registered in. Before, when it had no
  lane yet and the giver named its own worktree, it lost them with that worktree. Where no
  process is recorded for the receiver, as for a worker that was only named so far, a new
  lane still goes to the given worktree, unless that is the giver's own and the receiver
  is registered in another, and names the branch of the worktree it is in. Files given to
  an agent that has ended and whose worktree is gone are no longer held by nobody. The
  mail of a session that another Claude Code process runs in another repository can only
  be peeked at. A registration that only says that a running peer is there no longer
  changes its provider or surface, also when that peer has just changed the surface
  itself. And a message sent to a terminal id is refused as ambiguous when one peer
  registered that terminal and another is seen to run in it, where it went to the first
  alone. An agent cannot take such a terminal id as its own `peer_id` either.
- **Closing idle terminals no longer interrupts an agent.** A tab opened straight into an
  agent looked idle in the middle of a turn, so `waylode_terminal_close` (for a session
  the caller did not spawn) and `waylode_session_teardown` closed it without
  `force_busy`. Both now leave it open and name the agent, or give the reason
  `agent_at_work`. For Claude Code they go by its own session list, so a tab that waits
  for a prompt can be closed, also after `/clear` or an interrupted turn, and of two tabs
  with the same session each is judged for itself. In the first ten seconds of a turn the
  list may not show it yet, so the tab is left open. An agent of another kind that was
  interrupted, or never says it is idle, is left open.
- **An agent that starts another in its own terminal still counts as at work.** When the
  second one ended or finished, the terminal read as idle, so `waylode_terminal_send` with
  `if_idle` could type into the first one's turn, a close could end it, and
  `waylode_terminal_wait` reported the terminal as finished. Each agent in a
  terminal now has its own turn, and the terminal is busy while any of them is in one.
  Where the reports cannot tell whether an agent works on, was interrupted or was killed,
  Waylode looks at its record in the repository and at its process. One without a record,
  because it runs in another repository, counts as idle then. An interrupted Codex turn is
  reported by nothing: the terminal counts as busy until the next turn of it, or of a new conversation there, ends.
- **A killed agent keeps no terminal open.** After an agent was killed in a shell you
  opened, also at a permission question, or together with the interrupted turn of the
  agent that ran it, closing the terminal was refused with `agent_at_work`. It now closes
  once the shell says that the command is over, unless the agent is seen to work on in the
  background, or once the agent is seen to be gone. Its question goes once the command is
  over; in the background, or in a shell that marks no commands, a key pressed there closes
  it. An agent killed there without a record counts as at work until another one there gets
  a second prompt. Antigravity does not report when it starts, so its prompts do not count
  for that: press Escape or Ctrl-C there before its next prompt, or close the terminal with
  `force_busy` once Antigravity has ended. A
  send with `if_idle` finds out the same way, so an interrupted Claude Code turn no longer
  holds it back until the next prompt. After Escape in a Claude Code turn in which no tool
  call has finished yet, any send is refused with `input_pending`: Claude Code may have put
  the prompt back on its line, and the text would be submitted behind it. To send there, clear
  the line first, as an agent does with the key `ctrl+c`. A terminal where you interrupted Codex and started
  a new conversation can be closed once that one is idle.
- **A result that arrives after its handoff ran out is shown**, also when the handoff's
  record has made room for newer ones.
- **`waylode_insights` answers in time while the agent bus is busy.** Its `coordination`
  section no longer waits past the snapshot's deadline. It also shows what a Claude Code
  session is seen doing, and counts older handoffs under their task's job.
- **An agent you started outside Waylode is recorded as ended when it ends.** The
  `SessionEnd` hook read nothing in a terminal that is not Waylode's, so the end and its
  reason reached the agent list only for sessions Waylode had opened.
- **Claims that do not fit are refused.** Many agents with long lists of claims could write
  a claims file larger than any reader takes, and every later claim, release and transfer
  then failed. Such a write now fails with `bus_file_full`, and the file stays as it was.
- **Long handoffs that have ended make room for new ones.** When the handoffs file is full,
  a new offer drops the oldest ended ones, and never an open one. An offer or an update
  that still does not fit is refused before anyone is told of it.
  A dropped one goes on reading as ended, and its id cannot be used again while its offer
  can still be on the bus.
- **A long handoff can be accepted, declined and cancelled.** An offer with many files,
  symbols or commands could be posted, but its answer did not fit in one message and was
  refused, sometimes after the claims had moved. The answer now leaves out what does not
  fit and says how much, and claims move only after it is posted. An accept that went
  through is no longer reported as failed when the file-claims log cannot be updated: the
  answer carries a warning.

### Security

- **An agent's shell can no longer delete a handoff's work.** `refs/waylode/handoffs/*`
  holds the only copy of uncommitted work shared with a handoff. It is now guarded like
  `refs/gitpulse/*` and `refs/waylode/retired/*`, in the shell guard and in the branch and
  tag actions, which guarded only the first.

## [0.2.0-beta.2] - 2026-12-27

### Upgrade

- **The DevMap store moves one way from schema 29 to schema 48.** The reader
  floor is 30, so a `devmap` CLI or `waylode-mcp` that reads only schema 29
  (including the beta.1 builds) cannot read an index that beta.2 writes. After
  updating the app, update a separately installed `devmap` CLI too. Run
  **Settings → Agents → Connect your agent** again so agents start the
  `waylode-mcp` that ships with this version.
- **The task board moves one way to dc-store schema 12 and workbench schema 20**
  (from 11 and 17). Older programs refuse it, so update Waylode, Manvi, `dcstore`
  and DevCouncil together. Waylode keeps a backup beside the board.

### Added

- **Auto-merge from a pull request.** Off until a repository's
  `.gitpulse/pr-gate-policy.json` sets `"allow_auto_merge": true`. Enabling it then
  passes the same preflight, override and confirmation as a merge, and is pinned to
  the commit on screen. Waylode does not delete the branch afterwards.
- **What branch protection asks for.** A pull request's preflight lists the required
  checks, approvals, code owners and review threads of its base branch. Open threads
  block a merge only where the repository requires them resolved.
- **Re-run and cancel checks from a pull request.** Each asks first and names the
  workflow run. Cancelling says that it stops every unfinished job of the run. Job logs
  are split into steps, with a search and **Next error**.
- **Check annotations in the pull request diff.** They mark the line they name in
  **Files**, and following one from a check opens the diff at that line.
- **More on SSH hosts in Manvi.** A chat thread can run on a saved runner, with its pinned
  host key and, where you approved it, your Mac's Claude sign-in. Two settings under
  **Settings → Agents**, both off by default, let Codex and custom agents run on SSH hosts,
  and let chats list and preview the files there. Turning either on asks you in a system
  dialog. A chat reads files only below its own folder, and `@` names them from there. If a
  saved runner is removed or added again, its chats go on: over your own ssh settings,
  without the Mac's sign-in, while the host is not saved. See
  [Manvi](docs/MANVI_CHAT.md#ssh).
- **Screen reader mode.** **Settings → Terminal → Screen reader mode** is Auto, On or
  Off, and replaces **Terminal screen reader support**. Auto, the default, turns the
  accessible terminal tree on while VoiceOver runs. Plain shells then also get a
  command field that a screen reader can review and edit. Staging, committing and
  saving a conflict resolution are announced. See
  [Terminal](docs/TERMINAL.md#screen-reader-support).
- **Allow matching requests in a Manvi thread.** A permission request can offer
  **Allow matching in session**, with the rule it would save: one build, test or
  read-only Git command, or one editing tool in one folder. No rule exists until you
  choose it. Waylode still checks each matching request, asks you when a check has
  anything to say, and drops the rules when the thread ends. **Rules** in the
  thread's header lists and revokes them. Not over SSH.
- **MCP servers and plugins in Manvi.** `/mcp` opens a panel with the servers a Claude
  Code thread reported, their status and errors, and the ones the repository declares.
  **Settings → Agents → Reconnect MCP servers from Manvi**, off by default, lets it
  reconnect a server or reload plugins in the running agent.
- **Your own commands in Manvi's `/` menu.** The menu is now grouped and says where each
  entry comes from. **Settings → Agents → List your own commands and skills in Manvi**,
  off by default, adds the ones in your home folder's `.claude`.
- **Stop agents at your spend caps.** The spend circuit breakers only turned an
  indicator red. **Settings → Agents → Stop agents at these caps**, off by default,
  now refuses new agent runs and follow-ups, and an agent's commands and file edits,
  once a cap is reached. Bypass mode does not waive it. A Manvi chat
  thread takes no further turn then, and says why. Costs are estimates from the
  usage read so far. While it is on, Waylode reads the usage once a minute, also with
  its window hidden. The caps can also be changed with no repository open. While it
  is on, Manvi is also given the caps for its own Claude calls.
- **Plan parallel lanes before starting them.** Two read-only agent tools,
  `waylode_launch_preflight` and `waylode_plan_wave_batch` (`preflight` and
  `plan-wave` in the `waylode-worktree` command), check a planned launch against the
  other lanes and sort up to 20 tasks into waves that do not touch the same files.
  Creating a worktree makes the same check for the files, symbols or task it is given
  and reports the finding. It refuses on a finding only when asked to, with
  `require_preflight` or `--require-preflight`.
- **Check races, campaigns and Codex threads.** **Settings → Agents → Check races,
  campaigns and Codex threads against other agents' work** is off by default. With
  it on, a race or campaign agent does not start while someone else holds the files
  its prompt names, and its conflicting edits are refused. Codex asks only about edits
  its sandbox does not allow by itself, and may not name their files. A thread in
  Manvi chat then says the edit was not checked, and a race or campaign refuses it.
- **Agents that start agents.** An agent can't start another one, by kickoff or in a
  terminal, that may do more than it can. An agent Waylode can't identify, such as one
  in a terminal outside Waylode, can start others only in a mode that asks before it
  acts, and one in a Manvi thread only while you let agents start other agent threads.
  This is on for everyone, also after an update. Turn off **Settings → Agents → Hold
  agents that agents start to the same permissions** and Waylode only tells you instead.
- **Import in four steps.** **Settings → Workspace & MCP Importer** now goes through
  sources, repositories, MCP servers and a receipt. Tower, Fork, Conductor and T3 Code
  are new sources; Waylode reads them only when you pick one, and their import has not
  been tried on real files yet. MCP definitions you select are only stored in
  `tools.json`: Waylode does not start them or pass them to an agent. Values that look
  like credentials are masked in the preview and refused when saving.
- **Limits on agents that agents start.** **Settings → Agents → Limit how many agents
  agents can start**, off by default, limits kickoffs to 6 a minute, 8 for one task and
  2 levels deep, and automatic verification to 3 checks for one card.
- **Reopen a split after a restart.** When a restart ends the terminals of a split,
  the split layouts menu offers to reopen it, for 14 days. Agents start fresh and
  nothing opens by itself, unless you choose **Reopen shells** in **Settings →
  Terminal → Splits after a restart**, for splits made only of shells and files.
- **Command check in Cursor.** **Settings → Agents → Check Cursor's shell commands**,
  off by default, lets Waylode's Cursor plugin judge each shell command and refuse it
  or ask you. Update the plugin from **Connect your agent** after you turn it on.
  The same page now lists which agents have the command check, as their files say.
- **Block commands of your own choosing.** **Settings → Agents → Command deny rules**,
  empty at first, holds commands Waylode refuses wherever its command check runs, in
  every permission mode. A rule matches a command's text, so it helps against mistakes
  and is not a security boundary. If the rules cannot be read, Waylode says so.
- **A Manvi thread refused under memory pressure can be tried again.** The refusal now
  offers **Try again** and **Admit anyway**, which asks you in a system dialog.
- **File overlaps on agent tabs.** Antigravity, Gemini CLI and OpenCode tabs, whose
  agents have no check before an edit, show when another agent holds the same files.
- **The session on commits from agent terminals.** **Settings → Agents → Record the
  session on commits from agent terminals**, off by default, gives each commit an agent
  makes in one of Waylode's terminals a local git note naming the session. The commit
  and its message are not changed.
- **Provenance notes shared with your team.** After `wl provenance config --notes-sync
  true`, off by default, Waylode's session and verification notes are fetched, merged
  and pushed with each fetch and branch push of that repository, or by hand with `wl
  provenance sync`. Only the repository's own remote is used. Notes are sent only for commits that
  remote has, and are scanned for secrets first; local transcript paths are left out. A
  failure recorded on your computer counts over a fetched pass, and agents get text
  from notes marked as untrusted. With Manvi installed, `wl provenance config` is
  refused, on and off, because an agent can run it too: turn the setting on or off
  yourself with `git config --local waylode.provenanceNotesSync <true|false>` in your
  own terminal.
- **Find conversations you started outside Waylode.** **Settings → Agents → Index
  saved agent conversations**, off by default, lists the Claude Code and Codex
  conversations saved for the open repository in Manvi, and searches them with the
  thread filter. They are read when you open the list, and a redacted copy is kept in
  a private file that **Delete index**, or turning the setting off, deletes. Opening
  one starts no agent. Manvi's list also keeps up to 500 threads instead of 60.
- **Manvi chat in the mobile app (not reachable yet).** The app has a screen to read a
  Manvi thread, start one, write to it, stop it, and review and answer its permission
  requests. It is off by default and cannot be reached yet, because Waylode has no
  relay host for it. When there is one, it must be turned on by itself, apart from
  remote control. A phone can start and write to threads only in the modes that ask
  first, and an answer counts only with the phone's hardware signature.
- **CI news for Manvi threads.** **Settings → Agents → Tell me when CI finishes on a
  Manvi thread's branch**, off by default, notifies you when a GitHub Actions run
  settles on a recent thread's `mavi/` branch. It asks GitHub through `gh`.
- **Settings sync through a folder you choose.** Pick the same folder on each computer
  in **Settings → Profiles & Sync**, such as one your sync app keeps or a dotfiles
  repository, and appearance, layout, features and shortcuts stay in step. There is no
  account and no server. A setting changed on two computers is shown for you to choose,
  never overwritten. Shortcuts, and features the folder would turn back on, always ask
  first. Waylode never puts secrets, trust or approvals in the file. The light or dark
  theme is still set on each computer. See
  [Customization](docs/CUSTOMIZATION.md#sync-settings-through-a-folder).
- **A Manvi thread can hand work to other Manvi threads.** Once you allow it, its agent
  starts them with `waylode_thread_delegate`, each in a worktree of its own and with
  no more permission than its parent, or has one review what another finished. Results come back to the parent as messages, and only you answer a
  delegated thread's questions. The other tools are `waylode_thread_status`,
  `waylode_thread_wait`, `waylode_thread_message` and `waylode_thread_stop`; they
  need the running app. See [Manvi](docs/MANVI_CHAT.md#delegating-to-other-agents).
- **Codex and your custom ACP agents run in Manvi.** Choose the agent when you start
  a thread. **Continue with another agent** in a thread's header moves the work to
  a different one in the same worktree, with a recap for its first message. Only
  Claude Code runs on an SSH host. See [Manvi](docs/MANVI_CHAT.md#agents-you-can-run).
- **Review requests from every repository in one list.** **Fleet → Review requests**
  lists the open pull requests that ask for your review, or a team's you are in,
  grouped by repository, with their checks and a link. It makes one GitHub read when
  you open it and one per **Refresh**, and nothing in the background.
- **Search pull requests on GitHub.** The pull request filter in Work → Remote only
  matched the rows already loaded. **Search GitHub**, or Enter, now asks GitHub for
  up to 50 matches in the chosen state, with its qualifiers: `author:`, `label:`,
  `review-requested:@me`, `is:merged` and the others.
- **An imported GitHub issue brings its description.** A task made from an issue held
  only its title, link, labels and dates. It now holds the issue's own text too, up
  to 16 KB, inside a code fence and named as untrusted, because anyone can file an
  issue and an agent reads the task. When the text can't be read the task is still
  created and says so.
- **Coverage of the lines you changed.** Insights → Coverage → **Changed files**
  marks each tracked file with uncommitted edits as covered, partial, stale
  (edited after its report was written) or unmeasured. Untracked files are not
  checked. The page also shows when the newest report was written, and rescans by
  itself when a report is written, gitignored ones included.
- **Review, accept and discard work brought back from a runner.** The review now
  shows the diff and names lines that look like secrets. **Accept onto branch** puts
  a branch at the work, and **Discard** deletes it; both ask in a system dialog. A
  branch that exists moves only from the commit the review compares with, and never
  while it is checked out. Work waiting for review is listed in the Runners panel
  after a restart, work brought back by older versions included. Bringing back the
  same session twice keeps both.
- Work an agent amended or rebased on a runner can be brought back. It was refused.
- **Runners panel.** Rename a runner, check all runners at once, pick a host from your
  ssh config, and see why a check failed and how many places have a session open. The
  host key is optional when ssh already trusts the host: the key ssh verified is
  pinned and shown before you confirm.
- **Pull requests show up where you work.** Branch rows, worktrees, Work, code
  stacks, commits, Fleet and the header carry a chip with the pull request's
  number, toned by its checks. Resting on one shows a card with the title, state,
  checks, review, branches, author and size, and the age of the read it comes
  from. A card never calls `gh`: chips appear once Work has read the repository.
- **A pull request opens in the app from anywhere.** Chips, `#12` in the commit
  view, `#` and a number in the command palette, and the header chip open it
  under **Work → Remote**, merged and closed ones included.
- `#12`, `owner/name#12` and pull request addresses in Manvi conversations, agent
  asks, commit messages and pull request text are links to the pull request. A
  bare number is one only when the last read of that conversation's own
  repository lists it; an address is one whenever it names that repository.
- **Discuss in Manvi** starts a message about a pull request, and **Send to agent**
  on a review thread in the **Files** tab places it in an agent's prompt. Neither sends anything by
  itself, and GitHub text is marked as other people's words, never typed into a
  plain terminal.
- A pull request's header shows state, checks, review and merge state as
  labelled chips.
- **Files move freely between the tree, the dock and Code.** Drag a file to a
  terminal to type its path, to a pane's edge to open it beside the terminal, or to
  the tab strip to open it as a tab. With the dock closed, a strip along its edge
  takes the drop; hold there, or over a tab, and it opens so you can pick a pane. Drag a
  file, or a Files tab from the dock, to the page to open it in Code. Each target
  says what a drop will do. The tree's menu has the same moves for the keyboard: **Open
  in Code**, **Open in the dock** and **Open beside the terminal**.
- Several files or a folder dropped on the window from Finder or Explorer open
  together, up to 20. A folder outside any repository is browsed read-only.
- **Organization policy you can enforce and see.** An
  administrator's `policy.json` can now lock settings: agents' MCP tool families,
  features, the review gate, local-only browsing, the same-file guards and others.
  **Settings → Privacy & Permissions → Organization policy**, `wl policy status` and `wl policy check <file>`
  show what is locked and every entry that is not in force. `locked_tool_config`
  was accepted before and did nothing. See
  [Organization policy](docs/ORGANIZATION_POLICY.md).
- **Open more controls in browser**, under **Organization policy**, opens a page
  Waylode serves on this machine only. An administrator can write a `policy.json`
  with every setting it can lock, have it checked as they type, compare it with the
  installed one, and search and export the isolation logs. It changes nothing on the
  machine: you install the file. `wl policy console` serves it without the app.
  It gives the install commands for macOS, Linux and Windows.
- `wl policy install <file>` checks a `policy.json` and installs it with the right
  owner and permissions. It refuses a folder that others can change.
- On Windows, a policy file that is ignored because it does not belong to an
  administrator is listed under **Organization policy** and in `wl policy status`.
- **Settings → Updates** says when your organization manages updates, and why. A
  policy that could not be verified showed a default channel there instead.
- A log of what Waylode's signer was asked to sign for sandboxed sessions, beside
  the egress log. That log now shows the time and reason of each entry, and the
  entries of terminal sessions: it was empty on macOS and Linux, where another
  process runs them.
- **Work on files side by side in Code → Explorer.** Split the editor into up to
  three groups with `⌘\`, open a file's uncommitted change in a tab of its own,
  and close, pin or move tabs from their menu.
- **More editing commands**: comment, indent, move, copy, join and delete lines,
  replace in a file, folding, snippets, and suggestions from the words in the file.
  The keyboard-shortcuts window lists the keys.
- **Language checks while you edit.** Waylode marks layout mistakes that a language
  punishes, such as a Go `{` or `else` on its own line, and offers a fix where there
  is only one right answer. They cover Go, Python, JavaScript, TypeScript, C, C++,
  shell, YAML, Makefiles and JSON, and can be turned off.
- **Changes or blame beside the code.** One side of the editor shows the lines
  changed since the last commit, or blame as a color strip or with author and age.
  The other side shows an overview of the whole file. Both can be switched off from
  **Margin** in the status bar, and the command palette lists what the side can show.
- **History of the open file.** The path bar's **History** button lists the file's
  commits, followed across renames. Choosing one shows that version in place, and
  **Older** and **Newer** step through them. Paths with spaces work.
- **Viewers for tables (CSV, TSV), Jupyter notebooks, JSON, and zip and tar
  archives.** Notebooks are not run and archives are not extracted.
- **Themes, snippets and language settings from VS Code extensions.** Install a
  local `.vsix` file in **Settings → VS Code extensions**. Waylode never runs
  extension code, so commands, panels, debuggers and language servers from an
  extension do not work. An extension stays off until you enable it.
- **Audio, video, game files and other binaries open in Explorer.** They showed a hex
  dump only. Sound and video play, game textures (TGA, DDS, VTF, KTX, PVR,
  ASTC and others), Aseprite art, fonts, BMP and ICO are drawn, and 3D models (GLB,
  STL, PLY, 3DS, Quake MD2 and MD3) can be turned and zoomed. Engine packages, ROMs,
  archives and programs show what they are and what is inside. Every byte is behind
  **Hex**, with a search and a jump to an offset. A binary over 8 MB opens too, where it used to fail. See [View reference](docs/VIEW_REFERENCE.md).
- Shader, Godot, Unity, glTF and Unreal project files have a language name.
- **Portable environments.** `scripts/cloud/portable.sh pack` writes one file with the
  headless Waylode, DevCouncil and Manvi suite, a repository with its unpushed
  commits, its tasks, ledger and terminal history, and the agent versions it uses. `portable.sh up` rebuilds all of it on another Linux host, VM or container,
  offline except for the agents, and can be run again. Approvals, sign-ins and remote
  passwords are not carried. See [Portable
  environments](docs/PORTABLE_ENVIRONMENTS.md).
- `wl workspace import --no-replace` refuses when the profile already has tasks or
  terminal history, so a script cannot replace those of a profile that is in use.
- `wl workspace export --no-index` leaves out the code index, which can be rebuilt and
  can be too large for the archive.
- The headless container image and `bootstrap.sh --from-source` include `wl`.
- **Work → Overview is now a Dashboard of cards.** Pull requests, issues, tasks
  with their deadlines, current agents, and local and remote branches each get a
  card with a count, a bar and up to five rows that expand in place. Pull requests
  and issues assigned to your GitHub account come first. The rows
  per worktree and their filters are in the **Work in flight** card, closed until
  you open it. Searching the command palette for "overview" still finds the page.
- **The command palette searches everything at once.** Type in `⌘K` or the view
  bar's field to find commands, files, branches, commits, symbols and text inside
  files in one list. A prefix still searches one kind: `>` is commands, and `"` is
  new and finds text. A misspelt command or file is found anyway, and so are other
  words for a command (`preferences`, `undo`). `model.ts:42` opens the file at that
  line, and `*.ts` and `!test` narrow a file search.
- Before anything is typed, the palette suggests what the repository needs: conflicts
  to resolve, files to commit, commits to push or pull.
- In the palette, `⌘↵` opens a file in your editor, `⇧↵` copies its path, `↑` in an
  empty field brings back earlier searches, and `Ctrl+N` / `Ctrl+P` move the
  selection. New commands copy the branch, commit hash, path or line, stage or
  unstage all changes, check out the default branch, and show the open file's history.
- **Browser sessions open any website.** They opened local dev servers only. A
  domain typed without a scheme is taken as `https://`. **Settings → Terminal →
  Browser → Only open local addresses** brings the old limit back, on every plan.
  Agents' `waylode_browser_open` opens local addresses only, whatever that
  setting is. Pages are refused the camera and microphone, which were granted
  before.
- A split browser tab is saved without a website's sign-in, query or fragment,
  as the address bar already was.
- Picking an element no longer lets the page put a file mention into the agent's
  input line: an @ in page text or in an address is written so that it attaches
  nothing.
- A misspelt or unknown key in the `browser` block of `tools.json` now keeps
  browser sessions on local addresses instead of being ignored.
- Text picked from a page is typed into agents' tabs only. With a plain
  terminal, open an agent's tab and send again.
- **Agents' terminal tools on Linux and Windows.** The desktop app offers them there
  as it does on macOS, in repositories you have approved. What differs on Windows,
  and the other rules, are in [the agents guide](docs/AGENTS_GUIDE.md). Agents type
  into a shell only while it waits at its line; to answer a command's question they
  pass the answer on its standard input through `exec`. On Windows, with the usual
  `cmd.exe` or PowerShell, agents can't type commands into a shell: they start a
  shell with a command, then wait and read, and can send ctrl+c or ctrl+d. If you
  installed the Codex plugin yourself, remove it, install it again and trust its
  hooks in `/hooks`.
- **Terminal sessions in Waylode's sandbox and in containers can sign your commits
  with a key you confirm.** **Settings →
  Agents → Commit signing** reads your global git settings, and a system dialog
  asks you to confirm the signing program's full path, the key and the format
  (openpgp or ssh; x509 cannot be used). A repository's settings never choose the
  program or key. A program that changes, such as after `brew upgrade`, has to be
  confirmed again. With signing on, a session that cannot sign says so in its first
  line, and a commit that needs a signature fails there.
- **Manvi threads check for other agents' work before they edit a file.** A local
  Claude thread now runs the collision guard that agent terminals have. When
  another worktree holds the file, a thread that asks for approvals asks you. One
  that runs without them, Bypass included, refuses the edit and tells the agent
  who holds the file. SSH, Codex and ACP threads, races and campaigns are not
  covered.
- Stash only the staged changes: the Stash form has an "Only staged changes"
  option that saves what is staged and leaves other changes in place. It is
  refused for a file that has both staged and unstaged changes, and while a
  merge, rebase, cherry-pick or revert is unfinished.
  Every stash, a discard included, is also refused where `refs/stash` only points
  at another ref, and where a file's Git filter would drop part of it.
- **Discard several files at once, with a way back.** "Discard all" and "Delete new
  files" put the files into a stash entry first, so that you can apply it to bring them
  back. Where a file and a folder have changed places, discarding one file, stashing, and
  a pull or merge that your settings would stash for first refuse and name the place, and
  "Discard all" leaves those files where they are and lists them. A stash of the whole
  working tree and a checkpoint restore refuse, naming the file, while a file marked
  assume-unchanged has changes. A checkpoint restore first saves the untracked files it
  would overwrite, so that undoing it brings them back, and refuses, naming the file,
  where it would overwrite an ignored file with other content or a file over the size
  limit.
- **Discard selected hunks or lines, with Undo.** The Diff view offers it for
  unstaged changes of a changed file, beside staging. It refuses when the file is no
  longer the one the diff shows, and Undo refuses once the file has changed again;
  it then names the Git object that still holds the lines. Undo is offered for 30
  seconds and not after a restart.
- **Campaigns run agents.** Under Tasks > Campaigns & Races, a campaign is a
  list of up to 8 steps that run one after the other, each with Claude Code or
  Codex in its own worktree, ending with a verifier. Only you can start one, after
  a box that says how many agents start and with which programs. A step may run
  15 minutes and is not run again. Waylode commits what an author step leaves
  uncommitted. The campaign counts as verified only when the verifier's reply
  passes that exact commit. Land then runs the repository's CI steps on it and
  fast-forwards your branch to it; if the branch has moved on, nothing lands.
  Failed and cancelled campaigns keep their worktrees and branches. Campaigns
  cannot be started over MCP or the command line. A campaign lands only on the
  branch it was created on, and only while that branch is still where the
  campaign started. A campaign that changes what the check before landing runs
  (`.waylode/ci.toml`, the `check`, `test` or `build` script of a
  `package.json`, a removed manifest, or an added top-level `Cargo.toml` or
  `go.mod`) is not landed by Waylode; read it and merge it yourself. Build scripts, recipes and tests of the change run during
  the check, as with every landing. The same holds in a Best-of-N race: such a
  candidate keeps its result but is marked not verified and cannot be promoted.
- **With Git hooks, you may need to commit an agent's work yourself.** With a
  commit, checkout or ref hook, a campaign waits for you to commit the step's
  changes and then continues, and Promote asks the same. With some hooks, Claude Code is
  not given the permission to edit without asking.
- Best-of-N and campaigns don't start in a repository whose git filters or merge
  drivers run other programs than Git LFS or git-crypt. Nor do they where the
  signing program could come from the worktree. Git LFS extensions and custom
  transfer agents count too. On Windows git-crypt always writes its full path,
  so agents don't start there in a repository that uses it.
- **Claude Code edits its own worktree in a campaign or a race.** Once you have
  started one, Claude Code may edit files in its own worktree without asking:
  in a campaign's author steps, not the verifier step, and for a Best-of-N
  candidate, except where your hooks withhold it (above). Commands stay as restricted as before, your own deny rules still
  apply, and Claude Code's protected paths such as `.git` and `.claude` stay
  protected.
- **A compiler cache for agent terminals, on by default.** Rust builds in agent
  terminals reuse compiled dependencies across worktrees through the bundled
  `waylode-rustc`. **Settings → Agents → Compiler cache for agent terminals**
  turns it off. A compiler wrapper from your environment or from cargo's configuration for the folder you build in wins, such as sccache.
  Nothing in the cache is deleted unless you clear it there.
- **Terminals run on Waylode's own engine, written in Rust.** It reads the
  output, keeps the history and draws on its own thread. It is the default for new terminals. **Settings →
  Appearance → Rust terminal engine** turns it off, and terminals opened after
  that use xterm.js again. Waylode also uses xterm.js by itself where the system
  cannot run the new engine, where GPU rendering is off or the screen-reader tree
  is on, and when the engine fails. See [Terminal](docs/TERMINAL.md).
- **Branches stacked on a landed one are looked after.** After a landing from the
  Worktrees panel, Waylode finds the branches that were stacked on it and remembers
  where each was cut, so a restack does not repeat the landed commits. By default it
  only suggests: each branch has a Restack button. "Automatic" is a setting of your
  own that a repository can lower but not raise, and turning it on asks in a system
  dialog, because it rewrites branches. It leaves alone, and says why, branches that
  are in use, are in the middle of a rebase or bisect, have uncommitted changes, a
  merge commit or signed commits, are checked out in the main checkout, are already
  pushed, or are protected, locked or under `archive/`. It also leaves a branch alone
  when a restack would drop a commit that was never landed, and names that commit. When
  several branches are on one commit, such as a backup beside its branch, the recorded
  stack decides which one moves; without a record all of them are only suggested. So is
  a branch without commits of its own, which can be a backup of the landed one. A
  conflict stops that branch and the ones on top of it, not the others. Every
  automatic restack can be undone, and one that a crash cut short is reported, not
  continued. It needs Git 2.53 or newer. Landings through MCP or the command line do
  not do any of this yet.
- **The merge train is shown live** in the Worktrees panel. The events go to every
  open window.
- **Worktrees can be moved and repaired** in the Worktrees panel. The claims and
  handoffs of agents, the task, the terminal tabs and the code index of a worktree
  follow it, and what could not follow is named. A worktree somebody works in stays
  where it is, and so does one that was made for a task attempt or belongs to an
  unfinished campaign. Repair only a worktree you moved yourself: the folder then
  counts as part of the repository, approval included.
- **Clear all stashes at once.** Waylode asks first and saves them, so you can bring
  them back. A backup stays until you remove it, and with it any password that was in
  a stash; the app shows the line that removes it. `git push --mirror` sends the
  backups to the remote as well.

- **Task search: ways out of an empty result, counts in completions, and search for agents.**
  When the filters leave nothing on the board, it offers each filter taken out on its own
  with how many tasks that would show ("Remove `priority:high` · 4 tasks"). Value
  completions say how many loaded tasks hold each value. The agents' `waylode_list_tasks`
  tool takes `query` (every word, as a prefix, in a title or description) and `label` (one
  exact label).

- **Homebrew cask.** Publishing a stable or beta release runs `publish-homebrew.yml`,
  which checks that the DMG and the app are notarized and then opens a pull request
  for `Casks/waylode.rb`. This repository is the tap. It replaces the package-manifest step of
  `channel-manifests.yml`, which called a script that was never in this repository.
- **Read and join a pull request's conversation.** A pull request's detail has a **Conversation** tab with its
  comments, reviews and inline review comments, a page at a time, and a box to post a comment. The description is
  drawn as Markdown, and its checklist items can be ticked: Waylode reads the description again first and refuses if
  it changed on GitHub. Comments GitHub hides stay folded with the reason, and a comment says how its author relates
  to the repository and whether it was edited.
- **Review every file of a large pull request.** When a pull request's diff is over 512 KiB, or GitHub refuses to
  send it whole, the **Files** tab lists its files 100 at a time and loads the lines GitHub left out of that list
  per file, on demand. The files past the cut used to be missing.

- **An interactive rebase can stop.** The rebase dialog has an **edit** step: the rebase
  stops at that commit so you can amend it, and Overview offers to continue, skip or
  abort. A conflict stops it too, where it used to undo the whole rebase. Git runs the
  plan itself, so a stopped rebase survives a restart and a terminal can finish it.
  New messages for later commits are kept, and stacked branches move only at the end.
  Moving stacked branches this way needs Git 2.38 or newer.
- **Answer a pull request's review threads in the app.** The **Files** tab shows each review thread under the line it
  is on, or above the files when that line is not shown, and you can reply to, resolve and unresolve it. One shown above the files
  carries the end of the diff it was written on. Replying and resolving
  ask first, because they are published on GitHub.
- **The pull request tools for agents take `repository`** (`waylode_pr_create`,
  `waylode_pr_review`, `waylode_pr_merge` and `waylode_pr_execute_plan`). It is
  required only where gh's default repository is not the one `origin` points at.
  An approval through `waylode_pr_review` also needs `head_oid`, the commit that
  was reviewed.
- **Runtime isolation** (Settings → Agents → Runtime isolation level): Native
  (trust and hook gates, not an OS sandbox), Contained (each provider's own
  sandbox, with Grok and raw shells in `sandbox-exec` or `bwrap`), and
  Container (an ephemeral OCI container or Apple microVM against a one-commit
  shallow clone, with open, allowlist or offline egress). Managed Manvi runs
  refuse to start under Contained or Container. Manvi is not covered by the
  terminal posture. Limits are in [Security](docs/SECURITY.md).
- **Keep Awake** on macOS (Settings → Keep Awake): a timed session, optional
  auto-start while agents run, and lid-closed power changes behind a
  person-installed sudoers rule for four `pmset` commands. Battery and thermal
  floors end the session. `waylode_awake_status` and `waylode_awake_session`
  stay off until `"mcp": {"awake": true}` in `tools.json`.
- **What stays on is a setting.** Settings → Views hides a view from the header
  and leaves it in the command palette. Settings → Features turns views,
  sections, surfaces and background work off and closes every door. Settings →
  Mods installs declarative mods that stay off until enabled, and Help →
  Enable Safe Mode (Disable Mods) turns them all off. Settings → Profiles & Sync switches Full
  Agentic, Pure Git and Minimal, and exports a `waylode-profile/1` file. The
  shortcuts window records a replacement chord.
- **Idle memory efficiency** (Settings → Agents, Balanced by default) frees
  off-screen GPU contexts and caches, then hibernates an idle window after 10
  minutes. Shells and agent sessions stay in `waylode-ptyd`.
- **Two hygiene reclaim scopes ship on:** build caches in idle linked
  worktrees, and agent scratch builds. Neither deletes anything until a person
  previews the set with Inspect saved roots. A policy saved before the default
  changed shows the scopes on and still waits for a new preview.
- **Leased builds compile without incremental by default.**
  `host_load_leases.incremental_off` (default true) sets `CARGO_INCREMENTAL=0`
  for a build that holds a slot. Turning the setting off keeps incremental
  compilation. Nothing is deleted.
- **Plain-text logs kept for 7 days**, one live file per binary, rotated near
  2 MB or at the UTC day, credentials redacted before the line is written.
  Diagnostics → Log files opens the folder. [Logs](docs/LOGS.md).
- **`waylode_stack_info` answers for an inert repository.** It is a Git read.
  The stacks file is not followed through a symlink.

- **A prompt box under agent terminals, for dictation and proofreading.** Turn
  on **Settings → Appearance → Prompt box under agent terminals**, or **Prompt
  box** in an agent tab's options. A terminal's input line is not a text field,
  so dictation and writing tools that edit the focused field (macOS dictation,
  Writing Tools, DevType's voice and proofread actions) cannot work inside it.
  This box is an ordinary text field for them to edit. While the agent is
  asking a permission question, Send waits and says why, because typed text
  would answer that question. Return types the prompt into the session through the
  same path as your own typing (a block of lines as one bracketed paste), then
  presses Return after the same 40 ms settle that `waylode_terminal_send` uses.
  Shift+Return adds a line, and Escape goes back to the terminal. The box has a
  fixed height, so typing never resizes the agent's screen. Off by default.

- **Manvi over SSH lists Other changes and resumes with its history.** A
  thread running on an SSH host now takes the same turn fingerprint a local
  one does, read over ssh, so files a command, formatter or generator changed
  on the host show as Other changes with their patches. Resuming a remote
  thread reads the conversation's transcript from the host (the same locator
  rule and 16 MiB bound as a local resume) instead of starting empty, and a
  conversation saved for another directory there is refused, as it is locally.
  The fingerprint, transcript and patch reads share one ssh spawn path with
  the probe's options and confined environment. A patch is read only for a
  file under the thread's repository (or its directory outside Git), now also
  by the absolute path the agent's edit tools use; a path that leaves it,
  directly or through a symbolic link to a directory, is refused
  ([Manvi](docs/MANVI_CHAT.md)).

- **Allowed automatically: repositories whose Git setup runs nothing.** A
  repository whose own Git files name no program to run (no hooks but samples,
  no `include`, no program-naming key, no submodule or embedded repository)
  opens with no prompt on Unix hosts (not Windows), and Git and the repository read
  tools work in it, including over MCP and the file watch. Everything that
  runs the repository's own code still asks: staging, committing, stashing,
  scripts, installs, agents, terminals, the task board and the agent-to-agent
  reads. The sidebar says so and offers **Trust**; a refused terminal, stage,
  stash or commit offers the prompt and retries. Security impact: this widens
  who can run Git without asking, but only against a configuration that names
  no program, and a process running as the same user could already write the
  trust store ([Security](docs/SECURITY.md)).
- **Trusted folders.** **Settings → Agents → Trusted folders**, the `Trust
  <parent folder>` choice in the trust prompt, or `waylode-mcp trust --folder
  <dir>` trusts every repository inside a folder, including ones added later.
  The home folder and what contains it, temporary and shared folders,
  Downloads, the Trash and the folders that hold drives cannot be trusted; a
  folder another account owns or can write is refused; at most 32 can be
  trusted. Security impact: a repository cloned into the folder later is
  trusted, including its hooks and scripts, which the confirmation says.
- **Revoking a repository means "always ask".** The repository asks every time
  until you trust it again, even where it is inert or sits in a trusted
  folder, so Git and the read tools stop working in it too. The prompt says why
  a repository asks.
- **`waylode-mcp trust` for hosts with no desktop.** In the headless build
  (from source; no Linux build is published) the person who owns the host
  grants trust in a terminal with `waylode-mcp trust <path>`, `--folder <dir>`,
  `--list` (which shows when and by which surface each grant was made) and
  `--revoke`, each change written to the durable log; its grant forms
  (`<path>` and `--folder`, `--yes` for a setup script included) refuse inside
  an agent session, while `--list` and `--revoke` are not gated. On a host where the agent runs as the same
  user that check is a speed bump, not a gate. The MCP server still never grants trust,
  the refusal names the command and the parent folder when it may be trusted,
  and a kickoff with no desktop reports `no_desktop_on_host` instead of a
  queued spawn that can never happen. [Cloud, SSH and Remote Control
  sessions](docs/CLOUD_SESSIONS.md) says how to set a host up by hand.

- **Several Claude accounts for remote runners.** Save each `claude setup-token`
  token under a name in the Runners panel (one Keychain item each); pick the
  account each approved host uses beside its "Use my Mac's Claude sign-in"
  switch, and optionally another saved account when a session starts. Turning
  the switch on or moving a host to another account asks in a native dialog,
  and so does every start that picks an account the host was not confirmed
  for; picking an account for a start never turns the switch on.
- **Manvi**, a chat-first view for coding agents ([docs/MANVI_CHAT.md](docs/MANVI_CHAT.md)).
  Claude Code runs in its structured stream-json mode, here or on an SSH host,
  and its work reads as a timeline: tool runs collapsed by what they did,
  permission requests answered in place against the change they propose, a
  queue for messages written while a turn runs, Stop, and Resume of the
  conversation after a quit. SSH uses the system `ssh` with `BatchMode` and
  strict host keys, and checks a host before starting with a typed answer.
- **Live changes per turn.** Manvi's Changes column shows, per file, the edit an
  agent is asking to make, the exact hunks of each edit it made, and paths that
  changed during the turn outside its edit tools ("Other", from a read-only
  worktree fingerprint at each turn boundary), for one turn or the whole thread.
- **Manvi is part of the app and the terminal dock.** The Manvi tab carries a
  count of threads waiting for you; a thread that starts waiting or fails
  raises a toast with Open; the command palette starts, asks about the open
  file, and opens threads; new threads take Claude's defaults from Settings →
  Agents and can start in a new worktree. In the dock: New Manvi thread in the
  + menu, live threads in the terminal pill's menu, open file panes reload
  (and Follow agent works) as a Manvi agent edits, Open a terminal here, and
  **Continue in terminal / Bring back to Manvi**, which moves a conversation
  between Manvi and a Claude Code tab without ever running it twice. Running
  Manvi threads are named in the quit question.
- **Continue in Manvi, with the conversation's history.** A Claude Code tab's
  menu moves its conversation into a Manvi thread, checked before the tab ends
  and started only after it has exited. Every resume (after a quit, Bring back
  to Manvi, Continue in Manvi) now shows the earlier turns, read from Claude
  Code's own transcript and rendered like live ones, edits and their hunks
  included, instead of an empty timeline.
- **The Agents window lists Manvi threads**, under the plane's rows and in its
  columns, counted in the headline, and following its filter and repository
  scope, with Open and End.
- **Manvi audit pass.** Permission requests: no single-key Allow, a subagent's
  request is always shown, withheld inputs are labelled, and a request closes
  when its tool finishes or is cancelled; the "waiting for you" bar appears only
  when the card is off screen. Per-thread drafts; queued messages survive a
  refused send and return to the composer when the agent ends; threads can be
  renamed, and removing one asks first. Turn footers and the Changes column no
  longer count proposed edits or show zero counts, and turn totals are computed
  in one pass. The host refuses SSH diffs of absolute paths, never shows a
  tracked unchanged file as new, keeps oversized permission requests
  answerable, and reserves a worktree and conversation while a thread starts.
- **Manvi: the rest of the audit.** Windows paths match their worktree (edit
  chips, the Changes column, file reloads); a thread is not marked seen under
  an expanded terminal dock; drafts and queued messages survive a quit, and the
  quit question names queued messages; a subagent's streamed output is kept
  apart from the main agent's and its prose stays with its Task; one quiet
  screen-reader announcement per state change; tool groups keep their key (and
  their expanded state) when an answered request joins them.
- **Live pulse knows which agent is editing.** Explorer's Live pulse shows the
  Manvi threads working in the repository, badges and lists first the files they
  touched, and warns before discarding a file an agent is editing right now.
- **Skills for landing work: `gitpulse:commit-and-merge`, `gitpulse:merge-prs`
  and `gitpulse:wrap-up`.**
  - `commit-and-merge` commits finished worktrees and merges the verified
    branches into the default branch. It keeps every locked-in branch: locked
    worktrees, branches a live agent holds, protected and `archive/**` names,
    and the repository's own list in `git config gitpulse.lockedBranch`.
    A locked-in branch may merge once it verifies, and is never deleted,
    rewritten or committed into.
  - `merge-prs` merges open pull requests with `gh`. Each merge is pinned to
    the head commit that was checked, and none happens without the owner's yes
    on the list.
  - `wrap-up` lets running agents finish, fixes the critical bugs found,
    reviews every branch with the strongest model, then merges, prunes stale
    and regressed branches behind backup refs, and updates the task board.

  A repository can store its gate, integration worktree and disk floor in
  `gitpulse.*` git config, so no skill carries any one repository's names or
  paths.

- **The managed Antigravity plugin installs `gitpulse-merge-train`**, with its
  `failset` helper, beside `gitpulse-commit-and-merge`, `gitpulse-merge-prs` and
  `gitpulse-wrap-up`, so the landing skills' references to it resolve there too.

### Changed

- **`check:schema-parity` compares Manvi's DevMap schema mirror at Manvi's own pin.**
  It asked Manvi for a contract package Manvi does not hold, so the row was always
  red. It now compares Manvi's `contracts/devmap.mcp.schema.json` with the file at
  the DevCouncil commit Manvi pins, byte for byte. The full check is red for this
  row when no Manvi checkout is found; name one with `WAYLODE_MANVI_ROOT`, or use
  `--source-only` to check without the companion programs.
- **Waylode asks before it checks finished tasks with Claude.** If you never chose a
  model for Manvi, a finished task now waits in Review until you answer. **Settings →
  Agents → Verify finished tasks automatically** turns the checks on or off. If you
  chose a model, nothing changes. While they are off, a wave does not start.
- **The Manvi system steward asks before it uses Claude.** A Claude account or key on
  this machine used to be enough for it to send memory, processor and disk figures to
  Claude while the machine was under load. Now it sends nothing until you press
  **Allow Claude** in **Settings → Agents → Manvi system steward**, and your agents get
  its built-in message instead. If you chose Claude for Manvi yourself, nothing changes.
- **Searching files in the palette no longer stalls typing in large repositories.**
  Files are ranked in native code on another thread instead of in the window, and the
  list is prepared before you open the palette. Text typed with no prefix now
  searches everything; type `>` first for commands only.
- The runners panel says that its AWS option needs a separate `gitpulse-cloud`
  helper, which does not come with Waylode, before you fill in the forms.
- A long command is refused if Manvi hasn't answered about it in time, with a
  request to split it.
- **A build started outside the app is noticed sooner.** While the host-load
  sampler rests, it now watches the build-lease folder instead of only looking
  every 2 seconds. It still looks by itself every 10 seconds while watching, and
  every 2 seconds where the folder cannot be watched.
- **A letter you type appears sooner in terminals on Waylode's own engine.** The
  answer to a key is drawn when it arrives instead of with the window's next frame.
- A wave that was left running now waits for you to resume it. **Suggest next** shows
  it. **Resume** verifies every finished task again at its current commit before it is
  merged; **Stop** ends the wave and keeps the branches and worktrees.
- **`waylode-worktree` with Manvi installed.** `create` and `switch --create` make a
  worktree next to the repository. `merge` lands the branch, leaves the worktree in place
  and says why. `create --target`, a `--base` that is an expression such as `main~1`,
  `prune`, `land-batch` and `checkpoint-restore` are refused with exit code 1 and a
  message that says what to do instead. An `--exec` command is judged before the
  worktree is created.
- `waylode-worktree radar --peer-ref` compares your worktrees with other refs, such as
  fetched pull request heads, without checking them out. It needs a repository you
  have approved, and it writes nothing to it.
- **Restacking needs Git 2.53 or newer.** On an older Git, Restack used to fall back to
  `git rebase`, which could write the new base's version over an ignored file. It is now
  refused, and the panel says so before you click: which Git Waylode found, where, and
  what to do. This affects, for example, the Git that Ubuntu 22.04, 24.04 and 25.10 and
  Debian 12 and 13 come with.
- **Restacking a pushed branch is refused.** The Stack view used to rewrite it without
  a warning, which leaves the pull request on the old commits. The message has the
  commands to do it by hand; the forced push that follows is yours to make.
- **Restack asks first, with the whole plan:** every branch that moves, the ones that
  stay, commits that are not copied, and signatures and notes that are lost. Only what
  was shown is moved; if any of it has changed since, nothing more moves.
- **Restacking a branch that contains a merge commit is refused.** It used to be
  flattened without a word, and anything resolved or added in the merge could be
  lost. The message names the merge and what to run instead.
- **Restacking a stack moves its own branches only.** The lower branches still move
  along, but a locked or `archive/` branch, or a backup that marks the same commit, now
  stays where it is; it used to be rewritten too, or to stop the restack. So does what
  sits on a locked branch. The answer names both kinds. A lower
  branch that is in use or has uncommitted changes stops the restack instead of being
  left behind, and Manvi is shown each command that really runs.
- **Restack onto…** in the Stack view moves a branch, with everything above it, onto any
  other one, also when no parent is recorded. It shows the same plan and asks first.
- **A restack by hand can be undone**, like one after a landing, also when Waylode was
  stopped in the middle. "Undo restack" is in the Worktrees panel, which names the
  snapshot with the old commits.
- **Landing several branches keeps a worktree that somebody works in by then.** It was
  only looked at before the landing in the app, and only for agents through MCP.
- **The DevMap store moves one way to schema 48.** Waylode now reads and expects
  the DevMap at DevCouncil `0f40db7d`. A repository's index is rebuilt once. The
  reader floor stays 30, so a build that reads schema 30 or later still reads the new
  index (beta.1 does not), but an earlier `devmap` refuses to write it: update a
  separately installed `devmap` with the app. Manvi moves to the version that expects the same DevMap.
- The code map draws large graphs in far fewer strokes. When more than 12,000
  unselected links are in view (6,000 when zoomed far out), it draws an even
  sample of them. Links of a selected symbol are always all drawn.
- **A detached window only suggests restacks**, also with automatic restacks on: it
  shows neither the result nor the undo.
- **Restacking is refused when nobody can tell whether the branch was pushed**, for
  example when one of its remotes follows a single branch only. The message says how to
  change that.
- **`waylode_stack_restack` proposes a restack and changes nothing.** An agent gets the
  branches that would move, the ones that would stay and why, and what would be lost;
  the person runs it by pasting the proposal into "Restack onto…" in the Stack view.
  When it is refused, an agent gets the reason and no command.
  Name and input are the same. It is now marked read-only, so
  `waylode-mcp call` no longer asks for `--write`; the repository must still be approved.
- **Waylode says when it cannot check a helper download.** A ready-made `devmap` or
  `manvi` is downloaded only when its release is pinned in the app or its signature
  was checked. A version built without the public keys for that offers no signed
  downloads. Setup, Settings and `waylode doctor` now say so, and tell it apart from a
  signature that was checked and from one that did not pass. Building from a local
  checkout works as before.
- **Worktrees use relative links on Git 2.48 or newer.** They keep working when the
  folder that holds the repository is moved. Git records this in the repository as
  `extensions.relativeWorktrees`; it stays after the worktree is removed, and Git
  older than 2.48 then refuses to open the repository. The undo steps are in
  `docs/ZERO_COPY_AGENTIC_WORKTREES.md`.

- **The release workflow compiles the two macOS architectures side by side.** The
  macOS build was one job that compiled arm64 and then x86_64: 189m05s in the
  6 December attempt at this release (run 47635513607), its longest job. It is
  now three jobs. One builds the frontend once, two compile one architecture each against
  that frontend, and one stitches the binaries and bundles the app without
  compiling. In two trial runs of those jobs the compiles took 117 and 98 minutes,
  then 89 and 95, so the macOS build takes about as long as its slower
  architecture, plus the wait for a macOS runner at each of the three steps. The
  app from the second trial (run 47702893706) has the same file list, binary sizes
  and `Info.plist` as the app from that attempt, and both halves embed the same
  frontend. No tag was released this way before this one.

- **The release workflow runs its tests beside the platform builds, not in front
  of them.** Pre-flight used to run every gate and the full test suites before any
  build started: 86 minutes on 6 December (run 47635513607), followed by a
  189-minute macOS build. Pre-flight is now only the tag identity, version and
  changelog checks (9 seconds in that run). A new `tests` job runs the gates and
  suites while the build jobs run. The build jobs hold no token and only
  leave workflow artifacts. `prepare`, the first job that can write to the
  release, waits for `tests`, and so does every later job, so a failing test
  still stops the release before anything is uploaded. When the tests fail,
  "Re-run failed jobs" re-runs them and the release jobs skipped behind them, and
  those use the installers the first attempt built, which are now kept for 7 days
  (was 1). That was checked on a stand-in workflow with the same job graph (run
  47701378742). No tag was released this way before this one.

- **Mobile app on Expo SDK 58, waylode-core on TypeScript 6.0.3.** `apps/mobile`
  moves to Expo SDK 58 (with `expo-linking` as a direct dependency for
  `expo-router` 58, and foreground approval notifications presented as on
  Android), and `packages/waylode-core` moves to TypeScript 6.0.3. The mobile
  app version, which is its over-the-air update runtime (`runtimeVersion` policy
  `appVersion`), moves from 0.1.0 to 0.2.0 so an SDK 58 update is never offered to
  an SDK 55 build; a mobile test now fails when the Expo SDK major changes
  without a new, distinct runtime. A foreground approval alert now waits for its
  Deny and Deny & Stop actions to be registered, for up to 3 seconds, before it
  shows.
- **A merge plan holds a pull request back for the ones it needs.** It waits for
  the one it is stacked on in git and for those its code depends on, which
  DevMap guesses. Only a person in the app can choose to ignore the guesses, and
  the plan then names what it ignores. An approval holds for exactly one plan,
  named by its whole hash.

- **Panels stop redoing work on every keystroke and status poll.** The repository
  store publishes on every commit-message keystroke and every ~6 s status poll,
  and the interface store on every preference write. Effects that read one field
  of either re-ran on each of those: GitHub reloaded its pull-request triage and
  merge order and restarted its refresh timers, an open pull request reloaded and
  reset its Files tab, the commit graph repainted and re-requested its rows, the
  task board re-registered and re-fetched its catalog, and the terminal dock and
  sessions re-ran their hosting effects. Each now reacts only to the fields it
  uses. An open pull request still picks up new CI results: it reloads in place
  when its row in the list changes.

- **Icons load one module each.** Every file that used an icon imported the whole
  `@lucide/svelte` package, so tests, the dev server and the build processed all
  ~1,700 icon components. The shipped bundle is the same size; a build now
  processes 1,809 modules instead of 5,970 (15.2 s to 13.0 s here), and component
  tests run about twice as fast.

- **The Code and History views load in idle time after the first paint**, so the
  first switch to either does not wait for its code.

- **Fewer git processes for reviews, rebases and conflicts.** Review landing checks
  attempt tips in process and then in one `rev-list`; the rebase preflight accepts
  listed commit ids without a `rev-parse` per step; and the conflict editor reads a
  file's sides in two `cat-file` batches instead of up to six processes. The ledger
  prepares its per-row statements once per connection.

- **Desktop commands that wait on disk, a process or a dialog run on the blocking
  pool.** The folder picker, open/reveal in the file manager, the repository-root
  lookup, daemon status, the diagnostic log tail, the trusted-repository list and the
  macOS permission checks ran on the async workers every other command shares;
  an open folder dialog held one for as long as it was open.

- **Development builds optimize dependencies (`opt-level = 1`).** Tests that lean on
  SQLite, tree-sitter or gix run about 3× faster (the ledger tests 190 s to 61 s);
  an edit still rebuilds the app crate unoptimized, in the same time. A cold
  dependency build takes about 6 minutes longer, once per lockfile or toolchain
  change.
- **An approval names the commit you reviewed.** If the pull request has new
  commits since, Waylode asks you to look again.
- **Pull request actions go to the repository on screen.** Where several remotes
  are set up, the page names the repository it writes to.
- **Agents start other Manvi threads only once you turn that on**, in **Settings →
  Agents → Let agents start other agent threads**. It is off by default, has no
  money limit, and an organization policy can keep it off. You can still delegate
  from a thread yourself.
- **A delegated Manvi thread stays within its parent.** An agent starts threads of
  its own agent only, in a mode that allows nothing more, unless it runs in
  Bypass. In the form you can choose another agent, and it says whose settings
  apply.
- **Codex asks you.** In every mode but Auto, approvals come to you. In Auto your
  Codex configuration decides.
- **Plan only asks before a command in Claude Code**, unless your own settings
  allow it.
- **Manvi threads that run unattended need the command check.** Without
  `waylode-hook`, a local Claude Code thread starts only as Plan only, Ask first
  or Edit files and says so. Best-of-N candidates and campaign steps do not start.
- **At most two large previews are made at once.** One you have moved away from is
  dropped before it starts. Very large notebooks and 3D models are shown in part
  or not at all, and the preview says so.
- **`portable.sh` uses programs from outside the repository.** If a program is
  only inside it, the script stops and names it.
- **Settings an agent may give a Claude Code child.** With `waylode_terminal_spawn`,
  `settings` for `claude` may now choose models, set a few display switches and add
  `permissions.deny` and `permissions.ask` rules. `allow` rules and every other key are
  refused by name; a person can allow commands in their own Claude Code settings. With a
  lane worktree the file is read in the repository the agent named, before the worktree
  is made, so a refused file leaves no worktree or branch behind. `settings` no longer
  applies to `agy`; choose its model with `model` and its permission mode with `mode`.
- **Worktree hooks and agents.** When an agent creates, switches to, merges or removes a
  worktree and the isolation level is not Native, the repository's approved worktree hooks
  do not run, and the answer says why. Creating and merging still work. A worktree with
  an approved `pre_remove` hook is then kept with its branch, unless its removal is forced,
  and you can remove it in the **Worktrees** panel. This includes the `waylode-worktree`
  command line, the sweep of expired task worktrees and the storage cleaner. What the sweep
  kept is listed under **Work → Overview**. The cleaner keeps such a worktree also when you
  start the run yourself, and lists it as skipped without using up the run's target limit.
  What you do to a worktree itself in the app is unchanged.
- **The storage cleaner's saved history stays within its size limit.** The oldest finished
  runs are dropped first. A cleaner that started no more runs because its history was full
  starts them again.
- **Source builds use only a folder you set.** An installed Waylode builds DevCouncil and
  Manvi only from a folder you chose. To build from a checkout you already have, set
  `WAYLODE_DEVCOUNCIL_ROOT` or `WAYLODE_MANVI_ROOT` to it, or clone the source in the
  Source step of **Set up optional tools**. When a saved source folder has been moved or
  deleted, Waylode now names it. Waylode itself has to see the variable: on macOS, an app
  started from the Dock does not see one from a shell profile, so run
  `launchctl setenv WAYLODE_DEVCOUNCIL_ROOT <folder>` and restart Waylode; it lasts until
  you log out. Development builds still find neighbouring checkouts.
- **Windows hook and setup commands stay in the plain-word subset (breaking on Windows).** A hook
  (`post_create`, `pre_merge`, `post_merge`) or setup command that runs through
  `cmd /C` is judged by the command gate, which admits only plain words joined
  by `&`, `&&`, `|` and `||`, with the redirections `>`, `>>`, `<` and `N>&M`.
  It refuses, hard, `:` (so any absolute drive path), `\`, quotes, `%`
  expansions and the built-ins it does not model (`type`, `set`, `start`). A
  refused `post_merge` hook is reported in `hook_error` after the merge and
  teardown have landed, naming what the gate refused. Name files in the hook's
  working directory (the repository root for `post_merge`) rather than by an
  absolute path, and create a marker file with `echo x> file` (it writes `x`)
  instead of `type nul > C:\...`. The gate's model of `cmd` is to be extended
  in DevCouncil issue #71 (https://github.com/bharathvbcr/DevCouncil/issues/71).

- **The app's name is Waylode.** The window title, in-app text, README and
  docs use it. The binaries are `waylode`, `waylode-mcp`, `waylode-hook`,
  `waylode-ptyd` and `wayloded`, and the old `gitpulse*` names remain as
  compatibility links. MCP still accepts `gitpulse_*` tool names and
  `gitpulse://` addresses. `GITPULSE_*` variables and `gitpulse.*` git config
  keys still work. `node scripts/brand-rename.mjs` applies the rename, and its
  contract test fails if the old name comes back in the app's text.
- **GitPulse's branch cleanup keeps locked-in branches.** The dead-branch scan
  marks every branch under a `git config gitpulse.lockedBranch` value or under
  `archive/` as protected, a clean refuses to delete one, the Ops cleanup plan
  never proposes one, and `gitpulse_worktree_prune` skips its worktree even with
  `force`. Values match as `git for-each-ref` matches them, the same as the
  landing skills. A config GitPulse cannot read refuses the delete.

- **The plugin manifests no longer say GitPulse "never writes git".** Its
  worktree tools and landing skills do write; the description now says it never
  runs `git push`, and that the skills that change the default branch or the
  remote act only after you approve their plan.

- **`gitpulse:merge-train` no longer names particular repositories or paths.**
  It reads each repository's gate from its settings or its own instructions.
  Logs and reports now go under `<git-common-dir>/gitpulse/`, which no
  repository tracks. `failset` reports the two step-header runner formats as
  `ci-local-steps` and `local-ci-js`.

- **Plugin skills drop the repeated `gitpulse-` prefix.** Hosts already put the
  plugin's name in front of its skills, so they showed as
  `gitpulse:gitpulse-insights`. They are now `gitpulse:insights`,
  `gitpulse:collisions`, `gitpulse:tasks`, `gitpulse:terminal`, `gitpulse:load`
  and `gitpulse:merge-train` (`plugins/gitpulse/skills/<name>`). Antigravity runs
  a plugin's skill as a bare `/<name>` with no plugin namespace, so the managed
  Antigravity plugin keeps the prefixed names (`/gitpulse-insights`) and its
  copies name each other that way; a GitPulse terminal launch tells each agent
  the spelling its host uses.

### Fixed

- **A check of a merge candidate no longer fails because another worktree is being added.**
  Git can stop at the other one's unfinished record. Waylode then tries again, a few times.
- **Notifications no longer keep a processor core busy.** Where Waylode could not find
  its state folder, the first notice left the notification worker running without a pause.
- **The merge box and a pull request with conflicts.** It no longer says that Waylode does
  not hold the merge back while a conflict still does.
- **Saving an ssh host whose first check fails.** The form no longer offers to save a host
  that is already saved.
- **A worktree's code map written by a newer DevMap is left as it is.** Seeding a
  worktree replaced any map this version could not open, including an intact one
  from a newer DevMap. A map is replaced now only when it is missing, holds no
  index, is in an older format, is damaged or was built for another folder (a
  copied or moved worktree); otherwise the seeding is skipped and says why. Copying a map
  never writes through a map folder that links outside the worktree.
- **Agent defaults that were not read are never saved.** Choosing Antigravity's default
  model right after start could replace your deny rules, permissions and other agent
  defaults with empty ones. Settings that were not read are no longer saved, and a
  save changes only what you changed among the settings this version can read.
- **Large files in a pull request.** The viewer no longer shows the missing lines of a
  large file as blank lines, and says when a file preview is cut.
- **Viewed, in a commit range.** Looking at a commit range no longer lets you mark a
  file as viewed for the whole pull request.
- **Unfinished review comments stay.** An unfinished review comment on several lines is
  no longer deleted when you select those lines again.
- **Enter in the pull request list.** Pressing Enter on a button or link of an open pull
  request runs it. It no longer closes the pull request instead.
- **Drafting a pull request.** A title and description drafted from commits or by AI are
  not filled in if you changed the branch or the text while they were being written.
- **Your merge policy in the app.** Where `.gitpulse/pr-gate-policy.json` makes a finding
  advisory, for example with `"block_on_branch_protection": false`, **Merge** no longer
  waits for **override preflight**. The preflight says that the findings are advisory.
- **CODEOWNERS in the preflight.** An approved pull request that waits only for a check is
  no longer reported as missing a code owner's approval.
- **Pull requests across repositories.** The list shows only the pull requests of the
  selected view. When that view can't be loaded, the previous one no longer stays under
  its name.
- **Drafts set to Manvi.** A new-thread draft set to Manvi no longer switches to another
  agent when you reopen it while the app is running.
- **Changing the Claude key.** It no longer marks a kept server on a local model for
  replacement.
- **SSH threads on a Mac.** Resuming a conversation on a Mac you reach over SSH could be
  refused because an agent that had already ended still counted as running.
- **Saved restack records are checked.** Undo and "Keep as it is" use a restack record
  only after checking its id, branch names and commit ids.
- **Campaigns and races compare full commits.** A campaign or race compares against a
  recorded base only when it is a full commit id.
- **Stack sync returns to your branch.** Syncing a stack puts you back on the branch you
  were on, or tells you that it could not.
- **When Manvi refuses.** If Manvi refuses a change to a pull request or a new issue,
  Waylode says that nothing was sent and offers the page on GitHub.
- **Apply suggestion refuses characters nobody can see.** A suggested change in a pull
  request that holds control, format or other unseen characters is shown with them
  written out, such as `\u{202e}`, and can't be applied. Tabs, line ends and the
  characters emoji are joined with are still accepted.
- **`sudo wl` on macOS no longer stops your own logs.** Run before Waylode had made
  its log folder, it made one that belonged to root, and the app could not write
  there. Run as root among another user's files, Waylode now keeps no log file and
  no crash record.
- **Deleted worktree folders no longer block a launch.** A worktree whose folder was
  deleted, and that is not locked, no longer counts as one the launch check and the
  collision radar could not read.
- **The upgrade note written on first launch no longer checks the macOS Keychain.**
  It used to record whether six Waylode items existed. It read no values, and
  nothing used the answer.
- **Old compiler caches can be removed.** Beta 1 and beta 2 kept compiled Rust
  dependencies inside each repository's Git folder, where nothing uses them any more.
  **Insights → Storage → Inspect shared caches** lists the ones it finds with their size,
  and removes one only after you review and confirm it.
- **A terminal with nothing on it says so.** A tab whose program is running but has
  shown no text for four seconds now says that, with **Restart** for a shell, and the
  app log records what the tab knew. A tab still waiting for the agent settings says so
  too. If Waylode can't tell what a tab is running when you close it, the question says
  why: still starting, no answer in time, or not connected.
- **A terminal that never opened says so.** A new tab could be left with an empty half
  of the dock: no title bar, no program and no word about it. After about four seconds
  Waylode now says the terminal didn't open, offers **Try again** for a plain shell,
  which opens it in the same place, and writes what it saw to the app log.
- **A Manvi agent you stopped could be shown as failed.** If it ended while the
  stop was still under way, its exit was not yet known to be yours.
- **`install.sh` no longer names a winget package that does not exist.** On Windows it
  points to `distribution/install.ps1` alone.
- **Repeated characters no longer freeze the terminal.** With the terminal's screen
  reader setting on, a wide character followed by a very large repeat (`CSI Ps b`)
  could stop the whole window, and one line of output was enough. The xterm terminal
  now prints at most a screen of repeats for each sequence, and cuts scroll, line and
  tab counts to the grid ([#2411](https://github.com/bharathvbcr/GitPulse/issues/2411)).
- **The privacy notice names more of the uses of the network that are on by default.** It listed
  two things and left out six: the pull requests, issues, workflow runs and releases
  the Work view reads from GitHub; the dependency audit that starts when Health is
  open; CI watch; the check of a task an agent reports done, which sends part of the
  diff to Manvi's model; the automatic wording suggestions for a saved task, once a
  model has been chosen; and the Manvi system steward, which sends memory, processor
  and disk figures to Claude while the machine is under load, once you allow it or
  have chosen Claude for Manvi. `PRIVACY.md` and `TELEMETRY.md` now say what each sends and
  where to turn it off. The Work view's reads have no setting for that, and the notice
  says so.
- **The terminal dock no longer looks clear after an overlap check that stopped short.**
  With more than 128 worktrees, or more than 2,048 changed files in one, the check
  leaves some out. With no overlap found, the dock and its Console now say
  "Collisions unverified" and the tooltip says what was left out. They say so too
  when the check itself failed. An overlap it did find shows as a minimum,
  such as "3+ cross-worktree collisions".
- **The last line of a terminal could be missing.** On Linux, and perhaps on a Mac, what a program
  printed right before it exited was sometimes left out of the terminal and its saved output.
- **A file claim could be lost after a crash, on Mac and Linux.** If a crash had cut off the last claim
  on file, the next one was lost too when another repository's claims were being
  compacted at that moment.
- **The phone and the desktop speak the same protocol.** The phone's own types had
  drifted from the desktop's, so an inbox snapshot failed, terminal output came
  through empty and answered approvals stayed listed. Both now read one shared set
  of event examples. Signed decisions are kept until the desktop settles them, lost
  or reordered frames are noticed, and a dead link is replaced. Pairing a phone is
  still not available.
- **Runner connections end cleanly and can be taken over.** A runner tab whose link
  drops says why and offers **Reconnect** in the same place. Opening a session that
  another tab shows moves it. A computer that lost its link no longer locks you out
  of a runner: starting, reconnecting or stopping a session there ends the old
  connection, and refreshing the list never does. Runners need the updated
  `waylode-ptyd` for this.
- **Stopping a runner session holds.** The desktop app now retries a stop that could
  not reach its host, and a session stopped while it is being sent never starts its
  agent. One slow runner no longer holds up the list for the others.
- **Reading a repository no longer waits up to 15 ms after git has finished** (macOS
  and Linux). When git closed its output a moment before it exited, Waylode could
  sleep out a full step before it noticed.
- **Personal ssh settings no longer change runner connections.** Shared connections
  and `RemoteCommand` from `~/.ssh/config` are turned off for them, and a pinned host
  key follows `HostKeyAlias`.
- **Manvi over ssh.** Resuming a conversation first ends an agent left running for it
  on the host. "Reconnected" shows only once the host has answered, a turn cut off by
  a drop is closed, and a changed host key is told apart from an unknown one.
- The merge order in **Work → Remote** no longer stays on "Analyzing…" when the
  page refreshes while it is being worked out.
- A refresh whose pull request listing failed keeps the list and the open pull
  request on screen, and says how old they are.
- A pull request with changes requested is no longer shown in green as reviewed,
  and the author's own replies no longer count as its first review.
- An open pull request says when newer commits arrived and can be refreshed.
  Inline comments can't be submitted against a commit other than the one shown.
- Submitting a code stack no longer takes a fork's pull request for your branch,
  and its preview says when pull requests couldn't be read.
- Opening Manvi again no longer brings back a message that was already used, and
  handing Manvi a message keeps an unsent draft.
- Text between two `---` lines is no longer dropped from commit messages and
  conversations.
- A review comment on a line holding a code fence can no longer run on into the
  agent's instructions.
- **Dragging a file onto the terminal dock works on macOS and Windows.** The
  window's own handler for files from Finder and Explorer also took every drag
  that began inside Waylode, so a file lifted from the tree, a terminal tab or a
  pane header could be put down nowhere. Linux was not affected.
- Clicking a file in the sidebar's Explorer while the dock is expanded shows it.
  It opened in Code, behind the dock. With **Auto** it now opens beside the
  terminal, and with **Code** the dock makes room for the page.
- A click on a file whose pointer moves a few pixels opens the file instead of
  starting a drag that goes nowhere (macOS and Windows).
- On a Retina display, a file from Finder lands on the pane under the pointer. It
  landed at half the distance from the window's corner.
- Dropping a file of the open repository on the window opens it. It did nothing.
- A path dropped on a terminal is written relative to the folder the shell is in,
  or in full when the shell does not report its folder, and quoted for the shell
  that reads it (`cmd.exe` and PowerShell differ). A file name with a backslash on macOS or Linux is no
  longer changed.
- A file from a worktree's tree opens from that worktree in the dock and in Code,
  not the same path in the repository in front.
- Files open in the dock follow a file moved or renamed in the tree, unless they
  have unsaved edits.
- Opening a file with a very long line, such as a minified bundle, no longer freezes
  the code viewer. A line over 2,000 characters is drawn without colour, and
  ⌘-click (Ctrl-click) on it looks up the name under the pointer.
- A server set up with the generated cloud-init file got neither your SSH key nor the
  setup script, because the file's nesting was lost.
- `scripts/cloud/bootstrap.sh` installed release `v0.1.0` by default, which does not
  exist. It now follows the version of the tree it is in.
- **Styles added at run time show in release builds.** Tauri added a nonce to the
  page's `style-src`, which made the webview ignore `'unsafe-inline'` and refuse
  a Mermaid diagram's stylesheet, a mod's CSS and inline styles in the HTML
  preview. The style policy now ships as written; scripts are still restricted.
- **A file linked from a Markdown note opens in the pane that shows the note.** In the terminal dock's file pane the click changed the Code page instead, and the pane stayed where it was. A link to a line (`#L12`) opens at that line, a link to a folder or a missing file says so, and the notes listed as linking here can be clicked.
- **Landing branches, predicting merges and the pre-push check work with Git
  2.39 to 2.48.** Those versions hold back the answers Waylode waited for, so each
  of these ran until its time limit and then failed. Waylode now starts one Git
  process for each merge there. Git 2.49 or newer still does them all in one.
- One unreadable line in the old terminal session list no longer keeps every new session from being saved, and Waylode tells you when it can't open the list.
- On Linux your own Git hooks no longer stop after you log out in a repository where Waylode's pre-push check is installed. For a check installed by an earlier build, Waylode brings them back when it starts; run `waylode-hook install-pre-push` once more to keep them through every logout. Where they can't be found any more, Waylode says so and how to set them again.
- Settings no longer offers to apply an update in place, except on the headless Linux suite; everywhere else it links to the release page.
- Landing several branches at once with their worktrees removed keeps a worktree that is not on the branch that landed.
- A branch that may not be deleted now also keeps its worktree when a race is cleaned up and when setting up a new worktree fails, instead of losing the worktree and keeping the branch.
- A folder opened while Waylode had no window yet is no longer forgotten: the window that comes up opens it.
- The code index and the task boards no longer drop their own locks while they are in use. Another program writing at that moment could damage the index or lose a saved task. Search no longer enters a folder called `.devmap`, not even a tracked one; the index already left it out.
- Waylode no longer opens database files (`.sqlite`, `.sqlite3`, `.db` and their `-wal`, `-shm` and `-journal` files) in a repository to count lines, show, compare or scan them. Closing such a file dropped the locks of a database Waylode was using itself, so a task saved at that moment could be lost. The changes list, turn checkpoints and the secret scan say which files were left out; a staged or pushed database is still scanned from Git's copy.
- **The checks before a launch and a landing say what they could not
  establish.** The launch check now says when git gave no answer about whether
  two branches merge, which is not the same as no conflict, and waits for your
  decision; it works against a time limit, so this happens more often on a busy
  computer. A merge queue plan that found no conflict, but left some worktree
  folders unmerged by git, names them instead of calling itself clean. A landing
  that git calls a conflict without naming a file is stopped as a conflict.
- A code map in another format no longer reads as a missing one. If an older
  version built it, Waylode offers **Rebuild**; if a newer one built it, Waylode
  asks you to update. The collision radar and the launch check say when they did
  not check symbols because a code map could not be read. `waylode-worktree
  radar --fail-on-incomplete` counts that as incomplete.
- **The pull request preflight says what its impact counts leave out.** The report
  agents get from `waylode_pr_preflight` gave its code map counts as if they were
  whole. Its reason now names changed files the map does not know or has no use
  recorded for, and says when the search stopped early or the map was built from
  files that differ from the pull request's. In a change of more than 16 files, a
  group of files the map does not know no longer discards the counts for the rest.
  Changed files with non-ASCII names are now found in the map.
- **An agent's call path limited to strong links is a whole path or none.**
  `devmap_trace` with `min_rung` could return a path with its weak links missing,
  as if it were complete. It now looks for a path made only of links that strong.
  When there is none, it says whether weaker links connect the two, or that it
  could not tell.
- Asking whether the history database can be written no longer opens it: closing that file dropped the locks of a connection that was in use.
- **`waylode_merge_conflicts` answers in repositories with many lanes.** With 128
  lanes of this repository it spent its 25 seconds on five merges, finished none,
  and reported all 1,024 pairs it looked at as `unknown`. Each pair cost a whole
  `git merge-tree`, which was stopped after five seconds. Trees are now compared in
  the app, and Git is asked once about each file two lanes changed differently,
  however many pairs share it. A pair that takes more than that, such as one where
  a file may have been renamed, is still merged whole by Git. What was worked out is kept in memory, so a call that runs out of
  time leaves less for the next. The default cap rises from 1,024 to 8,128 pairs,
  every pair of 128 checkouts. `items` lists only the pairs that conflict or are
  `unknown`; the ones that merge are counted in `clean`. `not_tried` counts the
  pairs the time ran out for, and fetched pull requests are listed newest first, without those the default
  branch already contains. Comparing trees needs Git 2.45; with an older one every
  pair is still merged whole.

- Clearing up after a landing no longer deletes a branch, or its worktree, that got a new commit since. A commit made while the branch is being deleted is kept and named.
- **A resolved conflict no longer lands past the repository's commit hooks.** The
  landing queue already refuses to write a merge commit where a commit hook is set
  up, because it would not run. A conflict resolved from a proposal skipped that
  check. It is refused in the same way now, and the proposal stays.

- **The work of lanes that lose a best-of-N race is kept.** Promoting a winner or
  cancelling a race removed the other lanes with their commits and uncommitted files.
  Waylode now saves both first, under
  `refs/waylode/retired/<race>/<candidate>/<n>-<kind>` in the same repository, and shows
  the `git branch` command that brings them back. A staged version that differs from the
  file on disk is saved beside it. Waylode waits up to 10 seconds for the lane's agent,
  the programs it finds below it when it stops the agent and its own check of what the
  agent changed, looks once more right
  before it removes anything, and saves what was added in between. A program that
  detached itself earlier is only noticed while its working directory is in the lane. A
  lane that cannot be saved stays, with the reason: a program that is still running, a
  file that looks like a secret, more than 2,048 changed files, more than 256 MiB of them, a
  repository or submodule inside the lane, a merge, rebase or bisect under way, or a Git
  hook or policy that refuses the ref. Commits made in the winner's lane after it landed
  are saved the same way. Cancelling asks first and names how many
  lanes have uncommitted files. Files that Git ignores and commits an agent threw
  away itself are not saved. The refs are never pushed or cleaned up by Waylode.

- **A best-of-N lane that could not be checked no longer looks clean.** When Git could not
  read a lane's status, the comparison table showed no uncommitted files. It now says that
  they could not be checked, and promoting such a lane stops before anything is merged.

- **A merge no longer deletes commits that only a submodule holds.** After a merge the
  worktree was removed by force, and with it the repositories of its submodules. A commit
  made in one of them and not pushed was lost, while the target branch pointed at it. Such
  a worktree and its branch now stay, and Waylode says what to do. A removal that is not
  forced also refuses when a repository inside the worktree was committed without being set
  up as a submodule, and discarding a task run or a worktree with changed files says that commits in submodules
  go with it.

- **Removing a worktree sees changes that `git status` hides.** Changed files marked
  assume-unchanged or skip-worktree, and submodule changes that a setting hides, now keep a
  worktree unless its removal is forced. A file that a program writes while it is stopped
  after a merge keeps the worktree too. Sparse checkouts are removed as before.

- **A removal that is cut short no longer costs a worktree's files.** Waylode moves a
  worktree aside before it deletes it. If the app ended in between, a later cleanup could
  delete those files although the worktree was still in Git's list, and pruning stale
  worktrees could delete what Git knew about it. It is now put back when the repository
  is next opened, or kept, with the reason in the log and at the next removal or prune.
  Nothing is pruned until it is back.

- **Removing a worktree asks Git first.** Whether a worktree has uncommitted files was
  answered from a faster check inside Waylode, which could miss an untracked file after
  an ignore rule in an included Git configuration file had changed, and the file was
  then deleted with the worktree. Git itself is asked now, right before the removal.

- A mod's CSS can no longer restyle the places where you allow or approve
  something: Manvi's and agents' requests, the terminal's permission
  acknowledgement, merge reviews and the merge plan approval.
- Cmd/Ctrl+Enter and Cmd/Ctrl+Backspace no longer answer a Manvi permission
  request while another surface or dialog covers it, and a tool input shown cut
  short says so and offers the rest.
- Over MCP, `waylode_worktree_create` runs an `execute_command` only when the
  isolation posture is Native, and refuses it under Contained or Container and
  when the policy cannot be read.
- Deleting a folder from the file tree leaves the files its own .gitignore
  ignores in place, and the prompt counts every untracked file that will be
  removed, including ones the list does not show.
- The file tree of another worktree (the terminal dock's, or a moved Explorer)
  creates, renames and deletes files in that worktree, and opens nothing from it
  in the repository in front.
- The nightly benchmark's `ledger_burst` check no longer fails at random. When the
  30 ms grouping wait was removed and the benchmark switched to appends that wait
  for their commit, the check was set to 75% fewer database commits, which left
  almost no margin: a commit groups only the appends already waiting, and on
  unchanged code the median cut ran from 74% to 81% and crossed the line on macOS.
  The check now asks for at least three appends per commit in the best of its
  rounds and two and a half at the median, so it still fails if grouping stops or
  weakens in most rounds.
- A right-click in a terminal names the file under the pointer also after new
  output, and an open tab menu no longer closes by itself.
- A menu closes, or does not open, when Tasks, Agents or Fleet comes up over the page
  it belongs to. A terminal's menu could stand over the other page and paste into the
  hidden terminal.
- A bash, zsh or fish prompt stands there once after a pane changes its width, also with
  a text of several lines typed or pasted, on both terminal engines. Shell integration
  must be on.
- **A handoff no longer blocks its own launch.** After a claim was transferred to the
  agent being kicked off, `waylode_kickoff_agent` refused the launch because of that
  same claim, held as `run:<agent>`. The target's own claim no longer counts; any
  other agent's claim still holds the launch.

- **`waylode_merge_queue_plan` obeys the insights switch.** It belonged to no MCP tool
  family, so nothing in `tools.json` could turn it off. Turning `insights` off now
  turns it off too.

- **Task search is one state, and it finds what descriptions say.** The Filters bar's
  priority, type, owner, label, severity, due and repository selects now read and write
  the search, like the status select already did: a typed `priority:high` and the select
  can no longer disagree, each choice shows as a removable chip, and quick filters move
  their select. Saved views from before keep their choices, brought in as filters. The
  board asks the store's full-text index for up to three of the search's words, one
  request each, so a task whose description holds two of the words is a full match, not
  a partial one. A new word no longer re-reads the whole board from its first page: the
  tasks already loaded stay, and only the new word is asked for. `-ci` no longer drops
  "Specific" (an exclusion matches whole words and their forms); `owner:pat` finds "Pat
  Lee"; label and severity filters ignore case and accents. The archive no longer sends
  stopwords to the store, which made "crash in the login" demand words starting "in" and
  "the", and it finds "dependency" for "dependencies".

- **The nightly benchmark workflow's four reasons for never passing since
  14 November are fixed.**
  - macOS jobs failed with `mapfile: command not found`: macOS runs bash 3.2.
    The bench list is now read with a loop bash 3.2 runs, and a contract test
    keeps bash-4-only constructs out of the workflow.
  - `terminal_pty` and `idle_wakeups` failed on every run: the benchmark
    harness scrubs `WAYLODE_PTYD` before `main`, so the exported daemon path
    never reached them. They now use the daemon Cargo builds for them.
  - Linux ran out of time: each benchmark was linked in its own `cargo bench`
    call (55 of 67 minutes), after a separate 28-minute build of the PTY
    helper that the benchmarks never used. All benchmarks are now built in
    one call before any run, and the limit allows for the cold build.
  - Building them in parallel then ran the runner out of memory (a 10 GB
    library compile beside two more), so the job lost its runner. Cargo now
    runs two jobs at a time.

  - `watcher` stopped at its first check: it still expected 8 planned
    watches on a `.git` folder after linked-worktree folders became watched
    too (3 more in its fixture). It now expects 11, and its later checks run.
  - `real_repo_commit_graph` measured this repository at whatever commit was
    checked out. In CI that was a one-commit shallow clone, so its GitPulse
    rows walked 1 commit instead of 5,000, and on a full clone every new
    commit would have changed its counts. It now fetches a pinned commit
    (the one its baselines were taken at) the way it already fetches its
    pinned 100k-commit repository, and stops if fewer than 5,000 commits come
    back.

  macOS, which only compares counters, builds without LTO: its fully
  optimised build of the PTY helper alone took 71-80 minutes there. Linux
  still measures the shipped release profile.

- **A release tag named `undefined` no longer counts as the release of every
  untagged commit** in the DORA lead-time report.

- **A file whose lines could not be counted no longer looks unchanged.** An
  untracked file past the per-refresh line-count budget, unreadable or too large is
  reported at 0 lines with a reason. The file tree hid such a row's counts, and the
  live dashboard and the sidebar totals ignored the reason. All of them now show the
  count amber with a `~` and say why on hover; a total that includes such a file is
  marked as a lower bound.

- **Typing a custom editor command in Settings is no longer overwritten** by the
  saved one while you type, and **an armed Firebase deploy is no longer disarmed**
  by unrelated activity in the window.

- **The land queue no longer leaves out tests of code that is new on the target.** The
  tests for a landing were picked from the code map of the checkout, which may not be
  the commit being landed on: a caller added on the target was missed without a word.
  The map is now used only while its content is that commit's. Otherwise the full suite
  runs, and its scope says which file differs. This is checked again for every new base
  in a queue.

- **A lane that skips checks can no longer land content that just failed one.** In a
  split batch, a lane that opted out of verification could publish the very tree
  another lane's check had rejected. It now fails, and the message says so.

- **A split batch lands its halves in order.** A failed batch is split and both
  halves are checked at once. Whichever half passed first was published first, so a
  later lane could land ahead of an earlier one that it is incompatible with, and the
  earlier one was rejected. The later half is now published only when every lane of
  the earlier half has its result, and is checked again if the branch moved. With one
  bad lane this can take up to 3 checks per halving instead of 2. The order is that
  of the batch, which the code map may already have rearranged, and a lane that
  conflicts with another one in its batch is still retried after both halves.

- **A crash while landing a batch no longer leaves submitters waiting forever.** A
  check that panics counts as a failed check. If the landing worker panics, lanes
  whose result was already known get that result, the others get an error, and the
  branch keeps accepting landings.

- **The release workflow can attach its checksums and SBOMs.** The step that adds
  `SHA256SUMS.txt` and the two SBOMs to the draft sent each file to GitHub's upload
  host with `gh api --input -`. `gh` sends a piped body without a `Content-Length`,
  and the upload host answers `400 Bad Content-Length`, so the 6 December
  attempt at this release built and uploaded all ten installers and then failed at this step on every
  attempt (run 47635513607). The three files were attached outside the workflow.
  The step now sends each body from a temporary file, as the installer upload
  already did. A GitHub call that fails after its status line is printed now
  reports that status: the 400 was reported as "incomplete response" and retried
  three times. A 408 request timeout is still retried, like a 5xx.

- **The release workflow's macOS leg has its own limit, sized for a cold universal
  build.** The build matrix shared one 90-minute limit, and the macOS leg of
  the first attempt at this release was cancelled at it. A cold universal build at
  the release profile's single codegen unit later measured 139 minutes (two passes of 73 and 63 minutes
  on a 7 GiB runner). Each matrix leg
  now sets `limit`: macOS 240, the others 90. Pre-flight, which took 100 of its
  120 minutes in that release run, now has 180. The macOS installers of that attempt
  were built outside the workflow because of the old limit.

- **Landing, worktrees, stash, undo and checkpoint restore work with Manvi installed.**
  Manvi's command policy refused git commands that Waylode runs itself. Waylode now
  marks the commands it built, and Manvi accepts a closed list of them. The MCP tools
  for worktrees, landings, kickoffs, handoffs and checkpoints, and Claude Code's
  WorktreeCreate hook, do the same in trusted repositories. Anything forced stays
  refused there; a person can do it in the app. Commands an agent runs itself are
  judged as before, and an organization's rules still win. This needs the Manvi that
  ships with this version: with another one, Waylode refuses and says why. Some
  actions are still refused, such as creating a branch from a stash; the release
  notes list them under "Known limits in beta 2".

- **Undoing an operation from a snapshot no longer stops halfway.** Waylode checks
  everything and asks Manvi about every step before the first change, and takes back
  what it did if a later step fails. Each branch or tag that goes back or is deleted
  keeps a backup under `refs/gitpulse/backups/`. Protected and locked-in branches stay
  where they are, and so do branches another worktree has checked out. Over MCP,
  Waylode refuses to undo a whole operation, also when Manvi is not installed: a person
  does that in the app. Listing the snapshots and restoring a checkpoint work.

- **A merged lane is no longer removed by force over MCP.** Git itself keeps the
  worktree if there is anything unsaved or a submodule in it. The merge still counts,
  and the answer says why the worktree stayed.

- **A new worktree is refused where it does not belong.** That is inside a git
  directory, inside a checkout's agent settings other than directly in
  `.claude/worktrees/`, at a link, or at a path with a `.` or `..` part. In a bare
  repository, worktrees beside git's own files work as before.
- **Refreshing a stack whose branches have not moved is fast again.** Reading the
  branch list in-process skipped the ref cache, so every refresh counted each
  branch's commits ahead and behind again. The list is kept again until a
  branch, the remote branches, `HEAD` or the config change: refreshing 20
  stacked branches takes about 2 ms instead of 19 ms when nothing moved, and
  about 16 ms instead of 33 ms when only a tag did. A branch whose commit cannot be read
  for a moment, or a remote branch that points at a tag, is now listed by git
  instead of being left out or shown with the tagged commit's details.
- **Stopping or quitting ends a Manvi agent on an SSH host.** Quitting waits at
  most 3 seconds for the hosts. When one cannot confirm it, the thread says the
  agent may still be running there.
- **Allow answers only the request on the card.** The card shows the newest
  request. One that Waylode could not read cannot be answered.
- **Changes that a pull or merge set aside stay in sight.** When it is stopped or
  fails, Waylode puts them on the stash list and says so. While a merge or rebase
  is still under way they stay with it, and the message says where. A worktree
  that still holds such changes is not removed unless you force it.
- **Unsaved text stays when its file is gone.** The editor keeps it, with **Copy**
  and **Save as new file**. Saving never replaces a file that exists.
- **A JSON Lines file with broken comments no longer freezes the window.** The
  preview stops after 1,000 lines it cannot read and says so.
- **Unsent review comments past the storage limit are not dropped silently.**
  Waylode says how many there are, and saves them again once there is room.
- **A worktree that was moved gets better advice**: `git worktree repair` first,
  `git worktree prune` only for one that is really gone.
- **The Antigravity plugin says when `waylode-mcp` or `waylode-hook` is missing**
  and how to set it up again.
- **The Manvi approval card shows the whole request.** Every other field of a command or
  an edit, the files and changes of a Codex file change, a path the agent was held back
  from, and the raw request when nothing can be drawn. Every line of a change that is not
  drawn is counted, an added or removed line break at the end is named, and a text longer
  than ten lines says how many it has. The boxes scroll with the keyboard. A request that asks for more access
  says so in words.
- **Characters nobody can see are written out.** Agent requests, the approval card and diff
  lines in Manvi show characters that can't be seen or that change how text reads, and say
  so in one line. What is sent to the agent does not change.
- **The secret scan reads UTF-16 text.** The commit and push checks, the Health scan and
  turn checkpoints recognize a credential in UTF-16 text, in either byte order.
- **A Contained Claude Code session keeps the `deny` and `ask` rules it is started with.**
  They hold beside Waylode's own rules.
- **The Agents inbox counts only live peers as live.** The "Live peers" strip,
  the **Peers** button and the **Inbox** tab badge counted every session the
  registry held (239 on a busy repository, 26 of them live). The app's inbox
  and peers reads now apply the same default listing as `waylode_agent_peers`
  (exited, dormant and resumable-but-idle-over-a-day sessions are left out and
  counted; **Show them** in the Peers panel lists every peer, so an exited one
  that still holds claims can be named), the strip shows chips for live peers only, with a "N not live" count that opens
  the panel, and the panel lists live peers first, then the rest. Thread
  selection, "Select visible" (now a select-all box that shows a partial
  selection), checklist steps and "Transfer claims with handoff" are checkboxes
  instead of switches.
- **Old dead peers are pruned again.** A peer write probes at most 32 old
  records, and always the same first 32 in id order. Resumable sessions, which a
  saved transcript always keeps, filled that budget, so provably dead records
  sorted after them were never removed. The probe window now rotates with each
  write, so every old record is checked within a few writes.
- **`REPOSITORY_DIRECTORY_IS_SHARED` no longer refuses every directory under a
  `umask 002` home on Linux** (the headless source build; no Linux build is
  published). A group-write bit counts as private when the group is one only
  you can be in (your own primary group, no other member, no other local
  account), which Ubuntu's default 775 directories are. Other write never
  counts, and every lookup that fails, every directory-service account and
  every platform other than Linux still answers "shared".
- **`waylode-mcp` reports a non-UTF-8 argument as a usage error** (exit 2,
  naming its position) instead of panicking with status 101.
- **A config, cache, state or home directory taken from the environment is
  used only when it is absolute and non-empty**, so the trust store and the
  durable log no longer move with the working directory.
- **Linux: a live agent no longer reads as gone, and loses its lane claim, after
  the system clock is stepped.** Peers and claims record the process's creation
  identity beside its start stamp.

- File claims are no longer lost when several hooks compact or repair the claim
  store at once. A compaction recognised the file it had read by its device and
  inode number, and once that file was replaced the number could be reused by a
  newer one; the stale compaction then took the newer file for its own and
  renamed its older rows over it, dropping every claim appended in between,
  each of them having been reported as written. A compaction now keeps the file
  it read open until it is done, so the number cannot be reused meanwhile.
- **Linux bundling of a beta.** A beta's version (`X.Y.Z-beta.N`) is not a legal
  RPM version, and Tauri takes the rpm's version straight from the app version, so
  bundling failed at the `.rpm` (`invalid version "0.2.0-beta.1": contains invalid
  character`) on the release's Linux legs and CI's ARM Bundle job. A beta's Linux
  legs now bundle the `.deb` and the AppImage only, and the release manifest expects
  ten installers for a beta; a stable release still ships both rpms (twelve).
- **A folder named Manvi or DevCouncil is no longer taken for its checkout.**
  The tool-install search took the first parent directory with the tool's name,
  so Manvi's own data folder (`%LOCALAPPDATA%\Manvi`, beside Waylode's) read as
  a checkout and the install reported a missing `go.mod` instead of "no Manvi
  checkout found". A directory now counts only if it has the tool's layout.

### Security

- **Campaigns and restacks are recorded where agents can't write them.** The records say
  which commit may land and where an undo moves a branch, and were kept in the
  repository's `.git/gitpulse` folder. New ones are in Waylode's own state folder, and
  a Contained Claude Code, Grok or shell session can write neither place. Campaigns
  from 0.2.0-beta.2 and earlier stay in the list as `imported`: they can be cancelled,
  and not started or landed. Their files are not deleted. If you move a repository to
  another folder, its earlier campaigns and restack records no longer show there.
- **A malformed certificate file is not quoted in the log.** When `SSL_CERT_FILE` or
  `SSL_CERT_DIR` named a private key that had lost its line breaks, the warning about
  root certificates, and the error shown when none could be used, held the key's bytes.
  They now name the kind of problem only.
- **Release installers are built without a shared cache.** The build and attestation
  jobs could restore the Bun executable from a cache that any job on `main` can write.
  They now download it, and the installer builds restore no Rust cache either.
- **Landing a branch scans it for credentials.** The land queue and lane merges
  that Waylode builds without a checkout run no commit hook, and nothing scanned
  what they added. A branch whose commits hold a credential is now refused, with
  the file and line, and the other branches in the batch still land. A squash is
  judged on its net change, so a key that was added and deleted again does not
  stop it. If a finding is not a real credential, merge the branch in a checkout.
- **The secret scan can run as Git hooks.** `waylode-hook install-pre-push
  --secret-scan` makes Git refuse a commit, commit message or push that holds a
  credential, also when you or an agent run Git in a shell. Your own hooks still
  run, and `waylode-hook uninstall-pre-push` ends it.

- **A managed isolation floor no longer reads as absent when it cannot be reached.**
  A dangling symbolic link or an unreadable directory counted as "no floor", so
  sessions started without it. They are refused now.
- Denied and writable paths written with `~/` hold in Waylode's own sandbox. They
  were compared as written and matched nothing.
- `wl update apply` asks the organization's policy before it fetches anything.
- **Brackets around a command no longer hide the settings or hook file it writes.**
  An agent's command in a subshell, such as `(echo '{}' > .mcp.json)`, was not
  recognized as writing a protected file, because the closing bracket was read as
  part of the name. Protected branches and protected files are now read the same way.
  This also holds for a path with a substitution in it, such as
  `(echo '{}' > $(pwd)/.claude/settings.json)`.

- **Agents' commands and protected files.** Waylode's command guard also refuses
  a copy or move into a folder where it would create a protected hook, check,
  grant or settings file. In `.waylode`, `.gitpulse`, `.devcouncil` and `.claude`, in Git's
  hooks folder, and for the repository's `.mcp.json`, it refuses a write target
  with `*`, `?` or `[` that could name a protected file. Other files in these
  folders are written as before. A command whose copies and moves bring more
  than 1024 files into folders is refused.

- **Manvi threads on this computer follow the isolation level.** Under Container,
  Claude Code and Codex threads are refused; under Contained they use their own
  sandbox. A custom ACP agent runs in Waylode's
  sandbox under Contained (macOS and Linux), and is refused where Waylode cannot
  apply the level, including with an egress allowlist. Under Native each starts
  without added containment. A Codex thread under Contained says that Codex's own
  sandbox does not enforce a custom deny_read or an egress allowlist.
- **Manvi threads show only Waylode's own status lines as Waylode's.**
- Only a person starts or decides a best-of-N race, in the app; over MCP, the daemon and
  `wl best-of-n`, races can only be listed and compared.
- **Contained sessions of Grok and raw shells protect more of `.git`.** Git's settings,
  the files they include, the hooks folder they name and the folders above them are
  read-only, and the checkout folder that holds them stays in place. On macOS making
  repositories and worktrees inside the checkout is refused; on Linux making worktrees is.
  To hold missing names on Linux, Waylode adds a few small files to `.git`, which stay. `docs/SECURITY.md` lists what is protected on each platform and
  what is not, including your own terminal.
- **A Contained session does not start in a bare repository opened directly.** Open one of
  its worktrees instead.
- **On macOS, a contained session of Grok or a raw shell cannot mount volumes or disk
  images.** Building a DMG inside one fails.
- **On macOS, the folders above a file hidden from such a session** cannot be renamed,
  removed or cloned as a whole in it. On Linux, a file that is replaced from outside while
  the session runs, as many editors do when they save, becomes readable in it.
- `docs/SECURITY.md` says what the macOS sandbox of Waylode is not: it holds what is listed
  there and is not a complete barrier against a program that sets out to get around it.
- **Waylode notices nested repositories that a contained session left.** If the index,
  or the branch you go to, lists a new or changed one, Waylode does not run Git in that
  checkout until you trust the repository again. The prompt says how many there are and
  where all of them are named. Nothing is deleted. A trusted folder does not cover them.
  Checking out a pull request with `gh`, pulling, and ending or continuing an operation
  are refused while the checkout holds a repository that Waylode does not know.
- **Linux needs bubblewrap for a contained session in a repository.** Where only Landlock
  is available the session is refused, and the message says how to allow bwrap.
- **Waylode does not continue a rebase, pick or revert that would run a command.** It
  shows the command. You can continue in a terminal, and Abort still works.
- **Agents keep their own records and claims.** An agent that cannot show it is a running
  peer can only refresh that peer. Agents that share a role do not share its claims, and a
  kickoff does not replace the claims of a running agent. An agent that registers with its
  ids is known from then on. Two limits: an agent that reaches a remote or shared MCP
  server cannot show who it is and can only refresh its record, and sessions that share
  one app process cannot be told apart, so one of them can change another's record.
- **Folder grants match less.** A grant for `src/**` covers `git add` and a short list of
  programs that write only to the paths they are given, when every path is inside the
  folder. Shells, builds and archive tools ask, also when they run inside it, and so do
  unquoted braces or globs, `~name`, and a variable set in front of the program.
- **The launch prompt masks secrets more exactly.** Values of `DB_PASS`, `MYSQL_PWD` and
  most `*_KEY` variables are hidden, and a token inside `NODE_OPTIONS` no longer hides the
  rest of it.
- **Unpacking a workspace checks both ends of a `.git` file** and refuses a checkout that
  its repository does not know.
- **The mobile OSV exception is removed.** `apps/mobile/osv-scanner.toml` and the
  bun patch for `decode-uri-component` are gone: Expo SDK 58's `expo-router`
  dropped `query-string`, so `decode-uri-component` no longer resolves in
  `apps/mobile/bun.lock` and the two ignores had nothing left to cover. The
  Rust-side exceptions stay in `src-tauri/osv-scanner.toml` and
  `crates/waylode-worktree/osv-scanner.toml`.
- **The secret scan in Git's hooks** lets a commit or push go on only when the
  `waylode-hook` named in the hook files answers that the scan passed. Otherwise
  it says how to repair or remove the hooks.
- **A landing that was not fully scanned for secrets says so**, in the app and to
  agents.
- **A permission request is checked with its command, arguments and files.** What
  cannot be read in full is reported as unchecked.
- **An agent under Waylode's command check may read but not write the files that
  say what agents may do**: Waylode's tool settings, trust, approvals, isolation,
  spend limits and runners. In Bypass, Waylode only says so.
- **An agent's command may not write the repository's `.codex` folder**, and
  agents' settings files are not copied into a delegated worktree.
- **Contained shells on macOS may not use `open`, launchd jobs or AppleScript to start
  programs.** Opening apps, files or web addresses with `open`, creating launchd jobs and
  controlling other apps with AppleScript are refused. Other macOS services can still be
  reached; `docs/SECURITY.md` says what is not covered. Sign in to a command-line tool
  outside the contained session, or copy the address it prints.
- **Contained sessions that Waylode wraps in bubblewrap on Linux (Grok, shells and custom
  launchers) run without capabilities**, also when Waylode runs as root on a server or in a
  container. Such a session cannot write files of another user unless their permissions
  allow it, so run Waylode as the owner of the checkout. Claude Code, Codex and Antigravity
  use their own sandboxes, and this does not apply to them.
- **The sandbox proxy sets `Host` itself.** A plain HTTP request from a contained session or
  a container reaches its destination under the address the policy checked. A different
  `Host` set by hand has no effect. A request with a carriage return that ends no line, or
  a header line without a colon, is answered with 400.
- **Git works with the repository Waylode checked.** When Waylode opens a folder on
  macOS or Linux without asking, Git works with that folder's own repository or with none.
  A repository that Git itself cannot open is reported as incomplete. A repository inside a
  folder whose path contains `:` asks for approval. A repository whose `HEAD` is a link
  into `refs/` opens as in Git, also after its branches are packed.
- **A trusted folder does not cover what lies in a checkout Waylode cannot read.** When a
  checkout that had a contained session has no usable `HEAD` or `objects`, or a `.git`
  above a repository cannot be followed, the repositories below ask for their own approval.
  For a worktree, Waylode also looks at the folders around its shared Git directory.
- **On Windows, a repository's pointer files are not followed to a network share or a
  device.** A linked worktree, submodule or separate Git directory that is reached through a
  `\\server\share` or `\\wsl.localhost` path does not open. Use a drive letter or relative
  paths instead. For a linked worktree, `git worktree repair --relative-paths` in the main
  checkout (Git 2.48 or newer) writes them; an older Git can then no longer open the
  repository.
- **snow 0.10.3** (`waylode-protocol`'s Noise tunnel) for RUSTSEC-2026-0626
  and two low-severity snow fixes (GHSA-5396-6p4r-5hxg, GHSA-wgf2-rcv2-vhhr).
  It depends on curve25519-dalek 5.1, so the 4.1.3 copy left under RUSTSEC-2026-0620
  is gone, and both `deny.toml` exceptions are removed. The reasoned exceptions
  that remain are repeated in an `osv-scanner.toml` beside each lockfile for
  OpenSSF Scorecard.

## [0.2.0-beta.1] - 2026-11-18

The first beta of GitPulse 0.2.0 (see [GitPulse 0.2.0 release notes](docs/RELEASE_NOTES_v0.2.0.md)),
published as a GitHub pre-release for macOS only. Windows and Linux installers come
with a later release.

**Versions restart at 0.x, on two channels.** Only macOS is tested so far, so
GitPulse is not 1.0 yet; 1.0.0 is kept for the first release tested on macOS,
Windows and Linux. Betas are tagged `vX.Y.Z-beta.N` and published as GitHub
pre-releases; stable releases are tagged `vX.Y.Z`. A beta comes before the
stable of the same number. Every earlier release, `v0.0.2` to `v1.3.1`, and its
tag has been withdrawn; the sections below this one keep their history under
the old numbers.

This release follows 1.3.1, the last published under the old numbering. 1.3.5
was withdrawn, and 1.4.0, 1.5.0 and 1.99.0 (the former "2.0 beta") were never
published, so their changes are merged here, and upgrading from 1.3.1 also
brings everything in the 1.4.0 section. A 1.x build's release check compares
version numbers and will never offer 0.2.0-beta.1, which sorts below 1.x:
install it from the release page. Read **Upgrade** below first: the task
profile moves one way (dc-store store schema 11, workbench schema 17), the
DevMap store moves one way to schema 29, the ledger bumps to writer generation
2, the Unix terminal host (`gitpulse-ptyd`, protocol 3) is unconditional, and
`gitpulse-mcp` and `gitpulse-hook` need reinstalling.

### Upgrade

- **The task profile moves one way to workbench schema 17** (`dc-store` at
  `b5215026`, store schema stays 11). Schema 15 added CI result attention rows,
  schema 16 merged `inbox` tasks into `backlog` (rewriting archived and deleted
  tasks too without spending a revision), and schema 17 adds cross-repo queue,
  GitHub issue sync outbox, and DAG launch readiness tables. An older host refuses
  an upgraded profile with `schema_unsupported`; the desktop app keeps a backup
  (such as `<profile>.pre-schema-14.bak`). Rebuild and update GitPulse (app,
  `gitpulse-mcp`, `gitpulse-hook` via `bun run mcp:install`), `dcstore`, and
  Manvi together, then confirm with `bun run check:schema-parity`.
- **The DevMap store moves one way to schema 29** (from 27; `7ae2fa6a`,
  `2a919f00`, `d889efd1`). Stored extraction documents are zstd-compressed and
  the reader floor is 29, so a `devmap` CLI or `gitpulse-mcp` from before this
  release cannot read an index this build writes. Rebuild and reinstall the
  `devmap` CLI with the app, then confirm with `bun run check:schema-parity`.
- **The terminal host (`gitpulse-ptyd`, protocol 3) is unconditional on Unix**
  (from protocol 2; `55d90664`, `b7b698ef`), and **Keep managed agent runs
  running when GitPulse quits** (`keep_terminals_running`) defaults to on.
  Sessions still held by a `gitpulse-ptyd` from an earlier build cannot be
  adopted by this one; finish or close those terminals before updating.
- **Ledger schema writer generation 2 (OD 1)** and **toolchain floors**: rebuild
  `gitpulsed` alongside the app; source builds require Rust 1.100 and Go 1.27.4.
- **Reinstall `gitpulse-hook` and `gitpulse-mcp`** (`bun run mcp:install`): the
  hook gains `deliver`, `worktree-create`, `worktree-remove`, `peer-inbox`, and
  `stop-or-notify`, and both must read workbench schema 17.
- **`devmap_*` tools on `gitpulse-mcp` default to depth 3, not 10** (`8f276a4a`),
  matching the standalone `devmap mcp` server. A caller that relied on the old
  default passes `depth` explicitly.

### Added

- **Beta releases in the release check.** Settings → Updates → **Include
  beta releases** (off by default) lets a check announce a beta
  (`vX.Y.Z-beta.N`) as well as a stable release. With it off, a beta build is
  still told about the stable release that follows it. The choice filters the
  tag list on this machine and is never sent. The release workflow drafts a
  beta tag as a GitHub pre-release, and the release version gate accepts
  `X.Y.Z-beta.N` and requires the Windows MSI version `X.Y.Z.N` that Tauri's
  MSI bundler needs for it.
- **The open file's previous changes, one click away.** A History menu in the
  Explorer page's path bar, beside Diff and Blame, lists the commits that
  changed the open file, newest first. Choosing one opens that commit's
  change to the file on History → Diff.

- **Workbench schema 17 (`dc-store` at `b5215026`):** Cross-repo queue (`workbench/queue_driver.rs`), two-way GitHub issue sync outbox (`workbench/github_sync.rs`), and DAG launch readiness (`workbench/terminal_launch.rs`).
- **Pre-operation Git snapshot log & guarded undo:** Allowed agent Git writes record snapshots under `refs/gitpulse/ops/<n>` via the desktop single-instance mailbox (`src-tauri/src/engine/git_writer.rs`), with CAS-checked restore in `cmd_undo_op_snapshot`, dirty-worktree confirmation in `ReflogViewer.svelte`, deadline-bounded capture (`CaptureOutcome`), and resilient ref pruning (`f61212e4`, `8276c79a`, `1c241608`, `02be199f`).
- **Agent turn checkpoints & `gitpulse_turn_checkpoints` MCP tool:** When `turn_checkpoints.enabled` is set, hooks capture working-tree state at turn start and end (`refs/gitpulse/turns/`) via a private index preserving real index `mtime` with an in-flight cap of 2 and omitting `.env*` untracked files (`c9fd7eb7`, `dbe97cf3`, `b7052506`, `820d4864`), and `gitpulse_turn_checkpoints` lists checkpoints or returns a bounded patch (`9e8a057a`).
- **Durable interactive terminal session ledger (`src-tauri/src/terminal/session_ledger.rs`):** Bounded 64-row JSONL recovery log (`terminal-sessions.v1.jsonl`) and `TerminalResume` (`--fork` support) across app restarts and unexpected exits.
- **Live agent sessions over MCP (`gitpulse_sessions` & `agents.live`):** Reports running Claude Code, Codex, Antigravity, DevCouncil, and Manvi sessions per worktree path (`src-tauri/src/insights/live_sessions.rs`), plus `gitpulse_sessions` for zero-git session discovery (`is_caller`, `run_id`, `task_id`, `state`, `state_source`, `state_age_s`) and shared app-read metadata (`served_by`, `5db46657`).
- **Theme preset gallery, saved themes shelf, and macOS window wallpapers:** Settings → Appearance adds a 17-preset gallery across standard, developer, and sci-fi themes (`src/lib/ui/appearance/presets.ts`), a **My themes** shelf (`savedThemes.ts`, up to 24 saved or imported `gitpulse-theme/1` files), and 11 seeded static SVG backdrops or custom raster images (`<= 2560px` JPEG in IndexedDB, macOS only, cleared under reduced transparency or increased contrast, `fe965760`, `6b92f6f5`).
- **Manvi Anthropic account registry integration:** When `~/.anthropic-accounts` is present, GitPulse launches `manvi serve` via `anthropic-account exec --no-fallback --repo $HOME -- manvi` (`src-tauri/src/harness/anthropic_account.rs`) without reading or storing an Anthropic API key in GitPulse, and shows `Cloud · <model>` on the status-bar pill (`HarnessBadge.svelte`, `06c1ca2d`).
- **Commit author GitHub avatars & Map page tooltips:** Graph commit rows render GitHub author avatars (`src-tauri/src/github/avatars.rs`, `AuthorAvatar.svelte`) with initials fallback, and the Map page displays hover tooltips on files, symbols, and subsystems (`RepoMapPanel.svelte`).
- **Tasks inbox notification dismiss/restore & `expected_revision` CAS overwrites:** Each notice in the Tasks attention inbox (`AttentionInbox.svelte`, `attentionDismiss.ts`) can be dismissed out of Active/Unread and restored from All (`74604208`), and `gitpulse_add_task` with `overwrite: true` accepts `expected_revision` to refuse stale overwrites with `revision_conflict` (`4427d307`).
- **Crash-window contract, CI skip guard, `ci:local` tree check, & timezone runner:** Machine-checked crash-window table (`scripts/crash-windows.json`, `6bc0f1d2`), `scripts/check-workflows.mjs` guard forbidding skippable jobs/steps in release-gate workflows (`ef08c127`, `d601dd11`, `fe821b5a`), `ci:local` working-tree movement detection (`f6fbc6c1`), and `bun run test:tz` (`scripts/test-timezones.mjs`) across `America/New_York`, `Pacific/Auckland`, and `Asia/Kolkata`.
- **Trademark policy & DCO sign-off:** Added `TRADEMARKS.md`, Developer Certificate of Origin (`Signed-off-by`) guidance in `CONTRIBUTING.md`, and Apache-2.0 attribution for vendored DevCouncil crates in `NOTICE` (`f528a855`).
- **Theme and Pulse card exports save through the system save panel.** You
  pick the folder and name, the panel asks before replacing a file, and a write
  that fails says why in one sentence.
- **Long report lists open on their first five rows.** Health (vulnerabilities,
  Dependabot, code scanning, issues, outdated and dead code, secrets, host load,
  terminal incidents), Storage, Hygiene, the Pulse knowledge map, Fleet,
  Coverage and the Map page's lists show five rows and a "Show all N" control.
  Navigators stay fully listed: the Map's subsystem tree, file trees and the
  sidebar's worktree list.
- **The Map page opens on an overview** of size, caps and important files.
  A degraded graph, a stale index and analyses that could not run are stated
  plainly rather than reading as a complete map.
- **The Diff view has the commit graph beside the diff.** The file rail gets a
  History tab (⌥H) that draws the Graph view's own lanes, refs and rows at rail
  size, so opening another commit or comparing two no longer means a trip to the
  Graph view. It replaces the folded list of the newest 40 commits, which could
  not show which branch a commit was on. History takes the rail's whole height,
  so the column never holds two scroll areas, and it loads older history as you
  scroll toward the end.
  - **Hover** a commit for the Graph view's card, plus what the row does not
    carry: the full message body, the commit's plain git notes (what
    `git log --notes` shows: `refs/notes/commits` unless `core.notesRef` or
    `notes.displayRef` say otherwise) and its recorded GitPulse verification. Each is read
    once, on a resting pointer, and a note that could not be read says so rather
    than reading as "no note".
  - **Compare two commits:** Shift+click one (or use its compare button), then
    click the other. The diff is the direct change `older..newer`, whichever was
    picked first. The Files tab lists the comparison's own files, each opening
    within it, and the image view and hunk labels read the base as the old side.
  - **Keyboard:** the list takes ↑/↓, Page Up/Down, Home/End, Enter to open,
    Shift+Enter to start a comparison and Esc to cancel it.
- New read commands `cmd_get_compare_diff` (whole or one file, with renames
  paired to their source like a commit's file), `cmd_get_compare_files` (capped,
  and says when it was cut), `cmd_get_commit_notes` and `cmd_get_commit_bodies`
  (batched, input order). The card reads a commit's message alone, one
  `git log --no-walk`, never the whole patch the details pane walks, so the first
  hover on a commit of thousands of files costs what any other does.
- **Claude Code's own worktrees go through GitPulse.** The plugin registers
  `WorktreeCreate` and `WorktreeRemove` (`gitpulse-hook worktree-create` /
  `worktree-remove`, through `plugins/gitpulse/hooks/gitpulse-worktree.sh`), so
  `claude --worktree`, `EnterWorktree`, isolated subagents, workflow agents and
  background sessions get the app's worktree setup: approved `post_create`
  hooks, copy-on-write caches, `.worktreeinclude` and a copy-on-write clone of
  the DevMap store. They branch from the local default branch, not `origin`. Untrusted
  repositories and GitPulse failures fall back to plain git; removal discards
  work only after Claude Code has confirmed it with the user, and a failed
  `post_create` hook keeps the worktree, as the Worktrees panel does, and the
  session's start-up brief tells the agent. On Windows the plugin needs Git
  for Windows, and the Settings copy leaves these hooks out for now. Reinstall `gitpulse-hook`
  (`bun run mcp:install`): an older binary is detected and plain git is used.
- **`.worktreeinclude`** is honoured by every worktree GitPulse creates. It can
  copy `.env`-style files; [Security](docs/SECURITY.md) says why that is
  accepted.
- **The Firebase panel explains a failure and lets you copy it.** A failed
  Firebase CLI call names its state with the next step: the CLI could not
  start, a local file was refused, not signed in, wrong account, a missing
  permission (with the role when the error names one), an API that is off, the
  CLI missing, the network, or unknown. *Copy diagnostics* copies the CLI
  version, the active account and project, the recent command output and the
  classified error, with credentials redacted, and a debug view shows the same.
  Only the active account is included, never the other accounts you have signed
  in with.

- **Zero-copy agentic worktrees.** Eleven `gitpulse_worktree_*` MCP tools
  (create, switch, isolate, prune, merge, claim, release, send_message,
  overlay_sync, inbox, radar) give parallel agents their own checkouts and a way
  to coordinate them, each write gated by repository trust and the command
  guard (`7b200385`). Every tool reports what it did, and prune and sparse
  create no longer do work nobody judged or requested; prune reaps processes
  only when asked (`4891c590`).
- **Review and land an attempt's commit.** The agent panel shows what an
  attempt committed and lands the commit that was approved (`f732908e`); the
  guarded merge-teardown path offers a squash (`9b826ab1`).
- **Per-run activity timeline.** Each run in the agent panel has a timeline of
  its session's lifecycle (`e3e22104`), recorded as `session.state` ledger rows
  (`ba589278`) and read per run by `cmd_ledger_tail` (`1e2148a3`).
- **Agents plane thread tree.** Terminals and child sessions nest under their
  parent (`618fb52b`); a child whose parent no probe lists, and everything below
  it, is counted as unplaced rather than dropped (`e40658f0`, `eb287599`); and
  process lineage and the subagent id are carried through to the readers
  (`15b1bffe`).
- **Saved terminal transcripts.** The terminal host keeps each session's output
  on disk and answers a read-only transcript request (`55d90664`), which the
  renderer reads back (`c8fad9ee`; `docs/TERMINAL_HOST.md`, `1185a933`).
- **CI watching on agent branches.** GitPulse watches CI on the branches agents
  push and carries the result to the task and the inbox (`8970106d`). The panel
  has its own banner cursor, CI is attributed by branch only (`8751a9aa`), and a
  run listing that turns capped says so (`3beeb66d`).
- **Managed runs can outlive a quit.** The Manvi sidecar is hosted outside the
  app (`635e9249`); quitting asks before it stops managed agent runs
  (`d72fda27`) and offers leave or stop for runs a hosted Manvi keeps
  (`1d64fe2f`).
- **Board: subtasks and filters.** A card shows its parent and subtask progress
  from `items.lineage` (`a5b35d79`), and the Filters bar filters by due-date
  range and by status (`c10611e7`).
- **Code map build progress.** Building or refreshing the map index shows it is
  running, and success notes fade (`ca75963b`; the button now reads "Refresh
  index").
- **Send to agent.** A CI notice that names an agent attempt, and the attempt's
  run card, can put the result (or a note) back into the agent that pushed the
  branch (`58ddafce`). The panel shows the exact text and the route (live Claude
  session mailbox, resumed conversation with the text as its first prompt,
  managed follow-up through Manvi, or unavailable with the reason), and sends
  only on an explicit confirm. A live session is woken by a second `Stop` hook
  entry, `gitpulse-hook deliver`, registered with `asyncRewake`; a Manvi without
  `work.runs.managed.continue` is reported as unable to take follow-ups. See
  `docs/SECURITY.md`.
- **Collapsible inactive repository groups.** In the repository tab bar,
  inactive repository groups can be collapsed (`a244084f`; `RepoTabBar.svelte`,
  `tabGroups.ts`, `groupState.ts`), and so can the inactive tabs within a group.
  Settings → Layout has `collapseInactiveGroupTabs` (off by default) and
  `collapseInactiveIncludeShells` (on by default; turn it off to keep tabs with a
  shell visible). The strip menu can collapse inactive groups, and the Command
  Palette has *Collapse Inactive Repository Groups*, *Expand All Repository
  Groups*, *Collapse Inactive Tabs in Groups*, and *Toggle Collapsing Active
  Shells in Inactive Tabs*.
- **Tasks board: "Load all" in a column.** A column can page beyond the initial
  30 tasks (`84fa7f2b`, `e01aa9a4`; `TaskBoard.svelte`, `boardPaging.ts`,
  `taskSearchPlan.ts`). Cards are read in 200-card pages up to `MAX_CANDIDATES`
  (2,000 cards) or until stopped. The loaded depth is kept across board
  refreshes, and board verdict queries are chunked in batches of 256 IDs
  (`getBoardVerdicts`) so a large board never triggers a host refusal or clears
  its verdicts.
- **Tasks board: the hidden-repository note names the repository**
  (`78a3b3a4`; `taskHiddenRepositories.ts`) instead of giving a bare count.
- **A setting for whether a terminal bell asks for you.** "Count a terminal bell
  as waiting for you" in Settings → Agents (`asksForReader`, initially added as
  `bellAsksForReader` on by default and now off by default) decides whether bells
  from Codex, Cursor and shells count as the agent asking for the reader, on the
  task's Agents pane and the board's agent chips alike (`19d4ae12`, `cc7ccbd4`).
- **A durable record of hook reports that got no reply in time (`.drops`).**
  When a hook notification reply misses its budget (300 ms for `SessionEnd`,
  1.5 s for other events), the hook appends `{"v":1,"at":<unix_ms>,"event":...,
  "session":...}` to `<socket>.drops` beside the resolved socket (`51df4dc1`;
  `ft-6d8ff969`, `ft-878db72b`, `ft-f70ee2bb`). The file rotates to `.prev` past
  32 KiB with a single owner, appends stop at 64 KiB, and an owned record is
  tightened to `0600` best effort through the file handle; the reader leaves
  `.prev` untouched so its `ctime` stays the 7-day expiry clock. Settings shows
  "N hook reports in the last 7 days got no reply from GitPulse in time",
  separately from refused reports, and not as "lost": the app may have applied
  reports the hook stopped waiting for.
- **Release bundles are opened before a draft is called verified.** The release
  `verify` job downloads each installer by asset ID and opens it
  (`scripts/check-release-assets.mjs`; `f29d5043`, `c48ed964`, `4260328e`,
  `ft-ac3bba92`): the macOS archive's fat arm64 + x86_64 Mach-O binaries, the
  Debian package's ELF binaries, and the PE binaries 7-Zip extracts from the
  Windows MSI and NSIS installers, each checked for every `[[bin]]` in
  `src-tauri/Cargo.toml`. The `.dmg`, `.rpm` and AppImage are not opened.
- **Terminal WebGL contexts are held briefly when hidden.** A hidden terminal
  keeps its WebGL context for up to 5 minutes, least recently used first within
  the 8-slot cap, instead of tearing it down at once, and context loss recovery
  is bounded to 3 losses in 10 minutes (`35db4e1c`). Losing a held hidden
  context ends the hold and is not counted as a loss (`f1839034`).
- **Every xterm write ends outside a DEC 2026 synchronized-output block.** A
  chunk that ends inside an open `\x1b[?2026h` block has its unfinished tail held
  back until the block closes or a 100 ms deadline passes, so a stream that
  stops mid-frame cannot freeze the screen (`369a030c`; `syncFrames.ts`). This
  is a workaround in GitPulse, not a fix in xterm.js.
- **Unicode 11 character widths in the terminal.** `@xterm/addon-unicode11` is
  loaded by `TerminalSession.svelte` (`9b908b6c`), so emoji and other wide
  characters take two cells without shifting the text beside them.
- **Terminal footer GPU note and atlas refresh.** The terminal footer says when
  it renders without GPU acceleration, and the WebGL texture atlas is cleared on
  a device-pixel-ratio change so glyphs are not corrupted (`1ba2858f`,
  `e9a7c12d`).
- **Bypass permissions mode waives the PreToolUse gates.** In a Claude Code
  session the person put in bypass permissions mode (`permission_mode:
  bypassPermissions` on the hook payload), `command-gate` and
  `collision-guard` still run every check — the MANVI harness, the task scope,
  the collision scan and the signal guard — but what they would have refused or
  asked about is said instead of enforced: a notice to the person and the
  reason as context for the model, with no permission decision, so the host's
  own bypass rules decide. It plays the part of Manvi's yolo posture, scoped to
  the sessions that chose it. Every other mode, and a payload without one, is
  gated exactly as before. When the guard and the harness are both waived on
  one command, the answer now keeps what each told the model.
- **Out-of-repo operands are left to the host's rules.** A command whose only
  refusal is `command.operand.unverifiable` — a program the harness does not
  model handed a path outside the repository, such as `jq . ../x/package.json`,
  `cargo test --manifest-path ../x/Cargo.toml` or `go build -o /tmp/x` — is now
  reported and left to the session's own permission rules in an unbound
  checkout, like `cd`, heredocs and substitutions. It needs a `manvi` that marks
  the refusal `policy.unreadable_only`; against an older one it refuses as
  before.

- **Codex sessions are recorded in the ledger.** Transcript catch-up used to
  read only Claude Code transcripts, so work done by Codex, which GitPulse
  already hosts and counts live, never reached the ledger. Transcripts are now
  read through one source per agent. Codex rollouts
  (`$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl`, `CODEX_HOME` defaulting
  to `~/.codex`, or `GITPULSE_CODEX_TRANSCRIPT_ROOT`, which wins) become
  `session.edit` and `session.command` rows with `actor_id` `codex`, attributed
  to worktrees by the same path and `cwd` rules as Claude's. Claude rows are
  unchanged.
  - It reads Codex's structured tool calls: `function_call` `exec_command` and
    `shell`, `local_shell_call`, and `custom_tool_call` `apply_patch`. A line in
    any other shape, and a shell or patch call in a shape it does not know, are
    counted in `skipped_lines`, never guessed.
  - **Code-mode rollouts are parsed, within bounds.** A `custom_tool_call` named
    `exec` (what the Codex SDK writes) is a JavaScript program, read with
    tree-sitter-javascript. A straight-line `tools.exec_command({cmd, workdir})`
    or `tools.apply_patch(...)` with literal arguments (escapes decoded) becomes
    a row like a structured call. Every other call, such as one in a function,
    loop or conditional, with a computed name or a non-literal argument, or in a
    program that aliases `tools`, is counted in `skipped_lines` and never a row.
    A program over 256 KiB, a parse over 250 ms or a walk over 200,000 nodes is
    one skip.
  - A relative `CODEX_HOME` or override is refused with a reason. Paths are
    resolved lexically (`.`/`..`) and compared by whole components for every
    source, so a `../` call is attributed to where it lands.
  - Each source is walked under its own depth and file caps. `walk_complete`
    is true only when every walked source was whole, the unlisted counts add
    across sources, and a saved offset is forgotten only after such a walk.
  - A `GITPULSE_CODEX_TRANSCRIPT_ROOT` that is missing or unreadable marks the
    walk incomplete and says so in `error`. A missing default directory is a
    machine that never ran Codex, and is not an error.
  - The first read of a Codex rollout is not held to the baseline the older
    per-worktree watermark drew for Claude transcripts, so Codex history older
    than a worktree's newest Claude row is recorded rather than dropped.

- Tasks board: order the Tasks board by priority by default
  (`interfaceStore.taskOrder`, default "priority") in the View menu, saved with
  views and restored by Reset board view. Under Priority first the List layout
  sorts every row by priority across statuses (`listRows`); board order keeps
  the column-by-column rows, and a relevance search keeps its ranking.
- Storage panel: a user-clicked "Write commit-graph..." for a repository whose
  commit-graph is missing, out of date or lacks changed-path Bloom filters
  (Owner Decision 3, part 2 of the commit-graph card). It previews the exact
  command (`git commit-graph write --reachable --changed-paths`) and the common
  git directory it writes under, runs only after a confirm, is judged by the
  command gate, and is refused on an untrusted repository. It is hidden when the
  graph is present and fresh, bounded at 600 s, cancellable, and one per common
  directory (a second click joins the write already running). It writes derived
  data under `objects/info` and no git config; the result is recorded as a
  ledger event. Three new commands: `cmd_commit_graph_write_plan`,
  `cmd_commit_graph_write` and `cmd_commit_graph_write_cancel`. Nothing in
  ingest, the timers, hooks or MCP can run it. It is refused, and never
  offered, on a git older than 2.27 (no `--changed-paths`), on a partial clone
  (the write would fetch missing trees), and while another write is running; the
  spawn runs with lazy fetch off. A Stop sent before the write registers is
  remembered for five seconds and honoured, and a panel remounted mid-write
  shows it and can stop it. A stop that races git's publish reports a written
  graph, not "nothing written". GitPulse never deletes a commit-graph lock: a
  lock that blocks or survives a write is reported with its path, age and the
  manual remedy. The preview states the lasting effect: once written with
  `--changed-paths`, later graph writes keep the filters.
- `gitpulse_merge_conflicts` answers whether the checkouts' committed work
  would merge, which `gitpulse_collision_risk` cannot (it reads uncommitted
  files, so a lane's files leave it the moment the lane commits). For each pair
  of worktrees on different commits, detached ones included, it reports
  `clean`, `conflict` with the paths, or `unknown` with a reason (a git
  failure, unrelated histories, a deadline, a git before 2.38, a partial clone):
  an unknown pair is never clean. At most 64 pairs are merged; above that
  `ok` is false, `truncated` is true and `pairs_total` / `pairs_checked` carry
  both numbers. The merge runs in the Wave A object quarantine, so the
  repository's object store is byte for byte the same afterwards and the tool
  stays read-only. The one primitive is `object_quarantine::merge_tree_candidate`.
- Insights worktree rows carry `head`, `ahead`, `behind` and
  `commits_since_base`, measured from the HEAD commit so a detached worktree
  has them. The counts are cached by the immutable (repository, HEAD, base)
  triple in a bounded LRU (1,024 entries), so a snapshot with no HEAD and no
  base moved spawns no `rev-list`, and one moved HEAD costs exactly one, through
  the shared spawn gate. At most 8 such reads run per snapshot, within its
  deadline. A row that was not measured has null counts and a
  `divergence_note` starting `unmeasured:`, never zero. The shallow boundary
  (`<common dir>/shallow`, by length and mtime) is part of the cache key, and a
  shallow clone's rows say `shallow: counts are bounded by the clone depth`.
- `gitpulse_merge_conflicts` is `ok: false` whenever a pair is `unknown`, with
  an `error` naming how many (and `deferred` with `retry_after_ms` when every
  unknown pair was the spawn gate deferring). Conflicted paths are lossless:
  UTF-8 as is, a byte that is not UTF-8 as an octal escape (`\377`), a
  backslash doubled.
  `commits_since_base` is the same number as `ahead`.
- `gitpulse_landed` answers whether a commit's work reached a base and how:
  `via` is `merge` (decided before `ff`, so a non-tip commit of a `--no-ff`
  branch reads merge), `ff`, `squash` (decided before `rebase`, so a
  one-commit squash names its commit), `rebase`, or `tree` (the content is
  already on the base: `git merge-tree --write-tree`, run in a quarantined
  object directory that is deleted afterwards, so the repository's object
  store is byte-identical before and after). `landed: false` is given only
  when absence is provable; everything else is null with a `reason`
  (`partial_clone_fetch_required`, `search_depth_exceeded`,
  `content_not_provable`, `shallow_clone`, ...). `reverted` is true only when a
  revert commit is found by ancestry (a reland reads false; no content
  inference). `landed_at` comes from the base branch's own reflog, never
  `HEAD`'s; an expired reflog, a landing older than the 1000 newest entries
  and a base with no reflog give a reason (or the commit date, labelled)
  instead of a wrong time. A partial clone is refused before any command that
  could fetch.
- `gitpulse_landed` round 2: a partial clone is detected by asking git for the
  boolean (`yes`, `on`, `1`, any case and a bare key all count; an unreadable
  value refuses) and every git it spawns carries `GIT_NO_LAZY_FETCH=1` as a
  second fence; a net-empty branch that was cherry-picked reads `rebase`, not
  false; an unrelated history reads `tree` when its tree is a base commit's and
  otherwise null (`unrelated_history`), never false; `git diff`/`log -p` run
  with `--no-textconv`; a revert of one commit of a `--no-ff` merge is found; a
  clean "adds content" merge is absence only when the base never touched the
  branch's paths since the fork (otherwise null, `content_not_provable`); a
  revert chain longer than four is null (`revert_chain_exceeded`); a tag and a
  branch of one name are read by the ref git's lookup picks. The quarantine
  sweeps leftover directories (an hour old, its own name, this user's) when a
  new one is made.
- `engine::object_quarantine`: a reusable quarantined `GIT_OBJECT_DIRECTORY`
  (alternates to the repository's objects, removed on every exit path) for git
  commands that must write objects without writing the repository.
- `gitpulse_provenance` gains `verified` (a verification note is attached).
- `gitpulse_provenance` says where a commit sits relative to its base:
  `landed_on_base` / `on_base` (reachable from the base), `ahead`, `behind`,
  `merge_base` and `base_oid`, each null with `base_relation_reason` when it
  could not be measured (unresolvable base, shallow clone), never false.
  `distance` and `is_fresh` are unchanged and now documented for what they
  measure: how far the base moved past the commit, which is 0 for a commit
  *ahead of* the base too. Its output schema is typed.
- `gitpulse_ledger_events` takes `order: "desc"` (the newest first; `{order:
  "desc", limit: 5}` no longer pages the history oldest-first) and the filters
  `since_ts`, `action`, `object`, `worktree_path`, `task_id`, `session_id` and
  `after_ref`. `since_ts`, `action`, `task_id` and `session_id` are
  index-backed; `object`, `worktree_path` and `after_ref` are not, and stop at
  `limit` matches (one that matches nothing reads the whole ledger). The ledger
  gains two additive indexes (`ts_utc`, `action`) the next time a writer opens
  it; nothing else in the schema changes.
- **GPU terminal rendering**, gated on the TUI-redraw A/B in
  `docs/PERFORMANCE.md`, which has not run yet.
  - Terminals you can see draw through `@xterm/addon-webgl` 0.19.0 (a new
    dependency, pinned exact), so a continuously redrawing agent CLI no longer
    rebuilds rows of DOM elements on the interface's main thread.
  - A session holds a WebGL context only while it is on screen, at most 8 at
    once, and gives it back the moment it is hidden.
  - A lost context falls back to the DOM renderer at once (within two frames
    in the harness, not after the addon's 3 s restore wait). That session is
    never given another context.
  - **Settings → Appearance → GPU terminal rendering** turns it off.
  - `scripts/tui-redraw-bench.mjs` is the bench that decides whether this
    ships. It reads frame pacing through a new private terminal sequence,
    OSC 7700 (`frames-start` / `frames-stop`). The terminal answers it with
    frame-interval statistics only. See `docs/TERMINAL.md`.
- Host load governor, cards 1b and 1c: one verdict (`sysload::governor`) from the host-load sensor now decides what GitPulse does under memory pressure. Agent launches are refused at severe pressure (kernel level critical, or a thrashing memory compressor) before their checkout probes, capacity check and PTY open, with a typed `host_pressure` refusal that names the resource and value; the user's own shell is never gated, and stop, kill, cancel, save, commit, release and reconcile are never gated. GitPulse's own work is shed through the spawn gate's existing classes with the existing "deferred under load" marker: background work at `warn`, background and reactive work at critical or thrash, never a user action, resuming when the pressure clears. A stale-old or dead sensor admits with a warning and a `host_load.sensor_unavailable` ledger event and sheds nothing; Health shows it as ungoverned. Overrides are human only: **Admit anyway** (Health, and beside Retry on a refused launch) asks in a native dialog, then admits for two minutes. After 30 minutes of continuous refusal a toast offers one click to stop refusing; the refusal never lifts on its own. New setting `host_load.govern_launches`, new command `cmd_host_load_admit_anyway` (granted to the main window; 279 handlers). See `docs/LOAD_GOVERNOR.md`.
- Tasks board: a repository row in the Tasks sidebar can be hidden. Its tasks
  leave the All and workspace boards, and its own board still shows
  everything; a task goes by the repository an agent runs in. Hiding is a
  reader preference: store totals and per-column paging do not account for
  hidden tasks, and the archive, inbox, badges and suggestions still include
  them.
- Manvi can run on Claude: a "Manvi's model" card points Manvi's own model at
  a Claude model through the Anthropic API, with the key held in the login
  Keychain. The key travels on stdin, never argv, and is read only after
  `manvi version --json` promises to withhold `ANTHROPIC_API_KEY` from every
  child; the handshake checks it again, and a Claude selection may not name a
  base URL.
- Delivered banners are also offered to Graft's local socket, best effort
  inside a hard 1 s budget on their own thread, so an absent or hung Graft
  never delays a banner.
- Host load governor: low free disk space is advice only, with a byte cap and
  typed `low_disk` / `cache_error` advisories for worktree caches.

### Changed

- **Versions restart at 0.x, with stable and beta channels.** See the
  section introduction.
- **Explorer's search field is one row at every width.** Its Names | Contents
  switch could not sit beside the text below 288px, so in the 264px sidebar,
  the Explorer page column and the terminal's docked explorer it dropped to a
  second row and turned the field into a tall box. The field now filters by
  file name by default, and a single contents toggle at its right end
  switches it to searching inside files.

- **The Secrets scan no longer needs Kingfisher.** Health's working-tree
  secrets scan is now GitPulse's own in-process scanner (`leak_scan`, the
  vendored `dc-redact` credential table): it reads every tracked file and every
  untracked file git does not ignore, with a per-file cap, a byte budget and a
  time limit, and lists every file it could not read. A scan with any skip is
  partial, never clean. The report names its engine. A scan that left
  nested repositories unread is partial. The in-process scan recognises far
  fewer credential shapes than Kingfisher (recall tables in
  `docs/PERFORMANCE.md`), so Kingfisher is its second opinion: a Rescan click
  (`cmd_scan_secrets` takes an optional `second_opinion` argument) also runs
  it when installed and merges its findings, one row per path and line. The
  report says whether it was not installed, not run, unavailable (with the
  reason) or ran, and a failed Kingfisher never changes the in-process result.
  The green "No secrets reported" headline now needs both engines; the
  in-process scan alone reads "No known secret shapes matched". Kingfisher
  has no option to honour `.gitignore`, so its scope still includes ignored
  files.

- `gitpulse_provenance`: `verified` is now true only when the commit's verification note records a pass of the whole suite, and `confidence` is null whenever `verified` is false. A note recording a failure, a pass of the affected tests only (`passed-affected`) or an unrecognised verdict used to come back as `verified: true` with confidence 1.0 at the tip; it now reads `verified: false`, with the note still in `verification` so the verdict can be read. An MCP client that read `verified` as "a note is attached" should check `verification` instead. The Rust pass set is held equal to the freshness badge's by `provenance-verdict-contract`.

- **Unix terminal host (`gitpulse-ptyd`) is now unconditional, and hosted Manvi defaults to on:** On Unix (`#[cfg(unix)]`), PTY terminal sessions always live in `gitpulse-ptyd` so interactive shells and TUI agents survive app restarts or crashes (`docs/TERMINAL_HOST.md`, `b7b698ef`). **Settings → Agents → Keep managed agent runs running when GitPulse quits** (`keep_terminals_running`) now defaults to on and governs the detached `manvi serve --listen` process for managed Codex and Claude runs.
- **Tasks board automatic column fill, live on-screen refresh, two-row header, & verdict memo:** After every board read, `fillBoard` (`boardPaging.ts`) automatically pages remaining cards in 200-card chunks up to 2,000 cards while the column cursor matches; live task surfaces (`liveOnScreen`) stay active whenever the window is visible on screen (even unfocused, `bac79cf7`); the Tasks header splits into a title row and a toolbar row (`PageHeader.svelte`, `TaskBoard.svelte`, `5606e1d9`); and task verification verdicts are cached in `verdict_memo` with an exact SQLite change signal and shared byte budget (`2bdd2511`, `e7c4491a`, `86ca8530`).
- **Antigravity (`agy`) hook compatibility:** Stopped registering `PreToolUse` hooks (`collision-guard` and `command-gate`) in `plugins/gitpulse/hooks.json` and `plugins/gitpulse-agy/hooks.json` because Antigravity IDE 2.32.1 denied tool calls whose pre-tool hook returned `{}` without `"decision":"allow"` (`b643b232`). Informational hook notices without a permission decision now render as `{"reason": ...}` rather than `{"decision": "ask"}` (`71212fa3`).
- **Command gate, hook task-scope fence (`ft-d3bd46c0`), and collision path folding (`ft-9cfd5574`):** `command-gate` fences argument-writing commands and cross-checkout writes against declared task scope (`f7677983`), `SessionStart` (`session-brief`) queries the running GitPulse app before scanning worktrees directly (`f3cbc522`), and collision path matching folds file-vs-directory, case-insensitive filesystem, and submodule paths (`9a48dae8`).
- **Settings dialog, repository tab menu, & terminal dock dismiss:** Enlarged the Settings dialog (`1024x736`, `208px` category rail) with grouped `gp-card` sections (`78ce2e53`), streamlined the repository tab context menu to per-tab actions with icons (`df636f29`), added double-click on page headers/backgrounds to minimize an expanded terminal dock (`panelDismiss.ts`), and defaulted **"Count a terminal bell as waiting for you"** (`asksForReader`) in Settings → Agents to off.
- **Panes and cards float.** Side panes and cards sit on the window as rounded
  cards with their own margin, the darker separators between bands are gone, and
  page layouts follow the pane's width rather than the window's.
- **Health leads with its verdict,** severity chips share one casing, and long
  package names, rule ids and paths truncate with the full text on hover.
- **The Go helpers build on Go 1.27.4,** the version DevCouncil's orchestrator
  module now requires.
- **GitPulse builds on Rust 1.100.** Its own crates (`src-tauri`,
  `crates/gitpulse-worktree`, `crates/git-status-parity`) declare
  `rust-version = "1.100"`, an owner decision that replaces the unpinned floor.
  The in-tree `src-tauri/framework/*` forks of third-party crates keep their own
  `rust-version`. The vendored DevCouncil and MarkDev crates were re-vendored
  from their 1.100 trees with `scripts/vendor-crates.mjs`. That refresh also
    moved the vendored `dc-store` and `devmap-store` to `rusqlite` 0.41.1, so
    GitPulse's own `rusqlite` (and the `gitpulse-worktree` dev-dependency) moved
    from 0.40.2 to 0.41.1 with it, and `libsqlite3-sys` from 0.38.2 to 0.39.1,
    as the line next to the dependency requires.
  - **Cargo's new build-dir layout is handled.** cargo 1.100 no longer writes
    `target/<profile>/deps/`; units live in `build/<pkg>/<hash>/{out,run,fingerprint}`.
    The shared build cache (`gitpulse-rustc`) now finds its binary from a test
    or bench binary in either layout, and its fixtures cover both. A cloned
    `target/` rewrites a build script's recorded `run/stdout` and
    `run/root-output` (it previously rewrote only the older `output` files, so a
    1.100 clone kept the anchor's `OUT_DIR`), and treats `.cargo-build-lock` and
    `.cargo-artifact-lock` as a build in progress. The Rust build-cache
    integration test read `target/debug/deps` unconditionally and failed under 1.100;
    it now reads the dep-info of whichever layout the build produced and fails
    when it finds none.
  - **Registry cooldown.** `.cargo/config.toml` sets
    `[registry] global-min-publish-age = "3 days"`.
  - **Language features.** `strip_prefix(..).unwrap_or(x)` sites became
    `trim_prefix`/`trim_suffix`, `x = !x` became `x.toggle()`, and single-purpose
    function-local drop guards became `std::mem::DropGuard`.
- **The Tasks board has five columns: Inbox is merged into Backlog.** New tasks
  start in Backlog everywhere they started in Inbox: quick add, the task
  editor, issues imported from GitHub, task briefs without a `status:` and
  `gitpulse_add_task`.
  - **Nothing you saved breaks.** A search that says `status:inbox`, a hidden
    column, a column's work-in-progress limit, a saved view, a `status: inbox`
    brief in `tasks/` and an older agent's `inbox` in `gitpulse_add_task` or
    `gitpulse_list_tasks` are all read as Backlog. The tools no longer list
    `inbox` as a choice. A hidden Inbox column no longer hides Backlog unless
    Backlog was hidden too.
  - The Tasks header's **Inbox** button (notifications) and the agent inbox are
    different features and are unchanged.
  - **The task profile moves one way to workbench schema 16.** The vendored
    dc-store (DevCouncil `c6788883`) rewrites every task held as `inbox` to
    `backlog` the first time it opens the profile, archived and deleted tasks
    and their history included, without spending a revision. A host built
    against workbench schema 15 refuses the upgraded profile, so rebuild
    GitPulse, Manvi and DevCouncil from the same dc-store and reinstall
    `gitpulse-mcp` and `gitpulse-hook` before any of them opens it. An agent run
    brief written before the upgrade keeps the `Status: inbox` it was handed,
    and a run prepared but not yet started at upgrade time must be prepared
    again.

- **Work has three sections: Overview, Remote and Tasks.** Resolve and Policy
  are gone as pages; their content lives with the subject it acts on.
  - **The conflict editor leads Overview** while a merge, rebase, cherry-pick or
    revert is parked (or its state could not be read), and is absent otherwise.
    Every way in — the status bar, the tray and its `3` key, the merge dialog,
    blocked rows, the palette's *Resolve conflicts* — lands on the editor, even
    when you were already on Overview and scrolled into the rows.
  - **Overview** gains two collapsed disclosures: *Branch and tag cleanup*
    (always listed, no count until a scan has run; *Stale branches…* opens the
    dead-branch cleanup) and *Policy activity* (grants and the agent journal).
  - **Remote** gains *Outgoing commits* (checked before you push, works without
    `gh`), *Report issue…*, *Add to tasks* / *Add all to tasks*, and *Push
    release tag…* on Releases. Its issue list stays the only one.
  - **Settings → Agents** holds *Manvi policy*, *Capability boundary* and
    *Local model servers*; branch naming moved beside the new-branch field of
    the Worktrees panel.
  - Quick pull and Quick push are gone; they ran the same pull and push the
    sidebar, palette and branch menu offer.
  - A saved Resolve or Policy selection, an old native menu build, and the
    palette's Manvi phrases all land on the card that answers them. The Go →
    Work menu and the tray drop `section:work:policy` (12 sections now).

- **Regression suspects are Graph's third list, not their own section.**
  Graph's toggle reads *Commits | HEAD moves | Suspects*, and the commit
  details stay under whichever list is showing. History has two sections now
  (Graph, Diff), so ⌥3 goes and the Go → History menu loses its Suspects item.
  *Find regression suspects* in the command palette still opens it (same
  command id), with the symptom field focused, and a session saved on the old
  Suspects section reopens on the Suspects list.
  - **The question replaces the commit filter** in History's context bar while
    Suspects is showing: symptom, last known good, cone depth, *Find suspects*.
    ⌘F focuses the symptom there. The filter does not narrow a ranking, whose
    scores mean something only within one answer.
  - **Clicking a suspect selects it in place.** It used to jump to the Diff
    section, so the ranking and the commit it named were never on screen
    together. The details pane now carries the suspect's verdict (evidence,
    hops, touched symbols) whichever list selected the commit.
  - **The other lists mark what was ranked.** Commit rows and HEAD moves show a
    *suspect #n* chip whose tooltip names the symptom and window it came from;
    the chips go when the answer does, or when the repository changes.
  - **Any commit can start the question.** *Suspects since* in the details pane
    makes the commit on screen the last known good and switches to the list,
    running at once when a symptom is already named.
  - **Blame, a diff hunk and the code graph can ask too.** Blame's toolbar has
    *Suspects* for the blamed file, a diff hunk names the symbol it changes
    with *suspects* beside it, and a code-graph node's connections panel offers
    *Find suspects for …* by its DevMap id. The palette gains *Find suspects
    for the open file*. All of them land on Graph's Suspects list through one
    entry point (`codeintel/openSuspects.ts`) and ask at once.
  - **Branch and Reset act on the commit in the details pane**, whichever list
    selected it, instead of sitting on every HEAD-moves row. They are the same
    two actions as the graph's row menu, which gains *Reset Branch Here (keep
    changes)…*; one module owns both (`branches/commitActions.ts`), where the
    row menu and the reflog each had their own branch-at-commit. The reset
    still previews every commit that would leave the branch, still names the
    reflog entry it came from, and still uses `reset --keep`. HEAD moves now
    reloads whenever HEAD moves, not only after its own buttons.
  - **One selection path for all three lists** (`repoStore.selectHistoryCommit`).
    The answer lives in a store (`codeintel/suspectsQuery.ts`) rather than in
    the pane, so switching lists keeps it; the code-graph client still loads on
    first run, not with History.

- **The reflog is part of History › Graph, not its own section.** A
  *Commits | HEAD moves* toggle on Graph swaps the commit graph for HEAD's
  reflog, with the commit details below either list. History had three
  sections after this (Graph, Diff, Suspects; Suspects then folded into Graph
  too, above), so Suspects moved from ⌥4 to ⌥3 and the Go → History menu lost
  its Reflog item. *Open Reflog — HEAD movements
  and recovery points* in the command palette still opens it, and a session
  saved on the old Reflog section reopens on the HEAD-moves list.
  - **Clicking an entry selects it in place.** It used to select the commit on
    Graph while the Reflog pane stayed on screen, so the click changed nothing
    you could see. Commits a reset or amend left reachable only from the reflog
    now open too, marked *Not in the graph*; a pruned one shows the details
    error and Retry. Choosing one survives graph reloads.
  - **The commit filter narrows the reflog.** Its text matches an entry's
    selector, sha, action or message, and the header says how many of the
    loaded entries match. The branch chip does not apply, since this is HEAD's
    log.

- **DevMap live refresh no longer waits on a hung status probe.** The status
  probe is off the live-refresh IPC path: a refresh waits at most a 1 s grace
  for it and otherwise defers with `probe_pending` (`9514886d`).
- **Untracked line counting is bounded.** Counting the lines of untracked files
  (`git_reader.rs`) stops at 2,000 files and 128 MiB per refresh, skips a file
  over 64 MiB, opens files with `O_NONBLOCK`, and reuses counts through a
  `ScanIdentity` cache bounded to 8 repositories of 20,000 files each
  (`b7c2e2e8`).
- **`devmap_*` tools on `gitpulse-mcp` match the standalone server.** Depth (see
  Upgrade), `explore` carrying source, callers and callees, the path, language
  and kind filters, and the freshness fields now answer as `devmap mcp` does
  (`8f276a4a`, `bd8bac6f`).
- **Typed command errors across IPC.** Runners carry an error's kind as a
  `CommandError` to the command edge, which types the error it is handed; the
  thread-local error record is gone (`6c153062`, `c291f4a3`).
- **Terminal host `Host::knows` answers from the client's vouched snapshot**,
  without a round trip to `gitpulse-ptyd` (`ft-67f95e2d`). Authority survives
  spawns, quits and wrapped exit records mid-adoption, and a newly opened
  connection revokes the previous one's.
- **Terminal host adoption and exit reporting.** `record_exit` runs once per
  session (`ft-c113d00b`); `adopt` skips reported exits and reads `vouched.late`
  after proxy scans, and a second exit report during recording leaves proxy and
  host state intact.
- **The terminal input write timeout is a stall bound**, not a total, so a large
  write no longer fails because it is long (`cc0cfb90`).
- **An expanded terminal dock hides the view behind it and makes it `inert`**,
  so focus and pointer input cannot reach it (`077de305`).
- **Terminal tab titles are cleaned by `sessionActivity.clean()`**, which drops
  split surrogate pairs, unprintable controls and ANSI artifacts (`19d4ae12`).
- **The short columns of the advisory tables are pinned** in `HealthTable.svelte`
  and `HealthPanel.svelte` (`e60712a0`).
- **Lappi settings say plainly that diffs are sent**, and to nowhere else,
  instead of "not an AI provider" (`709ef806`).
- **macOS background-class children enter the background band before `exec`.**
  `procguard::spawn_background` sets `PRIO_DARWIN_PROCESS` in the child through
  a `pre_exec` hook (`2ae27514`, `ft-b597add5`), so a fast-execing `sh -c` or
  `git` wrapper can no longer run at normal priority because the parent's
  demotion landed late. A spawn that cannot enter the band (for example under a
  sandbox) fails rather than running at normal priority.
- **The workbench verification sweep reads every held card's verdict in one
  walk** (`latest_many`) instead of scanning `evidence_list` per card every
  3 seconds; a single-card `latest` selects `LIMIT 1` instead of reading up to
  10,001 history rows, and parked card notes reuse existing decision records
  (`c7e97f6d`). On a 1,000-card profile the sweep's idle duty cycle fell from
  about 80% to about 27%.
- **A hidden terminal is never fitted.** A terminal that is hidden or has no
  size is not fitted (`fitSchedule.ts`); a shown pane refits, and resizes are
  coalesced with theme and device-pixel-ratio changes (`265326b9`).
- **xterm is the 6.1 beta pair, every `@xterm` package pinned exactly**:
  `@xterm/xterm` 6.1.0-beta.317 and `@xterm/addon-webgl` 0.20.0-beta.311, with
  the matching fit, search and unicode11 addon betas (`e0f44df9`).
- **Vendored DevCouncil crates re-vendored at `7926697d`** (`2a919f00`), with
  the devmap store at schema 29 and dc-store at workbench schema 15 (see
  Upgrade); the zstd 0.14.3 lockfile follows (`c9c8ead0`).
- **The view panels are rebuilt per repository again.** `ViewSectionPanel` keys
  its content on the current repository, as it did before `cfac83b3` removed
  the key without untangling any panel, so a file tree, diff or commit table
  cannot carry one repository's scroll offsets, drafts or requests into the
  next (`10510561`).
- The minimum supported Git is now 2.36, up from 2.23, because worktree
  listing uses `git worktree list -z` with no fallback (Ubuntu 22.04 and
  Debian 11 ship older Git). The version check names every feature an older
  Git lacks, and force push now sends `--force-with-lease --force-if-includes`
  so a background fetch can no longer defeat the lease; the fleet commit
  rhythm walk falls back to a count-bounded `git log` below Git 2.37.
- dc-store is re-vendored at DevCouncil `95021ef1`: the task store is schema
  11 (a `reviews` table, which `llm_review` acceptance criteria are discharged
  from); workbench stays 14. A store a schema 11 host has opened is refused by
  a schema 10 build, so GitPulse, Manvi, DevCouncil and the installed
  `gitpulse-mcp`/`gitpulse-hook` move to 11 together.

- A ledger is bound to the directory it was anchored in (OD 1). The identity
  record's detail JSON now also carries a lineage UUID and the checkout
  directory's site (inode, and on macOS the volume's persistent UUID rather than
  `st_dev`, which a reboot can renumber). A ledger carried into a sibling clone
  or a history-merging repository is refused even after its source is deleted; a
  rename keeps the inode and keeps recording. No schema change and no
  `WRITER_VERSION` bump: older binaries ignore the added fields, and a record an
  older binary rewrites without them is looked past (up to 32 records back) so it
  never reopens the roots-only rule. The refusal names **Adopt this ledger**,
  a new user-only action (`cmd_adopt_ledger`, behind an OS confirmation and the
  repository trust check) that takes over a ledger refused only for its site
  (a cross-device move, a restore, a copy whose source is gone) and writes a
  `ledger.adopt` audit row with both sites, both paths, the lineage, the actor
  and the time. Legacy records get a lineage and site on their next settle.
  The earlier-location probe now runs before the ledger's write transaction
  (checked again briefly inside it), at most one probe thread per path, and the
  30 s retry runs on the repo's clock seam.
  Accepted gaps: where the platform has no inode (non-unix) the ledger stays on
  the roots-only rule, filed as a gap; and a new checkout that reuses a deleted
  checkout's inode, at the same path with the same roots and lineage, is
  indistinguishable from the original.
- `deadbranch::is_branch_merged_by_tree` is tri-state (`TreeMerge::Merged`,
  `NotMerged`, `Unknown`). A conflicting merge (merge-tree exit 1) is
  `NotMerged`, where it used to read as an unreadable failure, and the check
  now writes its trees to the quarantine instead of the repository. A partial
  clone is refused once per scan.
- The clone floor (2.45.1) is a feature floor that gates cloning only (owner
  decision 13); the app's own floor is 2.36 (see the minimum supported Git
  entry above, which superseded the 2.23 floor this decision kept). A git
  before 2.38 makes the conflict engine answer `unknown` for its
  `merge-tree --write-tree`, per feature.
- The ledger moves to writer generation 2 (owner decision 1), one additive
  schema bump: a typed nullable `events.occurred_at` (filled from a
  well-formed event-time stamp), a nullable `events.reflog_ordinal`, a nullable
  `transcript_cursors.fingerprint`, the `reflog_watermarks` and
  `catch_up_state` tables, and a unique reflog identity index over (worktree,
  object, event time, cut-object hash, ordinal). Nothing reads the new columns
  or tables yet. The migration runs once, in one transaction, on the first
  writable open. It deletes no row: reflog rows that share an identity are
  numbered 0, 1, 2 by id (existing duplicates get ordinals; the first of a
  group keeps a NULL ordinal that reads as 0), so genuine repeats and old
  double-writes are both kept for the reflog replay work to reconcile. A
  generation-1 app, `gitpulsed` or `gitpulse-mcp` that starts after the
  migration refuses to write the ledger (`gitpulse-ptyd` never writes it), so
  rebuild and reinstall them together. The stamp is read when a connection
  opens, so a generation-1 process that was already running keeps writing
  after the migration and must be restarted. A second process opening an old
  ledger waits for the migration (up to two minutes) instead of failing.
  Identical reflog entries of one replay pass are recorded under ordinals 0, 1,
  2; an entry another pass or process already recorded is refused without
  counting as a dropped append, and the catch-up result counts it in
  `duplicates_refused`.
- Reflog replay resumes from a per-(worktree, ref) watermark, reads every
  worktree's HEAD log (a window of 16 per pass, rotated so each is read within
  ceil(N/16) passes) and the default branch's own log, and records the rows and
  the watermark in one transaction. Known limits, pinned as ignored tests: an
  identical reflog entry whose older twin lies outside the 200-entry read, and
  its time went backwards, takes the twin's ordinal and is refused as it; and
  `git reflog delete` of one of several identical entries renumbers the rest, so
  the next identical entry is taken as already recorded.
- Transcript cursors carry a fingerprint (head, tail, file length and mtime), so
  a rewritten transcript is read again, a moved one resumes after its old lines,
  and an unchanged one costs a `stat`.
- `gitpulse_provenance` `confidence` is null when the commit has no
  verification note (it was 1.0 for an unverified tip). `distance` and
  `is_fresh` are unchanged. A verification does not carry over a rewrite
  (rebase, amend, squash): the new commit has none.
- Files and folders the editor or file tree creates follow the process umask
  instead of being owner-only: a new file is `0o666 & !umask` (typically 0644,
  as `touch` makes it), a new executable `0o777 & !umask` (as `git checkout`
  makes it), and a new folder `0o777 & !umask`. This deliberately widens the
  default mode of user-created content, as approved on 2026-10-19. Overwrites
  keep the existing mode, and the staged temporary stays owner-only until it is
  published. Under a umask that clears the owner write bit (`0o277`) a new
  folder has no owner write bit, exactly as `mkdir -p` makes it; a test pins
  that.

- **A repository is read one snapshot at a time, and switching back to a tab
  you just read no longer reads it again.**
  - A watcher event, a poll, an activation or a mutation's refresh that arrives
    while a snapshot is running no longer starts a second one beside it. They
    share one more read, taken after the first. Against a 4 s `git status` and a
    watcher event every 250 ms, reads used to stack 17 deep on one repository.
  - Switching to a tab whose snapshot landed in the last 5 s, under a live
    watch, issues no snapshot read (the tab-switch harness went from 22 IPC
    calls a switch to 15; the 7 removed are the snapshot reads and the stats
    drain).
  - The status poll rests ten times what its last `git status` cost, so a 4 s
    status keeps git under 10% busy instead of about 40%. A cheap status is still
    polled every 6 s however long nothing has changed: the worktree watch is
    non-recursive, so the poll is what sees an edit to a nested file. The watch
    is re-asserted on a one-minute timer rather than every tenth poll, so a
    slow repository's longer rest does not lengthen a dead watch's blind window.
  - Branch churn is not asked for again when no branch tip has moved since the
    last complete drain, and a cold pass stops starting new tips after 5 s and
    says so (`capped`), the next call resuming from the cache. The drain stays
    one call at a time: the backend runs a pass serially on purpose, to keep
    its git start rate under the app-wide cap.
  - Identical read-only calls in flight (`cmd_get_status`, `cmd_list_branches`,
    the graph and a few more, an explicit list) reach the backend once, but
    only within one generation: any other command (a write, or one not on the
    list) and every watcher event ends the generation, so a refresh asked for
    after a change never rides a read that began before it. A caller that gives
    up leaves the call running for the others.
- **Open tabs no longer hold their commit history, and terminal history is a
  setting.**
  - The graph keeps the rows of the 6 most recently used repositories. A tab
    you have not looked at in a while shows the loading state and reloads
    when you return, at the page size and with the commit selected that it had.
    Measured with `scripts/memory-footprint.mjs` on the two committed
    real-repository fixtures, a 5,000-row page is about 3 MB (600 to 760 bytes a
    row), and more once you "load more".
  - **Settings → Appearance → Terminal scrollback** sets the rows each terminal
    keeps: 5,000 for shells as before, 1,000 for agent CLIs and task runs.
    xterm stores twelve bytes per column per row whether or not the row has text,
    so a filled 200-column session of 5,000 rows holds 11.6 MB (about 14 MB with
    its JavaScript objects), against 2.4 MB at 1,000 rows. Changing the setting trims
    open terminals at once.
  - On macOS, Option is Meta in the terminal by default (Option+B / Option+F
    send ESC b / ESC f), and Option-click selects inside mouse-reporting
    programs. **Settings → Appearance → Option as Meta in terminals** turns it
    off, for a layout that types a character with Option (such as `@` on a
    German keyboard) and so cannot type it in a terminal while it is on. The
    setting applies to open terminals at once and is hidden off macOS.
- **An idle GitPulse wakes far less often.**
  - Each watched repository's loop waits for an event instead of waking five
    times a second; it looks at the repository itself every 30 s.
  - The single-instance mailbox waits for a connection or for shutdown instead
    of polling twice a second, and answers connections on a small pool of
    kept threads rather than starting one per connection.
  - The task-board change check now does two `stat` calls per second and reads
    the database only when its files changed, and no longer asks the main
    thread whether the window is visible on every pass.
  - Background commands (the live index and docs refresh) hold at most two
    blocking-pool threads at once; the async runtime uses 2 to 4 workers and
    at most 64 blocking threads, and rayon uses half the cores.
  - Measured with `idle_wakeups` (interrupt wakeups per second, process-wide):
    an idle mailbox went from 4.7 to the 2.7 floor, 8 idle watches from 39.9
    to 2.7, and 24 idle watches from 117.3 to 2.7.
- **An idle terminal no longer wakes its reader ten times a second.** Each
  session's reader polled its PTY every 100 ms and asked `waitpid` whether the
  shell had exited, about 860,000 wakeups a day per idle session, which also
  kept the Mac out of App Nap. It now sleeps in one kernel wait (kqueue on
  macOS, epoll and a pidfd on Linux) that ends on output, a hangup or the
  shell's exit. Whether the shell exited is still decided by asking it, and a
  missed exit notification is caught by a five-minute safety net (or, where
  exits cannot be watched, by the old 100 ms lap).
- **Switching repository tabs no longer rebuilds the sidebar, the view shell
  or the status bar.** All three were keyed on the active repository's path, so
  every switch destroyed and recreated them. They now stay mounted and re-point
  at the new repository; each part that holds state of its own (filters, open
  menus, drafts, scroll offsets, worktree rows) resets it on the switch, and an
  answer still in flight for the repository you left no longer lands in the one
  you are looking at. The contents of each view panel are still rebuilt per
  repository. One visible difference: the view's entrance fade no longer replays
  on a switch. A merge dialog left open across a switch stays up, says the
  repository changed, and refuses to merge until you close it.
- **The live code index no longer rebuilds on every edit.**
  - After a productive build it rests for a while, at least 30 s and twice the
    build's own time, before the next one.
  - Its own writes no longer count as edits.
  - Only one automatic build runs at a time.
  - Only the active tab's repository is kept live.
  - A repository whose index takes too long backs off for 10 minutes, doubling
    up to an hour, and says so.
  - In the edit-storm benchmark, builds per 40 edits went from 40 to 1.
- **Listing worktrees is cheap by default.** The list asks git only for what
  every caller needs, and a worktree whose status is clean skips its diff. The
  Worktrees panel still asks for the full measurements.
- **Language statistics are cached per file and read in parallel.** Each file is
  cached by size, inode and modification time. Files under `vendored/` and
  `framework/`, and anything `.gitattributes` marks `linguist-vendored` or
  `linguist-generated`, are no longer counted. A large binary no longer makes
  the scan stop early on this repository.
- **The documentation vault refreshes incrementally.**
  - It reads only the notes that changed.
  - The build happens outside the lock that queries wait on.
  - Renaming a note reuses the cached vault instead of rebuilding it.
  - Refreshes that overlap share one scan, instead of each running its own
    after the last.
- **The live index asks `devmap status` once per repository, not once per
  caller.** The repository's build slot is now held from the status question
  through the build, so a burst of edits no longer starts a status process each
  or a second build behind the first. A caller that finds it held is told a
  build is running and tries again later.
- **The wave, verification and host-load polls stop while the window is
  hidden.** They resume with one immediate refresh when it returns. A test now
  fails on any new timer that keeps ticking behind a hidden window.
- **Reading the ledger no longer asks git for the worktree list every time.**
  - Git's answer is remembered while the repository's worktree registry is
    unchanged. A worktree that is added, removed or moved, or a checkout that
    only claims to belong, is checked with git again. Trust is still checked on
    every call.
  - A sibling worktree's ledger is imported again only when its files change.
- **Catching up on agent activity is bounded and done once per repository.**
  - One time budget covers the whole pass: the git calls, the ledger reads, the
    directory walk and the transcript reads. A pass cut short says so, with how
    much it read and how much there was.
  - A repository is caught up at most once a minute, however often you switch
    tabs.
  - Each Claude transcript is read and parsed once for all of a
    repository's worktrees, instead of once per worktree, in 1 MiB chunks.
- **The Insights snapshot reads each worktree's status once.**
  - The worktree rows and the collision check now describe the same read.
  - The whole snapshot stays within its deadline, and a worktree it did not
    reach is reported as not scanned.
  - The collision check runs in the caller's background class.
  - Detecting a paused rebase or merge no longer starts git.
  - On an 18-worktree fixture, the snapshot went from 37 git processes to 21.
- **Commit details take one git call, and repeat views take none.** Re-opening
  the same commit is served from a cache for about a minute. A commit whose file
  list is larger than 4 MB shows how many files it listed and marks the totals
  as partial.
- **The menu-bar status popover stays quiet while hidden.** It receives updates
  only while it is open, and its web view is closed after five minutes hidden.
- **The spawn budget shared between GitPulse processes is versioned.**
  - It is now `spawn-budget.v2`.
  - A record that cannot be read now counts as an empty budget, not a full one.
  - Concurrent writers no longer tear records.
- **Benchmarks are committed.** `cargo bench` covers:
  - terminal throughput and echo latency;
  - idle wake-ups;
  - the live-index duty cycle;
  - the main command timings;
  - graph layout and word diff;
  - watcher event handling;
  - the MCP protocol.

  Each run is interleaved, records the host's load, and is compared against a
  committed baseline by `scripts/bench-compare.mjs`. See
  `docs/PERFORMANCE.md`.

### Removed

- The unaddressed `cmd_stash_pop` IPC command and `GitWriter::stash_pop`. Nothing
  called them: the menu, palette and native actions pop the listed entry by object
  id through `cmd_stash_action`. Its generated `allow-cmd-stash-pop` permission goes
  with it (derived from the handler list at build), and the registry is 284 handlers.

### Fixed

- **Hiding Live pulse did not stick.** Its visibility was kept per repository
  and in memory, defaulting to shown, so it came back on every repository
  switch and every launch. It is now one app-wide setting, remembered across
  launches, and the Live pulse column has its own Hide button.
- **Double-clicking a file in the sidebar's File Explorer did not keep its
  tab.** It did the same as a single click, so the file opened in a preview
  tab that the next click replaced. It now keeps the tab, as a double-click
  in the Explorer page's own tree already did. The same holds in the
  terminal, at the sidebar's Tab and Split targets and in the terminal's
  docked explorer: a kept file pane is no longer pointed at the next file you
  click, even from its own explorer, which opens in a tab beside it instead.
  Follow Agent stops driving a pane you keep, and a kept pane in a split
  stays kept when the split is restored. An Alt-double-click (a split) keeps the file in that split rather
  than switching to Code.
- **Live pulse called an unreadable file history empty.** A failed read
  showed "No prior commits recorded for this path"; it now says the history
  could not be read.

- **A conflicted file was scanned and counted up to three times.**
  `git ls-files -t` lists an unmerged path once per stage and `--deduplicate`
  does not apply with `-t`, so the working-tree scan now keeps one entry per
  path (tracked wins).

- **Read-only hook ledger binding lookup:** `read_active_task_binding` only refuses unimported sibling rows that would be kept as a `bind` or `unbind` under `SourceAuthority`, preventing unrelated sibling ledger traffic from failing read-only hook lookups (`95a17657`).
- **Health automatic scans & secrets signal crash reporting:** Automatic dependency and secrets scans wait for the pane to settle, skip fresh results, and hold off after a failure (stating why, `5f2a1e0b`, `4c81201d`), and a secrets scanner killed by a signal is reported as a crash naming the signal (`b0382546`).
- **Bare push upstream planning:** Planning a bare `git push` reads the branch's own upstream configuration (`branch.<name>.remote` and `branch.<name>.merge`) and never falls back to `push -u` when the config read fails (`246be08b`, `34c37455`).
- **The Firebase panel no longer fails with "Unable to obtain permissions".**
  This was not a Google Cloud permission. The Firebase CLI writes
  `firebase-debug.log` into the folder it starts in, before it reads any
  command, and GitPulse started it in `/`, where it cannot write. Each run now
  keeps its debug log in its own temporary folder, removed afterwards, so the
  log no longer lands in `/` or in your repository.
- **A Firebase deploy that times out or loses the network is reported as an
  unknown outcome.** It says to check the Firebase console before deploying
  again, never "try again", because a second create deploys twice.
- **Go to line works again.** Every Go threw "trim is not a function" and the
  cursor never moved.
- **The Code page keeps the editor's minimum width beside two floating cards,**
  counting each card's margins.
- **A commit clicked in HEAD moves or Suspects stays selected when the graph
  reloads without it.** A filter typed above the reflog, the page size or a
  watcher refresh dropped the clicked commit from the loaded graph and the
  details pane jumped to the newest commit, under a highlight that had not
  moved. Those lists now pin their selection; a click on the graph itself
  still falls back as before when a filter drops it.

- **A branch comparison in the Diff view no longer lists the working tree's
  files.** The file rail guessed the selection's kind from which ids were set, so
  a range diff (`main...feature`) read as a worktree file and offered your
  uncommitted files beside it. It now uses the kind the store recorded.

- **A task agent's new worktree starts with a DevMap index instead of a cold
  rebuild.** Lanes under `.gitpulse/worktrees/` now get a copy-on-write clone of
  the main checkout's DevMap store, bound to the lane, before the agent starts.
  Then GitPulse's live refresh runs the lane's own incremental build in the
  background whenever the clone is not fresh for the lane's tree. Until that
  build lands, `devmap status` in the lane reports the index as stale. Before,
  lanes started with no store, and DevMap's SessionStart hook cold-built a full
  one in every lane. Measured on this repository: a lane is query-ready in about
  1.2 s (debug build) instead of about 7.6 s and ~38 CPU-seconds, and costs
  7–20 MB instead of about 366 MB. Its own build then takes about 2.5 s. With
  eight lanes at once, a bare clone plus incremental build took about 9 s,
  against about 42 s cold. The same seed-then-refresh now covers every
  GitPulse path that creates a worktree:
  - The Worktrees panel seeds by default (new `seedDevmap`). The zero-copy
    pointer is now opt-in, because only GitPulse reads it: the `devmap`
    agents run cold-builds beside it.
  - MCP `gitpulse_worktree_create`, `switch` and `isolate`.
  - The `gitpulse-worktree` CLI, whose plain `create` with shared caches
    used to seed nothing.

  A seed that is skipped (low disk, or no index in the
  main checkout) or fails is logged, and the lane still starts; DevMap's own
  hook then builds the index as before. Measurements and remaining work are in
  `docs/ZERO_COPY_AGENTIC_WORKTREES.md` §7.

- **The cleaner reclaims again.** Its refusal is scoped to the repositories it
  could not read (`2540db65`), each artifact tree is budgeted on its own so a
  readable one is not condemned with its repository (`5e5a380e`), and the panel
  no longer vetoes what the host allows (`bb632ca1`).
- **Pulse:** 30-day velocity no longer reads +100% when the prior period has no
  data (`63d8b7c2`), and the Line Changes totals sum the 26 weeks they are
  labelled with (`cb905dc2`).
- **Diff:** hunk and line staging are off while Ignore whitespace is on
  (`50f9438f`), and Copy patch says when it copies only the first part of a cut
  diff (`ce52d92f`).
- **Remote panel:** Refresh shows it is running and a failed refresh keeps the
  last good data (`3c800f80`), and a merge or create confirmation survives the
  reload that follows it (`3c00a678`).
- **The menu-bar status popover keeps its width and place on a second display
  of another scale.** With the menu bar on a 1x display beside a 2x one, it
  opened at half width and half its offset from the icon (`677cb324`).
- **Git reads waiting for the shared spawn budget are served in arrival
  order.** Waiters used to race for each token as it landed, so a read that
  had waited its whole deadline could lose it to one that had just arrived and
  be refused while later reads ran. Four waiters went from splits as uneven as
  8 to 34 grants to 19–20 each (`55675d14`).
- **Opening a terminal menu keeps focus in it.** Unrelated changes (any
  repository-store update, another tab's first line of output, a tab
  mounting) re-ran the panel's reveal and moved focus back to the bypass
  prompt or the grid while the session-type menu was open (`674e29b0`).
- **A failed read is no longer shown as an empty result:** branch backups
  (`689f48df`), the health rescan, which keeps its last report and says so
  (`e39953d3`), the file tree while it re-lists (`73add72d`), a history commit
  read and a filter or load-more reload (`9c460099`, `ac1facf2`), Settings' first
  load, which now offers Retry (`1af13742`), the code map's broken-links check
  (`70ee1bdc`), the repository section headers (`8d9021d2`) and a task's attempts
  (`a132d63f`).
- **History:** one resolved current commit drives the row highlight, header,
  details and diff (`a19c4ff9`).
- **Code map:** the previous graph is cleared when the map view changes
  (`df53aca5`), and the view tabs have a roving tabindex, arrow keys and a
  tabpanel (`93e9083c`).
- **Accessibility:** Escape in Settings search clears it and an IME Escape no
  longer closes Settings or Shortcuts (`76b52302`); the bypass prompt takes and
  keeps focus, and terminal spawn, exit and error status is announced
  (`82c4e49e`, `546cd67a`); the commit message box is named and AI errors are
  announced (`6c268d55`); and toast Undo and Dismiss are no longer inside an
  `aria-hidden` pile (`47e2c286`).
- **Run in waves is bounded by the Suggest next priority ceiling** (`c83a7fb0`).
- **Terminal:** a navigation key, including an application-cursor (SS3) arrow,
  no longer counts as answering the program (`ea287775`, `c1f28c45`), and
  session failures show in Shell mode, not only in the Console input bar
  (`6dd3ca7a`).
- **Settings:** launch-at-login says Checking while it loads and reports a
  refused change (`536d7750`), host-load toggles stay disabled until a read
  succeeds (`3704204c`), and Run setup closes Settings first so the setup
  wizard stacks above it (`a55efdbd`).
- **The Tasks board draws every loaded card again.** `cfac83b3` windowed a column
  past 35 cards, and the list past 35 rows, at a fixed row height, but a card's
  height follows its content and the board's keyboard, focus and drop handling
  find cards in the DOM, so Home/End, a moved card's focus and Load all's counts
  went wrong (`8a611e6e`).
- **Code map Docs search labels and vault-refresh failure restored.** The
  `ui/docs-files` merge (`ce653343`) dropped them (`b606533e`, `323ac038`).
- **Ledger answers over MCP say how current and how whole they are.** Added
  fields only; nothing is renamed or retyped.
  - `gitpulse_ledger_events`, the `ledger` resource, `gitpulse_status` and the
    insights ledger facet carry `as_of` (when the newest row was appended),
    `last_catch_up` with its `last_catch_up_basis`, and `stale` with
    `stale_reason` (no catch-up or recorded event within `stale_after_secs`,
    600). An empty or unreadable ledger has `as_of: null` and is stale with the
    reason; a clock set backwards is never reported fresh.
  - `catch_up` carries what the last passes covered, including `skipped_lines`
    and `transcripts_unlisted`. Each pass now leaves its outcome in the ledger's
    existing `catch_up_state` table, so a read-only process can report it.
  - `recording` is true only for a process that is writing. A read-only open
    reports `recording: false` and `recording_state: "readable"`; `"unknown"`
    means no ledger or one that could not be opened.
  - `dropped` is labelled `dropped_scope: "this_process"`: a reader reports 0
    whatever another process dropped.
  - The ledger tool and resource carry the same `legacy_ledger_unconsolidated`
    caveat as the status facets (`caveat`, `caveat_code`), and
    `gitpulse_change_context` names the `as_of` of the ledger it read
    (`ledger_freshness`).
- **The transcript walk counts what it leaves out.** It now reads the
  `slug/session/subagents/workflows/wf_*/agent-*.jsonl` layout (five
  directories deep), guards against symlink loops by device and inode, and
  reports `transcripts_listed`, `transcripts_unlisted` (split into `unlisted_depth` and
  `unlisted_cap`) and `walk_complete`. A tree past the depth bound or the
  5000-file cap marks the pass `truncated` with the reasons in `error`, in
  `gitpulsed` output and in `gitpulse_status`, instead of reporting a complete
  walk. A transcript's saved offset is still forgotten only after a walk that
  listed everything.

- CI: the suites that failed only on GitHub's runners now run there. A
  macOS-only QoS test module no longer breaks the Linux test build; a test
  that spawned `rg` (absent on runners) walks the tree itself; path
  comparisons normalise `\` to `/` on Windows; the vite watcher test
  expands the runner's 8.3 temp path; git- and bash-spawning tests that ran
  past vitest's 5 s default on Windows have explicit timeouts; the wide-table
  word check ignores collapsed zero-width rects; and the host-probe test
  accepts a named reason for VM-only readings while bare metal stays strict.

- The Edit/Write hook (`gitpulse-hook collision-guard`) asks the running app for
  its collision scan instead of reading `git status` in every worktree itself.
  The app keeps the scan for 5 s, so a burst of edits over 7 worktrees spawns 8
  git children where it spawned 40 (100 down to 50 when the file is contended).
  A contended file is still re-read in the worktrees that hold it before it is
  reported. With no app, a busy or older app, or an answer that is stale or
  looked at nothing, the hook scans for itself as before. `gitpulse-hook` and
  the app need reinstalling together to get the saving.

- Pulse's ownership and bus-factor report samples the highest-churn files of
  every top-level area instead of the first 128 paths, and names the areas it
  did and did not sample. It is blamed at `HEAD` and kept until `HEAD`, the ref
  stamp or the mailmap inputs move, so a second call spawns no blame. A
  repository with a `.mailmap` no longer reports zero scanned files: `git blame`
  rejects `--use-mailmap` and applies the map itself.

- **A dependency or coverage scan returns by one deadline, and a partial
  coverage scan no longer reads as Measured.**
  - The whole dependency scan has one `AUDIT_TIMEOUT` (90 s) deadline, checked
    before each auditor and each npm root. A command still running at it is cut
    at it (its timeout is what is left of the deadline). The report comes back
    with `audit_complete: false`, a limit notice and a `scan_deadline` issue
    naming each step that did not run. A fast repository is still complete.
  - The coverage scan checks the same deadline before each artifact and each
    source read; a cut report is `truncated`, names what it did not read, and is
    not cached.
  - When the path-existence memo fills (200,000 probes), the report is
    `truncated` with a "path existence checks" notice, and the Coverage header
    says Partial coverage. It also counts reported files that matched nothing in
    the repository as a reason.
  - The end-of-file check reads a source only as far as the highest line the
    report recorded for it (never out to 2 MiB for a file with early hits), and
    at most 8,000 source reads per scan; past that the report is `truncated`.
  - A coverage cache hit shares the stored hit maps instead of copying them.

- **Ledger rows say when the thing happened, and which task was bound then.**
  A transcript or reflog row used to be stamped when a catch-up pass read it, so
  twelve rows from two sessions sat within 5 ms of one another, and every one of
  them carried the task bound when the pass ran: work done under T1 with the app
  closed was filed under T2 after a rebind.
  - `detail_json.occurred_at` holds the call's own time (a transcript's
    timestamp, offsets converted to UTC) or the reflog's own record of the move
    (`--date=unix` on `%gd`, no longer the committer date `%ct`, which a
    checkout of an old commit leaves where it was), with `occurred_at_basis`
    (`transcript`, `reflog` or `ingest`) and, for those rows, `task_basis`
    (`bound`, `unbound` or `unresolved`). `ts_utc` stays the append clock, and
    the event contract, `WRITER_VERSION` and the schema are unchanged: no
    top-level field was added. The journal shows `occurred_at` and falls back to
    `ts_utc`; `gitpulse_ledger_events` says so in its description.
  - `task_id` is the newest bind or unbind at or before the event
    (`binding_as_of`, one `(ts_utc, ulid)` order shared with the live gate). A call from
    before the first bind is `unresolved` with no task, never the current
    binding. So is a call whose time is unreadable or more than a minute in the
    future (`occurred_at_basis: "ingest"`), and a reflog move in the same second
    as a bind or unbind. Removed worktrees resolve from their own path's bind
    history without authenticating the family, which widens whose calls can be
    attributed, not who can act.
  - Binding or unbinding a worktree first catches up its transcripts and reflog
    (5 s, best effort). A catch-up that fails or is cut short does not stop the
    bind; it is recorded on the bind row (`detail_json.catch_up`) and counted in
    the ledger status's own `catch_up_failures`, never as a dropped append. No home
    directory to read transcripts from is not a failure; the row notes it.
  - `occurred_at` on a transcript row comes from the agent-written transcript, so
    its task attribution is as trustworthy as the transcript, not an authority.
  - Retention, ordering, the reflog's already-seen set and the legacy import stay
    on `ts_utc`: pruning by `occurred_at` would delete reflog rows git still
    holds and record them again on the next pass.
  - The transcript pass compares a call with a worktree's baseline as instants,
    not as text, so a call spelled with an offset is no longer recorded twice.

- A slow host no longer kills a terminal's input. Any keystroke whose answer
  took more than five seconds stopped the tab's input for good ("Input delivery
  failed; restart before typing again"), and Restart ended the process in it,
  an agent included; every late resize said "Resize failed". Input now waits for
  the real answer and keeps what was typed meanwhile queued, in order, with one
  notice that it is slow; it stops only when the backend says the session is
  gone or nothing answers for 60 s, and then says so. A slow resize is silent
  and a failed one is reported once per run of failures. Deadlines count the
  time the page actually waited, so a blocked or hidden window no longer
  charges its own stall to the backend.
- Terminal output travels on a channel of its own instead of a global event. A
  view hands the backend a per-session `Channel` when it starts or takes over a
  session, and the reader writes raw bytes to it: no base64, no JSON wrapper and
  no script evaluated in every other tab's webview. The reader gathers up to
  64 KiB per message, so a flood that was 1,024 messages per MiB is about 16,
  and a session whose tab is not on screen is sent a few times a second rather
  than at frame rate (`HIDDEN_MAX_HOLD`, 250 ms). The page's credit window is
  512 KiB so the larger messages keep the reader running ahead of the paint. A
  message longer than a read can make is now repaid in full and reported
  instead of being dropped with its credit still owed. An exit waits for an end
  marker sent down the channel after the last byte, so it can no longer
  overtake output still being fetched.
- Typing no longer wakes the still-running watchdog once per key. Every
  command registers with a watchdog thread that reports calls stuck past five
  seconds, and registering notified it each time, so a burst of 50 keystrokes
  woke it 50 times. It is now notified only when it is asleep with no deadline;
  awake, it finds the call at its next one-second sweep, and a call that stays
  in flight is still reported on the same schedule.
- Closing a terminal waits for its jobs by sleeping on their exit, not by
  reading the whole process table every 20 ms. A cleanup that takes 0.8 s read
  the table 32 times and now reads it twice; jobs that obey the hangup end the
  wait in about a millisecond instead of a lap. The shell's lock is no longer
  held for the grace (up to 2.5 s), so the unmount check's context read and a
  second close are not stuck behind a job that ignores the hangup: a read made
  during a close reports nothing known and answers at once, where it used to
  wait out the grace. A job that ignores the hangup is still killed when the
  grace ends, and the groups signalled are the same ones as before.
- Closing a terminal no longer skips its question when GitPulse could not tell
  what was running in it. A context read that timed out, failed or came back
  unreadable was treated as "nothing running", so a shell with a live job closed
  without a word whenever the host was slow. The read now reports known, nothing
  to stop, or unknown, and unknown (or a foreground or job list the OS would
  not describe) asks: "GitPulse could not tell whether something is still
  running in this terminal." The quit guard likewise reports a shell whose
  answer was unreadable instead of counting it as clear.
- A terminal that prints a lot no longer costs the webview a script evaluation
  per kilobyte. Each `terminal-output` event is a script run on the app's main
  thread, and macOS hands a PTY reader about 1 KiB per read, so a 1 MiB burst
  was 1024 events. The reader now gathers what the tty has queued (a stream
  that goes quiet for 2 ms, or has been held 8 ms, is sent; anything under
  512 bytes, such as an echoed key or a prompt, is sent at once) into events of
  up to 16 KiB: the same burst is 64 events, byte for byte, with the same
  acknowledgement accounting. A repainting TUI already arrived as about one
  event per frame and is unchanged.
- Typing and resizing a terminal no longer wait behind git. Terminal commands
  shared the pool every git command uses (`queue_ms=1165` for a keystroke on a
  loaded host, git commands holding threads for minutes), and a resize blocked a
  Tauri async worker on a mutex instead. Keystrokes and resizes now run on a
  thread per session (in order, bounded, a full queue refused at once) and the
  slower commands (close, attach, context, list) on a separate bounded pool, so
  a session whose child stopped reading delays only itself and the frontend's
  five-second deadlines no longer measure the slowest git command in flight.
  The new-session command also reads settings and looks for the hook binary on
  the blocking pool instead of an async worker.
- Every signal GitPulse sends now goes through one guarded primitive,
  `procguard::signal`. It refuses pid 0, 1 and negative ids, the app's own
  process, group and session, a group GitPulse did not create, and a pid whose
  start time moved, and it logs who sent each signal and why. Terminal close,
  the Health orphan Terminate and every spawned-child teardown use it; a test
  fails the build if production code signals a process any other way. The
  browser-regression watchdog and `dev-port` reclaim likewise refuse a pid they
  have not verified.

- **Branch names that git allows now work.**
  - Branches such as `fix/a&b`, `feat(ui)=x` or `a]b` were refused as "Invalid
    ref name". GitPulse now applies git's own ref-name rules.
  - Two rules stay stricter than git: a name may not start with `-`, and it may
    not contain C1 control characters.
  - Branch-backup files quote each name, so a pasted restore line cannot run
    part of a name as a command.
- **Copying build caches into a new worktree is all or nothing.**
  - A partial copy is reported as a failure.
  - The target must be one of the repository's own worktrees.
  - Cargo's `target/` is shared only by a real copy-on-write clone, and never
    while a build holds it.
- **A liveness probe on the instance mailbox no longer logs a warning.**
- **WebView2-only browser arguments no longer sit in the macOS configuration.**
  They now live only in the Windows configuration.
- **A build that would ship source maps now fails.**
- **A file-system event can no longer abort GitPulse on macOS.** A path that is
  not valid UTF-8, a flag bit that macOS adds later, or a panic in the watch
  handler could unwind out of the FSEvents callback and end the process. Each is
  now handled, and a panic costs only that batch of events.
- **A slow repository no longer piles up refreshes.** While a repository's
  refresh is still running, further file events wait and are paid with one
  trailing refresh, instead of starting overlapping reads of the same
  repository.
- **Closing a tab group now releases its tabs like closing a single tab.** Their
  per-repository records and cached journals no longer outlive them.
- **A peer that sends a byte at a time can no longer hold a local socket open.**
  The alert bridge and the code-index daemon probe each cut a connection at one
  wall-clock deadline, and the two private copies of that deadline in the Lappi
  and local-model clients are now one. A panic while updating the native menu is
  reported to the command that asked, instead of ending the app.
- **One failing GitHub alert tier no longer hides the others.**
  - Severity tiers are fetched three at a time, all under one 20 s deadline.
  - A tier that fails or runs out of time is named as missing, and Health shows
    "Incomplete" instead of an empty or "unavailable" list.
  - A failed request is not remembered for the session, so reopening Health
    asks again.
- **Code-intelligence previews and file saves refuse oversized content
  up front.**
  - The limits are 2 MiB per previewed file, 8 MiB and 256 files per preview
    batch, and 8 MiB per save. Each is checked before any work starts.
  - A preview batch that is superseded is now actually cancelled, within one
    file.
- **Slow repository metrics refresh less often.** Lines of code, coverage and
  storage wait at least ten times their measured cost before refreshing again,
  up to 10 minutes. A manual Rescan still runs at once.
- **With many repositories open, ledger reads stay warm.** The worktree-family
  and ledger-import memories used to empty completely when they filled (256
  families, 64 ledgers), so every read went back to `git`. They now drop only
  the least recently used entry.

- **A commit that finished after you switched repository tabs cleared the other
  repository's message.** The commit box wiped the draft and the amend flag of
  whichever repository was showing when the commit returned, not the one it ran
  in. It now leaves the repository you are looking at alone.

- **An update check that could not reach GitHub no longer says "up to date".**
  The check confirms a release by asking for its checksum file. A failed
  lookup, a timeout, a refusal or a server error used to read as "that release
  is not published", so the check reported nothing newer. Now only a "not
  found" means not published; anything else fails the check and says why. The
  prebuilt-install option reports the same way.
- Size walks count what they could not read: Storage and Insights walks count
  unreadable and non-UTF-8 entries, a permission refusal or missing root makes
  a total a floor, and unread worktree admin is never offered as reclaimable.
- A wide Markdown table keeps its words whole and scrolls inside itself
  instead of squeezing every column to a character.
- A transcript row is recorded once however often its line is read: rows get a
  deterministic id from their identity, so a stale cursor, a forget or a
  second root spelling cannot duplicate them, and a transcript root confirmed
  absent for five passes is retired.
- The pre-edit collision check asks about the file, not the repository-wide
  overlap list. It reads one path-limited status per worktree, fails closed on
  a binary diff, matches case-insensitive volumes and nested repositories, and
  ask-gates an edit it cannot locate.
- The hook bridge survives accept errors: transient errors (EMFILE and the
  like) back off and keep the socket, each connection is read on its own
  supervised worker (at most 100 open, a 1.2 s ceiling under the hook's
  budget), and reports are ordered by accept stamp.
- An agent's MCP read waits a bounded time for the shared spawn budget instead
  of being shed at 0 s; a load-shed worktree resolution answers
  `deferred_worktree` with `retry_after_ms` and is retried once, and a refusal
  names its bucket and level.
- A command run with hooks retries only on git's own `index.lock` failure,
  never on a hook's or a network command's output.
- A command's error is `{ kind, message, detail? }`, typed by the code that
  raised it: the retry, stash refresh, identity and trust prompts read `kind`
  instead of matching message text, and only reviewed reads are retried.
- A busy database no longer fails or restarts the ledger and churn cache: one
  owner switches them to WAL with a bounded total wait, and the churn schema
  rebuilds in a single transaction.
- A sidecar farewell larger than its output queue no longer gets the child
  killed in its own shutdown grace.
- Resolving a worktree no longer leaks a file descriptor each time, which a
  burst of 100 terminal sessions turned into hundreds.
- Non-ASCII names no longer panic the remote URL parser, the `tasks/` scan or
  the commit-graph HEAD reader.

### Security

- **Expanded secret redaction (`dc-redact` at DevCouncil `cbd51369` & `dc-glob` commit briefs):** Bare Google OAuth credentials (`ya29.`, `1//`, `GOCSPX-`), 25-char GitLab tokens (`gldt-`/`glft-`/`glrt-`/`glwt-`), Slack `xoxe-` refresh and rotated tokens, AWS `ABIA`/`ACCA`/`A3T` key IDs, HuggingFace `api_org_` tokens, and CLI passwords after `command=curl` / `$(curl` are redacted across copied diagnostics, ledger records, and every surface using the shared redaction table (`d9c7a512`, `046df249`), while eliminating false positives on `fn npm_…()`, `MIN_TOKEN_NAP`, `++latest`, and single-brace templates. Test-path classification in `src-tauri/src/ai/commit_brief.rs` is delegated to `dc-glob`.

- **The signal guard models the Linux tools on Linux** (`d9954240`, `1ba087a0`,
  `ft-06723bb7`): `procps` `pkill`/`pgrep`, `psmisc` `killall` and `sysvinit`
  `pidof`. It matches process names against `comm` or the `argv[0]` basename,
  reads UIDs from `/proc/<pid>/status` and enforces real `kill(2)` permission,
  counts ancestors as `procps` `pkill` does, and asks the user to confirm
  `psmisc` `killall` options it does not model.
- **Workflow lint forbids piping a download into a shell**, and the actionlint
  download in `ci.yml` is checked against a pinned SHA-256 (`f29d5043`).
- **pulldown-cmark 0.13.5 for RUSTSEC-2026-0414** (`4a344600`). Under
  `ENABLE_WIKILINKS`, a malformed wikilink (`[[a|]]`) caused an exponential
  parser event blow-up that could exhaust memory within `MAX_RENDER_BYTES`.
  `cssparser-macros` is locked to `syn` 3.0.5.
- **zstd 0.14.3** (with zstd-safe 8.2.0 and zstd-sys 2.1.2) for the devmap
  store carries the fixes for RUSTSEC-2026-0391, -0395 to -0406 and -0410
  (`c9c8ead0`; `src-tauri/vendored/devmap-store/Cargo.toml`).
- **7-Zip never sees the release job's GitHub token.** The bundle check runs 7z,
  which parses untrusted installer bytes, with every `*TOKEN*`, `*SECRET*`,
  `*PASSWORD*` and `*CREDENTIAL*` variable removed from its environment
  (`ef302a4e`).
- A withheld Markdown picture loads only from text that parses as an https
  URL, and the parsed URL, not the attribute's text, is what reaches `src`.
- The release build and the ARM bundle build pass `--locked` to cargo, so the
  installers are built from exactly the committed `Cargo.lock`.

- **The release job no longer runs package install scripts with the GitHub
  token, and no checkout keeps its credentials.** Every workflow pins each
  third-party action to a commit rather than a tag or branch, reads Bun's
  version from `package.json`, and pins the SBOM tool's version.
  `bun run check:workflows` now fails on an action that is not pinned to a
  commit, and on a checkout that keeps its token.
- Hook reports must name a session the terminal registry knows, and each
  session is rate-limited: a report for an unknown session is refused as
  `unknown_session` and a flood as `rate_limited`. A Claude session outside a
  GitPulse terminal no longer raises banners or attention through the hook
  bridge.
- The hook-report protocol says what it did: the socket acks only what the
  worker took, every refusal carries a reason from a closed set, a tombstone
  covers each ended session, the queue is capped per class, and a clip is
  measured on the serialized size.
- Notify text has one cleaner and one hidden-character table: every display
  channel goes through `alerts::text`, Rust and TypeScript share one generated
  table of hidden code points, route guards catch a retargeted notify entry,
  and the plugin's SessionEnd hook timeout is 1 s so it cannot raise Claude
  Code's exit budget.
- Notify events ride into every GitPulse-launched Claude: PermissionRequest,
  PostToolUse, UserPromptSubmit, Stop and SessionEnd are injected beside
  PreToolUse (report-only), a twin report from plugin and injection folds into
  one, and `notify` reads no stdin when it has nothing to report.
- Outbound data goes only where you chose: npm and bun scanners run with an
  allowlisted environment and a pinned npm config, and a repository-set
  registry, token, proxy or TLS setting refuses the scan. With no chosen AI
  endpoint, a discovered local server is offered for confirmation and nothing
  is sent until you confirm.
- A sibling worktree can no longer author a binding the gate honours: the
  newest binding is the highest row id, not the latest clock stamp, and
  bindings imported from a sibling after the anchor are history only.
- The file sandbox also refuses nested git directories and spelling tricks: a
  delete or move of a folder holding a nested gitdir, HFS and backslash `.git`
  spellings, and a symlinked `.gitmodules`.
- Remote credentials stay out of the webview: remotes list display URLs plus
  `has_credentials`, the judge, verdict and ledger see only display URLs, and
  fetch, pull and push refuse a name that is not a configured remote.
- Manifest and lockfile reads are bounded and no-follow, and the XML entity
  decoder is linear.
- Ledger event strings are bounded, and every cut is recorded in a sibling
  field.

### Hardened

- **Platform builds:** `clippy --all-targets -D warnings` passes on Linux
  (`b825758e`) and Windows (`c8e05736`, `2937829e`), five
  integration tests no longer assume macOS behaviour (`cb9ce6f4`), and local
  macOS builds are signed with a team identity (`77f2ddea`).
- **Load accounting counts DevCouncil by its real binary and every agent kind**
  (`c6090735`).
- **ci:local never reads a coverage report from an earlier run as this run's**
  (`738417a1`).
- **Every Rust lint and coverage step in CI refuses a lockfile it would
  rewrite** (`--locked` on the main crate's clippy in `ci.yml` and
  `release.yml`, on `cargo llvm-cov` in `coverage.yml`, and in ci:local;
  `fd07e56c`).

## [1.4.0] - 2026-10-11

Agents that start in the background with a pane showing every one at work,
stacked worktree tabs, a model choice per agent, one agent guidance in every
handoff, and board tools that delete and merge tasks and make agents group work
before filing — plus stale-branch cleanup with backups, a secret scan that never
reads a partial scan as clean, worktree cache sync and named local routes,
symbol-level collision notes, Markdown rendered by MarkDev, terminals that
report what they are running, coloured tabs, timers that stop in the
background, Bun for installs and scripts, and git spawns admitted by class so
a refresh storm can no longer starve the actions you asked for, with branch
churn kept across restarts. Two live agents sharing one worktree now show up
in collision risk; the task board gains Undo, bulk changes and full keyboard
operation; workspaces can be reordered, imported from tab groups and relinked
to a moved checkout; and the code graph opens the maps devmap 0.2.4 writes.
Tasks gain checklists, links, search filters, swimlanes, saved views and
work-in-progress limits; the code view searches file contents and renames,
moves and deletes files; pull requests can be reviewed and merged. A terminal
agent now ends only by its own exit, a Close or Quit — never because its view
stalled or went away — every way to quit on macOS reaches the confirmation,
and a second launch on macOS hands its request to the running GitPulse.

Since the first 1.4.0 build: the app enforces an ACL on its own commands, and
trusting a repository or pointing GitPulse at a new tool binary asks in a native
dialog the page cannot answer. The board runs tasks in waves, takes Manvi's
proposals and next-task suggestions, and can post a task's verification
verdict to GitHub. Task writes are safer to repeat, and a failed read no longer
looks like an empty one. The Rust tests run hermetically. The host-load
sampler is supervised and its commands are granted. `bun run
check:schema-parity` asks every installed reader which DevCouncil schemas it
reads.

### Added

- `bun run check:schema-parity` compares what DevCouncil's checkout writes (devmap store, dc-store and workbench schemas) with what every reader reports. The readers are the vendored crates, `devmap` and `dcstore` on PATH, the `gitpulse-mcp` on PATH, the `gitpulse-mcp` bundled in GitPulse.app, and the DevCouncil commits Manvi and Jarvis pin. Pins are judged by the constants at the pinned commit. It also compares GitPulse's copy of Manvi's serve contract with Manvi's. The `gitpulse://server/manifest` resource now declares `dcStoreSchemaVersion` and `workbenchSchemaVersion` beside `storeSchemaVersion`, so an installed binary can be asked rather than inferred from source. On its first run it found the installed app reading store schema 26 against DevCouncil's 27.

- Run the board in waves: from a repository board, "Run in waves" launches the top N suggested tasks (default 3, at most 5) in their own worktrees, waits for each run, runs `work.verify.task`, and merges only tasks whose verdict is `passed` at the head the worktree is still at, one at a time with a re-verify after each, then launches the next N. Tasks whose file scopes overlap, or are unknown, never launch together. Degraded, failed and could-not-run verdicts, refused launches and merge conflicts hold that task and are shown; nothing is pushed. A wave is kept on its cards (a `wave:` label and one log line) and resumes after a restart without relaunching a claimed run; Stop ends launching and merging.
- A minimal in-repo string catalogue and translator (`src/lib/i18n`), piloted on the setup wizard chrome. No new dependency; a test fails when a catalogue key is looked up nowhere.
- Setup wizard is a real modal: Tab stays inside, Escape closes it, focus returns to the opener. Install is disabled until the selected tool's ladder has loaded, and a late reply for the previous tool is dropped.
- Board: moving a card with Left/Right keeps focus on it and announces the new column; the drop target is measured once per frame while dragging.
- Code graph: layout no longer reruns on resize, hover hit testing runs once per frame, and a lost canvas context repaints on restore.
- The agent hook's command gate asks the running app over the single-instance
  mailbox instead of starting a `manvi serve` per Bash call: about 31 ms to
  about 10 ms median per call (release hook, loaded machine; see
  `docs/PERFORMANCE.md`). The app judges on its own hook-lane sidecar,
  isolated from the shared one; with no app, a slow or malformed answer, the
  hook judges the command itself as before, and never allows what that path
  would refuse. The mailbox's peer check now covers the connecting side too.

- Post a task's verification verdict to GitHub as the `devcouncil/verify` commit
  status for the verified commit, and optionally as a pull-request comment,
  through your own `gh` login (`gh api`; GitPulse never reads the token). Off
  for every repository until you turn it on, and only from a desktop command:
  no MCP tool posts. A verdict that was not recorded, could not run, did not
  settle, or covered a worktree with uncommitted changes posts `error`, never
  `success`; a verdict that cannot be tied to the commit posts nothing. Posts
  carry counts and criterion numbers only, never command output, environment,
  diff text or criterion text. A dry run shows what would be sent. The task
  sheet has a "Post verify result" action beside Verify: disabled until the
  repository has opted in (and while the setting cannot be read), and it asks
  before anything is sent. Every `gh` call it makes now passes the command gate
  and is recorded in the ledger like each other `gh` mutation, and runs through
  the one `gh` runner the GitHub actions use. The main window is granted the
  three `cmd_verify_status_*` commands the sheet calls (without the grant the
  app ACL refused them at runtime).
- A weekly `deep-checks.yml` workflow runs the lane-solver deep fuzz and the
  Go-backed repository-hygiene test, and a native PTY test now round-trips a
  real shell command on the macOS and Linux CI legs.
- Windows trust-gate tests: an admitted directory (and its ancestors) cannot be
  renamed or removed while the admission guard is held, and a junction is
  refused by the pin but resolved before admission.
- An agent's `done` that is held in review for lack of a passing verification
  now starts that verification itself (one per task and head, at most two at a
  time, off the MCP response path) and moves the card to done when Manvi's
  verdict is `passed` for the head and nobody has touched the card since.
  `failed`, `degraded` and a verification that could not run keep it in review,
  each recorded distinctly. Task details show the verdict chip with
  per-criterion results and a Verify action.
- Review Manvi's proposals. A **Proposals** panel beside the task board runs
  Manvi's repository gap scan and lists what it found with its evidence and its
  coverage (a capped or partial scan says so, with both numbers). Accept files
  the task in the inbox through the board's own intake, so the related-task
  check still applies and a double click files one card; Edit changes it first;
  Dismiss hides it for you. The task sheet gains **Suggest refinements**, which
  shows Manvi's acceptance criteria, splits and duplicate links as a diff and
  applies only what you select, at the revision you reviewed: a task that
  changed since is refused and re-read. Nothing Manvi proposes is applied
  automatically, and a sidecar that is down is an error, never an empty scan.

- **Task search filters and repository search.** The Tasks search box takes
  `is:bug`, `priority:high`, `status:open`, `repo:name`, `owner:`, `label:`,
  `severity:` and `due:` filters, with `-` to exclude; they filter the loaded
  cards and only the remaining words go to the store. Quick filters (Bugs,
  Urgent, Overdue, Unassigned, Open …), removable chips, a syntax panel, a
  Repository filter, and a navigator box that finds workspaces and
  repositories by name or path.
- Task checklists with a done state per item, and links between tasks
  (parent, blocks, related, duplicate of), edited in the task sheet and read
  from both ends in the agent brief.
- The archive's **Deleted** view restores a deleted task with its id, checked
  against the revision its deletion wrote.
- **Merge…** on the board's selection bar, running the same merge as
  `gitpulse_merge_tasks`.
- **Model for this launch** in a terminal handoff: model, effort and advisor
  for one attempt, recorded on the attempt and shown on its row. For Claude
  Code, model and advisor are chosen from its aliases (fable, opus, sonnet,
  haiku); other agents take a model id.
- **Board views: swimlanes, saved views and work-in-progress limits.** Lanes
  group cards by owner or first label on the board, and by status in the list.
  A board's current arrangement — layout, lanes, columns, card chips, filters
  and search — can be saved by name and put back with a click, and each column
  can carry an optional limit that marks it once the store's count for it goes
  over. Views and limits belong to one board: the global board, a workspace's
  or a repository's.
- **Missing checkouts are marked before you act.** Each registered
  repository's checkout is checked on the host when the board loads, on
  Refresh and when the window comes back; one that moved or was deleted is
  marked on its navigator row and on its tasks' cards before a launch or a
  relink, a check that could not run says so, and a repository known only by
  its remote is shown as Remote only and can be linked to a checkout.
- **Search file contents across the repository.** Code → Search (also in the
  palette and the View menu) runs `git grep` over the working tree — tracked
  and untracked files, never ignored ones — or over a revision. Results are
  capped, can be cancelled, and a capped, cut, timed-out or cancelled answer
  says it is partial and why instead of showing a count that looks complete.
- **Rename, move and delete from the file tree.** Tracked files move with a
  staged `git mv` and are deleted with `git rm` (restorable until you
  commit); untracked files are moved with a plain rename and removed with
  `git clean`, which the delete confirmation names as unrecoverable. Ignored
  files are never deleted. The doc-vault rename now goes through the same
  path, and every move or delete is judged by the policy gate before it runs.
- **Open, review and merge pull requests.** Each pull request expands to its
  description, size, CI and merge state, with Approve, Comment, Request
  changes and Merge; the panel can also open a new pull request from the
  current branch. Every action is confirmed first and says what it publishes
  where. A merge is pinned to the head commit you were shown, so a push after
  you looked makes gh refuse rather than merge it; opening a pull request
  never pushes.
- **Act on a reflog entry.** Create a branch at an entry, or reset the current
  branch to it. The reset confirmation lists the commits that would leave the
  branch and how many no other branch, tag or remote still holds, and it uses
  `git reset --keep`, so uncommitted work is never discarded.
- **Blame at a revision.** Each commit block in Blame can step to the file as
  it stood in that commit's parent — following a rename to the old path — to
  get past a reformat or move to the change that really wrote a line. Back and
  Working tree return; picking another file ends the walk.
- **An agent's question survives a reload.** What a session stands asking for
  is read once the page is listening, so a permission asked while the window
  reloaded is still shown, and typing an answer withdraws it.
- **Agents waiting on you show on the tray.** A session that needs an answer
  is counted with the same rule as the task pane, including a permission asked
  through the agent hook, and the menu-bar glyph names that count while the
  window is closed. A session that has finished is shown and is not counted.
- **Two agents in one worktree are no longer invisible.** Collision risk used
  to compare worktrees only, so two sessions editing one checkout read as
  `overlapping_files: 0`. `gitpulse_insights` now reports running Claude Code
  sessions (CLI and Desktop) per worktree path in `agents.live`, read from
  Claude Code's session registry with each pid checked against its birth
  time. `gitpulse_collision_risk`, the Work view and the session brief flag
  the dirty files of any worktree two live sessions share. Codex keeps no
  registry of running sessions, so it is reported as unknown rather than
  zero, and `sessions_ok` stays false while any kind cannot be seen.
- **Undo on the task board.** A move, bulk label, priority, owner, due date,
  reorder or archive offers Undo (and ⌘Z / Ctrl+Z) for a minute. The undo puts
  back each task's own previous values with a revision-checked write, so a
  task someone edited since is refused rather than reverted. A confirmed
  deletion is held for 12 seconds before anything is written — Undo in that
  window sends nothing, Delete now sends it at once — because the store never
  reuses a deleted task's id.
- **Bulk changes from the selection bar.** Change… opens status, labels,
  priority, owner and due date for the whole selection, beside Archive and
  Delete.
- **A keyboard-operable board and list.** Up/Down, Home and End move between
  cards; Shift+Up/Down extends the selection; X selects without a modifier;
  Alt+Up/Down moves a card within its column. A selected card says so to a
  screen reader, and the list layout is a labelled group.
- **Workspaces can be reordered and imported.** Move up/down (or
  Alt+Up/Down on a workspace) stores its position, so the order survives a
  restart. Import turns the repository tab strip's named groups into
  workspaces, skipping a group whose name a workspace already has.
- **Relink a repository whose checkout moved.** A moved or re-cloned
  checkout resolves to a new git identity and used to register as a second,
  empty repository. Relink points the original record at the new folder and
  keeps its id, so its tasks, memberships, runs and history stay attached;
  an empty record the new folder had already registered is folded in, and a
  copy with work of its own is never merged. Needs dc-store's new
  `repositories.relink`.
- **The home workspace is editable** in the task sheet; it could only be set
  when a task was created.
- **Agents can merge duplicate board tasks.** `gitpulse_merge_tasks` folds up
  to 25 tasks into one that stays: a `## Merged from …` section per task in its
  description, the union of their acceptance criteria and labels, and the most
  urgent priority, highest severity and earliest due date among them. The
  merged tasks are then deleted with the reason and the target in their
  history, each only at the revision that was copied, so an edit made
  mid-merge is copied again rather than lost. An interrupted merge reports
  what it finished and is completed by running it again. Like
  `gitpulse_delete_task` it is a destructive write (`destructiveHint: true`),
  behind the repository trust gate, with no unmerge over MCP.

- **Agents group work instead of filing a card per finding.**
  `gitpulse_add_task` refuses a new task with `related_tasks_exist` while the
  repository has open tasks that look like the same work, and lists them. The
  agent folds its work into one — `overwrite: true` now also takes a board
  `item_id`, so a card the person made can be extended — or names every listed
  task in `reviewed_related` to say its task is separate. The gitpulse-tasks
  skill, the tool description and the server instructions tell agents to read
  the board and group findings by concern first. Overwrites and `tasks/`
  imports are not gated.
- **Agents can delete a board task.** `gitpulse_delete_task` on the GitPulse
  MCP server removes a card through the board's own `items.delete`, by its
  filed `task_id` or its board `item_id`, with a required reason that is
  appended to the task's logs first and so stays in its history. It honours
  `expected_revision`, answers `unchanged` for a task already deleted, refuses
  another repository's task and a task linked to other repositories too, and
  needs the repository to be trusted. *Security impact:* this is the first
  destructive write an agent has on the board, annotated `destructiveHint:
  true`. The delete is soft — the row and its revisions stay in the profile and
  the id is never reused — but there is no undelete over MCP.
- **Stacked worktree tabs.** Every checkout of one repository — the primary
  checkout and its worktrees, agent worktrees included — now shares one tab
  with a switcher instead of taking a tab each, so five agent worktrees no
  longer push every other repository off the strip. The tab carries the
  combined uncommitted, conflict and terminal badges of all its checkouts.
  Stacks can be unfolded in place, are turned off under Settings → Layout, and
  respect your own groups. Membership is read from Git's common directory by
  the backend (`ResolvedRepo.common_dir`), so a checkout it cannot read stands
  alone rather than joining a guess.
- **Choose each agent's model.** Settings → Agents → Agent models sets the
  model each agent starts with, for task attempts and new agent tabs alike;
  empty keeps the CLI's own choice. Claude Code takes a model, an effort level,
  up to four fallback models and an advisor model; Antigravity a model and an
  effort level; Codex and Grok a model. A task attempt checks that the
  installed CLI advertises each control before starting. The fields suggest
  names: Antigravity's **List models** asks `agy models` only when you press
  it, and Claude Code offers its aliases plus the models your settings name.
  Managed sessions keep the CLI's own model.
- **Dead-branch cleanup.** Scan local and remote branches for age, protection,
  work-in-progress names, ancestry merges, and squash or rebase merges
  (`git merge-tree`). Cleaning writes a restorable tip backup first and
  records it in the ledger. Restore puts those tips back.
- **Secrets panel.** An optional Kingfisher scan for the Insights Secrets
  section. Findings keep rule, path, and line only. Secret-bearing fields are
  dropped, stdout is not logged, and a missed or truncated scan is reported
  as not clean.
- **Secrets shows where each finding lives.** Rows are repo-relative and
  located against Git — `.git` metadata, tracked, untracked, nested
  repository, ignored — sorted with the actionable ones first, so a token in
  committed source no longer sits among build output. Location chips filter
  the list, rows holding the same value are marked, each row can be revealed
  in the file manager, and the panel states what the scan covers (working
  tree only, the file-size limit, symlinks, inline ignores). The header shows
  the scan's age, and a result older than five minutes refreshes on reopen.
- **Worktree copy-on-write cache sync.** Missing build caches (`node_modules`,
  `target`, `.venv`, and the other standard cache directories) can be cloned
  from the anchor checkout with APFS clonefile, Linux `FICLONE`, or a bounded
  copy when copy-on-write is unavailable.
- **Worktree routes.** When portless is running, a worktree is matched to its
  named localhost URL. Otherwise the worktree gets a stable port derived from
  its name.
- **Worktree lifecycle hooks.** Trusted repositories can declare
  `post_create`, `pre_merge`, and `post_merge` commands in
  `.gitpulse/hooks.toml`. Untrusted checkouts refuse to run them.
- **Symbol-level collision notes.** After the path collision scan names an
  overlapping file, DevMap symbol spans say whether the two sides touch the
  same symbol or only the same file. A missing or stale index stays a
  file-level notice.
- **Diff symbol groups.** Unified-diff hunks can be grouped under the symbols
  declared in that file.
- **Supply-chain parsers** for `cargo deny` SARIF and `cargo crev` JSONL,
  reported next to `cargo audit` in dependency health.
- **On-device commit phrasing from patch brief.** Structured factual commit briefs
  classified directly from the patch (type, scope, subject), with fallback to
  on-device Apple Intelligence for subject phrasing, or pure patch-based draft
  when no model is running.
- **Coloured repository tabs and tab groups.** A tab can carry its own colour,
  and a group can carry one that its tabs inherit when they have none.
  Colours persist with the workspace, survive restore, and are named in the
  tab bar's accessible labels, including when a colour is inherited.
- **Notices stack into one pile.** Two or more toasts, or attention-inbox
  notices, collapse to one card with at most two edges showing behind it,
  expandable to every loaded card; the toggle says how many unread notices
  the pile holds. A missing or invalid count draws nothing rather than one
  notice.
- **Terminals report what they are running.** A live session's foreground
  program, whether it is a job under the shell, and its working directory are
  readable, and a new terminal can start in a chosen directory.
- **Coverage guidance where there is room for it.** With no coverage files,
  the wide pane carries one card per language family: why it cannot run, an
  artifact it found but skipped and why, the setup and generate commands, one
  Run button, and the report shapes it reads. Only the family actually
  running says "Running…".
- **Health can send a coding agent a bounded prompt.** Dependencies,
  coverage, secrets and storage each have a prompt that states what was
  measured and what was not, so a missing scan is not described as clean.
  Paths and report text are escaped, and the prompt stays within the
  terminal's argument limit.

### Changed

- Re-vendored DevCouncil at `8229de20` (wave 6): the `devmap-*`, `dc-store`, `dc-redact`, `dc-glob` and `dc-proc` crates, and the shared contracts (`lease.schema.md`, `verdict.schema.json`, `CHECKSUMS`). `devmap-query` now links `dc-glob` (already vendored; `Cargo.lock` gains the edge); `dc-evidence` and `dc-sparse-encode` (and its git-pinned `tessl`) are not part of GitPulse's closure. A map built by the new devmap is store schema 27, and the devmap-store now refuses any store that carries a trigger. Re-vendored again at `9add99c2` (`a6b5e815`): `devmap-extract`'s Swift scope self-lookup recursion fix only.
- A task whose planned file declares an `allowed_change` outside `create`, `modify`, `delete`, `read_only` is now an unreadable scope (the Go decoder refuses the whole task), reported through the same broken-scope path as damaged JSON instead of being read as a plain path. GitPulse writes no such value anywhere.
- A failed `devmap ... --json` run (doctor, status, preview, integrate, build, live refresh, the index sweep and the map pane) now reports DevMap's own `{"error": ...}` envelope from stdout. Under `--json` stderr is empty for exactly the failures that have a reason, so the reason used to be replaced by "exited N".

- Workbench store at scale (dc-store re-vendored from DevCouncil `40b6bbbf`):
  finding a repository by identity and reading a task's last revision are one
  store request each (they paged 23 and 25 times at 5,000 repositories and
  5,000 revisions, and failed past 10,000), a request receipt no longer copies
  the record body, `events.list` and `items.history` bound their per-page count
  (`total_exact` says when `total` is a floor), and a newly created profile is
  `auto_vacuum=INCREMENTAL` so `store.compact` gives pages back. A profile that
  already exists keeps its size until a full `VACUUM`. The workbench profile is now schema 13 (short receipts: a schema 12 host refuses it with `schema_unsupported`); the upgrade runs on the first write, after the backup, as for earlier schemas.

- **The task profile's schema moves only when the desktop app moves it.**
  The app upgrades an older profile once, after dc-store's own backup
  (`<profile>.pre-schema-<n>.bak`) and before the first read, and a failed
  upgrade is returned to the caller, logged and listed in Diagnostics. The MCP
  server's handles refuse upgrades (`schema_upgrade_required`), so an older or
  newer server never migrates a profile the app and Manvi share. Manvi's own
  `schema_upgrade_required` is shown as what to do. Task views and scopes open
  the repository store read-only and judge leases without sweeping them: a
  lapsed lease is no longer rewritten by looking at it, and a lease whose
  expiry cannot be read is listed with that text (`expiry_error`) instead of
  failing the list.
- **Task writes are safer to repeat.** `gitpulse_complete_task` and
  `gitpulse_delete_task` take an optional `request_id`, which the store keys its
  receipts by, so a call whose answer was lost can be sent again. A delete the
  caller allowed with `even_if_running` carries that to the store, which now
  refuses a delete under a live run inside its own transaction. `gitpulse_add_task`
  files a new task only against the board it scanned for related work: the write
  names the scan's sequence, and a board that changed in between is scanned
  again once, then reported as `board_changed`.
- The profile is compacted once a day: the host runs dc-store's `store.compact`
  (expired receipts, events and revisions, a bounded number per pass) from its
  existing background loop, off the UI thread, never beside itself, never
  creating a profile. The last attempt is stamped beside the profile, so a
  restart does not start another window and a failure is logged and retried next
  window. The log line carries deleted, eligible and truncated per table.
- Accepting a refinement's splits runs the board's related-task check on each
  split title. A split that looks like open work holds the whole accept, and the
  sheet offers "They are separate: apply anyway". DevCouncil is re-vendored at
  `c0bc26d5` and the serve contract refreshed from Manvi's `work.store.compact`.
- DevCouncil is re-vendored at `acb5e3b9`: dc-store workbench schema 12 (refinement
  proposals, an `acceptance_criteria` lock) and `dc-glob`. A profile that
  Manvi's dc-store has taken to 12 is refused by a GitPulse built at 11, so the
  installer now requires a `dcstore` that reports schema 12. Suggest
  refinements now accepts through the proposal Manvi stored (parts chosen
  against the proposal and task revisions reviewed; each accepted split is a new
  inbox task with an id the host makes), and the Map panel says when a
  workspace's link scan could not read part of it.
- The profile worker's per-call timeout now comes from Manvi's `hello`
  (`op_limits`: the lane and server-side deadline of each op) plus a 5 s margin,
  clamped to 15 minutes, instead of a hard-coded table. Against an older Manvi
  that advertises nothing the built-in table still applies, and a log line says
  so. The vendored `contracts/serve.ops.schema.json` is refreshed for it and for
  the repository roots Manvi's `devmap.*`, refine and scan ops now require
  (`E_BAD_ROOT` otherwise); GitPulse sends none of those ops today.
- **The update check announces releases, not tags.** `git ls-remote --tags`
  only says a tag exists, and the release workflow runs for many minutes after
  a tag is pushed and may never publish, so a `vX.Y.Z` pushed early (or a
  mistaken `v9.0.0`) was announced to every user. A tag newer than the running
  build is now announced only once its release is published, confirmed by one
  bounded `HEAD` of the release's checksum asset (a draft's assets are not
  public); at most five tags are probed, a check that cannot be made fails the
  check rather than guessing, and a tag with no release is not announced.
- **`gitpulse-mcp` answers an unknown protocol version with the newest it
  supports.** A client asking for a revision the binary does not list (such as
  `2025-06-18`) used to be answered with the oldest, `2024-11-05`, under which
  `outputSchema` and `structuredContent` may be ignored. The lifecycle
  specification says the answer SHOULD be the latest the server supports.
- The MCP output-schema contract test now validates every advertised tool,
  the task-board writers included, and fails a tool whose calls all errored
  instead of skipping it. The thirteen tools that declare only
  `{"type":"object"}` are named in an explicit allow-list with a reason each,
  and the list cannot go stale.
- **The Rust tests run in a hermetic environment.** Every test process now
  starts in a per-process temporary home with its own git configuration, so a
  developer's `core.hooksPath`, `init.defaultBranch`, `~/.claude` sessions,
  repository-trust store and `tools.json` can no longer decide whether the suite
  passes (and fixture repositories are no longer granted trust in the real
  store). There is one environment lock instead of six, enforced by the type
  `bind_env` takes; raw `set_var` is refused outside
  `src/test_support/env.rs`; every wall-clock limit goes through
  `coverage_relaxed` (Rust) or `wallClockBudget` (TypeScript). The Rust suite now
  also runs on 8 threads in a separate workflow (`test-parallel.yml`); the serial
  gate in `ci.yml` is unchanged.
- **A runaway test process is stopped.** Test processes sample the operating
  system's own write counter and abort with a message when one averages more
  than 40 MiB/s over 30 s or writes more than 8 GiB, a guard added after a
  `gitpulse_lib` test binary was reported writing 549.8 GiB in 90 minutes.
  `node scripts/test-disk-writes.mjs` attributes bytes to single tests and fails
  any over a budget.
- The coverage floors are less generous. `graphStore.ts` and `repoMetrics.ts`
  count again, each remaining exclusion names an owner and a review date (a
  passed date fails `scripts/coverage-exclusions-contract.test.ts`), and the
  function floor has a margin of over one point instead of 0.05. The coverage
  workflow now reports Rust branch coverage (nightly `--branch`); it is reported,
  not gated, until a floor has been measured.
- **The task-scope fence covers argument-writing commands.** With DevCouncil
  `ec26e906` in the harness (Manvi `hx/wave2` or later), `rm`, `truncate`,
  `touch`, `dd of=`, `perl -i`, `install`, `ln`, `rsync` and `patch FILE` against
  a plan that excludes the file are refused as `scope.unplanned`, and a write
  whose target is not in the command (`git apply`, `xargs`, `find -exec`) is
  refused as `command.substitution` while a scope is bound. GitPulse still
  runs no parser of its own: the hook forwards every command verbatim with the
  bound scope, and a test proves each one arrives. The real-harness fence test
  now asserts the refusals against a Manvi built from `hx/wave2`. Escaped
  descendants and second-profile agents stay documented as outside what a hook
  can judge.
- **`gitpulse-hook` correctness.** The hook now takes down any `git` or harness
  child a check abandoned at its deadline before it exits (a stalled `git
  status` used to outlive it and could hold `.git/index.lock`); one 8 s
  deadline starts when the process does and every wait is cut to what is left,
  so a late stdin no longer adds up to the host's 10 s timeout and drops the
  decision; the collision verdict is computed for the file being edited rather
  than the first overlapping file; a file touched in another worktree on
  different symbols (or with a stale index) informs the agent through
  additional context instead of asking, which a launched agent turned into a
  refused edit; a Cursor deny or ask is shown as a warning instead of looking
  like a clean pass; and the `MultiEdit` tool the guard judges is now in the
  plugin's matcher, with a test that keeps the two lists equal. Security
  impact: the guard now also covers `MultiEdit` and no longer leaves orphans;
  the disjoint-symbol case stops asking, which narrows nothing that was
  blocking a real conflict (shared-symbol and file-level overlaps still ask).
- **A released app's safety hooks and MCP server now resolve, and a hook that
  cannot launch no longer fails open.** The plugin's manifests name bare
  `gitpulse-hook` / `gitpulse-mcp`, which only a developer's `mcp:install`
  puts on PATH, and a host runs the tool call anyway when a hook cannot start.
  Settings now resolves both binaries beside the app, says `not reachable`
  when `gitpulse-hook` is missing and when either is not on PATH, and copies
  `.mcp.json` and a new `hooks.json` built from the resolved absolute paths.
  In the copied hooks the collision guard and command gate refuse the call
  (exit status 2, reason on stderr) when the binary is missing, and session
  start tells the agent the hooks are off. Security impact: this narrows what
  proceeds without a gate (a missing gate now blocks instead of passing); it
  grants nothing. The plugin's own static `hooks/hooks.json` keeps its
  portable bare names.
- **Repository hooks need your approval.** `.gitpulse/hooks.json` and
  `hooks.toml` come from the working tree, so a pulled branch or a compromised
  agent could write shell commands that GitPulse then ran on every agent
  launch, worktree add and merge. They now run only after you approve the
  exact file text (the Worktrees panel shows it); any edit asks again. Each
  command goes through the command gate and the ledger before it runs, "Run
  repository hooks" is its own option and off by default (split from "Share
  build caches"), a file that does not parse is an error instead of falling
  back to the other format, and TOML commands containing commas are no longer
  cut apart. Unapproved hooks are skipped with a notice, never run. Security
  impact: this narrows what repository content can execute; nothing widens.

- CI now fails when a vendored crate is edited in this repository, through the
  new `bun run check:vendor-edits` (`vendor-crates.mjs --check --allow-drift`),
  which `ci:local` runs too. Upstream drift is still printed but never fails a
  gate: DevCouncil commits land independently, so bare `vendor:check` stays the
  check to run right after `bun run vendor`.
- An agent's `gitpulse_complete_task(done)` no longer takes its own word. The
  task lands in `done` only when Manvi's `work.verify.task` stored a settled
  `passed` verdict for the head its worktree is at now; with no record, a
  `failed` or `degraded` one, one still running, one for an older head or
  another task or repository, or an evidence store that cannot be read, it
  lands in `review` with the reason in the task's history
  (`held_for_review: true` in the reply). A passed verdict is attached to the
  history ahead of the agent's summary. A person moving a card is unaffected.
  Security impact: this narrows what an agent can do (it can no longer
  self-certify done); nothing widens, and the check fails closed.
- The profile worker may now call `work.verify.task` and `work.verify.get`
  (host methods `verifications.start` and `verifications.get`), which only name
  the work to judge; no command or criteria travel in the request.
- **Less background work while you type and while the window idles.** A
  commit-message keystroke or status poll no longer re-runs code-impact
  queries, re-lists every file in the tree, re-walks a file's history,
  refetches provenance or markdown backlinks, or rescans dead branches
  (which also reset the cleanup selection); those refresh when the
  repository, selection, staged paths or HEAD change. Dragging the terminal
  dock writes preferences once on release instead of every frame, an
  unrelated preference change no longer resets the graph's tile cache or
  native zoom, and the Agents clock stops while the window is hidden.
- **Fewer spawns and faster ledger reads.** The ledger's foreign-repository
  check uses index seeks instead of scanning every event on each gated
  action and agent hook; dead-branch scans and cleans read the worktree list
  once rather than once per branch; the update check, persisted log and MCP
  info no longer block the interface thread or a shared runtime worker.
- **Ranked task search on one shared parser.** The Tasks board, the archive dock
  and the navigator's find box keep one search language (`taskQuery.ts`), which
  now also reads `"phrases"`, `OR` between words, and comma lists for any of
  several values (`label:ui,ci`), and reports a stray `OR` or an unknown
  `todo:fix` instead of dropping it. A search or Filters choice reads one
  candidate set for the board (200 at a time, **Load more tasks** up to 2,000)
  plus one full-text read for the most selective word, so filters reach every
  task rather than the loaded column pages and descriptions still match. Words
  are ranked locally — word forms, related software terms, parts of words and
  close spellings, weighted by field and rarity — with **Relevance** or **Board
  order**; dragging and keyboard reordering are off under Relevance. A line
  under the search says what was read and never lets a partial answer read as
  complete, cards say why they matched when it is not obvious, and the search
  box completes filter names and values. Lexical ranking, not embeddings.

- **More than 24 repositories can be open at once.** Opening a twenty-fifth
  used to be refused with "Too many open repositories (max 24)", because every
  tab held one of 24 native file watches. Tabs and watches are now separate:
  a workspace holds up to 1000 repositories, and the 24 used most recently are
  watched live. The rest are *parked* — dimmed on the strip, "Paused" in the
  status bar and fleet, counts hidden in the menu — and are read in full and
  watched again when you open them. Restoring a large workspace reads only the
  watched repositories, so it no longer slows with every tab you keep open.
- The Open Repositories menu keeps the current repository listed past its 64
  rows and says how many more are open in the tab bar.
- The fleet view says when its 64-repository sweep limit, not the clock, left
  rows unscanned, instead of suggesting a refresh that would reach the same
  ones.


- Archived is its own flag, independent of status (dc-store schema 11).
  Finishing a task leaves it in Done; Archive files a task away from any column
  and Restore brings it back with its status unchanged. Upgrading a profile
  archives every task that was Done, keeping when it was completed.
- The archive lists most recently completed first and refreshes its loaded
  pages in place after a change.
- A merge whose source's delete fails after its reason is recorded now reports
  a partial merge naming that source, not a bare error.
- **The shared contracts are vendored, not hand-copied.** `contracts/` is
  refreshed from DevCouncil's `backend/contracts` by `vendor-crates.mjs`
  (`--contracts` for just those files), and `vendor:check` reports drift
  against DevCouncil. The old CHECKSUMS test hashed the copy against itself
  and passed while it was stale. `verdict_json` is now described as the
  `PolicyVerdict` projection the ledger actually stores, and a test holds
  `LedgerEvent` and every `PolicyStatus` to that schema.
- **Agents leave running and locked work alone.** `gitpulse_delete_task` and
  `gitpulse_merge_tasks` refuse a task another agent may still be working on
  (`task_in_use`) unless told the running agent is the caller, and
  `gitpulse_add_task` with `overwrite` refuses to change a title or
  description the person locked (`field_locked`).
- **A deleted task says where it went.** Reading or completing a task that
  was deleted or merged answers `task_deleted` with its reason, or
  `task_merged` with the task it was merged into, instead of `not_found`.
- **Branch churn survives a restart.** The per-branch line counts were
  measured again for every branch on every launch. They are now kept in
  `churn.v1.sqlite` in the platform cache directory. Each answer is keyed on
  everything besides its two commits that can change a diff: the diff
  config, replace refs, `shallow`, `info/grafts`, the attributes files
  outside the worktree, and the git version. A move of the default branch
  still measures every branch again.
- **A branch's churn is measured with that branch's own `.gitattributes`.**
  It used to read the checked-out worktree's, so an uncommitted attributes
  edit changed the numbers shown for every other branch. A git that rejects
  `--attr-source` measures churn as before and keeps it in memory only.

- **Every agent handoff carries the same agent guidance.** A task's brief now
  opens with an `## Agent guidance` section from the task store — read the
  repository's own instructions first, orient with GitPulse, DevMap and
  DevCouncil and treat an unavailable answer as a gap, fix root causes with a
  test that fails first, never report a check that could not run as passed —
  so a clipboard copy, a terminal launch, a managed run and `gitpulse_get_task`
  all say the same thing, and each run records it. A task made from an issue
  no longer stores its own narrower workflow block.
- **Launching an agent keeps you on the task.** Starting an agent from a task
  sheet, or from a board card's Send to agent, no longer switches to the
  repository and opens its terminal dock — which closed the sheet you
  launched from. The agent starts in the background. The launch toast and the
  task's Agents pane each offer Show terminal for when you want to watch it.
- **The task sheet's Agent tab is now Agents.** It leads with the attempts
  working now, each showing what its terminal is doing in this window:
  running, starting, waiting for a free terminal session, or not connected.
  Show terminal, Stop agent (asked first, as the tab's × asks), and a resumed
  conversation listed under the attempt it continues. Ended attempts follow,
  under History. The tab's badge counts the attempts working now, not the
  whole history.
- **Every agent on a task, at a glance.** The Agents pane lists all the
  attempts working on the task — read apart from the history, so an old one
  is never paged off — most urgent first. Each line says what its agent last
  told you (needs your permission or input, asking a question, finished,
  stopped on an error, with what it asked), what it calls itself, and when it
  last printed — "Output 4s ago", "Quiet for 3m", never "working" or "stuck",
  which output cannot tell. Its checkout's uncommitted file count shows when
  GitPulse has read it, and a managed attempt says how many requests wait for
  you. The summary and the tab's badge count the agents that need you. An
  agent still running after the window reloaded, whose terminal is not on
  screen, says what it asked too.
- **Board cards show the agents working on them.** A card carries how many
  agents are working on its task, amber with "1 needs you" when one is asking
  for you — judged exactly as the task's Agents pane judges it. The board
  reads while an agent works and when a task changes; if it cannot read, it
  says so and marks no card rather than keep old marks.
- Permission modes in the handoff use the same names and descriptions as
  Settings → Agents.
- **Next/previous tab and the number keys follow the strip as drawn.** A
  folded stack is one stop, and a group's tabs are visited where the group is
  drawn. Moving, dragging and dropping a tab plan against the drawn strip too,
  so a move can no longer swap with a tab you cannot see.
- **A worktree opened while its repository is open lands next to it**, not at
  the far end of the strip. Restoring a workspace keeps its saved order.
- **Markdown is rendered by MarkDev's module crates and HTML renderer.** The
  single vendored `markdev` crate is replaced by `markdev-md`,
  `markdev-highlight`, `markdev-html` and `markdev-vault`. Relative pictures
  are read only from inside the note's repository, rendered ids are
  namespaced, every link is handled by GitPulse rather than navigating the
  window, and the content security policy admits `https` pictures (README
  badges) and nothing else remote.
- **Bun replaces npm for installs and package scripts** (`packageManager`
  Bun 1.4.2, `bun.lock` replaces `package-lock.json`). Vite, Vitest and
  svelte-check still run on Node. A `bun-audit` workflow takes over the npm
  advisory check, and every workflow, hook, devcontainer and guide names Bun.
- **Background windows stop their timers.** The status poll, enhancement
  refresh, task-run polling, hygiene and cleaner refreshes, Manvi operations
  and the status popover stop entirely while the window is hidden or
  unfocused, instead of waking the renderer every period to return early, and
  stretch their next run when the event loop is already behind.
- **Vendored DevCouncil crates now name a reachable commit.** `VENDOR.json`
  recorded `c55d479`, a DevCouncil commit that was never pushed, and the
  vendored `devmap-store` carried `latest_symbols_for_file` (behind
  `cmd_codeintel_symbols_for_file`) that DevCouncil did not have. That code
  landed upstream in bharathvbcr/DevCouncil#14 and the crates are re-vendored
  from it (`4efeecf`), bringing DevMap store schema 23 and LSP resolution
  tiers. That commit also brings DevCouncil's bounded LSP client
  (`devmap-resolve`, with its `dc-proc` session helpers), so every wait on a
  language server has a deadline, and its Windows fixes in `devmap-extract`,
  `devmap-query` and `devmap-store` (file identity checks, native path
  validation, sharing-violation retries, and serialised store opens so
  concurrent opens cannot livelock on the WAL index). The crates'
  `package.version` is now DevCouncil's `1.3.5`.
- **Policy decisions go through the Gusset engine.** DevCouncil is pinned at
  `3b58dd7` and gusset at `92c2056`; an engine that cannot answer denies. The
  verdict schema is synced from Manvi, adding the hard `command.directory_change`,
  `path.secret_read` and engine-unavailable rules. A new `gusset-check`
  command and CI job exercise the linked engine; without it the check exits
  "could not run", never success.
- **Tauri 2.12.1.** The ported Tauri crates move to the `tauri-v2.12.1` tag
  with WRY 0.57, Muda 0.20 and tray-icon 0.25, and the opener and autostart
  plugins to 2.7, matching the JavaScript packages: `@tauri-apps/api` and
  `@tauri-apps/cli` 2.12, `@tauri-apps/plugin-autostart` and `plugin-opener`
  2.7. `tauri build` refuses an npm package and its crate on different minor
  releases, so a test now checks every such pair from both lockfiles. The
  GTK 3 port carries over unchanged, and Muda's local lint allow is retired
  because 0.20 no longer needs it.
- **Dependency updates.** JavaScript: lucide, vite-plugin-svelte, Vite,
  Vitest and its coverage, and `@types/node`. CI: `actions/setup-go` 7.
- **CI can run by hand on a branch**, a failing browser harness names its
  failing checks in a GitHub annotation, and `--all` runs every harness
  before failing instead of stopping at the first.

### Fixed

- Host load in the installed app: the status bar and Health → Host load called four commands the main window was never granted, so every call failed "not allowed by ACL". `cmd_host_load_status`, `cmd_host_load_settings`, `cmd_host_load_settings_save` and `cmd_host_load_terminate_orphan` are now granted. Terminate now also needs a Yes in a native dialog that page script cannot answer, and the process is re-checked after the dialog closes as well as before it. See `docs/LOAD_GOVERNOR.md` → Orphans for the security impact.
- The host-load sampler runs under the supervisor (`Policy::RESTART`). A tick that panics no longer ends the thread and leaves the last pulse standing as though it were current. A sampler that keeps panicking stops visibly in Diagnostics. A sampler stopped during a restart backoff waits out that backoff (1 s, doubling to 60 s) before it joins.

- `bun run gusset:check` runs from a linked worktree under `.claude/worktrees/<name>`. It used to exit 2 there, because `go/go.mod`'s `../../DevCouncil` and `../../gusset` replaces point inside `.claude/`. It now finds the checkouts the way `vendor-crates.mjs` does (`GITPULSE_DEVCOUNCIL_ROOT` / `GITPULSE_GUSSET_ROOT`, then ancestors, then the canonical checkout's siblings) and, only when they are not where go.mod points, hands them to go through a temporary `go.work` whose replaces take precedence.
- `gitpulse-mcp` `devmap_neighbors` no longer fails every call with "data must be object": it answers the `CodeintelResponse` envelope (`source_freshness`, `available`/`reason`, `total`/`shown`/`truncated`, `walk_incomplete`). `depth` and `min_confidence` were advertised but hardcoded to 10 and 0.0 in `devmap_neighbors`, `devmap_impact`, `devmap_trace`, `devmap_explore` and `devmap_affected_tests`; they now reach the walk through one `WalkBounds` and an out-of-range value is refused, not clamped. `devmap_dependencies` reads one file's direct edges, so it drops the no-op `depth` and gains `min_confidence`. `devmap_trace` declares the `min_rung` it reads. All eleven DevMap tools now declare typed `outputSchema`s, and the contract tests run each of them and require every declared argument to be read and every read argument to be declared.

- Windows: `git worktree add` and `remove` are given an ordinary `C:\...` path rather than the canonical `\\?\C:\...` one git rejects, so a managed attempt's worktree can be created, reused and reclaimed; a task brief that is a directory or a link is refused as "not a regular file" instead of an access error or a followed link; the vendoring manifest records `/`-separated origin paths on every platform. Linux: closing an idle shell hangs up its jobs under bash, and a process ID past `pid_t` is reported unknown rather than gone.
- Multi-module Maven and Gradle builds: each module's own JaCoCo report
  (`<module>/target/site/jacoco/jacoco.xml`, `<module>/build/reports/jacoco/...`)
  is found and resolved against that module's sources; modules past 128 mark the
  scan capped. The Health view, its vulnerabilities facet and the text report
  show the audit census ("N of M audited; not audited: ..."), and the coverage
  report names the stale, unresolved and past-end-of-file data an artifact
  dropped from its totals.
- AI replies: an orphan `</think>` (templates that open the tag in the prompt) now drops the reasoning before it and keeps the answer after it, and a reply that ends inside its reasoning reports "the model's reply ended inside its reasoning; no answer was produced" instead of a generic empty reply.
- Secrets scan: a refused envelope version no longer replaces a valid probed one (the refusal is reported as `kingfisher_version_rejected`), and a finding without a line carries no line (`null`) rather than line 0.
- Task board: a refresh after any write keeps the pages a reader loaded (columns and navigator) instead of snapping back to page one; moving a card to the bottom of a paged column reads the column to its end first, so the card is not hidden after reload; overlapping catalog reads no longer land out of order.
- Archive and Attention inbox keep their pages and selection across a window blur; closing a tab through any of the three close routes now forgets every per-tab record and the harness journal cache.
- One shared `workbench-changed` subscription: each write refreshes each surface once (a repeated sequence and the watcher's echo of an in-process write are dropped), the inbox re-reads only when enhancement status really changes, and a failed listener is reported on every surface.
- Backend calls can now be bounded: `invoke` takes a deadline and an abort
  signal, a timeout is a distinct `DeadlineError`, and the GitHub context, runs
  and workflows reads time out with a message instead of a spinner that never
  ends. The five separate timeout helpers are replaced by one. A switched-away
  repository's Overview load no longer holds up the new one.
- A failed read no longer looks like an empty or successful one: issue import
  refuses while the task list is unread, a failed diff shows its own error with
  a retry (and no longer disables Review changes or keeps the previous file's
  diff), quick commit picks end on the last pick, Launch at login shows
  "unknown" instead of Off, branch stats no longer revert a newer branch list,
  an unreadable checkout-holder list forces a worktree, sticky error toasts
  outlive other toasts, a failed notification read can be dismissed, and a typed
  answer withdraws the session alert.
- The local-model client now tries every address `localhost` resolves to (an
  IPv4-only Ollama was refused when `::1` came first), treats a chunked reply
  cut off before its last chunk as an error, and reports non-text reply
  content instead of an unexplained empty one. Suggested branch names pass the
  app's ref-name validation, and the branch-name prompt reads a capped diff
  that names untracked files.
- The staged patch reaches Lappi as git's exact bytes rather than a lossy
  UTF-8 decode.
- A Markdown link to `other.md#section` opens that section, and a footnote
  whose label matches a heading no longer shares its id.

- Checks that could not run no longer read as clean. A task whose scope JSON is
  unreadable is a broken scope (not "nothing forbidden"); govulncheck killed
  mid-stream or silent, a cargo-audit document with no vulnerabilities list or a
  mismatched count, and any scanner that exits 0 with no output are issues and
  are not counted as run; RustSec CVSS vectors are scored (critical/low) and a
  missing score is `unknown`, not `high`. Every multi-command git action folds
  all of its verdicts, conflict save's file verdict included. A log-lock timeout
  drops one line instead of silencing the sink. `tools.json` is written under a
  writer and file lock, atomically, reloads when edited by hand, and a failed
  save of an installed tool's path is reported. Preview debounce claims its slot
  atomically and evicts expired ones.
- The dependency audit's "complete" now compares audited against found targets
  (`audit_coverage`): a nested `package-lock.json` is audited on its own,
  workspace members use their root's lockfile, `uv.lock`/`poetry.lock`/
  `pyproject.toml`-only Python and ecosystems with no scanner are reported as
  not audited, empty cargo-crev output is not a run, and `engines.node` ranges
  compare full versions (`>=18 < 20`, `< 20`, `>18.5.0`).
- Coverage maps JaCoCo and Cobertura hits onto Maven/Gradle sources and applies
  Cobertura `<source>` roots, resolves a nested report against its own module,
  refuses single-component suffix matches, leaves unmatched paths out of the
  totals (counted per artifact as `unresolved_files`), drops hits from files
  edited after the report was written and lines past end of file, and reads
  SimpleCov (`.resultset.json`, JSON formatter) for Ruby.
- **Store reliability.** The ledger no longer caches a failed open for the
  process lifetime, holds one lock per repository instead of one for every
  repository across its IO, reopens a database whose `.devcouncil/` was deleted,
  takes an IMMEDIATE transaction for every multi-statement write (fleet metrics,
  languages and history are one), and validates action names against the event
  schema. `gitpulse_status`, `gitpulse_ledger_events` and the ledger resource
  open the ledger read-only (no DDL, no chmod, no legacy consolidation); the
  resource pages like the tool, returns `next_cursor`, and `truncated` is exact.
  URL userinfo that is a bare token, or a password containing `/` or `@`, is
  redacted. Reflog catch-up dedups with one indexed query against redacted
  identities and stops when it cannot read what is recorded. The instance
  mailbox releases a handler's slot even when the handler panics.
  Security impact: redaction only removes more; binding resolution still
  enforces a legacy sibling binding, now through a read-only connection.
- **Profile durability.** Repository-trust grant, revoke and migration take one
  directory lock and move records with a no-replace link, closing a window in
  which a migration could undo a revoke (no access widened). The churn cache
  deletes its database only when it is not a database or is corrupt, not on a
  transient busy error. Startup re-registers a hygiene or launch-at-login
  LaunchAgent that still starts a moved or replaced app (never a translocated
  path). DevCouncil's dc-store now upgrades the workbench profile only on a
  write and after an online backup; this lands here when that change is
  re-vendored.
- **Task MCP retries.** `gitpulse_complete_task`, `gitpulse_delete_task` and
  `gitpulse_merge_tasks` recognise their own earlier work before comparing
  `expected_revision`, so an identical retry is `unchanged` and an interrupted
  delete or merge (including one started from the board) finishes. A task with
  more than 25 related open tasks can be filed: `reviewed_related` takes up to
  500 ids and a refusal names 25 at a time. A server timeout says the work may
  still finish and a write's outcome is unknown.

- Destructive git actions are bound to the state they checked. A release tag is
  created on the commit the release checks were made against, not on whatever
  HEAD is by then; a local CI note is written only if HEAD and the tree are the
  ones the run started on; merge-and-teardown holds one lock from its checks
  through the removal and re-reads the worktree and the branch tip before
  `worktree remove --force` and `branch -D`. A git read that produced no answer
  (the current branch, `origin/HEAD`) is an error, never "detached" or "not the
  default branch", so a rebase or restack can no longer finish with HEAD
  detached and a force delete can no longer remove the default branch after an
  unreadable `origin/HEAD`. A failed `rebase --abort` during a restack is
  reported instead of "rolled back". With a tag named like the branch, the
  current branch is still found.
- Git's output format and environment no longer depend on the developer's
  settings. Every git child gets `log.showSignature`, colour and diff-prefix
  settings pinned, patch-printing commands skip `diff.external`, and the
  environment is decided once for both the git builder and the `gh`/tool
  builder: `LC_ALL=C`, no credential prompt, no optional locks, and
  `GIT_LITERAL_PATHSPECS` (and its glob/icase siblings), `GIT_SSH`,
  `GIT_PROXY_COMMAND`, `GIT_TRACE*`, `GIT_DIFF_OPTS`, `GIT_SHALLOW_FILE` and
  `GIT_ATTR_SOURCE` stripped. A signed commit under `log.showSignature=true` no
  longer produces a "No signature" graph id, `color.ui=always` no longer puts
  escapes in the diff viewer, and the identity GitPulse shows follows git's
  order (environment before config).
- A cancelled or timed-out git command is asked to stop before it is killed:
  SIGTERM to its process group, then SIGKILL after the 500 ms grace, so git
  removes its own `.git/index.lock` and the next commit does not fail on it.
  Reads that were cut short no longer pass for complete ones: a notes listing
  killed at its deadline is an error rather than "nothing is verified", a blame
  cut at its byte cap marks the ownership report truncated, and a failed or
  malformed submodule or remote read is an error rather than "none". The shared
  spawn-rate budget's file IO no longer runs under the gate mutex, so a user
  action does not queue behind a background re-poll. SHA-256 repositories
  resolve revisions for provenance.
- Git parsers read unusual but legal repositories correctly. Worktree paths
  with a newline or a trailing space round-trip through one `-z` parser used by
  every caller; a tag named like the branch no longer hides the graph's HEAD
  chip; a remote named `team/fork` owns its branches (one longest-prefix owner
  in `remotes.rs`) instead of `team`; a branch named `release/HEAD` is listed
  while a remote's own `HEAD` pointer still is not; a `--depth 1` boundary
  commit is drawn as a stub rather than the root of the history; and a path
  git printed as non-UTF-8 carries a warning instead of silently naming a file
  that does not exist.
- Long histories and wide graphs say what they leave out. A graph wider than
  the 4,096 px canvas shows how many lanes are not drawn; a filter that joins
  more than 32 ancestors onto a commit reports how many parent links the cap
  dropped instead of cutting them silently; and a window longer than 5,000
  commits is read and kept as chunks, so "load more" no longer re-reads and
  re-parses every earlier commit (one 100k-commit answer exceeded the cache's
  per-entry cap and was never kept). Git still skips past earlier commits for a
  new chunk, and lane solving still covers the whole window.
- Tasks board: **Suggest next** asks Manvi (`work.tasks.suggest`, through the
  host method `tasks.suggest`) which open tasks to start, ranked by priority,
  severity, due date, idle age, what each unblocks and its last verification,
  with a one-line reason per task, a priority filter, and a plain statement when
  blocked, duplicate, in-progress or unread tasks were left out or the board read
  was capped. It is deterministic and makes no model call. The serve contract
  mirror and the profile worker allowlist gain the op.
- Tasks board Filters: a severity filter (saved views keep it) and a Priority
  first order for the columns, a view that never writes a position. A card's
  priority pip now has an accessible name.

- **Panels no longer reset or re-ask when the repository store publishes
  something they do not read.** An armed "click again to remove" on a
  worktree stayed armed through a status poll, the GitHub spinner clears when
  its answer lands even if the store published mid-fetch, "Show more" on the
  Overview keeps its rows, and the line-count, storage and language metrics
  keep one subscription instead of resubscribing (and recording a pulse
  history point) per publish. Effects now key on `repoStore.currentPath`, a
  store that notifies only when the active repository changes, or on values
  compared by value; the hand-kept `prev*` guards they replaced are gone, and
  a contract test fails if an `$effect` reads `$repoStore` again. The branch
  list and pull-request list each hold their own freshness token, so one
  list's success no longer clears the other's error. `harness/repo-churn.html`
  drives fifteen panels through unrelated publishes in Chrome and WebKit.
- Quitting (Cmd-Q, the Dock, a logout) and a `SIGTERM`/`SIGHUP` now run one
  teardown: launch forwarding stops first, every terminal is closed under a
  deadline, the sidecar is asked to finish, then procguard's children are
  swept. Before, a normal quit never swept `git fetch`/`ci_local` children and
  a signal never closed the terminals, so runs stayed "running".
- Closing a terminal hangs up every process group in its session (`cmd &`,
  `nohup`, a dev server, a stopped editor), not only the foreground group, and
  gives them 2.5 s to clean up (an agent's SessionEnd) before killing the rest.
  A tab with a background or stopped job is no longer treated as idle when its
  view goes away, and closing it asks.
- A worktree is not removed or merged away while any process, including an
  agent typed into a plain dock tab, has its working directory inside it, even
  with no workbench profile. An exited-but-unreaped child no longer counts as
  running, and the sidecar reaps its child when its stdout ends.
- One panic no longer disables a subsystem until restart: the hygiene cleaner,
  the terminal session map, the task board's store and worker, the watcher and
  the recent-repositories list recover from a poisoned lock. A panic in the
  cleaner's clock thread is recorded as a degraded subsystem (listed in
  Diagnostics) and the thread keeps running. Concurrent model probes, agent
  model listings and MCP completions share one run, and no longer hold a cache
  lock across a CLI or git call; a failed model listing is remembered for 5 s.
- `gitpulsed` holds a per-profile lock and refuses a second copy (exit 3,
  naming the owner); the ledger stamps a writer generation and refuses a
  writer older than its stamp; Diagnostics flags a running daemon from another
  version.
- Terminal sessions: sessions above a lowered limit are all adopted after a
  reload; the quit guard counts host sessions no tab shows and agents typed
  into shell tabs; `spawn` no longer waits on git and the ledger; one rejected
  input write no longer ends the tab's input, and a cut-off bracketed paste is
  closed; failed output emits no longer leak flow credit; a session whose
  process outlives its terminal is listed as ending, with Stop.
- GitHub calls on any host but github.com no longer fail: `gh pr/issue/run/
  release` have no `--hostname` flag, so the host now travels inside
  `--repo HOST/OWNER/REPO` from one builder (`gh_repo_flags`). `ssh.github.com`
  remotes normalise to github.com. A 403 whose message says "API rate limit
  exceeded" or "secondary rate limit" is classified rate-limited, with the wait
  when GitHub gave one; a scope-only 403 stays forbidden. A fork pull request
  whose head branch shares a name with a local branch no longer attaches to
  that row or shows freshness for `origin/<name>`.
- Insights finds agent sessions under every Claude config directory
  (`CLAUDE_CONFIG_DIR`, `GITPULSE_CLAUDE_CONFIG_DIRS`, `~/.claude`, the XDG
  directory and `~/.claude-*`) and reports not-ok when that list could not be
  completed. Storage cleanup is no longer blocked machine-wide by an unrelated
  `uv`/`npm`/`cargo` process (the path-scoped open-file scan remains), discovery
  no longer walks repository source trees (an ~80k-entry root completes), a
  symlinked cache root is an error rather than 0 bytes, and a partial removal
  says entries were already removed. The fleet commit walk is bounded by its
  window, so only a window that hit the cap reads as truncated; change totals
  cover every file.
- The watcher ignores read-only access events (Linux self-refresh loops),
  treats a backend rescan/overflow and a full event queue as one full refresh,
  no longer lets continuous noise hold a real change back, ignores a sibling
  worktree's `git add` and the main checkout's HEAD/index, and keeps a
  truncated ignore list instead of re-listing every 30 s. The status poll now
  tells the live index and document vault about nested edits the
  non-recursive worktree watch cannot see.
- Performance: DORA lead time is one `git name-rev` instead of up to 30
  `describe` processes, bounded by a 60 s deadline, and a failed read is
  reported rather than published as an empty answer. Stage/unstage of a
  selection is one git process. `gh --version` and an agent CLI's
  `--version`/`--help` are probed once per binary (path, size, mtime). Alert
  ranking asks GitHub for the worst severities when the first page is full.

- The agentic workspaces plan no longer describes the flat graph export as
  "generation 1". It records the real path, `.devcouncil/graph/code_graph.json`,
  and how fresh each repository's export was on 2026-10-09.
- A new test holds what GitPulse sends Manvi to Manvi's published serve
  contract (`contracts/serve.ops.schema.json`): a field on the Rust host scope
  or policy params the contract does not declare, or a profile-worker op the
  harness does not serve, now fails the build instead of being dropped silently
  at runtime. That is how a task's allowed commands once stopped being honoured.
- The module-integration guide no longer shows board edits going through Manvi;
  they run in-process on the vendored store.
- **Freshness badges no longer spend a third of launch's git budget.** The
  branch list and the Remote pane asked for provenance freshness from effects
  that re-ran on every repository-store emission — a status poll, a diff
  selection, a loading flag — and the branch list also reset the shared store
  each time, dropping whatever was in flight: one launch ran 108 `git notes`
  listings, two per freshness request, in its first 32 s. The effects now ask
  only when the
  repository, its branches or its pull requests change; an identical request
  still out is joined; the two lists' answers no longer discard each other.
  Each notes ref is listed once until it moves, rather than twice per batch,
  and every branch or remote-tracking tip in a batch is measured by one
  `for-each-ref` instead of one `rev-list` per row.
- **Code-index retries no longer return in lockstep.** A deferred index check
  or initialization, and a busy index writer's retry, now wait the shared
  jittered backoff, so tabs refused by one spawn storm come back spread out.
- **Dead-branch backups belong to one repository and never overwrite each
  other.** Backups were filed by folder name and second, so two repositories
  called `app` shared a directory and two cleans in one second wrote the same
  file. Each repository now has its own directory, keyed by its git common
  directory and shared by its worktrees, and every backup claims a new file
  name. Backups written by 1.4.0 are still listed and restorable, but only by
  the repository their header names.
- **Restoring a backup can no longer run a git option.** Restore reads only
  this repository's own backup files, up to 4 MiB. Each line must be
  `git branch <name> <full commit id>` and is run as
  `git branch -- <name> <commit>`. A line such as `git branch foo -D` used to
  delete `foo` and report it restored.
- **Restore reports what happened to each branch.** A branch counts as
  restored only when it exists at the backed-up commit afterwards. Git's exit
  status alone no longer decides.
- **The ledger records a branch deletion after it happens, with its outcome.**
  A dead-branch clean journaled every branch as deleted while writing the
  backup, before the policy check and before any delete. A refused or failed
  clean still recorded deletions. Each row is now written after its delete,
  as `ok` or `failed`, with the command that ran.
- **A dead-branch clean no longer spawns git several times per branch while
  holding the repository lock.** It lists worktrees once, reuses the default
  branch the branch listing already resolved, and runs `merge-tree` only for
  the selected branches (none with force). A 50-branch clean went from 457 git
  processes to 109.
- Branch freshness badges in the sidebar were requested and then discarded:
  the reset that clears them on a repository switch ran after every load,
  voiding it, and wiped the GitHub panel's PR badges with it. It now runs only
  when the repository changes.

- **A terminal agent is no longer ended by anything but its own exit, a Close, or Quit.** The PTY reader killed a session whose window did not acknowledge 256 KiB of output within 30 s — a hidden, minimized or busy window, which macOS throttles — and a failed output event killed it too. It now skips output for that view (one notice, the screen redrawn when the view catches up; a view that lagged once is waited 2 s, not 30) and the process keeps running. A terminal tab that unmounted for any reason other than Close — its repository tab closed, its pane crashed, the dock re-hosting — killed its process; it is now detached and its slot handed to **Sessions**, where it can be shown again or stopped. Only a plain shell known to be idle at its prompt ends with its view. Quitting asks first when agents are running. Every session end is logged with its cause.
- **One GitPulse per profile on macOS.** LaunchServices keeps one instance per
  app bundle, not per identifier, so a notification banner routed to another
  copy of GitPulse.app, Finder's "Open with" or a folder dropped on the Dock
  icon could start a second app on the same profile. A lock on the profile now
  picks the owner; a later launch hands its folder, reveal or banner response
  to the running GitPulse over a private socket and exits. On Windows and
  Linux, `gitpulse .` from a terminal opens the folder relative to where it was
  typed, not where GitPulse was started.
- **A handoff retry is answered with the attempt the store already made.** A
  preparation whose reply was lost is kept for its task after the form closes
  and is replayed exactly; the host answers a replay with the attempt it
  committed instead of a second one, and **Discard it** is the deliberate way
  out. A checkout is recognised as busy by its Git directory, so a subfolder
  of a busy checkout is busy and a worktree nested inside it is not.
- **The task drag preview stays under the pointer.** It was drawn inside the
  board's pane, whose containment offset it by the pane's origin; it is now
  drawn at the card's own size where the card was grabbed. A drag always ends:
  on Escape, a release anywhere, lost capture, the window losing focus, or the
  board going away, and a second pointer cannot take it over.
- Typing a filter into the Tasks search no longer searches for its words: the
  store's full-text query split `is:bug` into "is" and "bug" and never matched a
  task by its type, so searching for bugs found only tasks that said "bug".
  The archive's search had the same defect and now reads filters the same way.
- Changing a Tasks filter (type, priority, owner, label, due) now clears the
  selection. The filters write a field in place, which the board did not
  notice, so a selection the filter had just hidden stayed live for a bulk
  Delete or Archive to act on.
- **Cmd-Q, Dock → Quit and a Quit Apple event no longer skip the quit confirmation on macOS.** TAO's application delegate answers `applicationWillTerminate:` but not `applicationShouldTerminate:`, so AppKit approved these quits without asking, and Tauri never raised `ExitRequested` for them. Only the status menu's Quit item and the main window's close button reached the guard that protects running Git actions, in-flight saves and unsaved editor drafts. GitPulse now adds `applicationShouldTerminate:` to the delegate's class and answers `NSTerminateLater`, replying once the window confirms or cancels. An approved quit therefore leaves through AppKit's own termination path, and a logout waits for the answer instead of being refused. One owner (`desktop/exit.rs`) now serves every way to quit: tray, window close, `ExitRequested` and AppKit. The window must acknowledge a request within 3 s, or the quit proceeds, so a crashed or hung page can no longer leave Force Quit as the only way out. A request that could not be delivered quits instead of waiting. A second Quit while the confirmation is open quits at once, which is AppKit's behaviour. `native_quit_guard` drives nine of these paths against real AppKit and a SIGKILLed WebKit process.
- **A terminal killed by a signal no longer reports "exit 1".** For any signal death, portable-pty substitutes the exit code 1. That code reached the exit event and the task run record, so an agent killed by SIGKILL or SIGSEGV read "exit 1", the same as a command that failed on its own. A signal death now reports the signal and no exit code. A real SIGKILL, SIGSEGV and SIGABRT are now covered in `terminal_pty_stress`.
- **A terminal whose output cannot be read stops and says why.** A PTY read error other than the master closing (`EIO`, a broken pipe) ended the reader silently. The shell kept running, input went nowhere, and no exit event reached the tab until it was closed. Now the shell is stopped and the error is reported.
- **Crash containment in the helper processes.**
  - gitpulse-mcp now answers a request whose worker thread could not start. Previously the request was marked answered without a reply, so the client waited until its own timeout.
  - gitpulsed turns a panic in one repository's catch-up into that repository's error. Previously the panic exited the whole daemon and stopped catch-up for every repository.
  - gitpulse-hook exits 0 after a panic, as its contract promises, instead of 101.
- **A panic inside the logger no longer deadlocks the panic hook.** A panic raised while the logger held its own lock re-entered the logger from the panic hook on the same thread and waited on itself forever. That also held std's hook lock, so a crash became a hang with nothing recorded. The nested entry is now dropped, and the persisted log reports how many were dropped.
- **The policy sidecar's 30 s respawn backoff holds.** A policy call made during the backoff cleared it to retry, so a `manvi serve` that died at every start was respawned twice per gated action.
- **A crashed window is logged, and reloads back off.** When the WKWebView content process died, Tauri reloaded the page immediately, every time, with no trace in the log: its "web content process terminated" debug line was written when the webview was built, not when it died. A page that crashed while loading therefore reload-looped invisibly, and the quit listener went with it. Each crash is now logged as an error with its count. The quit confirmation is disarmed until the reloaded page listens again, both on a crash and on any reload. Two crashes a minute reload at once; after that, reloads back off from 1 s, doubling to a 30 s cap.
- A commit authored or committed as a test fixture (such as
  `contract@gitpulse.test`) can no longer be pushed or recorded by another
  route. Only `git commit` ran the fixture-identity check, so merges, rebases,
  cherry-picks and commits made before the check existed reached `main`
  unchecked; eleven did. The pre-push hook now checks every commit a push would
  add and the tagger of an annotated tag, a pre-merge-commit hook covers
  merges, and CI's `fixture-authors` job runs the same check over each push and
  pull request, for clones without the hooks. In the app, merge, squash, pull,
  cherry-pick, revert, interactive rebase, restack and annotated tags refuse a
  fixture identity as commit already did. The shell and Rust rules now agree on
  malformed addresses (empty, no `@`, over 254 bytes: refused) and are tested
  against one table. `.mailmap` attributes the eleven to their real author.
- **Black rectangles over the title bar and repository tab strip on macOS, staying until the pointer passed over them.** The WKWebView has a backdrop of its own between the page and the window's material, `underPageBackgroundColor`, and wry clears it only when a background colour is configured — `transparent: true` never reaches it. It stayed WebKit's opaque default (alpha 1.0, read off the live webview), so every region the page had not painted showed near-black instead of glass: tiles discarded while the window was inactive, occluded or on another Space, and the edge an elastic root dragged into view on a vertical swipe over the chrome. Both transparent windows now set a fully clear background colour, and the root no longer rubber-bands. The native material test reads the backdrop's alpha off the main and status webviews and fails against the old config.
- **A blank band at the edge of the title bar and tab strips with nothing hovered.** The overflow cue painted its fade as a 32px band of one colour (`--c-bg`, or a black shade on macOS); over the glass title bar, the repository strip and every surface toolbar it read as a darker block with a hard edge. The scroller now masks its own edge, which needs no colour, and the cue overlay paints only its chevron. The cue also stopped advertising space that is not content: the title bar's drag spacer, and the end padding of the code viewer's, media viewer's, MarkDev's and explorer's toolbars, no longer bring up an arrow that scrolls into nothing. The repository strip no longer shows a scrollbar track under its tabs when the system shows scroll bars; a mouse wheel pans it instead, and that wheel leaves pinch and ctrl/cmd zoom, line- and page-mode wheels and the strip's ends to the page.
- **The overflow cue no longer keeps closed tabs alive.** It observed each child of its scroller and never stopped, so the repository strip held every tab ever closed until the window did. It now unobserves children as they leave, answers on the first frame when it moves to another scroller rather than showing the previous one's edges, and hears a padding change that leaves the content box alone.
- **Unsaved edits to a suggestion are asked about.** Editing a Manvi or Apple
  Intelligence suggestion made every way off the task — another card, a tab,
  close, Escape, New task, a terminal's link to another task — do nothing
  without a word. Each now asks, in the task sheet and in Quick Enhance.
- **The newest running suggestion is found wherever it sits in the history.**
  Only the first thirty attempts were looked at, so an older running one was
  never shown or polled and did not stop a second from starting; the history
  also collapsed back to one page every second while a suggestion ran.
- **Every task in a column can be reached in the list layout**, which had no
  paging; a repository's board links to the Tasks board for everything.
- **Code intelligence reads schema 26 stores again.** The vendored
  `devmap-store` was schema 25, so every repository indexed by a current
  `devmap` reported code intelligence unavailable. It is re-vendored at
  schema 26 with DevCouncil's reader floor, so a later additive schema bump
  no longer blinds GitPulse until the next re-vendor.
- **MCP tool results match their declared output schemas.**
  `gitpulse_change_context` declared `collisions` as an array (it is an
  object), `gitpulse_codeintel_suspects` declared fields it never returns, and
  `gitpulse_ledger_events` can return a null `next_cursor`. A test now
  validates every read-only tool's result against its schema.
- The hook-to-socket notification test no longer hangs: state and resolve
  events are sent from a GitPulse session, as the hook requires, and a hook
  that exits without connecting ends the wait instead of blocking it forever.
- **Startup loads less again.** The Worktrees panel pulled the task board's
  attempt and session code into the startup bundle for one lookup, and the
  setup wizard was parsed at boot though it opens only on request. The lookup
  has its own module and the wizard loads on first open, which brings the
  startup chunk from 791 KB back under its 780 KB budget (766 KB).
- **The code graph opens maps the current devmap CLI writes.** The vendored
  store read schema 23, then 24, while the CLI moved on to 25, so every
  code-intel answer in GitPulse was "unavailable". DevCouncil's crates are
  re-vendored from `c17fd37` (`dc-verify` aside; see the next entry) and the
  five `devmap-*` crates again from `c390778`, which reads schema 25 — the
  schema devmap 0.2.4 writes. The same refresh lets GitPulse, which links no
  grammar, check that a map was written by the current analyzer, so a current
  map now reads as fresh rather than "analyzer freshness unverified".
  `markdev-html` is re-vendored from MarkDev `20dec7a`.
- **Ledger redaction no longer holds a DevCouncil crate back.** The
  credential table came from `dc-verify`, which had to stay at `4efeecf`:
  upstream it now links tree-sitter 0.25 for stub detection, the Markdown
  highlighter links 0.26, and cargo allows only one. DevCouncil split the
  table into `dc-redact`, a crate with no dependencies, and GitPulse vendors
  that instead (`devcouncil@1a956bf`). The table is unchanged since `4efeecf`,
  so redaction behaves as before. `dc-verify` and the two crates only it
  needed, `dc-glob` and `dc-evidence`, are no longer vendored, and
  `vendor:check` no longer reports DevCouncil drift.
- **Many open tabs no longer starve GitPulse's own git budget.** Every open
  tab ran a full refresh on each of its own file events, so with about ten
  repositories open the shared spawn budget stayed spent and the reads you
  asked for were deferred under load for seconds. Background tabs now refresh
  at most every 30 seconds each, a hidden window catches up when shown, a tab
  switch is credited like the action it is, and ref listings, history walks,
  status, branch and worktree counts and provenance notes each cost one git
  process where they cost one per branch, worktree or note. Two panels asking
  for the same worktree listing share one scan. Git is started past Apple's
  `/usr/bin/git` shim when a real git is installed, and an idle `gitpulse-mcp`
  no longer wakes ten times a second.
- **A summary or deletion reason is reported as recorded only when it was.**
  A retry treated any logs that merely ended with the same words as its own
  earlier write, so `gitpulse_complete_task` answered `unchanged` with
  `summary_recorded: true` for a summary never written, and
  `gitpulse_delete_task` deleted a task without its reason block.
- **Folding work into a card that was merged or deleted no longer files a
  twin.** `gitpulse_add_task` with a removed card's board id as `task_id` made a
  new card under that id; it now answers `task_merged` or `task_deleted`, naming
  where the card went.
- **`gitpulse-mcp --help` and `--version` answer and exit.** Any argument
  used to start the server, which then waited on the terminal's input
  forever. Any other argument now exits with status 2.

- A repository opened in the background (a task agent's checkout, a restored
  tab) no longer cancels the repository you were opening at that moment.
- A terminal started while hidden opens at 24 × 80 instead of the 6 × 11 grid
  measured inside a hidden dock, so an agent's first screen is not laid out
  for 11 columns.
- The handoff form read at most 50 attempts per state when working out which
  checkouts already have an agent, below the 64 attempts that may be live at
  once; it now reads 100 per state.
- A managed agent's request review listed requests oldest first, 30 at a
  time, so on a long run the ones waiting for you sat pages behind answered
  ones. It now leads with the requests still pending.
- **Group all by parent folder put every agent worktree in a "worktrees"
  group**, away from the repository it belongs to. Worktrees now join the group
  of the folder their repository lives in.
- **Send to agent from a board card crashed on every launch.** The sheet's
  host closed it while the form still read the card it was opened for; the
  form and sheet now hold what they were opened with.
- **A branch's menu Push, Pull and Checkout did nothing and threw.** Each read
  the branch from the menu after closing it; they now read it first.
- **"Not installed" is said only when the system found nothing to run.** A
  `gh` or `npm` probe deferred under load, refused, or that started and then
  failed was reported as a missing tool — the Health panel told people with
  `gh` on their PATH to install it. Each probe now reports *not found*,
  *found but failed* or *not run*, and only the first suggests installing.
- **Agent activity from transcripts is no longer lost.** Transcript catch-up
  compared an agent's timestamps with the ledger's write time, so a pass cut
  short, a terminal spawn or a line still being written dropped events for
  good, and a checkout no agent had touched re-read every transcript on each
  call. Each transcript is now read by byte offset, committed with the events
  it produced, so a cut-short pass resumes where it stopped.
- The diagnostics report no longer carries a JSON parse error for every
  successful `devmap serve --print-socket-path`, which prints a path, not a
  report.
- **A pulse history walk that hits its deadline keeps the commits already read.**
  The pulse report runs `git log` for up to 5,000 commits under the 90s git
  deadline. When that deadline fired, every commit git had already printed was
  discarded and Diagnostics recorded `git log timed out after 90s`. A capped
  git read now keeps that prefix, drops the cut-off last record, and shows the
  rest as an incomplete log. A deadline that produced no complete commit is
  still an error, so an empty report cannot pass for a repository with no
  history. Commands that must see the whole stream still fail, and a slot wait
  is still a slot wait.
- **No test or bench process draws from the per-user spawn budget any more.**
  An earlier build kept six stress tests off it, but every other integration test that
  ran git still opened `spawn-budget.v1`, spent what the running app and
  agent sessions share, and could be deferred by them. Sharing is now opt-in:
  the app, `gitpulse-mcp`, `gitpulsed` and `gitpulse-hook` opt in at the top of
  `main`, before anything can spawn, and anything else that links the engine
  keeps its own per-process budget. Shipped behaviour is unchanged. A guard
  reads the binary list from both `Cargo.toml` and `src/bin/` and fails if any
  binary does not opt in. An opt-in made after the first spawn panics; it
  could no longer take effect.
- **A deferred DevMap ignore check is no longer reported as an unignored
  directory, and it is retried.** When `git check-ignore` waits out the spawn
  budget, initialization used to say the state directory "is not ignored" and
  remember that for the session, so cross-repository search stayed empty
  after the budget recovered. The registry reason now says the check did not
  run, and the same open-tab set is asked again after the live-index backoff.
  A directory git has actually refused to hide is unchanged: still withheld,
  still not retried until the open tabs change.
- **A storage scan whose ignore or tracked-file probe did not run is no
  longer a license to delete.** `check-ignore` exit 1 (nothing ignored) and
  a deferred or failed probe both used to come back as an empty set, so
  every artifact looked unignored and untracked and the global cleaner
  could select it. An unrun probe is now unexamined: reclaim stays blocked,
  and the cleaner skips the directory and marks the inventory partial. Exit
  status is matched on a token boundary, so status 128 is not read as status
  1. A deferred `git worktree` listing no longer fails the scan; the report
  is marked truncated instead.
- **Secrets no longer reports a partial scan as clean.** Kingfisher exits 0
  when it cannot read a file and records the gap only in its audit block,
  which was ignored, so an unreadable `.env` produced "No secrets reported".
  The audit now decides completeness, and an envelope with no findings list,
  a JSON-lines finding, or an unreadable row can no longer read as clean or
  vanish. A Dock-launched app also stopped saying Kingfisher was not
  installed when Homebrew had it: lookup now uses the shared tool resolver.
- **Secrets runs one scan at a time, once per open.** Its effect re-ran on
  every repository-store update, so each open fired two full scans; a newer
  scan now also cancels an older one, so switching repositories runs one
  scanner instead of a queue. Kingfisher's default deduplication hid repeat
  locations of a value; every location is now listed.
- **Open repository tabs and their groups survive quitting the app.** Restore
  used to write the workspace once per tab as it came back, and it never put
  the group or collapsed state back on those tabs. Quitting during that walk
  replaced the saved list with however many tabs had opened, and the next
  launch saved the stripped list again. A save that is not a real edit can no
  longer drop tabs or clear groups; a quit flushes the live workspace even
  when the status poll is stopped; and an untrusted repository stays in the
  list without a prompt or a git command. Open editor files come back with
  the session. Unsaved editor text is still discarded on quit.
- **Repository trust survives reboots and toolchain updates.** Stored
  approvals compared the device number, which macOS reassigns at mount and a
  reboot renumbers, so a reboot revoked trust; and record filenames came from
  a hasher a Rust release may change. Approvals now compare canonical path,
  inode and birth time (Windows: the file identity), records use a stable
  hash with a one-time migration of the old names, and a damaged record fails
  closed. *Security impact:* a same-user attacker who mounts a crafted volume
  over the exact path could match an approval; that user can already edit the
  0600 trust store. Nothing widens which repositories are trusted.
- **A tab refused for trust stays quiet.** It is left out of live indexing,
  DevCouncil init, docs refresh, metrics and status polling, so a refusal is
  one state rather than a stream of failing calls. A workspace registry sync
  reports such tabs as skipped.
- **Terminal input and lifecycle.** Paste and erase guards follow what the
  terminal actually handled instead of predicting it, output is credited per
  emitted chunk so the PTY cannot run ahead of the renderer, and a session is
  hung up before it is killed. Ctrl+K typed into a terminal is the shell's
  kill-line again; the command palette leaves it alone.
- **Coverage.** The file pane no longer says "Loading…" forever after a scan
  with no files. A failed run shows its cause line (a missing example, a link
  error) instead of the first progress line, and a project that did not build
  is classified as such. Rust is planned the way Cargo resolves workspaces, so
  a member no longer reruns the whole workspace and vendored crates are
  skipped. The family strip wraps instead of pushing Rust off screen, and a
  run cancelled by another no longer stays "running" and disables every run
  control.
- **Worktree hooks are bounded.** A hook that hangs no longer hangs worktree
  creation: hooks run with a 15-minute deadline and a 1 MiB output cap, and
  the process tree is killed at the deadline.
- **Worktree names get line one back.** The hover-only action rail stayed in
  layout while invisible and took about 98 px of the name's line; it is now
  overlaid, takes no pointer events while hidden, and is still reachable by
  Tab.
- **Tasks keep focus.** Quick add keeps the cursor while a line saves, so
  rapid entry works and the parse preview shows; closing a task returns focus
  to its card.
- **Branch-list health no longer claims a squash-merge flag the list does not
  send.** Squash and rebase detection stays on the dead-branch scan, which is
  the path that runs `git merge-tree`. The fast branch list remains a single
  `for-each-ref`.
- **Dead-branch cleanup is judged on the git commands it actually runs.**
  Each `git branch -d/-D` and `git push --delete` is authorized before the
  first delete. A refusal stops the batch before any branch is removed.
- **A bun.lock is audited with bun, not recorded as a failed npm audit.**
  `npm audit` exits ENOLOCK on a Bun lockfile. That used to look like the
  audit ran and failed. `bun audit --json` runs when bun is on PATH and a
  `bun.lock` is present; an empty or unexpected body is an error, not a
  clean report.
- **A build-directory storm no longer fans out into git.** The watcher
  ignores directories that are build output by construction and directories
  gitignore already covers, and git spawns are rate-limited after a short
  burst. A failed or truncated ignore query stays partial; it does not read
  as "nothing is ignored".
- **A repository with `core.fsmonitor=true` no longer refreshes itself once a
  second.** Every `git status` makes git's filesystem monitor write a cookie
  under `.git/fsmonitor--daemon/`. The watcher counted that as a change, so
  each refresh announced the next one: about 1,350 git processes a minute,
  all against the one watched repository that had fsmonitor on. The daemon's
  state directory and socket are now watcher noise, including a linked
  worktree's: the main worktree watches the common directory, so every
  `git status` in an agent's worktree used to refresh the main tab.
- **A repository with `core.splitIndex` no longer refreshes itself either.**
  Every `git status` and `git diff` touches `.git/sharedindex.*` to keep it
  from expiring, even with optional locks off. A real index change still
  rewrites `.git/index`, which the watcher still sees. A test now runs a
  whole refresh's reads under each index feature against the real watcher
  and fails on any self-announced change.
- **One refresh resolves the default branch once, not three times.** The
  branch list, the tag list and branch stats each spent five git processes
  finding the default base, all at the same moment. The answer is now
  memoized against the identity of the files that decide it (HEAD, config,
  packed-refs, the branch and remote ref directories, the global config). It
  is recomputed the moment any of them changes, never on a timer. A lookup
  during which any git process was refused or failed to start is never
  memoized for later callers; under load it would have read as "no default
  branch". Callers already queued behind it share it instead of repeating a
  ~2 s refusal one after another.
- **Branch stats walk one tip at a time.** Up to 96 tips started at once, two
  git processes each.
- **Identical reads waiting at the spawn gate share one git process.** A read
  can only join one that has not started yet. A read that arrives after the
  process started may be asking because of a write it cannot have seen, so
  it starts its own.
- **A refresh storm can no longer refuse your own actions.** Spawns are
  admitted as interactive (a mutation you asked for), reactive (refreshes,
  the default) or background (indexing and docs). Interactive work is
  limited by concurrency only and never waits for, or spends, a rate token.
  Background work is shed first, as soon as the rate budget is down to the
  quarter kept for refreshes. A cancel check that panicked can no longer
  leave its waiting place behind, which would have blocked every refresh
  for the rest of the session, and the check no longer runs while the gate
  holds its own lock.
- **A deferral says it was a deferral.** A spawn refused under load used to
  read "git -c timed out after 89.99s waiting for a process slot" after
  about two seconds. It now reads "deferred under load after 2.013s". Every
  panel shows it as a warning that expires and logs it as a warning, rather
  than as a sticky error toast and an ERROR entry. When the gate refuses
  work, the diagnostic log records the per-class totals of admitted, shared,
  deferred, shed and timed-out spawns, and where the rate budget lives.
- **Every panel asks again after a deferral, not just the repository
  snapshot.** The frontend now has one IPC entry point
  (`src/lib/ipc/invoke.ts`), and a test fails if a module imports Tauri's
  `invoke` directly. A deferred call is retried after 3, 6, 12, 24 and 30 s,
  never straight back into the limit. Identical calls waiting to retry share
  one chain, so a poller cannot stack retries. If all five retries are
  deferred, the deferral is shown as a warning. Retrying is safe because of a
  backend guarantee: a command that reached the mutation guard never returns
  the deferral marker, so a deferred call is one that changed nothing.
- **All GitPulse processes share one spawn budget.** The app, each agent
  session's `gitpulse-mcp`, `gitpulsed` and the hooks each had a rate bucket
  of their own, so N processes could start N times the capped rate. They now
  also draw from one per-user record (`spawn-budget.v1` in the GitPulse config
  directory), updated under an advisory lock. The record can only tighten a
  process's own limit, never loosen it. One that is not a private regular
  file is refused at open, and the process stays on its own budget and logs
  why. A lock held longer than 25 ms (a stopped process) is skipped for that
  decision and counted; it never stalls this process.
- **Agent and daemon work is background work.** `gitpulse-mcp` and
  `gitpulsed` start every thread in the background class, so under load an
  agent's query is deferred before the app you are looking at is.
- **The refresh after your own action is not deferred.** A mutation grants
  its repository a short credit: up to 32 spawns in the next 3 s are admitted
  like the action itself, so the screen catches up with what you just did
  even while a refresh storm holds the rate budget.
- **Worktree listings say why a count is missing.** A worktree whose status
  read failed or was deferred showed "not scanned", the same as one past the
  32-worktree limit. Each entry now carries its reason. The scans run four
  at a time, in the caller's admission class, instead of all at once on
  rayon's pool, whose threads start in the default class. The worktree
  summary no longer reports "Worktree clean" when none of its reads
  answered.
- **A refused lookup no longer passes for an absent answer.** The default
  branch read through a refusal used to render as "this repository has no
  default branch", and a refused current-branch lookup drew the graph with no
  HEAD label. Both now fail with their own cause, which is retried when it
  is a deferral.
- **Live index: a status probe the spawn gate sheds or defers under load now
  answers `skip_deferred` instead of `skip_unavailable`.** The frontend
  re-queues it with the shared deferral backoff (3 s, doubling, at most 5
  retries) rather than recording it as settled, so tabs restored at launch
  heal later in the session; a tab whose retries run out says so and asks
  again when focused or on its next change. The background queue now runs the focused
  repository first instead of in tab order.
- **More of a refresh's reads are shared.** The stash list, `HEAD`, the
  branch-stats ref listing, a history page and the graph's ref listing now
  share one git process when identical reads are queued together.
- **Opening a repository no longer starts a burst of `git worktree list`.**
  Every ledger and task-store read authenticates the repository with that
  command. In a three-minute sample of the app it was 305 of its 420
  children, and a timestamped re-sample put 232 of its 243 in the first 15
  seconds. It came from three places:
  - **The action journal read the whole ledger to show its last 200 rows.**
    It paged from the start, 200 rows per request (about 148 requests on a
    29,573-row ledger), and the display cap then threw away all but the
    newest. Each sync now asks once for the newest 200 rows after its cursor
    (`cmd_ledger_tail` with `newest`). The window is the newest rows by
    insertion order, then sorted by time for display. Before, it was the
    newest by time across the whole history, so the two can differ for a
    replayed row that carries an older timestamp. The check that every row
    belongs to this repository now covers the rows read, not the whole
    history.
  - **Every ledger append started its own journal sync.** A catch-up
    announces each replayed row, and each announcement cost two git
    processes. A request that arrives during a sync now folds into one more
    sync after it.
  - **The Work view asked for each task title separately.** That was up to
    32 requests per refresh. Titles, and the Worktrees panel's task scopes,
    now come from one `cmd_task_scopes` request, which replaces
    `cmd_task_scope`.
- **Finding a worktree's task is one indexed query.** The lookup runs before
  every gated action and once per worktree on each Work refresh. It read the
  whole ledger 1000 rows at a time, holding the app-wide ledger lock for each
  read (about 30 on a 29,573-row ledger), so it briefly blocked every other
  ledger read and write. It is now one query on a new partial index, created
  when the ledger opens. It still refuses to answer if any row names another
  repository. A row elsewhere in the ledger that cannot be decoded no longer
  fails the lookup. The Worktrees panel now reads its worktrees' tasks four
  at a time, through the same reader the Work view uses, instead of one
  after another.
- **Integration stress tests no longer spend the running app's git budget.**
  Test crates link the library without its unit-test gate, so they ran
  under the production spawn cap and drew from the same per-user
  `spawn-budget.v1` the app and agent sessions use. Five concurrency tests
  failed as "deferred under load". Tests that measure contention now lift
  the rate cap for their own process only; the concurrency limit still
  applies. A guard fails if any shipped source calls that switch.

### Security

- The app now enforces an ACL on its own commands. The main window is granted
  only the commands the frontend calls and the status popover only its three;
  six registered commands nothing calls are denied everywhere. Webviews can no
  longer navigate off the app origin.
- Trusting a repository, and pointing devmap or manvi at a new binary or source
  root, ask for a native confirmation drawn by the OS, not just the in-app
  modal. Open-in-default-app requires a trusted repository and confirms
  executables, `.app`, `.command`, `.terminal` and `.fileloc` before running.
- Remote images in repository Markdown no longer load on render; click one to
  load it.
- Child processes drop relative `PATH` entries (`.`, `bin`,
  `./node_modules/.bin`), which resolved inside the repository being opened.
  A setup that relied on one must use an absolute path. The Manvi sidecar now
  starts from an allowlisted environment, so provider API keys and tokens set in
  the launching shell no longer reach it.
- Remote tool installs build one pinned commit (`cargo install --rev`,
  `go install @<sha>`) from a fixed working directory; curl is confined to
  https for the request and every redirect; prebuilt installs need a version and
  SHA-256 pinned in the app and refuse a downgrade (none are pinned yet, so
  that rung reports itself unavailable). Clone refuses Git older than 2.45.1,
  and submodule recursion Git older than 2.50.1, with the reason shown.

### Documentation

- **Feature reference, terminal, performance and README now cover the
  behaviour they had skipped:** Secrets locations, scope, age and single-scan
  rule; coloured tabs and restore; stacked notices; terminal foreground
  reporting; and background timers that stop.
- **The HTML entry points describe the app.** `index.html` and `status.html`
  carry a description, application name and social metadata, and explain in a
  `<noscript>` block that GitPulse is a desktop app that needs JavaScript.
- **Docs audit against the code.** Every relative link, `bun run` script and
  source path named in the maintained docs resolves, and the stated handler,
  view and section counts match the code. The one live `npm run typecheck`
  instruction in `DEPENDENCY_HEALTH.md` now names Bun; dated verification
  records keep the commands they were run with. `SECURITY.md` was checked
  against the code (file budget, attribute limits, Kingfisher flags and
  environment, daily release check, dead-branch authorization); its CSP
  section now states `style-src 'self' 'unsafe-inline'`, `base-uri` and
  `object-src` instead of calling styles same-origin, and the worktree hook
  deadline and output cap are documented. The trust section now records the
  reboot-stable identity check (no device number), the stable record names
  and startup migration, how refused tabs are treated, and the revocation
  fallback for a deleted checkout.

### Upgrade

- dc-store schema 11 is a one-way migration, and a host built against schema
  10 refuses a migrated profile. Rebuild GitPulse, Manvi and DevCouncil from a
  schema 11 dc-store before any of them opens the profile.
- Reinstall `gitpulse-mcp` and `gitpulse-hook` (`bun run mcp:install`): a
  1.4.0 binary built before 2026-10-08 carries the schema 25 `devmap-store` and
  cannot read a store a current `devmap` has built.

## [1.3.1] - 2026-09-22

Fixes and visual polish for code navigation, viewer layout scaling, and tooltip placement.

### Fixed

- **Code viewer zoom row height scaling.** Code line heights in `CodeViewer` now scale proportionally with editor zoom stops (70%–160%) using `scaledRowHeight`. The virtual row containers and text line heights stay perfectly matched, eliminating visual line overlap and row clipping at compact zoom.
- **Boundary-aware tooltip bubble placement.** Tooltip positioning now calculates viewport edges through `placeTooltipBubble`, keeping tooltips fully on-screen across arbitrary window sizes and respecting preferred directional hints (`above` vs `below`).
- **Responsive horizontal header controls and scroll cues.** File viewer headers across `CodeViewer`, `FileTreePanel`, `MarkDevViewer`, and `MediaViewer` now gracefully scroll horizontally when horizontal space is constrained, paired with `ScrollCue` visual indicators to ensure all controls and action buttons remain reachable on narrower viewports.
- **MarkDev rendered view layout and scrolling.** The markdown rendered preview pane now uses bidirectional scroll containers and proper flex bounds, preventing text clipping on oversized formatted blocks.
- **Breadcrumb path navigation typing.** Fixed navigation strip element bindings in `FileViewer` to ensure strict type compliance.

## [1.3.0] - 2026-09-21

A consolidation release. It joins live delivery observability — GitHub Actions
workflow runs and Firebase App Hosting rollouts tied directly to repository
commits — with the bodies of work that were in flight beside it: native
notifications for agent sessions, Claude Code supervised in the managed lane,
code-age history in Blame, a terminal dock that belongs to a repository rather
than the workspace, terminal output whose links are safe to click and land where
they point, and walkthrough replay moved out of the title bar.

Re-cut on 2026-09-21 over a wider tree, adding native notifications for agent
sessions, quiet hours and sound control, managed Claude Code runs hosted over
stream-json, regression suspects from the code graph, a Health view that reaches
a verdict, repository tab groups, and the coverage and impact surfaces reduced
to what they can actually claim. Two process-lifecycle defects are fixed behind
them: an ordinary policy-harness shutdown that leaked whatever the harness had
forked, and a test suite whose verdict depended on how busy the machine was.

### Added

- **Native notifications for agent sessions.** An agent running in a GitPulse
  terminal tab was completely silent: Claude Code only sends desktop
  notifications in a handful of terminals it recognises, Codex's OSC 9 probe
  recognises a similar short list, and GitPulse's terminal matched neither — so
  the only signal a waiting agent could give was an unread dot on a tab you had
  to be looking at. Three layers now carry it, each independently sufficient:
  - GitPulse reads the PTY itself and understands every notification convention
    a terminal program has to choose between — `BEL`, OSC 9, OSC 777 and kitty's
    chunked OSC 99 — so a CLI that signals *any* of them is heard, whatever it
    is. ConEmu's OSC 9 sub-commands for progress and working directory, which
    Claude Code's progress bar emits continuously, are not notifications and are
    not treated as any.
  - Sessions GitPulse launches are given each CLI's own documented notification
    flag (`claude --settings`, `codex -c tui.notifications`) for that session
    only — no file of yours is written — so the CLIs actually emit something.
    Turn it off under **Configure agent CLIs GitPulse launches**.
  - The GitPulse plugin's `Notification` and `StopFailure` hooks report *why* an
    agent stopped — permission, idle, input, finished, asking, error — over a
    private local socket, which also covers a Claude Code running outside a
    GitPulse tab.
- **Quiet hours, sound and per-kind control** for those notifications, and a
  counter panel that distinguishes a notice suppressed by a rule you set from
  one that was lost. Notifications are suppressed while you are looking at the
  session they are about.
- **Claude Code runs in the managed lane.** Previously only Codex could be
  supervised by GitPulse — every Claude Code handoff opened a terminal and
  GitPulse stepped back. A managed Claude run is now hosted over Claude Code's
  own `stream-json` protocol, so its permission requests arrive as structured
  approvals you answer in GitPulse, its output is captured, and its completion
  is a receipt rather than a guess. All six permission modes map to real Claude
  Code modes, and the one that does not round-trip (`ask` is reported by the CLI
  as `default`) is verified as such rather than assumed.

  Two honest differences from managed Codex, both visible in the run's recorded
  configuration: Claude Code has no OS sandbox, so the record says so instead of
  naming a confinement that does not exist — a managed Claude run is supervised,
  not confined — and its model is not in that record, because the CLI names it
  only after the record has been written and made immutable. Repository settings
  files are deliberately not loaded for a managed run, so a checkout cannot
  widen the permissions of the run inspecting it.
- **Claude Code is now the default agent** for a new task handoff, and leads the
  provider list. The connection still defaults to a terminal in `ask` mode: a
  first launch should be the reversible one, and the managed lane stays a
  deliberate choice. An existing remembered preference is untouched.
- **Platform coverage is written down.** [Platform
  coverage](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#platform-coverage) separates what is *known
  absent* off macOS — desktop notifications for activity and agent sessions, the
  agent hook socket, the menu-bar status item — from what is merely *unverified*
  there, such as managed runs. macOS is the platform GitPulse is developed and
  hand-tested on, and the docs now say so instead of leaving it to be discovered.

- **Regression suspects — which commits could have caused this?** Blame joined to
  the code graph, and the order of operations is the whole argument: a
  blame-first tool reads a file's gutter and ranks by recency, this reads the
  graph first, so candidates are ranked by what actually reaches the symptom.
  Ships as two vendored crates (`dc-regress`, `dc-regress-store`) so every host
  asks the same question of the same graph, plus a Regression Suspects panel.
- **The Health view gives a verdict**, rather than a wall of readings for you to
  add up, and every repeated decision behind it now has one owner instead of a
  copy per caller.
- **Repository tab groups.** Open repositories can be grouped and named, so a
  workspace with a dozen checkouts is navigable rather than merely complete.
- **Markup and stylesheet extraction.** A template file's HTML and CSS halves go
  through a real grammar, closing the gap left when only its `<script>` blocks
  did.
- **A substance gate for verification.** Every other gate answers "is something
  wrong with this change"; this one answers "is there anything *in* it", which
  nothing did before.
- **Live GitHub Actions Run Polling**: Automated, bounded polling for in-flight
  workflow runs that refreshes only while runs are queued or executing, backing
  off on failures, pausing while the window is hidden, and announcing newly
  failed runs via dismissible notices.
- **Delivery Timelines**: Visual duration and outcome timeline for workflow runs
  and Firebase App Hosting rollouts, scaled to sample bounds with pass rates,
  median execution times, and clean handling of queue time vs execution time.
- **Firebase App Hosting Rollout Monitoring**: On-demand live refresh for
  authorized project and backend pairs, providing live rollout status alongside
  commit history.
- **Action Dispatch & Rerun Controls**: Enhanced GitHub Actions panel with rerun
  actions, branch filtering, and granular status reporting.
- **Clickable terminal output.** A URL opens in the OS browser only when its
  scheme is http or https, verified with a real URL parse at both detection and
  activation. A file reference opens in the code viewer only when it resolves
  inside the session's repository, with containment checked on normalised path
  segments — a string prefix test calls `/repo-evil/x` and `/repo/../etc/passwd`
  inside `/repo`, and segments do not. A span GitPulse will refuse to open is
  never decorated as a link: underlining it and then doing nothing teaches
  people to distrust the underline instead of the output. OSC 8 hyperlinks obey
  the same allowlist, judged on the escape sequence's target rather than its
  display text.
- **A file reference lands on the line it names**, with the line selected; one
  naming a line past the end of the file opens near the end rather than
  refusing. The line travels as a one-shot request with an explicit consume, not
  on the repository session: "scroll to line 12" is a navigation intent that must
  not survive a restart or replay when the file is reopened for another reason.
- **Screen reader support in the terminal.** The terminal had no accessible
  text at all — `screenReaderMode` appeared nowhere — so a preference now builds
  xterm's row tree and applies to running sessions. The Console command field had
  no accessible name either; a placeholder is a hint, not a name.
- **The terminal harness is CI-gated.** `npm run test:browser -- --harness
  terminal` (and `--webkit`) runs in the automated sweep instead of waiting for
  someone to press a button, with 75 real-DOM checks over the production
  components and a simulated PTY transport.
- **Code-age timeline in Blame**: a chronological axis above the gutter showing
  what percentage of the open file was last changed in each period. Resolution
  adapts to the file's history (daily through yearly) and is bounded; a history
  too long for even a yearly axis folds its oldest lines into the leading column
  and says so. Clicking a column filters the gutter to exactly the lines that
  column counted — the picture and the filter share one classifier, so a column
  cannot claim a share it would not select. Quiet periods are drawn as empty
  columns rather than omitted.
- **Off-axis lines are named rather than dropped**: worktree-only, clock-skewed
  and undated lines carry their own labelled, selectable shares beside the axis.
  Columns plus chips account for 100% of the file.
- **Commit blocks in the gutter**: consecutive lines from one commit state their
  hash and author once at the head of the block, keep the hash reachable on
  hover or focus, and mark the whole commit down the left edge when hovered.
- **Line age in the gutter**: each line's commit age, following the shared
  timestamp preference, with the other form on hover. `docs/FEATURES.md` had
  described this since the page was written; it was never drawn.
- **Code-age rail in Blame**: a heat strip down the right edge showing *where*
  in the file each age lives, with a band marking what is on screen and
  click/drag to navigate. It maps the list actually drawn, so a filter re-maps
  it; the freshest tone wins each bucket and the mark's intensity says how much
  of the bucket that tone really is. Geometry is the diff minimap's, reused
  rather than re-derived.
- **The legend now carries the distribution and filters on it**: each age band
  states its share of the file and selects those lines. Period columns,
  off-axis chips and age bands are one selection model with one matching rule.
- **Blame browser harness**: `npm run test:browser -- --harness blame` (and
  `--webkit`) mounts the production pane over fixture IPC, 59 real-DOM checks.
- **Go to, in the cross-repository Sessions list.** The list could already name
  every shell across every open repository; now it can bring one on screen —
  switching repository tabs and opening that repository's dock when the session
  lives in another one.
- **Live-session marks on repository tabs.** A repository tab carries a terminal
  glyph while it holds sessions, with a count past the first, so a shell running
  where you are not looking is visible — and so "what is using the 32 slots" is
  answerable at a glance.
- **Command palette entries for each launcher** — *New Terminal Session*, *New
  Claude Session*, *New Manvi Session*, *New Codex Session* — which open this
  repository's dock if it is hidden and start the session in one step. Starting a
  session previously required opening the dock and then finding the launcher
  dropdown and the **+** beside it.

### Changed

- **Coverage headers collapsed from five bands to three**, and the measurement now
  names what qualifies it instead of presenting a number as unconditional.
- **The impact question is answered in one line** instead of reprinting the
  engine's prose, and that prose is bounded where it enters rather than where it
  is rendered — a cap at the render site leaves the oversized string already in
  memory and in the payload.
- **One owner for collapse-and-expand in long rail listings.** Workflows, run
  cards and the delivery timeline all previewed then expanded, each with its own
  copy of the logic.
- **The Task pane has one owner for what it shows and in what order.**
- **The terminal dock belongs to a repository tab, not the workspace.** Opening a
  shell in one repository no longer opens the dock over every other repository you
  switch to. Because hosting a terminal panel starts a shell, it also no longer
  spawns a PTY — and spends one of the 32 global session slots — in repositories
  you were only reading. Each repository remembers whether its dock was showing,
  across a restart, and its dock reappears when you return to it. `Ctrl+\``, the
  status bar button, the command palette entry and the native Show/Hide Terminal
  menu item all act on the active repository. Persisted additively on the existing
  workspace schema, so an older build reads the same session file unchanged.

  After upgrading, every repository starts with its dock closed once; the previous
  workspace-wide preference is not carried over.
- The blame age scale (row tint, timeline column fill, legend and rail) now
  comes from one table and one per-line classifier instead of a colour function
  beside a hand-listed legend.
- A blame line with no knowable age — worktree-only, undated, or dated after
  now by a skewed clock — carries no row tint. It used to tint as the freshest
  code in the file, which also disagreed with the band filter that excludes it.
- **Walkthrough moved out of the title bar**: the persistent **Walkthrough**
  pill no longer sits in the header. Replay now lives in **Settings →
  Appearance → Guided walkthrough**, beside **First-run coach marks**, and
  Settings closes as the tour opens so the guide is not drawn underneath it.
  The first-run tour itself is unchanged.

### Fixed

- **The notification bridge no longer fails Windows clippy.** Its socket
  is Unix-only, but the accept-loop timeouts and the rejection counter were
  still compiled everywhere, so `-D warnings` treated them as dead code.
- **Quiet hours compile on Windows.** The local clock is read through `libc`,
  and that dependency was declared only for Unix. `localtime_s`, the Windows
  spelling of the same call, was already written, but the crate was not linked,
  so the Windows CI leg stopped at clippy before any test ran.
- **Windows CI can finish, which the release gate requires before it will
  prepare a draft.** Three failures on the last `main` run would have refused
  `v1.3.0` at `release-state ready`: clippy `-D warnings` on Unix-only devmap
  test seams that were still compiled for Windows, a watcher fixture whose
  relative path cannot exist when the temp directory and the runner cwd are
  different volumes, and a terminal-hosting stress test that crossed Vitest's
  5s default on a loaded Ubuntu runner. The seams are `cfg(unix)` with their
  callers, the fixture is created on the cwd's volume, and that stress test
  has room past the default timeout. The same run's menu-payload and issue-task
  stress tests crossed their limits once coverage instrumentation was on, so
  those limits moved with the work. The process-admission storm that failed
  the same run because every spawn was refused — a result that proves nothing
  — is retried, and an escape still fails on the first attempt.
- The activity ledger recorded any shell whose path merely contained an agent's
  name — `/Users/claude/bin/zsh` — as an agent session. It now matches the
  program actually launched.
- Managed Codex could not start at all against codex-cli 0.153.4. The harness
  still passed `--listen stdio://`, which that build no longer accepts; rather
  than failing it exits successfully having written nothing, so the run reported
  only "managed provider connection ended" and named no cause.
- **An ordinary policy-harness shutdown no longer leaks process groups.** Closing
  the sidecar escalated with a kill aimed at the direct child only, so anything
  `manvi serve` had forked survived — observed outliving the process that started
  it, reparented to init. The whole group is now signalled, and signalled in the
  one order that is safe: while nothing has waited on the pid, because the pid is
  the group id and a reaped pid may be recycled. A graceful wait that polls
  `try_wait` reaps as it watches, and so had nothing left to signal by the time
  it knew the child was gone.
- **Blame rows now honour the density setting.** Rows carried a fixed 24 px
  height while `VirtualList` positioned them from `rowHeight("blame", …)`, so at
  Compact density every row overhung its 20 px slot and drew over its neighbour.
- **A long blame line has somewhere to go.** Lines were clipped at the pane edge
  with no scrollbar to reach the rest; the pane now shares one horizontal
  scroller, as the diff does.
- **Blame pane continuous flashing and state loss eliminated.** Background status
  polls and content revision updates no longer unmount the code-age timeline strip
  or replace the VirtualList with a loading screen. Implemented a stale-while-revalidate
  (SWR) architecture, deep line equality checking (`areBlameLinesEqual`), and
  subject-aware state tracking that preserves the user's scroll position and active
  timeline filter selections across background revalidations.

### Hardened

- **The Rust suite is a gate again.** Nineteen tests decided their outcome by
  whether a child process answered inside a deadline, so a busy machine failed
  them and a quiet one passed; they now assert the property directly, at the seam.
  The rest of the cascade was not flakiness at all: one test installed a
  process-global stub-binary override and cleared it on its last line, so a
  timeout there left every later test in the run pointing at a deleted temporary
  directory — one slow test presenting as nineteen failures across seven
  unrelated modules, each of which passed when run alone. The override is now an
  RAII binding that cannot outlive the test that took it.
- Native menu main-thread safety and command gate stress test coverage.
- Serde/TypeScript type sync expanded to 1188 data fields across 169 structs and 225 IPC handlers.
- Closing a repository tab that holds live shells now asks first, and says how many
  will be ended. **Close Other Tabs** and **Close Tabs to the Right** are covered
  too, counting every repository they would discard; both bypassed the single-tab
  close path entirely. The check fails open if the session count is unavailable —
  an unclosable repository tab is worse than a missing warning.
- The harness pages are typechecked. They are the real-UI verification layer and
  sat outside `tsconfig.json`'s `include`, so a harness host referencing a store it
  no longer imported typechecked clean and surfaced only as a browser-run timeout.
- Randomized-sequence coverage for the terminal hosting rule, asserting over
  hundreds of open/close/switch steps that no repository is ever hosted — and so
  no shell ever started — without the user opening a terminal on it.

### Removed

- The `showWalkthroughButton` preference and its **Layout** toggle, which
  existed only to hide the pill. Stored copies in existing profiles are
  ignored on read.
## [1.2.1] - 2026-09-16

A release about one wrong comparison, and the two spellings a repository path
carries. On macOS and Linux those spellings are the same string, so `===` held
and nothing showed; on Windows they never are, and the whole native surface of
the app went with it — the menu bar, the menu-bar status icon and the status
popover stopped tracking the workspace, every repository-scoped menu item and
its shortcut went dead, and opening a repository from Explorer started another
copy of GitPulse rather than reaching the one already running. None of it
reproduced on the machines the checks run on, which is what let it ship.

The fixes are at the comparison rather than at each symptom, and the checks that
would have caught it now run where the defect actually lived: the frontend holds
itself to the payload contract the backend enforces, and the Windows path
spellings are exercised on whatever host the suite runs on.

### Added

- Embedded branch chains and stacked diffs card directly into the Work view overview with a collapsible toggle.
- Walkthrough replay button visibility preference in Layout settings to allow showing or hiding the tour button in the window title bar.
- Horizontal scroll indicators with smooth cue transitions on repository tabs and view section bars.

### Fixed

- The native menu, the menu-bar status icon and the status popover stopped
  tracking the workspace on Windows. Every presentation payload was refused by
  `MenuState::validate`, and a refusal applies nothing, so all three surfaces
  froze on the startup state while `desktop:menu-state` repeated in
  diagnostics. Because the backend kept that startup state, it also judged every
  repository-scoped menu item disabled: File, Repository and Go entries, and the
  shortcuts bound to them, silently did nothing. macOS and Linux were unaffected,
  which is what kept it hidden — a tab stores its path normalised to forward
  slashes while the session keeps the OS-native spelling, and on those platforms
  the two strings are identical. On Windows they never are, so the switcher row
  marked active disagreed with the active-repository pointer, the repository
  switcher never showed work in progress, the status card fell back to a bare
  folder name instead of the tab's label, and the guard that keeps a stale menu
  click off the wrong repository rejected every click. Both spellings are now
  resolved through the same repository identity the rest of the app uses, and
  the switcher rows and the active pointer are derived from one source so they
  cannot disagree.
- A repository tab activated before its session finished loading produced the
  same refusal on every platform, for the moment that window lasted.
- Opening a repository from Explorer, a desktop shortcut, or "Open with
  GitPulse" started another copy of GitPulse on Windows and Linux instead of
  handing the request to the one already running — and then ignored the
  repository it was started for, because only macOS was reading it. Each launch
  brought its own window, its own file watchers and its own code-intelligence
  build over the same repositories, so repeating it stacked copies until the
  machine ran out. A launch now reaches the running GitPulse, which opens the
  repository and comes to the front; a login-item launch still stays out of the
  way rather than raising a window nobody asked to see.
- A native menu payload the backend cannot accept no longer costs the menus. It
  is repaired down to something sendable — losing the repository switcher at
  worst — instead of leaving the menu bar, the tray and the popover frozen on
  whatever they last accepted, and the reason is reported once rather than on
  every refresh.
- Two status-icon clicks landing together could leave the popover reporting an
  error instead of opening.

## [1.2.0] - 2026-09-15

A release about checks that were not telling the truth. Every fix here is a
report that read as an answer without being one: a doctor that compared a
version against itself and said `ok` for a binary running week-old code, an
installation check that named a cause it did not have, warnings dropped on the
way to the panel that promised to show them, and a measurement that silently
never happened on a window that had stopped painting. A check that could not
run must not read like one that ran and passed.

Repository trust is the other half. An approval made before 1.1.0 left every
linked worktree refused with nothing offering a way out — the app reported the
repository as trusted and never asked again, so worktree comparisons, collision
checks and the fleet view quietly dropped every sibling. Trust is now reported
as a scope rather than a yes/no, and the sidebar offers to extend an
approval that predates worktree coverage. Approvals are still never widened by
being read: extending is a decision you take, through the same dialog.

The new surface in this release, Firebase App Hosting, is built on the same
rule. Its backend and rollout listings are click-only rather than loaded on
render, because the upstream commands enable the App Hosting API on the project
they read — a read that bills is a decision, not a side effect of opening a
panel. What it buys is a join rather than a guess: App Hosting reports the full
commit SHA it deployed, so "this commit is live" is looked up against the graph
instead of inferred from a branch name and a timestamp.

That panel can now also deploy, and one action in this release changes what
production serves. Creating a rollout is neither reversible from GitPulse — App
Hosting publishes no rollback verb — nor idempotent, so it is the one place
here guarded twice rather than once: the target must be a full 40-character
SHA, the confirmation names the exact project, backend and commit and says
plainly that GitPulse cannot undo it, and editing any part of that target
disarms the confirmation so the values sent are always the values reviewed. The
policy gate runs before the process, not alongside it. And what the installed
CLI can actually do is probed rather than assumed, because the upstream
subcommand is registered only behind an experiment that is off by default — a
capability that could not be probed is reported as unknown, never as absent.

### Added

- App Hosting can deploy a named commit, not only report one. `Create rollout`
  is the only command in the Firebase module that changes what production
  traffic serves, and it is built to be refused easily and taken deliberately.
  The commit must be a full 40-character SHA — an abbreviation is an ambiguous
  target for something that reaches production, and is declined with the
  reason — and the deploying button does not exist until a confirmation naming
  the project, the backend, the commit and the fact that GitPulse cannot undo
  it has been read; changing any part of that target disarms it again. The
  write gate judges the argv before any process is spawned, and a contract test
  asserts that ordering directly rather than trusting it, because this argv is
  built in the Firebase module instead of being spelled out in the handler and
  is therefore exempt from the literal comparison the other commands get.
  `--token` is never passed, so no credential is placed on a command line other
  local processes can read, and `--force` is never passed either, so nothing
  here suppresses a prompt the user would otherwise have seen. A rollout that
  started is never reported as failed: if the CLI exits zero without confirming
  the result, the panel says so and warns against a blind retry, because
  upstream allocates a new rollout id per call and a false failure is what
  turns one deployment into two.
- The Firebase panel asks the installed CLI what it can do instead of assuming.
  `apphosting:rollouts:list` is registered upstream only behind the
  `internaltesting` experiment, which is off by default, and an unregistered
  subcommand exits non-zero having written nothing to either stream — which
  would have read as "no rollouts" rather than as "this CLI cannot answer". The
  probe lists a command *group*, so it needs no login, no project and no
  network, and the action is offered only when the subcommand is really there.
  A capability that could not be probed is reported as unknown rather than as
  absent, because the two have different remedies.
- The board's quick-add line can draft. Return still saves the typed line
  exactly as before, and then asks the configured model for a title and a
  description to review. Two rules keep it honest, and neither is a tiebreak
  applied afterwards: the task is written from the typed markers first and the
  model proposes against the saved result, so markers always win structurally;
  and the model can only ever touch title and description, because that is what
  the enhancement field type admits — priority, labels, owner, type, repository
  and due date are out of reach by type rather than by policy. The sentence
  shown before you press Return and the request made after it are derived from
  one value, so the promise on screen cannot name a field the request does not
  carry. Off by default, and remembered: it changes what a keystroke does, so
  it is chosen once rather than every time, and a stored value this build
  cannot read falls back to manual — the mode that spends a model call must not
  be the one a failed decode selects.
- Due is a control the sheet owns rather than the browser's `datetime-local`
  box. A trigger, a portaled month grid, and a word box that shares the board's
  quick-add grammar — type `friday 09:30` and press Return, the same phrasing
  that works on the quick-add line, which is also what proves the grammar is
  wired rather than duplicated. `taskDue` owns only what was unowned: the
  grammar of a date word stays with `parseQuickAddDue` and how urgent a deadline
  is stays with `dueState`, because the board sorts and filters on that and the
  sheet must not answer it a second way. All of it is local time — a due date is
  a day in the reader's week, not an instant, so the sheet cannot show "Sep 18"
  for a timestamp the board files under the 19th.
- The plugin package has a display name, and a mark where a client will actually
  render it. `name` is the install identifier, so the list showed `gitpulse`.
  The logo lives in `.cursor-plugin/plugin.json` and nowhere else: Cursor is the
  only one of the three hosts that renders a `logo`, Claude Code documents no
  field for one, and the Agent Plugins schema sets `additionalProperties: false`,
  so the same key in the portable manifest invalidates the package for a
  conformant client. `check-release-version` walks the Cursor manifest with the
  other three, so its version cannot drift from the release.
- Firebase App Hosting backends and rollouts, read through the `firebase` CLI
  and joined to the commit graph. `Build.source.codebase` carries `hash` — a
  full SHA-1, the same key `git cat-file` speaks — so "is this commit live?"
  becomes a lookup rather than an inference, and presence is read from the
  command's own `success` flag rather than from `is_ok()`, because
  `git_captured` returns `Ok` on a non-zero exit: absence is data, not failure,
  and reading it the other way would have made every rollout look locally
  present.

  The two listings are click-only and wear `Guarded<T>` on purpose, and this is
  the part worth stating plainly: `apphosting:backends:list` and
  `apphosting:rollouts:list` both declare `.before(ensureApiEnabled)` upstream,
  so *reading* them enables the App Hosting API on the Cloud project. REST does
  not avoid it — App Hosting's only OAuth scope is `cloud-platform`, full
  read/write, with no read-only counterpart of the kind classic Hosting accepts.
  A read that mutates a billed resource must be something you choose, never
  something a panel does because it rendered. Passing `--json` also implies
  non-interactive, which turns a would-be enablement prompt into a loud error
  rather than a silent one. `apphosting:rollouts:list` exists only in
  firebase-tools' source and is documented nowhere, so its envelope is parsed
  strictly and fixture-pinned instead of trusted to keep its shape.

### Changed

- Writing a task and asking the model to help with it are one pane again.
  Splitting the sheet into four panes fixed a sheet where nothing read as
  important and introduced a worse problem: the AI pane's *output* was drawn on
  the Task pane, beside the fields each suggestion would replace, so a reader
  pressed a button on one pane and the result appeared on another. Writing a
  task, scheduling it and improving its wording are one sitting, so they are now
  one pane in two columns. Only Agent still earns a tab — handing a saved
  revision to something that will act on it is a different decision, with its
  own risk and its own run history. A draft is still never tabbed.
- The suggestion picker can tell two attempts apart. Its rows read
  `state · model` plus `Task revision N`, which was the same string for two
  attempts by the same model at the same revision. A timestamp separates
  attempts made minutes apart and an ordinal separates attempts made in the
  same second; the ordinal is a reading aid derived from the page total, never
  an identity — the row's value is still the proposal id. State wording now
  comes from one table read by both the picker row and the heading it selects,
  which were previously the same literal list written twice.
- `extended_child_path` leaves a `PATH` already at the `execve` argument-size
  ceiling alone instead of appending to it. Growing a near-limit environment
  turns a working spawn into `E2BIG`, surfacing as "Failed to spawn git:
  Argument list too long" with nothing naming the cause.
- The vendored DevCouncil crates move to `b366f42`, taking the devmap store's
  schema from 20 to 22. A GitPulse built from the previous vendored tree
  refused the store its own repository already had — "schema version 22 is not
  supported by this binary (schema 20)" — and the code graph then answered
  "nothing" to every question, which reads exactly like a repository with no
  callers. `dc-proc` joins the vendored closure at the same time: it had never
  been vendored, but `dc-verify` and `devmap-extract` both took it as a hard
  dependency upstream, so a re-vendor without it fails to resolve rather than
  quietly building a stale tree.
- Anchored popovers have one owner. Ten surfaces hand-rolled the same panel — a
  clamp call, a dismiss call, and an `onMount` block pairing `addEventListener`
  with `removeEventListener` for some subset of pointerdown / click /
  contextmenu / scroll / resize / keydown — and they had drifted into ten
  different answers to the same questions, none of them visible at the call
  site. The action attaches to the popover node itself, so listener lifetime
  becomes popover lifetime: the old blocks lived for the whole component behind
  `if (!open) return` guards, so a component could hold four window listeners
  while showing nothing, and a node inside `{#if open}` cannot. What stays at the
  call site is what genuinely differs there — the dismiss selector, because what
  counts as "inside" is a per-surface fact and most sites must count their own
  trigger or the opening pointerdown closes the panel; focus restoration; and
  keyboard ownership, since a menu with roving focus already owns keydown and
  Escape is one branch of it.
- The task sheet's repository control names its links instead of counting them.
  The closed trigger draws a chip per linked repository, primary first and
  starred, with the summary sentence beneath for what chips cannot say — a
  remainder, or a link with no primary chosen. Its two rules moved out of the
  markup into `taskRepositories`, where they can be tested: a filter never hides
  a linked repository, because hiding a chosen row makes the control lie about
  what the task links to; and rows keep catalog order, because sorting linked
  rows to the top moves a row out from under the pointer that just checked it.

- A task handed to an agent now says what to keep and what to ask with. The
  preamble prepended to every copy — draft or saved brief — is the whole
  prompt: a run started from the handoff form sends only the task identity to
  Manvi, which reads the rest from the store, and a clipboard copy lands in a
  session that has never seen this repository. So everything the two agent
  guides say about DevMap and GitPulse was unavailable on exactly the path
  where an agent is least oriented. It now names both — the `gitpulse-insights`
  and `gitpulse-collisions` skills with the `gitpulse_*` MCP tools, the five
  `devmap` skills with the `devmap_*` MCP tools, the absolute `repo_path` every
  call needs, and this repository's own rule that a query which was unavailable,
  truncated or empty is not evidence of absence. The skill names are asserted
  against the directories that ship them, so the list cannot fall behind the
  package. It also says the thing the board's own tests have always been
  written around: the author's wording is evidence, not a first draft to tidy.
- Preserving the author's meaning moved from one on-device drafting kind to the
  block all three are built from. It sat only on `improve`, which left out the
  two kinds that need it most — `draft` writes the first version of a task from
  raw notes, and `extract` is under explicit instruction to leave material out,
  which is precisely where a model drops the error code the note was written to
  record. The contract asserts the structure rather than three strings: the
  kinds are derived from the Rust and TypeScript validators and cross-checked,
  and every branch may only add to the shared rules, so a fourth kind cannot
  reintroduce the gap.

- The two `@Guide` annotations no longer contradict the instructions above
  them. A guide steers the structured decoder token by token while the
  instructions are only something the model read, so where they disagree the
  guide wins — and both of them disagreed. "At most 12 words" is a budget a
  title cannot always pay: a note whose whole point is an error code and a
  symbol name spends most of it on the evidence, so the model bought the word
  count by rewording the identifier. And "two to five sentences" is a *floor*,
  which on a thin note is an instruction to invent — it repealed "if the notes
  are thin, stay general rather than guessing" from the layer that is actually
  enforced. The title guide now states the bound that is really checked (300
  characters, in `interpret` and again in the store) and says to go longer
  rather than reword evidence; the description guide caps at five sentences
  with no floor.
- The on-device prompt names the field that is not being written. Asked for a
  description with a title already present, the model would restate the title
  as the opening sentence; asked for a title, it would spend effort proposing a
  description the bridge then discarded. The clause appears only when that
  other field is actually in the prompt, because telling a model to leave a
  title alone when none was supplied asserts that one exists.
- A repository or label list that had to be shortened says how many it left
  out. Eight of forty presented as a closed list is how a model comes to write
  "affects both repositories" about a task that spans five more.
- The offer to widen a pre-repository approval moved above the branch list. It
  lived inside the worktrees panel, beside the rows it is about; adjacency read
  well and placed it badly. The sidebar body is one scroller and the branch list
  above it has no height cap, so on a repository with many branches the banner
  sat below the fold — and the refusal that sends people looking for it named a
  control they could not see. The refusal text now names the top of the sidebar,
  where the control actually is. Because the offer and the rows it affects are
  no longer one component, a grant made up there has to reach them:
  `repoStore.refresh` cannot carry it, since it re-hydrates under the existing
  `generation` and `generation` is precisely what panels compare to tell a stale
  response from a current one. The signal is its own store, and a counter rather
  than a flag — two extensions in one session are two events, and a boolean that
  has to be reset has a window in which it is wrong.
- A worktree row gives its name a line of its own. The single-line row could not
  hold the name, the session chips, the branch and the action rail at once: the
  name was the only flex item among shrink-0 chips, a branch capped at 90px and
  a permanently reserved rail, so it was the only thing that could give — and it
  gave all of it. Measured at the 360px default,
  `gitpulse-prompting-extraction-c8e628` rendered in 79px of the 210px it needs;
  at the 264px minimum it rendered in 0px and the branch painted straight
  through the change count. Line two carries the chips, the branch and the
  count, and the armed remove confirm moves there too — under the button that
  armed it, instead of splicing a 119px sentence into the name's line at the
  exact moment the reader needs to know which worktree is about to lose work.
  The right-edge mask is load-bearing rather than tidiness: the chips are
  shrink-0 and would otherwise paint through the row's edge, and the mask bites
  only when content actually reaches the last 14px, so a clipped row looks
  clipped instead of looking like a shorter branch name.

### Fixed

- The DORA change-failure rate and restore time no longer present a capped
  commit scan as the whole window. Both are derived from one `git log` that was
  fixed at `-n 200`, so on this repository the rate covered the newest 200 of
  532 commits in the default 90 days — 38% of the window — beside a card
  reporting release tags across all of it, and `git log -n N` returns the
  *newest* N, so the cut skewed both numbers recent. `cfr_sample_commits` could
  not surface this: it separates "measured" from "nothing to measure", but
  `200` is a plain positive number whether it is the whole window or a slice of
  it. The cap bought nothing to justify the blind spot — measured over a
  25,000-commit history, the scan costs 0.01s capped and 0.07s uncapped,
  against the 0.32s the lead-time loop already spends on `git describe` — so it
  now matches `MAX_PULSE_COMMITS` at 25,000, and the report carries
  `commit_scan_truncated` with the window total behind it when the cap is still
  reached. Both cards say when they read only the newest part of the window,
  because one scan feeds them both. The uncapped count is only taken when the
  scan actually hits the cap, and a count that cannot be read leaves the
  truncation flag set rather than letting a partial scan report itself complete.
- The DORA change-failure card no longer reports an empty window as `0%`. An
  empty commit window, a repository with no commits, and a shallow clone all
  left the rate at `0.0` with nothing to divide, and the card rendered that
  beside three measured numbers — a check that could not run reading exactly
  like one that ran and found nothing wrong. The sibling restore-time card had
  always declined to invent a number here; the failure rate could not follow it,
  because neither of its two existing signals can say "nothing to measure":
  `is_cfr_approximation` is set unconditionally at both construction sites, so
  it only ever means "heuristic", and unlike a restore time, `0%` is a
  legitimate answer when commits *were* examined and none were reverts. So the
  report now carries the denominator, `cfr_sample_commits`, and zero is the
  sentinel: the card shows `—` and says there were no commits in the window to
  examine. A measured zero still shows `0%`, and now names the sample it was
  measured over rather than leaving the reader to assume the whole window was
  read.
- The change-failure card's `Heuristic` pill was the literal word rather than
  the flag. `is_cfr_approximation` crossed the wire, was set by Rust, and was
  read by nobody, so a measured rate would have arrived still labelled a guess —
  and a stale label on a number is worse than no label, because it is believed.
  The pill and its caption now both follow the flag, as the restore-time card
  beside them always has.
- A repository approved before 1.1.0 made the repository the unit of trust kept
  every one of its worktrees refused, with nothing anywhere offering to fix it.
  The approval still admitted the checkout it named, so the app reported the
  repository as trusted and never asked again; the only way to extend it was to
  open a linked worktree as a repository, which nothing suggested. Worktree
  comparisons, collision checks, and the fleet view quietly dropped every
  sibling — honestly, saying each time that they had not been read, but with no
  way out. Trust is now reported as a scope rather than a yes/no, the worktrees
  panel offers to extend an approval that predates worktree coverage, and the
  refusal a linked worktree returns says so instead of telling you to approve a
  repository you already approved. Approvals are still never widened by being
  read: extending is a decision you take, through the same dialog.
- Installation health no longer invents a fault. GitPulse resolves `devmap`
  through `PATH` *plus* the GUI-launch fallback dirs, but spawned it with the
  `PATH` it inherited — under a Dock or Finder launch, launchd's
  `/usr/bin:/bin:/usr/sbin:/sbin`. `devmap doctor` resolves the bare `devmap`
  command that host MCP configs name against its own `PATH`, could not find the
  binary GitPulse had just resolved out of `~/.local/bin`, and reported "host
  MCP config names a devmap path that is not a file: devmap — this is not
  version skew". Nothing was wrong with the install; the check could not run
  and named a cause it did not have. Every child that reaches the bounded
  runner now gets the extended `PATH`, so this is fixed for `devmap`, the
  tool-install probes and the `curl`/`tar`/`cargo`/`go` ladder at once — a
  caller that chose its own `PATH` still keeps it.
- A warning `devmap doctor` raised could reach a panel that then said it "found
  nothing to report". The warning fields were written out by hand and devmap
  had six, so `stray_state_warning` was dropped. They are swept out of the
  payload now: unrecognised fields are shown last rather than discarded.
- Warnings are bounded before they are rendered, and say so with both numbers
  when they are shortened or the list is capped. `stale_server_warning`
  enumerates one process id per running `devmap mcp` — 84 of them on the
  machine that reported this — into a single line.
- `npm run mcp:doctor` no longer reports a clean pass over binaries running
  older code. `gitpulse-mcp` and `gitpulse-hook` report only their package
  version, which is a *release* identity: it does not move when a fix lands
  between releases, so the doctor compared 1.1.0 against 1.1.0 and said `ok`
  for a hook built the day before the repository-trust fix — while that hook
  went on handing users the pre-fix refusal. `mcp:install` now records a digest
  of the sources it compiled, and the doctor re-derives it as a third verdict.
  An install nobody recorded reports *unverifiable* rather than `ok`, because
  one that was never checked must not read like one that was checked and
  matched.
- A refusal embedded in the collision-guard notice no longer brings its own
  full stop with it, which was rendering "…covers all of them.. Other
  worktrees may hold…" in every agent session inside an untrusted worktree.
- The walkthrough no longer waits on a frame that may never arrive. Its
  spotlight was positioned from a measurement taken inside
  `requestAnimationFrame`, so on a host that had stopped painting — an occluded
  or minimised window, a background tab, a headless runner — the measurement
  never happened: no highlight was drawn, and the step said "The Open menu is
  not currently visible" about a control that was on screen. The measurement is
  now bounded, so it lands whether or not a frame does.
- Hook payloads from Cursor are read and answered in Cursor's schema rather
  than Claude's, which had broken the session brief in both directions. Cursor
  native `sessionStart` sends `workspace_roots` and usually no `cwd`, so every
  Cursor session looked like a session with no repository and got no brief at
  all; and Cursor injects only a top-level `additional_context`, so a brief
  that *was* generated parsed as valid JSON and was then ignored. Cursor
  `preToolUse` is a permission hook whose schema is not Claude's either, and
  emitting Claude's nested `permissionDecision` there blocked the tool — it now
  emits nothing and fails open. The host is chosen by a non-null
  `cursor_version`, not by event-name casing: Claude plugins running on Cursor
  still send camelCase `sessionStart`. Claude's own output is unchanged.
- An agent worktree's kind and slug come from one scan instead of two searches
  that could disagree. The kind was found by locating `/.<name>/worktrees`, the
  slug by independently finding the first `/worktrees/` in the whole path — so
  any ancestor directory named `worktrees` captured it, and
  `~/worktrees/app/.claude/worktrees/session-abc` reported its slug as `app`.
  Every session under such a parent collapsed into one label, which is the
  exact merging the slug exists to prevent. Two further shapes were misread on
  the way: `.GIT/worktrees` is git's own metadata store on the
  case-insensitive volumes macOS and Windows ship by default, and was reported
  as a real agent of kind `GIT`; and `/repo/../worktrees/x` reported an agent
  of kind `.`. Windows separators are matched in the same pass, so an agent
  worktree there is no longer labelled hand-made. Both implementations of the
  rule — the Work view's and the backend's — now answer to one shared corpus,
  so they cannot drift apart silently again.
- An agent-session count taken from a capped sample no longer reads as an exact
  total. The worktree walk is bounded, and a kind whose only worktrees fell
  past the cap was missing from the list outright rather than undercounted. The
  cell now carries the bound with it.
- The rule deciding whether a vendored manifest still inherits from a workspace
  has one owner. The vendor contract test carried its own copy, and when the
  copy in `vendor-crates.mjs` learned that a description is prose, the test's
  did not — so `dc-proc`, which describes itself as "shared by every place this
  workspace shells out", vendored cleanly and then failed the very contract
  that confirms it vendored cleanly.
- The worktree trust refusal named a control the UI does not have. It said
  "Extend Trust" while the button read "Extend trust to every worktree" in the
  left sidebar's Worktrees section, so a reader handed those words found nothing
  on screen and concluded the control had been removed — one of them read the
  source to find a banner that was visible the whole time. Naming a control by
  the wrong name is worse than naming none. The message is also shorter: the
  sentence before it already says approving any working tree covers the family,
  so restating the cheap path said the same thing twice. A new contract test
  pins the string against the button's own label, because Rust owns the message
  and Svelte owns the button and nothing else compares them.
- Choosing which suggested fields to accept no longer marks the task edited. The
  sheet marks dirty from any change inside its form, so the unsaved-edits guard
  was refusing the very acceptance the checkbox was selecting.
- The platform-vocabulary guard reads a comment for its whole length, and
  resumes scanning the moment it ends. It decided comment-or-not one line at a
  time, and the house style indents a block comment's continuation lines as prose
  rather than gutter-marking them, so line two was read as template text and a
  platform named in the explanation was reported as output. 629 comment lines in
  the scanned trees read that way; the guard was green only because none of them
  happened to name a platform, and the first that did was reworded to appease the
  bug. The reverse half matters as much — `<!-- why --> ⌘K` really does print a
  glyph, and the old line test skipped that line whole. The one way comment
  tracking can fail silently is an opener it should not have believed, which
  skips the rest of the file as prose, so the scanner now reports whether it
  closed what it opened and every scanned file is asserted to do so: a blinded
  scanner must not read as a clean one.

- A draft copy that had to cut an oversized description said so instead of
  ending mid-sentence. Notes are deliberately kept whole until the save
  boundary reports them, so an unsaved draft can carry more than a saved task's
  64 KiB — and the copy silently truncated to that cap, leaving an agent to
  answer as though it had read the rest. Same contract the model budgeters in
  `ai/prompt.rs` already follow: cut, and say so inside the text that was cut.
- The Swift bridge bounds a generated title in the unit everything downstream
  counts in. `String.prefix` counts grapheme clusters; `interpret` and the
  store both count Unicode scalars, and those are not the same number — one
  family emoji is one grapheme and five scalars. So the cut was wrong in both
  directions: a 300-grapheme title could carry 1500 scalars and be refused by
  the store *after* the model had already run, while on plain ASCII it landed
  exactly on 300 and made that refusal unreachable, so an over-long title was
  silently clipped instead of caught. The cut now counts scalars and stops on a
  whole character, so it never severs a combining mark or a ZWJ sequence.
- The assist button says which operation will actually run. The drafting kind
  and the button's verb were two separate readings of the same three fields, so
  they disagreed: with notes present the button read "Draft" while the request
  carried `extract`, and on an empty task it read "Improve" while the request
  carried `draft`. Neither expression was reachable from a test — both lived
  inside the component — so nothing caught it. The verb is now derived from the
  kind rather than re-read from the state, and both live in `taskEnhance` where
  they are covered.
- The archive-separation plan names the commit its vendored store was re-synced
  to. The closure moved to `0944ef51` and the plan still named `b366f42`, so the
  plan's own drift guard was red. Its other five checks re-read the new source
  and still hold — `work_items` has no `archived` column, `put_item` accepts
  exactly its eighteen named fields, `list_items` filters on exactly six, and
  the schema version is unchanged — so only the reference had gone stale.
- A task harness check asserted the button verb a bug used to produce, and so
  failed on both renderers. On a brand-new task — no notes, no title, no
  description — `draftingKind` returns `draft` and `draftingVerb` renders that
  as "Draft", but the check looked for `button("Improve with Manvi")`, and the
  harness matches button text exactly, so the lookup returned `undefined`.
  "On an empty task it read 'Improve' while the request carried `draft`" is the
  precise disagreement `draftingKind`/`draftingVerb` were extracted to end, so
  this line had been pinning the defect rather than the repair — it would have
  gone green again only if the bug came back. It now asserts "Draft with
  Manvi", which fails if the verb ever drifts off the kind again.

  Worth recording because of how it was nearly dismissed: it was carried in
  notes as a known pre-existing failure, on the strength of it also failing
  against a reverted baseline. That only established it predated one branch.
  The same check reads `"pass":true` in the 2026-09-14 CI log, so it was a
  regression with a cause, not a standing exception. "Fails on the baseline
  too" is not evidence that a failure is expected.

### Verification

Built and installed on macOS (Darwin 27.0.0, aarch64) from `main` at `28e6f3a`,
after three branches were merged into it: the App Hosting rollout work, the
empty-window change-failure fix, and the capped-commit-scan disclosure. The
tagged commit differs from that built tree only by this changelog entry.

- `npm run ci:local` → exit 0, **15 passed · 0 failed · 0 skipped of 15 gates**.
  Every number below comes from that single run.

  An earlier run of the same gates is *not* reported here, and the distinction
  matters more than the result did. Sources were edited while it was still
  running, so its later gates describe a tree that no longer exists; reporting
  them would have been the exact substitution this release is about — a check
  that could not run reading like one that ran and passed. It was discarded and
  the gates were re-run from a clean tree.
- `npm run check` → `svelte-check` over **5087 files: 0 errors, 0 warnings, 0
  files with problems**, then `tsc --noEmit` clean.
- `npm run coverage` → **7100 passed, 0 failed** across 504 test files.
- Rust tests under `cargo llvm-cov` → **2584 passed, 0 failed, 19 ignored**
  across 79 test binaries, summed from the individual `test result:` lines
  rather than read off a tail: this shell is zsh, where a piped `tail` launders
  both the counts and the exit status.
- `npm run test:browser:all` and `npm run test:webkit:all` → **894 checks across
  13 harnesses on each engine, 1788 in total**, headless Chrome 152 and
  WKWebView both green. The Firebase harness accounts for 85 of each engine's
  checks, up from 36, covering the rollout confirmation and the capability probe.
- `npm run check:coverage` → floors hold: frontend lines **96.17%**
  (12842/13354), frontend branches **89.47%** (12554/14032), Rust lines
  **85.36%** (69057/80902).
- `npm run check:ipc` → **224 handlers**, 0 orphaned, 0 missing.
  `npm run check:types` → **67 contracts, 167 structs, 1168 fields**, 0 drift.
  Both counts moved twice as branches landed and were read back from the
  checkers at each step rather than added up by hand; the documented-counts
  contract passes 13/13 over the four tracked docs.
- `npm run check:release` → `OK: all version sources agree on 1.2.0` across all
  ten manifests.
- `npm run tauri build` → exit 0, first attempt, release profile in 1m 30s.
  `GitPulse.app` and `GitPulse_1.2.0_aarch64.dmg` (21,974,040 bytes), every
  nested helper (`gitpulsed`, `gitpulse-mcp`, `gitpulse-hook`) ad-hoc signed
  before the outer bundle.

  The install was verified rather than assumed: `diff -r` between the built
  bundle and `/Applications/GitPulse.app` reports them identical, and all four
  binaries match by SHA-256. `codesign --verify --deep --strict` on the
  installed copy: *valid on disk*, *satisfies its Designated Requirement*, all
  three helpers validated, designated cdhash `a755a292ca1f8749…`. Not notarized
  — no Apple credentials in the environment, as usual for a local build.

  `hdiutil info` was checked for an attached `dmg.*` volume before the build,
  not after one failed; only system simulator runtimes were mounted.
- `npm run mcp:install` → `gitpulse-mcp` and `gitpulse-hook` replaced at 1.2.0,
  provenance recorded at source digest `36f4f49a2e01672c…` over **676 files**.
  `npm run mcp:doctor` → OK on all three claims.

  The digest is the whole reason this was caught. Before the reinstall, the
  doctor reported the version it wanted (1.2.0) and the store schema it wanted
  (22) on *both* sides and still failed, because the recorded digest was
  `06abf2cc16fb5fed…` over the same 676 files while the tree had moved to
  `36f4f49a2e01672c…`. Version is a release identity and does not move between
  releases, so two of the three verdicts would have passed a binary running
  pre-merge code.
- Superseded build evidence was pruned to the single entry whose chunks match
  the shipped build, **39 MB down to 9.8 MB**. Revision alone could not identify
  it: two builds of the same commit `28e6f3a` produced *different* chunk hashes
  (`main-1nI-zcB3.js` and `main-CJc8Sj5r.js`), so an entry can carry the right
  revision and still not be the one that shipped. The surviving entry was
  matched two independent ways — `dist/index.html`, and the chunk name embedded
  in the installed binary itself, which agree on `main-CJc8Sj5r.js`.
- Consolidation removed seven worktrees and three branches. Each branch was
  deleted with `git branch -d`, which refuses an unmerged branch, so the merge
  was confirmed by the tool rather than asserted; every worktree HEAD was
  separately checked to be an ancestor of `main` with zero unique commits, using
  a test carrying its own discrimination case so that an always-true check could
  not pass for one. About **57 GB** was reclaimed: 38 GB of worktrees, 18.7 GB
  of `target/debug` and stale coverage instrumentation, and the pruned evidence.

**What is not verified here.** Notarization is absent, as above. Nothing was
pushed: `main` is ahead of `origin/main` and the tag is local, so the
CI-provenance precondition in `release:ready` — a successful push run of
`ci.yml` and `coverage.yml` on the tagged commit — is not satisfied, and no
draft was prepared. The App Hosting panel, including the new rollout action, was
exercised by its own harness and unit tests only; no live Firebase project was
contacted and no rollout was created, deliberately, because creating one changes
what production serves and both listings enable the API on the project they
read. `docs/PROMO.md` needed a handler-count correction that is not in any
commit: `.gitignore` excludes it, and its contract test reports *skipped* rather
than passed where the file is absent.

### Changed — vendored crates

- The vendored DevCouncil closure is re-synced to `devcouncil@0944ef51`, moving
  the ten `dc-*` and `devmap-*` crates from 0.2.2 to 0.2.3. `vendor:check` had
  been failing — every crate `local: clean`, `upstream: drifted` — because the
  record was pinned at `b366f420` while that repository's `main` moved on; it
  now reports `upstream: matches` for all eleven and exits 0.
  `check:vendor-schema` confirms the vendored store schema is still 22, so this
  is not a migration: an existing store opens unchanged.

  Only the ten vendored packages moved in `Cargo.lock`, confirmed by name — a
  blanket 0.2.2 → 0.2.3 rewrite is the shape that has corrupted an unrelated
  dependency sharing that version before, and cargo resolved this rather than a
  text substitution.
- The end-to-end half of the pre-repository-approval test asserts
  `EXTEND_TRUST_CONTROL` instead of its own copy of the button label. Spelled as
  a literal it passed while the message and the button disagreed, then failed on
  the commit that made them agree — the exact drift the constant exists to
  prevent. The unit test beside the constant already referenced it; this one was
  missed, and the suite rather than the diff is what found it.

### Hardened — release automation

- Remote release verification (`release-state.mjs`) is hardened against three
  failure points before deployment:
  - Line endings: notes round-trip comparison during `finalize` normalizes CRLF
    (`\r\n`) to LF (`\n`), preventing spurious refusals when GitHub's Releases
    API converts markdown newlines.
  - Asset digests: SHA-256 digest inspection accepts uppercase hexadecimal and
    normalizes to lowercase before snapshot comparison.
  - HTTP 404 handling: the API helper allows missing endpoints unconditionally
    when `allowMissing` is true, regardless of child process exit status.

## [1.1.0] - 2026-09-14

A feature release that began as a patch. What was staged as 1.0.1 — the
repository-trust gate and the hardened file saves — was never published, and
ships here instead of on its own.

The tasks page was rebuilt around the work you do most: adding a task, finding
one, and handing one to an agent. Nothing on the board is hidden without saying
so, and the agent handoff is one form rather than two that had drifted apart.
Branch names get a line to themselves, drafting can run on the Mac instead of
over a socket, and DevMap builds its own index rather than answering every
question with an empty result.

The fixes are mostly of one kind: failures the app was *misreporting* rather
than merely failing. Truncated Git output that read as a complete short answer,
a plugin whose hooks were installed nowhere while its doctor said `ok`, and an
untrusted checkout described as a broken one.

### Added

- Quick add: one line creates a task, with `!priority`, `#label`, `@owner`,
  `due:`, repository and `::` note markers parsed as you type and shown as
  chips before anything is written. The line is capped and refuses rather than
  truncating, and the `a` key focuses it.
- A View menu that persists: hide columns you do not use, choose which fields
  each card shows, and reset. A board hiding work says how much and where.
- On-device drafting with Apple Intelligence on macOS 26 and later, as a second
  engine beside Manvi. Titles and descriptions are written on the Mac and never
  reach a socket. Where the framework is unavailable, the reason it gives is
  shown rather than a generic failure, and a build without the bridge says so
  instead of blaming the hardware.
- A handoff sheet on the board: launch an agent in two clicks, with the checkout
  already resolved, without opening the task.
- DevMap builds its own store on first use. Opening a repository with no index
  used to answer every code-intelligence question with an empty result, which
  reads exactly like a clean one. Component status is reported per component
  with its warnings kept separate, so a partial DevCouncil install is never
  rendered as a complete one, and a rebuild chooses between a full manifest
  pass and an incremental one instead of rebuilding on every change. The suite
  and agent-integration panels and a fleet-wide index sweep come with it.
- `gitpulse-hook --version` answers with its build and every subcommand it
  serves. No host sends it; `mcp:doctor` needs it because silence is a
  legitimate answer to every real hook invocation, so nothing else can tell an
  absent binary from a current one.
- First-run walkthrough: an interactive tour that highlights the controls
  themselves as you open a repository, try views, and explore Tasks and
  Settings, rather than describing them from a panel off to one side. The card
  anchors to the control it is describing — taking the space below it where
  there is room and above it where there is not — scrolls that control into
  view, and follows it as the window resizes. It sits below menus, trust
  prompts and Settings in the stacking order, so it never covers what it is
  pointing at, and it observes its target only while a step is on screen:
  nothing polls, and no listener outlives the step that created it. Replayable
  at any time from **Walkthrough** in the title bar.
- An **Archive** dock on the tasks board: completed tasks for the current
  scope, with their own search and **Load more**, and a header badge carrying
  the server's total rather than the loaded page. A selection restores to any
  other status, or is deleted, through the same confirm-and-retry dialog every
  other bulk change uses — the dock owns no write path of its own. It says
  whether the Done column is still on the board and offers the same hide the
  View menu owns, rather than keeping a second flag that could disagree with
  it, and the board's hidden-column banner offers the archive by name once
  Done is off screen. The panel reports the loaded count against the total for
  as long as they differ, and an archive that has not been read — the query is
  deferred while the window is in the background — says so instead of reading
  as an empty one.

### Changed

- The task editor is four panes — Task, Organize, Assist and Agent — instead of
  one long scroll, with the title first.
- The agent handoff is a single shared form used by both the board sheet and the
  editor, so the two cannot disagree about what will run. Provider, connection
  and permission are remembered between launches; `bypass` is not, and has to be
  chosen with its acknowledgement each time.
- The right-click menu groups status, priority, due date and owner into
  submenus, and disables what it cannot currently write.
- Sidebar branch rows are two lines. The name has the first line to itself and
  every measured number — lines added and removed, files changed, ahead and
  behind upstream, commits ahead of the base, provenance, author and commit
  age — sits on the second. On a default-width sidebar the single line gave the
  name whatever its row of counters and buttons left over, which was often
  three characters: real branches rendered as `b..`, `d..`, `r..`. Measured on
  a 320px sidebar with churn and divergence present, the name went from 52px to
  198px — 8 characters to 31 — at a cost of 22 visible rows to 16.
- The commit age carries staleness itself, tinted amber, instead of a separate
  `stale` chip repeating the same verdict less precisely beside it.
- Author and commit age were already on every branch record and shown on no
  row; they are now on the second line, and are the first things dropped when
  a narrow sidebar runs out of room. Counts are never clipped.
- **Appearance › Sidebar branch rows** switches back to the dense single-line
  list, which fits roughly 45% more refs on screen.
- Sidebar branch rows are three lines by default, because two was too cramped.
  The name keeps line one, the numbers — churn, uncommitted work, files, ahead
  and behind, freshness — keep line two, and the last commit's age and author
  now have line three to themselves, so a branch with many numbers no longer
  squeezes the author. A branch row is 62px tall (56px compact), measured
  rather than chosen, against 40px (34px) for two lines; headers, folders and
  tags keep their height. **Two lines** stays in Appearance, listed after
  **Three lines**. A saved "two lines" is moved to three once, because it was
  the old default far more often than a choice; picking it again afterwards
  sticks, and "one line" is never touched.
- Four macOS-only surfaces that shipped on every platform are hidden where they
  cannot work, decided by a capability the host reports once rather than a
  platform test repeated at each call site. Hidden rather than disabled: a
  permanently greyed control invites a hunt for the setting that enables it.
  The settings catalog still declares them, so they are provably hidden rather
  than quietly deleted.
- RUSTSEC-2024-0429 (`glib 0.18.5`) no longer applies: the September 2026 GTK
  migration moved the Linux stack to `glib 0.22.9`. On 2026-09-13 the tree
  passed `cargo audit --deny warnings` across 550 Rust dependencies and
  `npm audit` across 175 npm dependencies with no reported advisories. These are
  dated advisory-database checks, not exhaustive source or runtime verification.
- The IPC surface grows to 220 handlers, and the Rust/TypeScript contract check
  to 65 contracts across 1,104 fields.
- Repository trust is granted to the repository, not to one checkout. A linked
  worktree is no longer a second decision: approving any working tree covers
  the checkout the repository lives in and every worktree of it, including ones
  created later. Agent worktrees under `.claude/worktrees/` now open, index and
  report without a prompt each, and removing a worktree no longer asks for the
  target separately.

  The shared surface a trust decision is actually about — one configuration,
  one hook directory, one object database — was always repository-wide, so
  asking per checkout bought no authority it did not already grant. What
  membership means is now proved rather than assumed: a checkout is covered
  only when the approved Git directory vouches for it, by holding the
  repository as a real `.git` directory or by carrying a registered
  `worktrees/` entry whose `gitdir` names that checkout back. Pointing a
  gitfile or a symlink at a trusted common directory is a claim, not evidence,
  and is refused.

  Revoking now reaches the whole repository, including approvals recorded
  separately for its other worktrees, so a revocation cannot be partial.

  Approvals made before this release keep working and are *not* widened: each
  authorizes exactly the checkout it named, so upgrading re-prompts for nothing
  and silently grants nothing either. The scope of the decision changed, and a
  decision taken under narrower terms should be re-taken rather than
  reinterpreted — so the first approval after upgrading is the one that covers
  the family, granted through a dialog that now names that scope.
- Repository hygiene settings resolve in two layers: one host-wide default that
  every repository inherits, and an explicit per-repository override. Scope now
  decides where a setting lives. Retention had no default before, so every newly
  opened repository restarted at 30 days and a house rule had to be retyped per
  repository; and the shared-cache review — which measures caches owned by the
  host rather than by any repository — was stored per repository too, so opting
  in from five repositories scheduled five weekly scans of the same caches while
  opting in from one applied nowhere else. **Settings › Repo hygiene** gains a
  **Hygiene defaults** panel for the inherited values, and each control names the
  scope it governs.

  Settings stored by earlier versions are adopted when their repository is next
  opened rather than in one sweep, because the browser storage holding them
  cannot be enumerated for them up front; the old record is removed as it is
  adopted. A stored retention becomes an override only where it departs from the
  default, so a repository that had simply been left at 30 days stays an
  inheriting one.

  This layer governs the previewed cleanup in **Insights › Storage**. The
  scheduled global cleaner keeps its own retention in the backend policy file,
  because the headless worker that reads it has no browser storage to read — the
  two remain separate mechanisms.

### Fixed

- Turning off the last visible column reset every column back on, silently
  discarding the other five choices. The toggle now refuses, and the menu marks
  that one row closed.
- A prepared agent run was lost if the launch that followed it failed; the
  attempt is now published as soon as the store accepts it, and can be retried
  or recovered from the task's Agent tab.
- The due-date and owner rows of the context menu were offered as enabled while
  writing nothing.
- The editor offered to let Manvi draft a task while Apple Intelligence was the
  selected engine.
- Concurrent Git commands could return a truncated answer that looked like a
  complete short one. macOS has no `pipe2`, so a pipe is created and *then*
  marked close-on-exec in two separate steps; a process started on another
  thread in between inherits the half-built pipe and keeps that copy for its
  whole life. A stolen write end means the pipe never reaches EOF, so the read
  burns its grace window and hands up a prefix. Diffs failed to load, branch
  and tag labels went missing from the graph, and commit details came back
  empty — twenty-one of the forty-three events in one diagnostics report were
  this single bug. Child creation is now serialized across both spawn seams:
  measured on eight threads, 147 of 25,415 children (0.58%) inherited a foreign
  descriptor before the fix and 0 of 12,944 after, at a cost of one spawn
  syscall behind the lock (321µs median, 614µs worst over 300 `git` spawns).
- The repository status publish gate compared a hand-written list of eleven
  fields and silently ignored `warnings`. A repository whose churn had stopped
  being partial compared equal and never republished, so the explorer kept
  showing "counts may understate reality" for numbers that had since parsed
  cleanly. The gate now derives its comparison from every field the wire
  carries, treats an omitted and an empty list as the same fact, and compares
  array values element-wise instead of by identity.
- The plugin package installed only its MCP server, while its own manifests
  spawn `gitpulse-hook` for the collision guard, the command gate and the
  session brief — so a validated, fully tested plugin shipped with two gates
  permanently disabled and `mcp:doctor` reported `ok` throughout. The two
  failures are not symmetric: a missing server surfaces as a server that will
  not connect, but a hook that cannot start is a non-blocking error the host
  swallows, making it indistinguishable from a gate that ran and found nothing.
  Both binaries are now installed and given separate verdicts, and a derived
  contract test reads the executables out of the shipped manifests.
- An untrusted checkout was reported as `[invalid_worktree]` — the code said the
  opposite of the message it carried. Resolution runs Git, so a trust refusal
  happens before a single fact about the worktree has been established; the
  trust test now runs ahead of the arms that are verdicts about something
  actually examined. A path that is not a repository at all still reports
  `invalid_worktree`.
- The status popover's panel had been thinned to .55 alpha during the glass
  pass, which put its accent tokens at 2.1–2.5:1 against a white or black
  desktop. The panel floats over an arbitrary wallpaper, so its opacity is the
  only thing decoupling the text from it, and .8 is the lowest value clearing
  4.5:1 at both extremes. No glass is lost: a fifth of the desktop still shows
  through, under the hue field, the sheen and the tint.
- Three developer-facing guards were measuring the wrong thing, each now fixed
  with a test that fails against the pre-fix code: the custom-property sweep
  matched only the first declaration on a line, so three of the status
  popover's four hue channels read as undefined; the status browser fixture
  carried its own copy of the glass ladder and neither appearance arm, so it
  validated a surface that never ships; and the vendored macOS ports warned
  only in release builds, where a debug run could not see it.
- The code-intelligence browser fixtures had drifted from the wire shape they
  claim to speak, so three harnesses were exercising failure paths instead of
  the behaviour they name, and a field-name contract check could not see it.
  The palette harness had been failing, unrun, through a release because every
  caller hand-listed which harnesses to run and none named it; runs are now
  derived from the registry.
- **Menu bar status icon: the glyph is drawn at menu-bar weight.** The pulse was
  stroked at 2px in a 36px template shown at 18pt, which measured 1pt on screen —
  thinner than the count printed beside it and than every neighbouring icon, with
  over half the mark left as anti-aliasing fringe. It is now a 3px stroke, the
  ~1.5–2pt weight macOS menu-bar glyphs carry.
- **Menu bar status icon: the count beside the glyph can be cleared again.**
  Turning "Show counts beside the icon" off, closing the last repository or
  opening a bare one stopped updating the count but left the last value on screen
  for the rest of the session: `tray-icon`'s macOS `set_title` ignores `None`
  outright, so nothing cleared the button. GitPulse now sends the empty title
  that actually clears it — already what `None` meant on Linux, and ignored on
  Windows, so no behaviour changes there.

### Security

These narrow what GitPulse does on your behalf; no surface is widened. Opening
a repository is an explicit decision, and ordinary file saves no longer follow
links out of the entry they target.

- Opening a checkout requires an explicit **Trust and Open** decision before
  GitPulse runs Git against it. Path inspection is filesystem-only: a canceled
  or failed approval starts no watchers, status hydration, dependency scans, or
  code indexing. Trust permits that checkout's Git hooks, helpers, and project
  tools — including code in submodules — to run with your account's
  permissions. It is an execution decision, not an OS sandbox, and not a claim
  that the project is safe.
- Remembered grants live in the application configuration directory, outside
  repository policy and task files, and bind the canonical checkout, private
  Git directory, common Git directory, and their filesystem identities.
  Replacing a checkout or redirecting a gitfile requires fresh approval.
- Linked worktrees are approved separately. Shared Git-directory discovery is
  filesystem-only, and removing a worktree requires trust for the target as
  well as the parent, because Git may scan the target internally.
- Native Git, background analysis, DevMap, PTY startup, and MCP reads all
  enforce trust, and MCP cannot grant it. A refusal is an explicit error or an
  unavailable result, never a successful empty scan.
- Global tool probes run from a neutral filesystem root. Installing a tool from
  local source requires approval for the checkout used to build it.
- **Revoke repository trust** on the repository tab closes the tab and blocks
  subsequent operations. Terminals and agent tasks already running keep the
  authority they were given; stop those separately.
- Filesystems that cannot supply a stable creation identity are refused with an
  explanation rather than trusted silently. Trust decisions are local to this
  installation and are not portable project metadata.
- Editor and documentation saves replace file entries atomically under pinned,
  symlink-free parent directories, so saving one hard link no longer truncates
  the inode shared by its other names. External symlinks and special files are
  refused; nested paths, empty files, internal symlinks, and executable
  permissions still work, under the existing 8 MiB budget.
- Platform metadata preservation — macOS metadata copying, Linux ownership and
  extended attributes, Windows replacement — now fails the save rather than
  silently dropping metadata. Linux saves clear set-id and file-capability
  privileges as ordinary content writes do, with metadata work bounded to 512
  attributes and 1 MiB of values.
- A save that loses a race to a concurrent change fails with an error naming the
  retained recovery content. This is not an OS sandbox against a process already
  running with your rights.
- The working directory a child process is spawned in is pinned by descriptor at
  admission, and the child is re-anchored against that pin. The directory the
  trust gate admitted could previously be substituted between the check and the
  child starting. The re-anchor costs +123% per spawn, so a privately held path
  skips it.
- Dependency scanners no longer load repository-controlled code while scanning.
  Composer ran the project's own plugins and scripts, a Go scan let the module
  pick its toolchain, and `cargo-audit` went through the repository's alias
  table. Each is now invoked so that scanning a tree cannot execute it.
- The reserved harness policy endpoint forwarded the caller's string to the
  sidecar as `root`, so it answered for a path this process had never resolved.
  It resolves first, and returns `unchecked` carrying the resolution failure.

### Documentation

- Installation and first-run each have a single owner under `docs/`. The README
  had grown to 433 lines answering every question at once, and the wiki answered
  several of them again in its own words, so "how do I install this" had two
  implementations that could disagree. There is now a documentation index, a
  canonical installation guide, and a first-repository walkthrough; the README
  keeps what only it can do, and the wiki pages link to those owners instead of
  restating them.
- Corrected while moving: release availability, signing and quarantine,
  repository trust, optional tools, network boundaries, and the difference
  between a feature being implemented and being qualified. A version in a
  checkout is not a published release, and the docs now say so where readers act
  on it.
- The architecture-docs contract resolves every local link in the tracked
  documentation and fails naming the file and the href, so a moved guide cannot
  leave a dangling link behind. It carries a vacuity guard: too few links
  resolved means the walk broke, not that the tree is clean.

### Development

- `npm run ci:local` runs every gate CI runs, and no longer stops at the first
  failure. It was a single `&&` chain — the one shape `ci.yml` deliberately
  refuses, where "the first failure hides all of them, so a red build reports
  one problem per push and each fix reveals the next". The local gate had the
  defect the remote one was hardened against, so a machine that could have
  reported four problems at once reported them one push at a time.
- The WKWebView sweep is part of that run on macOS. CI runs the browser
  regressions under Chrome on Linux and under WKWebView on macOS, but only the
  Chrome half was in the local chain — so the engine that produced the only
  CI-only failure of this release was the one engine nobody could run before
  pushing. A derived contract test now fails when a workflow gains a gate the
  local runner does not have, and when the runner claims a gate CI no longer has.
- A gate that cannot run on this host is reported as skipped and named in the
  summary rather than counted as a pass, and the Rust step passes the
  `--no-fail-fast` and `--locked` that CI passes, so one failing test binary no
  longer ends the run.
- The pre-push hook refuses a release tag whose commit has not passed CI. The
  release gate requires a successful push run of `ci.yml` and `coverage.yml` on
  the exact tagged commit, and neither workflow triggers on tags, so a tag pushed
  too early spent three platform builds before being refused. The hook now runs
  the gate's own check, which fails closed when GitHub cannot be reached.
- The status harness waits for the popover's transitions to finish rather than
  for a fixed delay. Svelte's `slide` holds an inline `overflow:hidden` and
  unmounts an outroing node from its finish callback, so a probe measuring
  mid-transition read the transition instead of the rule — a failure only a host
  slow enough to still be animating ever saw. It waits on the animations'
  presence, which is what Svelte's cleanup removes, and reports its own headroom
  with the verdict.

## [1.0.0] - 2026-09-11

First major GitPulse release. The `v0.1.0` tag was cut the day before, but
GitHub never published it: installer uploads rewrote the draft's `tag_name`
to `untagged-<hex>` and finalize aborted with every installer already on the
draft. That desktop work — native menus, the macOS status popover, repository
hygiene, the rebuilt command palette, and the workbench — ships here together
with core Git workflow improvements, DevMap / code-intel hardening, and a
release pipeline that can finish after GitHub detaches a draft tag.

### Added

- Expand the native application menu with Go submenus for all 16 view sections,
  zoom controls, and Help entries for documentation, shortcuts, diagnostics,
  optional-tool setup, release notes and issue reporting. Section navigation
  reveals the repository pane from Fleet. Repository commands disable when unavailable.
- Add live menu checkmarks and progress labels, an open-repository switcher,
  clear-recents, staging and branch actions, parked-operation controls,
  copy/reveal/remote utilities and manual update checks.
- Add an optional icon-only macOS status item opening a compact light/dark
  popover: repository switching, changed/staged/conflict/stash cards, last-fetch
  sync counts, parked-operation and busy-work chips, History/Pulse/Fleet/Terminal
  shortcuts, copy/reveal/remote/appearance utilities, expandable details and
  contextual review/recovery actions. Refresh and appearance stay in the panel.
  Open GitPulse restores the main window; closing the main window while enabled
  preserves its session. Copy, refresh and appearance stay in the popover; Reveal
  and Remote dismiss it without bringing GitPulse forward. Right-click retains
  native app controls and adds the current primary action and Refresh when
  available. Escape collapses the switcher or details first; `R` refreshes and
  `1`–`4` open a nonzero metric. The status window still cannot mutate Git.
- Menu bar status enhancements: attention-dot glyph, optional tray title counts,
  per-repo switcher badges, real `FETCH_HEAD` age, hide-Dock-while-closed, and
  Launch at login (LaunchAgent with `--background`).
- Add a global build cleaner to Fleet and Settings, with selected roots,
  exclusions, retention and run budgets, opt-in native scheduling, closed-repo
  discovery, durable history and an optional macOS headless LaunchAgent.
- Reuse DevCouncil's Rust hygiene policy and generated agent guidance. Harden
  traversal, case-insensitive preservation, partial scans, revision revocation,
  lock release, registration failures and Git filesystem-monitor suppression.
- Add Repository hygiene to Storage: stale-output previews across supported
  language ecosystems, shared-cache inspection and tool-owned maintenance,
  saved retention/weekly-review preferences, cancellation and explicit outcomes.
- Drag task cards across Kanban columns with a movement threshold, mid-card
  insertion, and neighbor-column keyboard moves. Positions stay strictly between
  neighbors instead of appending `Date.now()` in the middle of a column.
- Add currently open GitPulse tabs as workspace or task members from the board
  and workspace editor, registering a path only when it is not already linked.
- Keep selected task title and description locked while automatic enhancements
  run.
- Add task board/list layouts, priority/type/owner/label/due filters over loaded
  cards, multi-selection and keyboard-accessible context menus. Actions include
  duplication, status/priority changes, agent copying and confirmed deletion with
  per-task outcomes and bounded delete passes.
- Add notes-to-draft editing, inline Manvi title/description suggestions and a
  Quick Enhance sheet for saved tasks. Proposals respect field locks and require
  explicit acceptance against the saved revision.
- Add agent copy for new unsaved drafts and saved task briefs. Saved copies name
  their revision and exclude unsaved edits; board copying reports its eight-task
  limit and partial results.
- Modular DevCouncil install in Setup: DevMap only (default), analysis suite, or
  full host. Copy the documented command or run it in Terminal → Console.
  Settings can disable or uninstall a GitPulse-owned binary without going
  through `cargo uninstall`. There is no uv / Python install path.
- Save named stashes from the existing repository panel, with controls for
  including untracked files and keeping staged changes. Preview entries inline
  in the read-only code viewer before applying, popping, or dropping them.
- Stage or unstage a selection in one native request. Bound path counts, bytes,
  and argument chunks; evaluate every planned command before the first write,
  hold one repository mutation lock, and report partial Git failures explicitly.
- Scan GitHub Dependabot and code scanning alerts when a repository opens, and
  warn when critical or high findings are open. Turn off under Settings →
  Analysis. Failures stay in Health and diagnostics, not as an all-clear toast.

### Changed

- Rebuild the command palette with eight discoverable search modes, fuzzy ranked
  commands, file and repository search, complete view/section navigation, Clone and
  Rebase dialog entry points, contextual availability, result paging and accessible
  keyboard/focus behavior. Successful-use history is validated and bounded.
- Keep palette searches current across query/mode/repository changes; show loading,
  deadlines, failures, retry and partial coverage. Resolve cross-repository symbols
  through the workspace registry before opening files, preserve help-mode transitions,
  and make the status-bar palette entry work before its first lazy load.
- Compact the Work inbox to open-and-read, fold notification settings, and give
  automatic suggestions a board-sized control. Fold task enhancement locks and
  repository membership into editor details.
- Give the macOS status popover the app's native background blur, translucent
  surfaces and rounded material bounds. Preserve the compact layout and provide
  opaque accessibility fallbacks. Match the native window to the panel on resize
  and reopen; the browser fixture includes a labeled glass simulation. Select
  the tray display using physical bounds so Retina coordinates can open the panel.
- Refine the macOS status popover around three large Changed, Staged and Conflicts
  cards, a monochrome repository header, last-fetch counts and one blue primary
  action. Keep stashes, workspace insights, the command palette and secondary
  shortcuts inside Details, with Open GitPulse, Settings and Quit in the footer.
- Named GitPulse as the successor to the deprecated LiquiTask workbench in the
  README, wiki home, and Tasks documentation.
- Document DevCouncil as independently selectable components and modules, Manvi
  as the wrap around them, and GitPulse as the host that uses each for its
  respective job.
- Refresh README, feature, architecture, contributor and wiki guidance for Tasks,
  schema-20 DevMap, current shortcuts, module ownership and verification limits.
  Add a Tasks and workspaces guide; preserve older implementation plans as plans.
- Resolve repository maps per worktree in both agent guides and document
  `devmap build --manifest` for missing generated state.
- Re-vendor DevCouncil analysis crates at v0.2.0 (`devcouncil@a31918e2`) from
  `rust/` after that workspace flattened out of `rust-port/crates`. Include
  `dc-evidence` so `dc-verify` can link. Re-vendor `dc-verify` so ledger writes
  keep using `rigor::redact_secrets`.
- Add a CodeQL config that excludes `src-tauri/framework/**`. Bindgen
  offsetof tests and WRY cookie conversion in those ports are not GitPulse
  sinks. Attach the file to default setup in GitHub Settings.
- Refresh `@lucide/svelte` 1.44.0, Vite 8.3.0, and `@types/node` 26.5.1.

### Fixed

- Resume a GitHub draft whose `tag_name` became `untagged-<hex>` after
  installer uploads, instead of posting a second draft. `/releases/tags/{tag}`
  does not return drafts, even while the tag is still attached; prepare lists
  drafts by that tag or by the name it POSTs, and refuses a truncated page
  rather than treating it as "no draft". Identify a draft by its tag and
  release ID. GitHub often rewrites `target_commitish` to a branch name after
  associating an existing tag; a SHA in `target_commitish` must still match the
  pinned commit, and a ref name is not a second pin. An `untagged-` placeholder
  is accepted only in GitHub's hex form, and finalize writes the intended tag
  name back with the notes. Platform builds upload by release ID only so
  tauri-action cannot retarget the draft. Prepare now also deletes leftover
  draft installers before the matrix rebuilds: GitHub 422s a second Windows
  NSIS/MSI upload of the same name, and tauri-action retries that as a
  flaky upload until the Windows leg fails. A draft still pinned to the
  previous tagged SHA is retargeted onto this commit after that wipe, never
  mutated until it is proven a mutable unpublished draft.
- Sign every nested helper in the macOS universal bundle before the main
  binary. Tauri copies every `[[bin]]` into `Contents/MacOS` and signs them in
  manifest order — main first. Once `Info.plist` is in the bundle, codesign
  treats that file as the bundle executable and every other Mach-O as nested
  code that must already be signed. `lipo` produces unsigned helpers, so the
  sign of `gitpulse` failed with `code object is not signed at all / In
  subcomponent: gitpulse-hook`. `scripts/bin/codesign` piggy-backs on the main
  binary's sign the same way `scripts/bin/lipo` stitches the helpers.
- Quiet Linux GTK framework ports that drowned the release clippy log:
  explicit `extern "C"` on libappindicator-sys, gir builder visibility and
  `TypedArrayData<'_>` in javascriptcore-rs, crate-level `unexpected_cfgs`
  on webkit2gtk, and wry `v2_42` / `macos_12_unavailable` check-cfg plus
  `allow(deprecated)` on webkitgtk `run_javascript`. Path patches are
  lint-capped, so those warnings never failed the job.
- Name an in-flight CI or coverage run instead of treating it as "no
  successful run". `release-state ready` checks that locally before the `v*`
  tag is moved, so a tag pushed with main cannot burn preflight and then die
  in the 5-minute prepare job. The release workflow still must not override
  tauri-action's `tauriScript`; the npm `tauri` script is what puts the
  lipo and codesign shims on PATH.
- Keep unmerged index entries in conflict review instead of reporting them
  as staged and ready to commit.
- Keep partially staged files visible on both sides in the sidebar and diff
  rail, with separate churn counts. Stage-all, native menu enablement, explorer
  actions, filters and previews include their remaining working edits.
- Unstage files before the first commit without losing working content. Include
  both sides when unstaging a rename so its old path is not left staged for deletion.
- Commit selected files without including unrelated staged changes. Treat glob
  characters as literal filenames, and allow amend with the existing message.
- Refuse a missing branch without checking out a same-named working file.
- Clone into a private staging directory, then publish without replacing any
  existing destination. Concurrent attempts cannot delete another clone's data;
  failed cleanup identifies the retained staging directory.
- Preserve stash-list and diff truncation across IPC and show limits in the UI.
  Distinguish repeated stash OIDs by stack position and discard late previews
  after repository switches or panel disposal.
- Keep bulk staging and Quick Commit attached to their original repository
  across tab changes and dialogs. Track interactive rebase through the same
  guarded mutation owner and reject stale plans.
- Keep bulk mutation activity visible through recovery refresh after failure.
- Reload task assistance when the shared model selection changes; ignore stale
  responses and recover without reopening the editor.
- Harden Manvi task drafting and review: preserve and consume extracted notes,
  expose task model configuration, and retain mutation identities after lost
  replies. Refuse stale or foreign proposal confirmations and unsaved-edit
  acceptance. Keep task fields, enhancement history and runs stacked in one
  scroller, with an opaque save bar that prevents text bleeding through controls.
- Preserve the latest native menu update through transient bridge failures.
- Keep native menu shortcuts from also executing in the webview. Match the
  platform's Command/Control binding so alternate webview shortcuts still work.
- Fix macOS status-icon left click: do not keep an `NSMenu` attached at rest so
  clicks open the popover instead of the native menu (verified on macOS 27).
- Stop labeling untracked environments, agent state, dependency stores, logs
  and scratch directories as automatically safe to reclaim. Cleanup previews
  validate ignored paths, tracked content, activity and file identities, and
  refuse stale, repeated or incomplete plans.
- Ignore in-app HTML5 and pointer drags on the native window drop path, so
  moving a Kanban card or tab no longer paints "Drop a Git repository to open".
- Treat an unborn HEAD (empty or orphan branch) as a graph notice, not a
  diagnostics fault.
- Keep Swift coverage `--package-path` inside the repository. Plan Go coverage
  from a root `go.work` or each nested module, and prefer a JavaScript project's
  declared coverage script or runner instead of inventing `npx` commands.
- Parse code-intel query envelopes with the `SourceFreshness` object the
  native side actually sends. A leftover boolean would have made an unverified
  tree look like a completed freshness check, and the IPC scanner now sees the
  six codeintel commands that a helper had been hiding.
- Treat `fresh: null` on advertised MCP output as an unverified check, not as
  a missing required field. Count the live-echo cooldown storm instead of a
  wall-clock window so coverage instrumentation cannot starve the bound.
  Isolate spawn-limit fan-out onto a private gate, and give a command its full
  timeout after it acquires a process slot so queue wait cannot report a
  timeout for work that never started. Run instrumented Rust coverage on one
  test thread so pipe and shebang fixtures are not starved. Cap uninstrumented
  CI and release `cargo test` at one thread so sidecar hello fixtures stay
  inside their 20s window. Coverage detail and working-tree reads for an
  outbound source symlink annotate the entry without following the target.
- Look up commit blobs named `0:foo.py` or `foo*.py` on Windows without
  trusting Git-for-Windows pathspec: match those names against
  `ls-tree --full-tree` and read them with `cat-file`. Git for Windows
  `read-tree` still refuses drive-shaped names (`invalid path '0:foo.py'`)
  even with `core.protectNTFS=false`, so tests seed those commits with
  `mktree` and never install them into the index. Other glob and colon
  names still enter the index through `update-index --index-info`. Pin
  `core.autocrlf=false` on stash fixtures so checkout does not rewrite LF.
  Classify relative `.devcouncil/` watcher events against an absolute
  worktree. Clippy `-D warnings` no longer fails the Windows job on an unused
  `mut` DirBuilder or a unix-only live-echo cooldown helper.
- Keep Windows `--lib`, hygiene, clippy, llvm-cov, and CI cache prefixes
  completing: volume-root canonicalize, comctl32 v6 manifest, writable fixture
  mtimes, ImageOS cache keys, coverage-relaxed sidecar deadlines, and
  filesystem-monitor / shared-cache slash normalization. Detail remains under
  [0.1.0].
- Seal macOS app bundles with an ad-hoc signature by default, avoiding invalid
  linker-only signatures. A configured Apple signing identity can override this;
  trusted distribution and notarization remain separate checks.
- Cap layered-impact and preview fan-out at 16 seeds and report the omitted
  remainder. A truncated walk is never presented as complete coverage.
- Parse Dependabot, code-scanning, and dependency-health payloads as typed
  reports instead of trusting raw JSON shape.
- Plan a first push of an unpublished branch against a configured remote
  (`checkout.defaultRemote`, then `origin`, then a lone remote). Refuse when
  none of those exist rather than inventing `origin`.

### Security

- Complete gitignore-literal escaping for copied hygiene ignore rules so a
  backslash cannot undo a later meta escape. Paths that still contain `\` are
  refused for copy-ignore and need manual review.
- Launch at login writes a per-user LaunchAgent only. It starts GitPulse with
  `--background` and does not add network access or broaden filesystem rights.
  Autostart IPC is limited to the main window capability.

### Verification

- Add real Git regressions, Tauri IPC round trips, clone races, bounded batch
  stress, and stash overflow tests. Gate the expanded Git-client browser harness
  in local CI and the Chrome/WebKit workflow.
- See [the release audit](https://github.com/bharathvbcr/GitPulse/blob/16483b7de2b5c74003c7e7af046f7142ece7699b/docs/archive/GIT_CLIENT_RELEASE_AUDIT.md) for measured
  results, inherited work, security impact, evidence limits, and remaining
  release gates.

## [0.1.0] - 2026-09-10

Tagged as the first minor release after the 0.0.x desktop series. GitHub never
published this tag: after installer uploads the draft's `tag_name` became
`untagged-<hex>`, and finalize aborted with every installer already on the
draft. That work is included in [1.0.0] as the first major release rather than
as a separate 0.1.x product line. The original notes for this tag follow.

### Added

- Expand the native application menu with Go submenus for all 16 view sections,
  zoom controls, and Help entries for documentation, shortcuts, diagnostics,
  optional-tool setup, release notes and issue reporting. Section navigation
  reveals the repository pane from Fleet. Repository commands disable when unavailable.
- Add live menu checkmarks and progress labels, an open-repository switcher,
  clear-recents, staging and branch actions, parked-operation controls,
  copy/reveal/remote utilities and manual update checks.
- Add an optional icon-only macOS status item opening a compact light/dark
  popover: repository switching, changed/staged/conflict/stash cards, last-fetch
  sync counts, parked-operation and busy-work chips, History/Pulse/Fleet/Terminal
  shortcuts, copy/reveal/remote/appearance utilities, expandable details and
  contextual review/recovery actions. Refresh and appearance stay in the panel.
  Open GitPulse restores the main window; closing the main window while enabled
  preserves its session. Copy, refresh and appearance stay in the popover; Reveal
  and Remote dismiss it without bringing GitPulse forward. Right-click retains
  native app controls and adds the current primary action and Refresh when
  available. Escape collapses the switcher or details first; `R` refreshes and
  `1`–`4` open a nonzero metric. The status window still cannot mutate Git.
- Add a global build cleaner to Fleet and Settings, with selected roots,
  exclusions, retention and run budgets, opt-in native scheduling, closed-repo
  discovery, durable history and an optional macOS headless LaunchAgent.
- Reuse DevCouncil's Rust hygiene policy and generated agent guidance. Harden
  traversal, case-insensitive preservation, partial scans, revision revocation,
  lock release, registration failures and Git filesystem-monitor suppression.
- Add Repository hygiene to Storage: stale-output previews across supported
  language ecosystems, shared-cache inspection and tool-owned maintenance,
  saved retention/weekly-review preferences, cancellation and explicit outcomes.
- Drag task cards across Kanban columns with a movement threshold, mid-card
  insertion, and neighbor-column keyboard moves. Positions stay strictly between
  neighbors instead of appending `Date.now()` in the middle of a column.
- Add currently open GitPulse tabs as workspace or task members from the board
  and workspace editor, registering a path only when it is not already linked.
- Keep selected task title and description locked while automatic enhancements
  run.
- Add task board/list layouts, priority/type/owner/label/due filters over loaded
  cards, multi-selection and keyboard-accessible context menus. Actions include
  duplication, status/priority changes, agent copying and confirmed deletion with
  per-task outcomes and bounded delete passes.
- Add notes-to-draft editing, inline Manvi title/description suggestions and a
  Quick Enhance sheet for saved tasks. Proposals respect field locks and require
  explicit acceptance against the saved revision.
- Add agent copy for new unsaved drafts and saved task briefs. Saved copies name
  their revision and exclude unsaved edits; board copying reports its eight-task
  limit and partial results.

### Fixed

- Harden Manvi task drafting and review: preserve and consume extracted notes,
  expose task model configuration, and retain mutation identities after lost
  replies. Refuse stale or foreign proposal confirmations and unsaved-edit
  acceptance. Keep task fields, enhancement history and runs stacked in one
  scroller, with an opaque save bar that prevents text bleeding through controls.
- Keep bulk staging and Quick Commit attached to their original repository
  across tab changes and dialogs. Track interactive rebase through the same
  guarded mutation owner and reject stale plans.
- Preserve the latest native menu update through transient bridge failures.
- Keep native menu shortcuts from also executing in the webview. Match the
  platform's Command/Control binding so alternate webview shortcuts still work.
- Stop labeling untracked environments, agent state, dependency stores, logs
  and scratch directories as automatically safe to reclaim. Cleanup previews
  validate ignored paths, tracked content, activity and file identities, and
  refuse stale, repeated or incomplete plans.
- Ignore in-app HTML5 and pointer drags on the native window drop path, so
  moving a Kanban card or tab no longer paints "Drop a Git repository to open".
- Treat an unborn HEAD (empty or orphan branch) as a graph notice, not a
  diagnostics fault.
- Keep Swift coverage `--package-path` inside the repository. Plan Go coverage
  from a root `go.work` or each nested module, and prefer a JavaScript project's
  declared coverage script or runner instead of inventing `npx` commands.
- Identify a GitHub release draft by its tag and release ID. GitHub often
  rewrites `target_commitish` to a branch name after associating an existing
  tag, which aborted v0.0.9 after every installer had uploaded. After those
  uploads it can also rewrite `tag_name` to `untagged-<hex>`, which aborted
  v0.1.0 with every installer already on the draft. A SHA in `target_commitish`
  must still match the pinned commit; a ref name is not a second pin. An
  `untagged-` placeholder is accepted only in GitHub's hex form, and finalize
  writes the intended tag name back with the notes.
  Platform builds upload by release ID only so tauri-action cannot retarget
  the draft.
- Keep Linux and Windows clippy from treating macOS notification activation as
  unused. The worker still matches that event so the protocol stays one type.
- Announce the workbench preview URL without stdio buffering, exit after SIGTERM
  closes the Vite server and Manvi child so leftover handles cannot hang coverage,
  and keep the lifecycle test's SIGKILL budget above that child's 6.5s close wait.
- Print the GitHub coverage summary from the counters the LCOV run already
  produced, instead of executing the Rust suite a second time with its output
  redirected away.
- Attach a daemon stdout pipe before closing the read end, and keep that
  reader out of the child with `FD_CLOEXEC`, so `--help` cannot treat an
  inherited descriptor as a successful delivery.
- Keep Windows clippy from treating the unix-only hygiene worker waiter as unused.
- Capture panic-redaction diagnostics from the child stderr pipe so Windows
  observes the hook instead of an inherited file handle that never received it.
- Embed the Windows comctl32 v6 manifest with catch-all `rustc-link-arg` so
  `cargo test --lib` loads instead of dying with `STATUS_ENTRYPOINT_NOT_FOUND`
  before any unit test runs. Omit tauri-winres's default app manifest from the
  bin `.res`; a second `/MANIFEST:EMBED` on `gitpulse.exe` is CVT1100.
- Keep Windows hygiene from stating a volume root (`C:\` / `\\?\C:\`) and
  resolve those paths with `canonicalize_plain`. `canonicalize` plus `git init`
  or `File::open` on a directory is os error 1, so `--lib` never checked the
  policy once the lib harness actually loaded.
- Compare discovered repositories after `canonicalize_plain`, so a Windows
  `.git` whose `validate_repo` root still carries `\\?\` matches the walk.
  Changing `validate_repo` itself mixed verbatim and ordinary spellings in
  the sandbox containment check and failed dozens of Windows tests.
- Set hygiene fixture mtimes with a writable handle on Windows. Read-only
  `File::open` cannot `SetFileTime` (`ERROR_ACCESS_DENIED`), which panicked
  the fixture and poisoned the shared test lock. Compile the Unix
  `File::open` path only off Windows so clippy `-D warnings` does not treat
  it as unreachable after the Windows branch returns.
- Compare shared-cache prefixes with normalized slashes, so
  `Library\Caches\go-build` on Windows is the same root as `Library/Caches/`.
- Keep XML comments in that manifest free of `--`, which made `mt.exe` reject
  the file with c1010070 and aborted the Windows lib link.
- Wait for the bounded-output worker to start before the first write, so a
  100 ms stderr deadline is I/O time rather than thread-start time on Windows.
- Keep hand-built test loggers off the harness stderr pipe, so a `--nocapture`
  timeout cannot inject "stderr mirror disabled" into the ring.
- Probe daemon stdout failure by saturating the pipe. `--help` fits in an
  empty buffer, so dropping the reader after spawn still exited 0 and hid
  the broken-pipe path.
- Copy the libtest harness before re-executing isolated cases, so llvm-cov
  unlinking `current_exe()` cannot fail `unwatch(".")` with `NotFound`.
- Give sidecar isolation tests coverage-relaxed deadlines so llvm-cov load
  cannot kill an EOF child or miss a 400ms policy retry.
- Keep sidecar hello at 90s when llvm-cov is running so the parallel
  instrumented lib suite cannot fail a live fixture handshake.
- Cap llvm-cov at four test threads so instrumented lib tests cannot starve
  stderr drains and sidecar handshakes.
- Key the CI Rust cache from the runner's `ImageOS` and `ImageVersion` via
  `GITHUB_ENV`. `${{ env.ImageOS }}` is empty in the workflow env context, so
  the previous prefix never applied and Windows kept restoring mixed MSVC
  artifacts.
- Skip the volume prefix when hygiene walks a path for symlinks. Stating
  `\\?\C:` is `ERROR_INVALID_FUNCTION`, so every Windows `--lib` hygiene
  fixture failed once the comctl32 harness actually loaded.

### Changed

- Rebuild the command palette with eight discoverable search modes, fuzzy ranked
  commands, file and repository search, complete view/section navigation, Clone and
  Rebase dialog entry points, contextual availability, result paging and accessible
  keyboard/focus behavior. Successful-use history is validated and bounded.
- Keep palette searches current across query/mode/repository changes; show loading,
  deadlines, failures, retry and partial coverage. Resolve cross-repository symbols
  through the workspace registry before opening files, preserve help-mode transitions,
  and make the status-bar palette entry work before its first lazy load.
- Compact the Work inbox to open-and-read, fold notification settings, and give
  automatic suggestions a board-sized control. Fold task enhancement locks and
  repository membership into editor details.
- Consolidate remaining agent worktrees onto `main` and retire detached checkouts
  whose commits were already ancestors of this release.
- Give the macOS status popover the app's native background blur, translucent
  surfaces and rounded material bounds. Preserve the compact layout and provide
  opaque accessibility fallbacks. Match the native window to the panel on resize
  and reopen; the browser fixture includes a labeled glass simulation. Select
  the tray display using physical bounds so Retina coordinates can open the panel.
- Refine the macOS status popover around three large Changed, Staged and Conflicts
  cards, a monochrome repository header, last-fetch counts and one blue primary
  action. Keep stashes, workspace insights, the command palette and secondary
  shortcuts inside Details, with Open GitPulse, Settings and Quit in the footer.
- Refresh README, feature, architecture, contributor and wiki guidance for Tasks,
  schema-20 DevMap, current shortcuts, module ownership and verification limits.
  Add a Tasks and workspaces guide; preserve older implementation plans as plans.
- Resolve repository maps per worktree in both agent guides and document
  `devmap build --manifest` for missing generated state.

## [0.0.9] - 2026-09-08

### Changed

- Consolidate all outstanding worktrees and align the embedded SQLite dependency
  with MANVI and DevMap. Add explicit DevMap navigation to both agent guides,
  with regression coverage that preserves the workflow across regeneration.

- Synchronize the canonical devmap query, HTML projection, extractor and store
  modules. HTML assets are owned by the upstream query crate; GitPulse no
  longer rewrites the HTML implementation while vendoring it.
- Document the Rust-library, Go-module and NDJSON integration boundaries in
  `docs/MODULE_INTEGRATION.md`, including configurable executable paths and
  independent host/protocol/database compatibility checks.

### Fixed

- Pin release builds to one verified commit and require successful CI and coverage
  for that commit. Refuse published or mismatched releases, resume matching drafts
  by ID, verify uploaded asset digests, and confirm changelog notes after writing.
- Accept GNU checksum records with escaped filenames and normalize Windows index
  transaction paths for Git. Preserve hostile filename tests on supported systems.
- Resolve regular-file conflicts on Windows with pinned directories, exact staged
  bytes and retained recovery content on replacement or staging failure. Preserve
  executable Git modes in the index; Windows reparse points require external resolution.
- Bound Unix terminal input delivery and lock waits, cancel pending input on close,
  and report partial delivery without retrying accepted bytes. Closing a Linux PTY
  no longer leaves a full input-queue write blocked after its child exits. Wake
  output readers on readiness so interactive and bulk output avoid polling delays.
- Avoid redundant JSON parsing during diagnostic breadcrumbs while retaining the
  existing credential redaction and stress-test budgets. Reuse fixed credential
  matchers instead of rebuilding them for every navigation field.
- Release watcher sessions when their backend event stream closes so watching
  again starts a live backend. An old backend cannot remove a replacement session.
- Rebuild the desktop, MCP and daemon from the current DevMap 0.1.1 integration.
  Embedded readers preserve distinct symbol identities and withhold source
  snippets when the indexed content hash no longer matches the current file.
  The external builder checks lexical binding scope, source freshness and
  bounded input reads. See DevCouncil's September 8 reliability audit for
  adversarial regression and stress-test evidence.
- Prepare complete vendor updates before replacing the current tree, refuse
  concurrent updates and symlinked sources, and retain rollback state on
  installation failure. Drift checks now detect upstream deletions and resolved
  Cargo manifest changes using the same snapshot builder as updates.
- Bound unsolicited MANVI sidecar output between requests and terminate an
  overflowing child. The per-request byte budget now has an idle-queue bound
  enforced by the same stdout pump in production and live-process tests.
- Git subprocess reads retain captured output when descendants hold pipes open.
  Unix pumps input and output without reader threads; Windows cancels blocked
  I/O and retains resource permits until workers exit. Queueing and lock retries
  share the command deadline, and the Windows tree-kill helper has a deadline.
- Optional tool installation shares the bounded runner, including cancellation
  and progress. Machine-output consumers refuse incomplete output, failed version
  commands cannot pass verification, and schema integers cannot wrap. Digest
  output uses the existing hexadecimal validator.
- Blame handles new, staged, ignored and unborn-repository text files without
  fabricating committed attribution. Oversized or incomplete blame is reported
  as unavailable instead of returning an unmarked prefix.

## [0.0.8] - 2026-09-07

### Fixed

- **Code → Map no longer pane-crashes on duplicate dead-symbol ids.** Real
  `repo_map.json` files can list the same `dead_symbol_candidates` entry more
  than once; Svelte 5's keyed `{#each}` then threw `each_key_duplicate` and the
  Map pane's error boundary reported a pane-crash (six times in diagnostics on
  open). Dead / unwired / unreachable lists are deduped before render, and
  keyed lists across Map, Work, stacks, harness, and the setup wizard use
  index-suffixed keys so a duplicate payload cannot take the pane down again.

### Added

- **Optional Manvi / DevMap install ladder.** Settings → Agents, Code → Map, the MANVI
  harness pane, and a resumable **Setup wizard** can install or update `devmap` and
  `manvi` without treating them as required. Resolution order: configured binary →
  `PATH` / `~/.cargo/bin` → checksum-verified GitHub release asset → remote
  install script → local source (`cargo install --path …/devmap-cli --locked --force`,
  `go -C …/manvi install ./cmd/manvi`). Progress is cancellable. Broken
  `GITPULSE_*_BIN` / `GITPULSE_*_ROOT` overrides are refused rather than searched past;
  clone missing checkouts via onboarding. Override roots with
  `GITPULSE_DEVCOUNCIL_ROOT` / `GITPULSE_MANVI_ROOT`.

- **`devmap doctor --json` verify on status.** Tool status prefers the doctor JSON
  contract (`expected_schema_version`, code-graph schema) over scraping `--version`
  prose, so schema drift is named instead of a silent mismatch with the vendored store.

- **Capability gating when optional tools are absent.** Map / harness UI degrades to
  explicit “not installed” empty states and CTAs instead of empty panels that look like
  “nothing found”. Wizard and palette entry: “Set up optional tools (devmap / manvi)”.

### Changed

- **Dependency refresh (2026-09-07).** Frontend floors raised to current stable
  (`svelte` ^5.57.0, `@tauri-apps/api` ^2.11.1, `@tauri-apps/cli` ^2.11.4,
  `@tauri-apps/plugin-opener` ^2.5.5). Rust direct reqs raised where already
  resolved (`rayon` 1.12, `notify` 8.2, `regex` 1.13, `tempfile` 3.27) and
  `cargo update` pulled latest compatible transitive crates. Intentionally
  unchanged: classic `typescript@~6.0.3` + `@typescript/native-preview@7.0.0-dev.20260707.2`
  (svelte-check peers still ^5|^6; tsgo split preserved), Tauri git pin
  `406feea…` (crates.io still 2.11.5; unpublished 2.12 line keeps urlpattern 0.6),
  `rusqlite` 0.31 (vendored `dc-store` / `devmap-store`), `notify` 8.x (9.0 is RC),
  `libc` 0.2 (1.0 is alpha). No rust-toolchain pin; toolchain left alone. No
  re-vendor.

- **Typecheck uses `tsgo` (TypeScript 7 native preview) for Node/script configs.**
  `npm run check` still runs `svelte-check` against classic `typescript@~6.0.3`
  because `svelte-check@4.7.6` peers only `typescript` ^5|^6 and does not drive
  tsgo. The former `tsc -p tsconfig.node.json --noEmit` step is now
  `npm run typecheck` → `tsgo -p tsconfig.node.json --noEmit` via
  `@typescript/native-preview@7.0.0-dev.20260707.2`. App `.svelte` typing
  remains on svelte-check until it accepts TypeScript 7 / tsgo.

### Note

- **v0.0.7 was tagged then withdrawn** after the Map pane-crash above was found in
  the local build. It was never published as a GitHub Release; this cut is the
  first ship of that work.

### Added

- **DevMap code intelligence works again at store schema 19, with a handshake that names drift.** The
  vendored `devmap-*` crates now match the on-disk `.devcouncil/codeintel/devmap.sqlite` stores every
  sibling repo already builds (schema 19). A mismatched build reports *map built by schema N, this
  build reads M* rather than a raw SQLite refusal, and `npm run check:vendor-schema` fails `ci:local`
  when the installed `devmap` CLI and the vendored constant disagree.

- **Build, refresh, status, and edit preview are driven by the installed `devmap` CLI.** GitPulse still
  queries the store in-process; it shells out for indexing (`build` / incremental refresh / `status
  --json` / `preview --file … --content -`). Lookup reports *which* path answered (env override vs
  `PATH` / `~/.cargo/bin`), refuses a configured path that does not resolve, bounds wall clock and
  stdout, and refuses a second build for the same repo while one is in flight.

- **Pre-commit blast radius: what this commit would break.** The commit composer and the diff file rail
  share one `devmap preview` batch over staged paths. Each file carries parse status, degradation,
  compared-against, and broken callers — and a walk that stopped early or a file with no grammar is
  marked unreliable rather than shown as "nothing breaks".

- **CI:local can scope tests to the change set, and fails closed to the full suite.** Affected-test
  seeds come from the working-tree status; results are test *files*, chunked at the kernel's neighbor
  target cap. A stale map, incomplete walk, or unmatched seed runs the full suite and says so — the
  GitHub CI panel never badges a fail-closed full suite as "affected tests passed".

- **Layered blast radius and a resolution-rung filter on Diff.** Change-set impact is composed over
  changed files by hop (`impact_layered`), rendering each band's sample *and* `nodes_omitted` /
  `node_count`. Flat impact offers a min-rung filter plus a rung histogram ("what you did not see");
  the control is suppressed wherever layered impact is active, because the kernel refuses that pairing.

- **Code → Map: subsystem navigator, code/doc graph canvas, and repo docs.** A third Code section
  (`⌥3` when Code is active) reads `.devcouncil/repo_map.json` with capped samples named as such,
  draws code-graph and map-preview canvases (and a MarkDev doc graph), and searches tracked markdown
  plus broken links / cross-repo link candidates. Freshness comes from `devmap status`; Build /
  Refresh live on the status strip.

- **The code map refreshes from the file watcher.** Debounced `repo-changed` events ask for an
  incremental refresh when status says the index is stale, with the same single-build-per-repo guard.

- **MarkDev's Rust core owns markdown parse/render and dual-backend highlighting.** The file viewer
  uses the flat UTF-16 model (no TypeScript reimplementation). Tree-sitter covers rust / JS / TS /
  Python / JSON / shell; everything else stays on the existing regex tokenizer under one owner in
  `diff/highlight.ts`. Commit message bodies and MANVI verdict detail render through the same path.
  The docs vault is built from `git ls-files` of markdown (not a filesystem walk), with backlinks in
  the viewer; rename is `git mv` plus staged link rewrites via MarkDev's pure rewriter.

- **Open tabs register in DevMap's workspace for cross-repo search.** Palette `::` searches symbols
  across registered repos (trailing `~` requests TF-IDF name ranking); bare `:` stays single-repo.
  Truncation and unavailable repos are named on the result strip.

### Honesty (read these as product rules, not caveats)

- `walk_incomplete` means the list is a floor, not a complete answer.
- Capped samples carry shown/total/truncated (repo map, graph legend, docs search, broken links).
- Schema mismatch and missing/`devmap` binary failures are named; they are not empty "all clear" panels.
- Affected-tests scoping that cannot prove coverage runs the full suite and says why.


### Added

- **Tags now say where their work stands, so work parked on a tag is no longer invisible.** A tag is a
  ref, so the graph walks it and draws its commit a lane — one shaped exactly like an unmerged branch.
  But `list_branches` and the cleanup plan read only `refs/heads` and `refs/remotes`, so nothing in the
  app could answer "is this merged?" for a commit held by a tag alone, which is exactly what a
  `retired/…` tag does. `TagInfo` now carries `commits_ahead_of_base`, `commits_behind_base` and
  `compared_to`, measured against the same default base branches are measured against and read in the
  same single `git tag -l` process via `%(ahead-behind:)`. The sidebar shows a `+N` chip on a tag that
  holds commits the base does not, and the tooltip says either how far ahead it is or that every commit
  is already in the base. `compared_to: null` means the comparison could not be made — an old git, or a
  tag that does not peel to a commit — and is never rendered as "merged".

- **Ops now reports what the repository retains on tags, which branch cleanup counts nowhere.** A new
  Tag retention card splits every tag into "holding commits the base does not have" and "every commit
  already in the base — safe to delete", with per-tag counts and the existing tag-delete path behind a
  confirmation. A tag the comparison could not be made for is reported as its own number and is never
  proposed for deletion, and all three caps (the tag listing, the retained rows, the deletable rows)
  say so rather than letting a sample read as the whole repository. No tag is pre-selected: unlike a
  merged branch, a tag is usually kept on purpose. Deletion is disabled unless the three buckets add
  up to the tag total, mirroring the branch plan's own coverage guard.
- **Graph tag chips carry the count too.** A tag lane is shaped exactly like an unmerged branch lane,
  so the chip on the commit row and in the graph tooltip now reads `+N` for a tag holding commits the
  base does not have, and its hover says either that or that every commit has already landed. It reuses
  the tag listing the sidebar has already loaded, so the graph pays no extra command on a path that
  reruns on every repo switch, and a tag past the listing cap simply says nothing rather than implying
  its work has landed. `ManviOpsPanel` joins the runtime harness (`harness/stress.html?c=ManviOpsPanel`),
- **Language breakdown now supports on-demand rescan.** The language segment dropdown now provides a manual
  rescan button (`locMetric.refresh` with `force: true`) with an active spin indicator, allowing instant
  recalculation of code percentages after checking out branches or generating code without requiring a full
  repository switch.
- **Scroll cues now surface overflow on clipped panels.** A new overlay component (`ScrollCue`)
  and DOM observer (`observeOverflow`) add edge chevrons and gradient fade cues to scrollers whose
  overflow was otherwise silent, including `BranchList`, `FileViewer`, `DiffFileRail`, `TerminalPanel`,
  `RepoTabBar`, and `VirtualList`. The graph layout's horizontal gutter overflow calculation now shares
  the same canonical `resolveOverflowHint` logic.
- **Soft pill dividers and high-contrast section borders unify panel styling.** Replaced harsh full-width hairline
  borders with centered pill dividers (`.gp-separator`, `.gp-menu-sep`) and solid high-contrast borders
  (`.gp-section-edge`) across modals, panels, and dropdowns to improve visual hierarchy and contrast in both
  dark mode and forced-colors accessibility modes.

### Fixed

- **A branch whose ahead/behind git never filled in would have read as merged.** `list_branches` parsed
  the `%(ahead-behind:)` field leniently, turning an empty or malformed value into `(0, 0)` beside a
  named base — the wire shape for "every commit is already in the base". Unreachable for branch refs,
  which are always commit-ish, but the safety of that lenient path was an argument rather than a check.
  Both listings now share one strict parser: an unparsable field leaves the row *uncompared* instead,
  and `branch_refs_always_yield_two_counts` pins the assumption. The lenient parser and its private
  tokeniser are gone.

- **An annotated tag reported its own object id where a commit id was expected.** `list_tags` read
  `%(objectname)`, which for an annotated tag is the tag object, not the commit it points at, so the id
  shown in the tag tooltip matched nothing on the graph. It now peels through `%(*objectname)`, as the
  graph's own decoration listing already did.

- **The storage trend sparkline ignored the chosen accent and always drew the same purple.** It
  read `var(--accent, #8b5cf6)`, and `--accent` is defined nowhere — the token is `--accent-color`.
  A misspelt custom property is invisible in a way a misspelt class is not: CSS resolves to the
  literal after the comma and paints a plausible colour, so the line looked designed rather than
  broken. A sweep of every `var()` and every scripted token read across `src/` found this as the
  only unresolved reference of 51; `src/lib/ui/cssTokens.contract.test.ts` now holds both surfaces
  to tokens something actually defines.
- **Every row in the coverage file list read the same, because the paths were truncated from the
  wrong end.** The list is flat and the paths share a prefix, so right-truncating the whole path
  produced rows identical up to the ellipsis (`rust-port/crates/devmap-e…`) and clipped away the
  file name, which is the only part that distinguishes them. The name now comes first with the
  directory dimmed after it, so truncation eats the half that repeats, and the full path is on the
  row's tooltip — the same shape `DiffFileRail` already used.
- **The work-in-progress indicator and its details dropdown rendered too transparently over underlying content.**
  Sitting on the translucent repository tab bar, the button carried no border, no background fill, and
  only a 10% amber hover state, making it read as ghosted or see-through over the glass chrome. It now
  wears the shared `.gp-btn` pill geometry in both states — an outlined surface pill with subtle emerald
  indicator when all clear, and a defined, tinted amber pill (`!bg-amber-500/20` light, `dark:!bg-amber-500/25`)
  with WCAG-accessible contrast text (`text-amber-700 dark:text-amber-300`) and active state when work
  is in progress. Furthermore, its details popover panel previously used `.gp-card` without `shadow-float`,
  causing it to miss the macOS float blur tier (compositing with 0px blur) and 50% opacity directly over
  underlying code and diffs. It now correctly carries `shadow-float` for proper float-tier backdrop blur
  and a dense `bg-surface/95` background with `border border-border/80` so content behind it does not
  bleed through.

### Internal

- **Two Rust tests asserted POSIX behaviour on every platform, and the Windows suite had never run
  to reach them.** `the_user_shell_starts_as_a_login_shell` expected `-l`, which `login_flag`
  deliberately never returns on Windows; it is now `#[cfg(unix)]`, the gate its sibling
  `login_flag_covers_known_shells_only` already carried.
  `a_slow_call_does_not_delay_the_answer_to_a_fast_one` made its slow call with `repo_path: "/tmp"`,
  which is not an absolute path on Windows — the call was rejected before doing any work
  (`duration_ms: 0`) and answered instantly, so it beat the "fast" request and failed the test for
  the exact opposite of the condition it exists to catch. The slow call now scans a directory that
  is absolute on every platform, with Unix keeping `/tmp` verbatim because the timing was tuned
  against it.
- **Windows clippy failed on unix-only test and bench code, and had been hidden behind an earlier
  failing step.** `-D warnings` promotes `unused_imports` and `dead_code` to errors, and six items
  reachable only from `#[cfg(unix)]` code were declared ungated: two imports in the `analyzer::deps`
  tests, two in the `procguard` tests, the `Registration::slot` test accessor, and the whole
  preamble of `benches/process_spawn.rs` (whose `not(unix)` main deliberately measures nothing).
  Each is now gated to the platform that uses it. CI steps also stopped at the first failure, so
  this sat invisible behind a Vitest failure on the same leg and each fix revealed the next one a
  push later; the independent checks now run under `!cancelled()` so one run reports all of them —
  the reasoning `--no-fail-fast` already applied to cargo, one level up.
- **CI was red on `main` for two checks that could not run, on platforms where nothing was wrong.**
  `pre-push-hook-contract` executed `.githooks/pre-push` directly, and Windows cannot exec a file
  by its shebang — `spawnSync ENOENT` failed a case that had never started. Git reaches hooks
  through a shell there (the `sh` bundled with Git for Windows), so the case now invokes `bash` by
  name with a relative path, which is both how git runs the hook and the one spelling that works on
  all three platforms; without any bash it is skipped rather than passed.
  `spawn_resolution_finds_rust_toolchain_in_cargo_bin` asserted that `rustup` resolves to a fixture
  in a temporary `~/.cargo/bin`, but that directory is the *last* GUI-launch fallback, behind real
  system directories the test cannot sandbox. A macOS runner with a Homebrew `rustup` resolved
  `/opt/homebrew/bin/rustup` — the right answer on that machine — and failed a test that meant to
  ask something else. The regression is now asserted where the host cannot reach it (the directory
  is in `gui_launch_fallback_dirs`) plus one uniquely-named probe proving resolution walks that far.
  Neither production path changed; the fallback ordering is deliberate and still stands.

## [0.0.7] - 2026-09-07

Withdrawn before publish (Map pane-crash). See [0.0.8].

## [0.0.6] - 2026-09-06

### Added

- **Eight new preferences, and a way to find any of them.** Settings gained a *Diff & code* category and five appearance controls, which took the page past thirty switches — the point where grouping stops being enough, because knowing that word wrap lives under "Diff & code" means already knowing GitPulse's taxonomy. A filter box now narrows the category rail *and* the rows inside each panel, matching synonyms the labels never say ("side by side" finds the split-diff default). Every control is stamped with the catalog id it is registered under, and the catalog and the markup are compared in both directions: a control with no entry is unfindable by search, an entry with no control is a result that highlights nothing, and neither can ship.
- **An accent colour.** Six choices tint selection, focus rings, the macOS glass and the commit graph's current-row marker. Each carries a separate light and dark shade — accent text sits on `--c-surface-hover`, which is near-black in one theme and near-white in the other, so one colour cannot be legible on both — and every pair is checked against WCAG AA by a test derived from the palette itself. `--shadow-glow` and `--ring-focus` are now expressed in terms of `--c-accent` rather than restated, so a teal window does not wear a blue focus ring; picking the default removes the override entirely and hands the theme back to the stylesheet.
- **Reduce motion, as an in-app preference.** Deliberately one-way: leaving it off follows the system, and turning it on can only *add* reduction — a reader whose OS has asked for less motion cannot be overruled from a checkbox. It reaches both places motion is produced, the Svelte transitions and the CSS entrance animations, because either half alone is a setting that visibly half-works. The two triggers are mirrored rule for rule and a test pins the lists equal.
- **Timestamps as dates.** Commit times can read `2026-09-06` instead of `3d ago` — fixed width, sortable, and the same in every locale, which `06/09` is not. It reaches the commit list, branch tooltips, the diff's change picker, Work and the stack through one owner; whichever form is shown, hovering gives the other, and the commit list's column widens for a date rather than truncating one.
- **Diff defaults that survive the next file.** Layout, word wrap, syntax highlighting and ignore-whitespace were fixed literals reset on every mount, so a reader who preferred split diffs re-selected split every time. They are now preferences that a diff *opens* at; the toolbar still owns the file in front of you. The whitespace default seeds each newly opened repository, and the copy names the wrap ceiling (4,000 rows) rather than offering a switch that silently does not apply above it.
- **Tab width — 2, 4 or 8 — everywhere code is drawn.** Declared once on the document root, where `tab-size` inherits, so the diff, the file viewer, blame and the conflict editor all follow without each learning the preference exists. 8 is the CSS initial value and stays the default, so nothing renders differently until it is asked to.
- **Arrow keys in the settings category rail.** It has always been a `tablist` of `tab`s and was one in name only: eight separate tab stops, none of which answered the arrow keys the role promises. It is now a single tab stop with Up/Down (wrapping), Home and End.
- **The macOS window is transparent, and the desktop behind it is blurred by the window server.** GitPulse previously synthesised its own backdrop because native transparency was switched off; the blur you saw was the app blurring itself. `macos-private-api` plus a transparent window and an `NSVisualEffectView` (`underWindowBackground`) now put the real desktop behind the interface, blurred by macOS rather than by the application, which costs nothing per frame. Three settings have to be present together and any one alone is inert — the feature gate is deeper than its name, because `tauri/macos-private-api` forwards `wry/transparent` and wry compiles its `setOpaque(false)` call only behind that feature, so without it the WKWebView stays opaque and paints over a material that is working perfectly. **This forfeits Mac App Store acceptance**, which is the reason it had been disabled. macOS-only settings live in `tauri.macos.conf.json`, which Tauri merges by JSON Merge Patch — arrays are replaced, not merged, so that file restates the whole window entry and a test derives the expected object from the base config rather than trusting the copy.
- **A hue field, so a translucent surface has something to be translucent against.** Four wide, saturated radial blobs span the shell and fade to their own colour at zero alpha rather than through the `transparent` keyword, which would dip the ramp through an unrelated hue on the way out. Sized to their own corners they left the middle of the window at the flat base colour — the one part of a window nobody can avoid looking at — so they are deliberately wide enough to overlap across the centre.
- **The MCP server now answers four capabilities, not one.** It advertised `tools` and nothing else, so the only way to ask it anything was a tool call. It now implements every server method the 2026-07-28 schema defines: `resources/list`, `resources/read` and `resources/templates/list` expose the control plane as addressable `gitpulse://` documents (eight repository facets as RFC 6570 templates, plus `gitpulse://server/manifest` and `gitpulse://server/health`); `prompts/list` and `prompts/get` ship four workflows that resolve against live state and embed it as `resource` blocks rather than telling the model to go and fetch it; and `completion/complete` completes `repo_path` for both. All four list operations are cursor-paginated. The method set is taken from the published schema, which is also why there is no `ping` and no `logging/setLevel` — neither exists in this revision, and inventing them would have been worse than omitting them.
- **`gitpulse-hook`, so the control plane can refuse an edit before it happens rather than describe it afterwards.** Three hooks ship in `plugins/gitpulse/hooks/hooks.json`. `collision-guard` escalates a `PreToolUse` edit to the user when the same path is dirty in another worktree; `command-gate` routes the agent's `Bash` calls through the MANVI command gate the desktop app already uses, so `git push --force` is denied with the gate's own words instead of the gate applying to the GUI alone; `session-brief` injects a bounded repository brief at `SessionStart`. Each degrades to *no decision plus a `systemMessage` saying the check did not run* rather than to silent approval — a hook that cannot check must never look like one that checked and passed.

### Fixed

- **`hidden` did not hide.** The UA stylesheet's `[hidden] { display: none }` loses to any author rule that sets `display`, so a Tailwind `flex` utility on the same element silently outranked it — two settings rows kept rendering while marked hidden, which the filter depends on. `[hidden]` is now enforced at author level regardless of which utilities a row picks up later.
- **The theme segment could report a choice the app was no longer honouring.** It snapshotted the preference at mount, and ⌘-shortcuts and the native View menu change it from outside the modal; reopening now re-reads it. A control that reads as selected while something else is in force is the same failure as a setting that does nothing.
- **The terminal stayed a solid slab, because two things under it paint black and neither is reachable from the stylesheet.** Second instance of the graph canvas's shape, and the last surface in the app that owns its own paint. `--bg-terminal` resolving to `transparent` makes xterm paint nothing, so the surface is the plate its mount div already carries — a second translucent fill from the terminal would be exactly the double coverage the panes were just cured of. The token is deliberately not `--bg-surface`, which has a second runtime reader in the graph's node *stroke*; a stroke is not a fill. Three things are load-bearing there and none is cosmetic: `allowTransparency` must be set before `open()` and cannot be changed afterwards; the colour must be hex, because `css.toColor` in @xterm/xterm 6.0.0 parses `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa` itself and pushes everything else through a canvas probe that **throws** when the sampled alpha is not 255 (measured in WebKit: `rgba(20, 26, 41, 0.5)` samples 128, the `transparent` keyword samples 0, and `getComputedStyle` returns exactly those forms); and xterm.css hard-codes `background-color: #000` on its viewport, which is why a transparent theme colour on its own changed nothing visible.
- **The commit tooltip was the one float in the application with no blur at all**, which is why it read as see-through rather than as glass: a filter that never runs looks exactly like one that does until content moves behind it. The float tier was written as `.gp-card.shadow-float`, which named the dialogs and missed everything else — the tooltip carries `shadow-pop`, and the toasts, the coach mark and the go-to-line popover carry `shadow-float` without `.gp-card`. The tier is now the float *shadow*, derived in a test from what the components actually wear, and those surfaces keep their denser `bg-surface` fill rather than the thinner glass one: a dialog card sits on a dimmed scrim, a tooltip sits straight on commit rows.
- **The sidebar's LOCAL, ORIGIN and TAGS rows wore a filled band that the folder rows beside them did not.** `bg-surface` on a section header was a barely-visible tint against an opaque sidebar and a dark bar against a translucent one — the same coverage arithmetic as the recesses above. Nothing scrolls under those headers (the list is virtualised, not sticky), so the fill was decoration; it is gone, and the two kinds of group header now look alike.
- **The Work screen hugged the left edge and stopped a third of the way down the window.** Nine bands each carried `max-w-6xl` with no centring, so a wide pane left a column of empty space on the right, and the empty states sat under the header with the rest of the pane blank beneath them. The scroller is a column now, every band is centred through one rule, and the empty states take the leftover height.
- **The commit-details preview was a black rectangle inside a glass panel.** Same arithmetic as above, one rung down, where the author picked the alpha instead of the utility: `bg-background/50` means "the base colour, thinned against the surface panel around me", which opaque is a nine-unit colour step and translucent is half a layer of *coverage* stacked on three others. Coverage is what darkens a glass stack regardless of the colour applying it — measured over a white desktop, the preview composited to rgb(22, 26, 36) beside a panel at rgb(34, 37, 50). The `/50` and `/60` band is now a shade, so a recess costs a ninth of the coverage rather than half, and each of those surfaces keeps a border or a layout edge doing the rest of the separating. `/80` and `/90` deliberately keep their fill: those are controls and floating fields where covering what is behind is the whole point, and the band is derived from the components so a new `/70` fails a test instead of compositing to another dark rectangle.
- **A base plate repainting the base plate it sits in, which is not depth — it is the same colour twice.** Surfaces are meant to compound: a card on a pane on the plate inside the veil should read as four things. Painting `--c-bg` on top of `--c-bg` is not one of them, and it costs nothing to get wrong while both are opaque. The graph gutter carried `bg-background` three lines below the pane that already carried it, so it composited 8.2% of the desktop against the commit list's 14.1% beside it and read as a hard rectangle in the middle of the glass — the same complaint as before, one layer further in. A nested base plate is now transparent, except where the nesting is an *occluder*: a `sticky`, `absolute` or `fixed` element sharing its parent's colour is covering content that scrolls under it, not repainting the ground, and the diff's sticky gutter is exactly that. The exemption list is derived from the components rather than written down, so a new occluder idiom fails a test instead of quietly going see-through. The overflow fades at the gutter's edges were the same fault in gradient form: `from-background` is a full-alpha stop, so a translucent pane had two opaque bands at its edges, and Tailwind's `to-transparent` is `rgb(0 0 0 / 0)`, so the ramp travelled through black and fringed on light themes. `.gp-edge-fade` owns both ends and fades a shade on macOS, since the gutter deliberately no longer has a colour to fade from.
- **Translucency that stopped at the chrome, which reads as broken rather than as a decision.** The glass classes covered the title bar, sidebar, status bar and workspace plate; the commit composer, branch cards, detail panes and every other ordinary panel painted through three bare Tailwind utilities that compile to alpha 1, so the result was glass wrapped around opaque rectangles. There are 439 such call sites and editing them is not a fix, it is 439 chances to miss one — the tokens are the owner, and `[class~=...]` overrides the bare utility only, so `bg-surface/60` keeps the alpha its author chose. Hover and selection stay dense on purpose: they are a *difference* against what they sit on, and thinning both sides equally erases it.
- **The graph gutter was a hard rectangle in the middle of a glass pane, and CSS could not fix it.** A 2D context with an opaque backing store paints every pixel it owns. Underneath was a conflation: `GraphTheme.background` served both as the colour to fill the surface with and as the colour to punch node haloes with — the same job only while the canvas is opaque, because over glass there is no colour that equals "what is behind", and a colour-matched disc stops being a hole and becomes a dark blob. The two are now separate: `--bg-main` resolving to `transparent` puts the canvas and its strip cache on an alpha backing store, clears each frame instead of filling it (an alpha surface that is merely not filled keeps the last frame and smears as it scrolls), and cuts haloes with `destination-out`.
- **Every macOS dialog was paying for a second blur that could not see anything.** A `backdrop-filter` makes its element a *backdrop root*, so the full-viewport blurred scrim left the card inside it sampling the scrim's own flat wash instead of the application — a card-sized filter pass per dialog whose only input was a solid colour, and one that renders identically to a filter that works. All eight dialog scrims now route through a shared `.gp-scrim`, which on macOS drops its own filter so the card is the only blurred surface and blurs the real application behind it. Probed with an `invert(1)` test page in Chromium 148: a `translateZ(0)`, `isolation`, `contain: layout paint` or `will-change: transform` ancestor passes the backdrop through, while `backdrop-filter`, `opacity < 1` and `filter` cut it off.
- **Four always-on backdrop filters ran on every composited frame for a difference nobody can point at.** The title bar, repository strip, sidebar and status bar are laid out *beside* and *above* the content panes and never over them, so the only thing in their backdrop is the shell's own smooth gradient — and blurring a smooth gradient returns the same smooth gradient. Chrome now carries translucency and colour but no filter, with its saturation baked into the field's colours instead; menus, popovers, toasts and dialog cards, which genuinely sit over commit rows and diffs, are the only tier still filtered. Nothing is filtered at all until one of them is on screen.
- **The workspace pane stayed opaque while the chrome around it turned to glass**, which is why the result read as a dark application with translucent edges rather than a translucent application. It is three quarters of the window. It now carries the same veil, and no backdrop filter, for the reason above.
- **Thinning the surfaces handed the contrast to whatever was behind them.** Once the field — and then the desktop — becomes the ground under 11px muted text, `--c-text-muted` is measured against a colour the design does not own. `--mac-shell-veil` keeps the shell at partial opacity so the worst case is bounded rather than unknown, the dark blobs are deep and saturated rather than pastel because chroma reads as glass without raising luminance, and the light theme dilutes the field and thickens the fill because dark-on-white has less headroom than light-on-black. Measured on the running app over a **pure white** full-screen backdrop: muted text held 4.74:1 – 7.23:1, body text 10.5:1 or better. An earlier iteration that passed dark at 4.9:1 was dropping light to 4.3:1.
- **A command whose output could not be read reported that its output was too large.** `BoundedRun.truncated` was one boolean meaning two unrelated things — stdout hit the byte budget, and the drain thread never delivered inside its two-second grace window — and every caller that turns a prefix into a sentence could only name one of them. They named the wrong one. A `git for-each-ref` whose entire output was 1,482 bytes reached a user's diagnostics log as `output exceeded 64 MB`, on a repository with 27 refs. Nine surfaces asserted that cause: `git_timeout`, `capture_command` (every non-git tool), three provenance readers, the terminal's truncation strip, the diff viewer's banner, the AI explanation's "this commit's diff exceeded the read budget" warning, and Pulse's "log output hit the payload budget". The reason now travels with the prefix as `Incomplete::{OverCap, Unread}`, rendered by one subject-free `describe()` that each surface prefixes with its own subject, and carried over the wire on `DiffPayload`, `PulseReport` and `TerminalRunResult`. The coverage banner, whose flag has three sources that are not all caps, drops the invented cause instead of naming one. The engine already kept the two apart one frame earlier and then threw the distinction away.
- **A test that could only fail for the wrong reason.** `a_fast_command_returns_well_inside_the_old_quantum` asserted a no-op command finished in under 200 ms end to end — a wall-clock claim about a machine the test does not own, so a busy host failed it for reasons unrelated to the property, and it was measured failing exactly that way. It also never protected the property it named: reintroducing the flat 15 ms poll tick it exists to catch costs ~33 ms end to end and passes the 200 ms budget comfortably (verified by injecting the regression). It now measures `run_bounded` against the same machine's own bare spawn-and-reap, best-of-12 alternating samples: contention inflates both sides together, the two minima match to the nanosecond with every core saturated, and the injected flat tick fails it with a message naming the cause.
- **The commit graph filed true statements about your repositories in the crash log.** History parked outside branches, remotes and tags — agent turn checkpoints in `refs/cmux`, `refs/codex`, `refs/cline` — is disclosed rather than silently dropped, which is right; it was disclosed *only* through the diagnostics ring. `graphStore` also carried it in `state.warnings`, and nothing in the UI ever read that field, so a repository fact arrived looking like a malfunction, once per repository per launch, and once more each time a harness wrote another checkpoint (the sentence embeds a commit count, so 36 → 37 defeats the dedupe). The payload now separates `warnings` (a probe that failed — someone has to fix it) from `notices` (what the graph deliberately does not draw, and how to change that), and the notices render above the graph they are about, next to a link to the setting they name. A workspace of five agent-driven repositories went from 23 diagnostics entries to 1.
- **`readOnlyHint: true` was false.** `gitpulse_insights`, `gitpulse_status`, `gitpulse_ledger_events` and `gitpulse_change_context` each created `.devcouncil/ledger.sqlite` — with its `-wal` and `-shm` — inside a fresh checkout, and `repository_status` additionally ran the legacy row migration. MCP clients gate user approval on exactly that annotation. Reads now go through non-creating variants (`ledger::status_readonly`, `ledger::tail_readonly`, `bindings::repository_status_readonly`), a binding lookup short-circuits when there is no ledger to hold one, and the ledger comes into existence when the first event is *recorded*. The desktop keeps the creating path. A derived test walks the whole catalog and fails if any tool leaves a file behind.
- **Code intelligence reported "I could not answer" as "the answer is none".** Every `devmap-query` `Unavailable { reason }` — not indexed, could not be parsed, no traversal start, no path — was funnelled through a constructor that hardcodes `available: true, reason: None`, so a typo'd or newly added symbol returned `total: 0, items: []`: byte for byte what a symbol with genuinely no callers returns. This repository's own instructions tell agents to check the blast radius before editing and trust the result. The engine's reason is now carried through, the six entry points validate `repo_path` through the same gate every other repository surface uses (`""` resolved against the server's own working directory and answered about whatever repository it was started in), and a blank query argument is refused rather than answered.
- **Every tool input is validated against its declared schema.** Each tool advertised `additionalProperties: false` and typed properties, and nothing checked them: `"limit": "500"` reached `as_u64()`, produced `None`, and silently became the default of 200 — a request answered with different work than it asked for, reported as success. `4294967296` truncated through `as u32` to 0. Unknown arguments were ignored. The spec makes this a MUST; a schema-subset validator now enforces it, numeric arguments carry real bounds, and a keyword the validator does not understand fails the build rather than passing unchecked.
- **The stdio transport survived nothing.** Measured against the previous read loop: one invalid UTF-8 byte ended it and the process exited **0**, so the client recorded a clean shutdown and every queued request behind that byte was discarded; 600 MiB of newline-free input took the process from 10 MiB to 616 MiB resident; a well-formed message that failed struct validation was answered `id: null` with a *parse* error, so the client's pending entry never resolved; a discarded broken-pipe error left a server executing requests and spawning git for a client that had gone; and one slow call blocked every other request for as long as it ran. Frames are now read bounded through a shared framer the harness sidecar also uses, a bad frame is answered and skipped, requests run concurrently under a deadline and a panic guard, and closing stdin drains in-flight work rather than discarding it. Twenty adversarial integration tests cover it, including structure-aware and raw-byte fuzzing.
- **`gitpulse_provenance` reported maximum freshness for an empty commit.** `commit_sha: ""` built the range `..HEAD`, which git resolves to `HEAD..HEAD`, yielding `distance: 0, confidence: 1.0, is_fresh: true`. The field's own doc comment says it was made `Option<u32>` precisely so an unmeasurable commit could not claim that.
- **`gitpulse_task_view` claimed it had read a store it could not open.** A corrupt `state.sqlite` returned `available: true, leases: []` — the machine-readable statement "I read it; there are no active leases".
- **`gitpulse_ledger_events` returned the oldest events and a fabricated total.** The cursor was pinned at 0 against an `ORDER BY id ASC` query, so a tool described as reading history returned the fifty *oldest* events ever recorded, with no way to reach recent ones; `total` was the returned count wearing the name of the history size. It now reports `returned` and `truncated` for what they are.
- **Insights folded "not measured" into "measured zero".** A worktree whose `git status` failed, or one past the scan cap, has `dirty_files: null` and was counted **clean** in the `dirty` aggregate; a failed agent listing rendered as "no agent sessions running"; a collision scan that failed on some worktrees still reported `ok: true` with those worktrees counted as neither scanned nor unscanned; `ChangeContext` had no failure channel at all, so four of its five probes failed into empty values that read as "nothing in flight"; per-row churn warnings were dropped, so an unreadable diff read as a file with no changes. Each now carries its own coverage, and `snapshot` has the aggregate deadline its cheaper sibling already had.
- **`worktree_path` could name a completely unrelated repository.** `gitpulse_active_changes` and `gitpulse_change_context` never related it to `repo_path`, so B's files came back stamped with A's identity. Both now go through the same family check the ledger already used.
- **Desktop external links, default app launching, and directory revealing were dead at runtime.** `capabilities/default.json` granted `opener:allow-default-urls`, which defined scopes for `http`/`https`/`mailto`/`tel` but left `commands.allow` empty, causing `open_url` to fail with "Command plugin:opener|open_url not allowed by ACL". `open_path` and `reveal_item_in_dir` were ungranted as well, with errors silently ignored in catch blocks or unhandled promises. Furthermore, raw path concatenation in file viewers bypassed containment checks. Opening and revealing files are now routed through a dedicated backend command (`desktop::shell`) that proves path containment against the canonicalized repository root, refusing path traversal and escaping symlinks. The frontend ACL grant is narrowed to `open_url` only. Dual contracts (`acl_contract.rs`, `openExternal.test.ts`) and a 32,000-case stress test (`shell_gate_stress.rs`) verify that frontend invocations and declared capabilities match.
- **Six accuracy defects on the Health view, where bounded results claimed complete coverage or obscured failure causes.**
  - Vulnerability breakdown: `formatAuditCounts` omitted `info` from its category list and parameter type, so findings counted into `total` silently disappeared from the breakdown.
  - Unreferenced symbols: `CodeintelResponse` carries `total`, `shown`, and `truncated`; all three were dropped on arrival, so a query stopped early by token limits reported "No unreferenced symbols" — an all-clear from a partial scan.
  - Direct vulnerability filter: printed an arbitrary floor threshold as a total count.
  - Dependabot status: rendered the same empty blank for "checked, nothing open" and "never checked", turning an unexamined remote state into an implied all-clear.
  - Local audit failures: an installed scanner that errored displayed a generic "Local audit incomplete" with no cause named. The panel now identifies the failing scanner and surfaces the error reason.
  - Ecosystem breakdown: printed `slice(0, 4)` without cap disclosure, concealing backend family limits.
  `HealthPanel.test.ts` derives count honesty rules directly from source, and `health-failure-codes-contract` verifies backend failure codes match the frontend scanner map.
- **Catastrophic regex backtracking (ReDoS) in line search and file queries.** The catastrophic-backtracking guard admitted patterns with bounded repetition (`(?:\w|(\w+){2,4}){3}`, taking 5.0 s at 26 characters during fuzzing), ambiguous alternation (`(a|a)*`, `(?:aa|a)*`), and variable-length group bodies (`(aa?)*`), which explode exponentially on hostile inputs. The backtracking detector (`hasUnboundedNesting`) now checks for repetition multipliers ($\ge 2$), overlapping branch openings, and varying matched lengths. Adversarial fuzzing (`redos.stress.test.ts`) verifies that admitted patterns evaluate within generous millisecond budgets on hostile inputs.
- **File tree filtering now honestly discloses partial matches when hitting time budgets.** Path filtering under complex queries or large file trees runs under a wall-clock time budget to prevent freezing the window. Previously, when a scan hit its time budget, the partial prefix was displayed as the full result. `FileTreePanel` and `fileQuery` now propagate a `truncated` flag end-to-end: the Explorer count displays `≥N files` in warning amber, the tooltip explains that a partial count is shown, and an explicit notice prompts the user to narrow the pattern.
- **Recent repository popup menu overflow and keyboard navigation.** The recent repositories menu in `RepoTabBar.svelte` could overflow the viewport. The menu now enforces height constraints (`max-h-[min(28rem,calc(100vh-7.5rem))]`, `max-w-[calc(100vw-1rem)]`, `overflow-y-auto`, and `overscroll-contain`), and both opening and arrow-key navigation scroll focused items into view (`scrollIntoView({ block: "nearest" })`).
- **Streaming numstat rename synchronization and bounded network git operations.** Git numstat parsing in `git_reader.rs` properly synchronizes brace-escaped and quoted rename paths. Network-facing git operations enforce execution deadlines and process group cleanup to eliminate orphaned background processes.
- **Logging truncation safety on UTF-8 char boundaries.** Truncation in logger formatting could cut across multi-byte character sequences; truncation is now strictly aligned to valid character boundaries.

### Performance

- **`completion/complete`: 12.4 ms → 1.1 µs.** It spawned `git worktree list` on every keystroke. The listing is now reused for two seconds, which collapses a typing burst into one spawn.
- **A rejected tool call: 40.9 µs → 1.5 µs.** Validating one argument rebuilt the entire 11.5 KB tool catalog to find one schema; the catalog is immutable and is now built once.
- **`codeintel::status` no longer materialises the whole edge table to count it.** It called `latest_edges(0.0)` and threw the rows away through `.len()` — 46 MB resident on a 13-file repository — on a call that runs on every `gitpulse_status` and every `gitpulse_insights`.
- `cargo bench --bench mcp_protocol` reports these; it is deliberately outside `cargo test`, because a wall-clock assertion that fails on a loaded machine is worse than no check.

### Internal

- **The app version is guarded as single-sourced from `package.json`.** Contract tests previously asserted hardcoded version strings (`manifest.version === "0.0.5"`), which passed when written but drifted or tested stale versions after release bumps. `scripts/version-source-contract.test.ts` scans all source, test, and CI workflow files to ensure no source file hardcodes the active version literal, requiring tests to derive it dynamically from `appVersion()`, and verifies that all release manifests discovered in the tree match.
- **The macOS universal build shipped a binary list that had gone stale, and the release died at bundling.** Tauri's `universal-apple-darwin` build lipos only `mainBinaryName`, while its macOS bundler copies every `[[bin]]` declared in `Cargo.toml` into the `.app`; `scripts/bin/lipo` closes that gap by piggy-backing on the main binary's lipo. Its helper list was written down when there were two auxiliary binaries, and `gitpulse-hook` — added later — never joined it, so the bundler failed with `gitpulse-hook ... does not exist`, naming the missing file rather than the stale list. No local build could see it: a plain `tauri build` targets one architecture, so every binary lands in the same directory and the shim is never needed. The list is now derived from `Cargo.toml`, a binary the bundler will ask for but that was never built now fails loudly instead of being skipped in silence, and `scripts/lipo-shim-contract.test.ts` drives the shim with a recorder to prove every declared `[[bin]]` gets stitched.
- **`macos-private-api` was declared for every platform but configured for only one, so Linux and Windows could not build.** On each platform it builds, `tauri-build` re-derives the Cargo features the merged config implies and aborts when they differ from the ones declared on the `[dependencies] tauri` entry. `macOSPrivateApi: true` lived in `tauri.macos.conf.json`, so off macOS the base config implied no features while `Cargo.toml` still asked for `macos-private-api`: the v0.0.6 pre-flight died on Linux with "remove the `macos-private-api` feature" before a single platform started building, and a macOS `ci:local` run could not see it because the host config agreed. The key now sits in the base `tauri.conf.json`, where it holds everywhere; the feature is a no-op off macOS, whose guards all read `any(not(target_os = "macos"), feature = "macos-private-api")`. Target-scoping the manifest instead cannot work — `tauri-build` reads the first dependency table naming the crate and stops. `scripts/mac-material-contract.test.ts` now re-derives that comparison for each config permutation, so a feature-implying key placed in a platform override fails locally in milliseconds instead of on a release runner.
- **Windows and macOS CI treated a check that could not run as a product failure.** Source-contract tests read files via a file URL's pathname property, which is not a filesystem path on Windows. The MCP doctor test assumed POSIX execute bits, which Node's `X_OK` ignores on Windows. Go coverage planner tests assumed `go` is on PATH; macos-26 only keeps it in the tool cache. Unix-only `real_repo` helpers were still compiled on Windows, so clippy `-D warnings` failed once Vitest started passing. The Codex plugin-path test required a `/plugins/gitpulse` suffix, which a Windows `\\?\` path does not have. The portable-path contract now catches the split pathname form, the doctor test injects `access`, Go command-shape tests force the toolchain present so a missing runtime is explained rather than failed, those helpers are gated `#[cfg(unix)]`, and the plugin-root assertion compares path components.


## [0.0.5] - 2026-09-05

### Added

- **Fleet: one surface for every open repository, and every recent one.** A workspace of two dozen tabs could only be inspected one tab at a time — "is anything unsaved anywhere", "which of these has an agent running", "what is all this costing on disk" were unanswerable without visiting each in turn. Fleet (`Shift+F10`, the leftmost chip in the repository strip, or the command palette) puts them on one grid: changes, sync, conflicts, stash, parked operations, worktrees, agent sessions and last activity, plus lines of code, disk usage, dependency audits and coverage on demand. It is deliberately **not** a sixteenth view — a `ViewTab` is stored on the active repository's session and its pane lives inside `{#key currentPath}`, so a view would be scoped to the wrong thing and rebuilt on every repository switch. It sits beside the repository pane instead, and the two swap by hiding rather than unmounting, because that subtree holds the live terminal PTY.
- **Every Fleet cell is a value, *not scanned*, or *could not read* — never a reassuring zero.** The failure a workspace dashboard invites is reporting a fleet of clean, empty, vulnerability-free repositories that nobody ever scanned. So the three states are distinct in the model, in the markup and in the totals: a repository with no audit shows "not scanned", an audit that ran but could not finish is marked as a floor, a ledger that could not be opened fails its four cells rather than emptying them, and a total says "1.50 GB — counted across 14 of 21, 1 failed, 6 not scanned" rather than a bare number implying the whole workspace. A repository whose sweep failed is reported *unknown*, never *clean* — but never at the cost of downgrading one that has real conflicts.
- **Expensive scans stay opt-in, on the same posture as automatic coverage and the release check.** Storage walks up to 250,000 files behind a 20-second deadline and the dependency audit spawns `npm audit` / `cargo audit` with a 90-second timeout; neither ever runs from an effect. The cheap tier costs nothing at all — changes, sync and conflicts are already hydrated in memory — and the middle tier is a new `cmd_fleet_snapshot`, two `git` spawns per repository in one rayon-parallel round trip, deliberately narrower than `cmd_insights_snapshot` (which probes every worktree and cross-scans up to 16 for collisions: correct for one repository on screen, several hundred subprocesses across a workspace). Family sweeps run two at a time for the expensive families and report successes, failures and skips separately.
- **Scan results are cached in each repository's own ledger, with their age.** A new additive `fleet_metrics` table records one row per repository, every family carrying its own value *and* its own timestamp, so "never scanned" is `NULL` rather than `0` and a displayed number can always be dated. Families are independent: a storage scan cannot blank last week's audit. Reads go through a read-only, no-create SQLite open, so rendering a row for a repository that is merely in the recents list never writes a `.devcouncil/` directory into a repository the user has not opened.
- **Fleet repository removal with accessible action button and keyboard navigation (`Delete` / `Backspace`).** Rows in the Fleet dashboard provide a direct removal action via an action button or keyboard shortcut (`Delete` / `Backspace`): removing an open repository closes its tab and drops it from the workspace, while removing a recent repository purges it from workspace history and last-closed tabs so stale paths stay clean without lingering.
- **The package is now installable and connectable as a Claude Code plugin.** The Agent Plugins 1.0 package described the server, but no client could find it: Claude Code discovers a package through a `.claude-plugin/marketplace.json` at the repo root and then reads `<source>/.claude-plugin/plugin.json` and `<source>/.mcp.json`, none of which existed. Those files now sit alongside the Agent Plugins and Codex manifests in the one canonical package, sharing its single `skills/` tree, and the marketplace points at it. Verified end to end: `claude plugin install` records 0.0.5, the component inventory resolves both skills and the MCP server, and `claude mcp list` reports the server connected.
- **GitPulse is now a native Codex plugin, not only an MCP binary that happened to exist.** `plugins/gitpulse/.codex-plugin/plugin.json` declares the native surface, `.agents/plugins/marketplace.json` makes it installable from the repository, and the same canonical package is bundled into `Contents/Resources/plugin` for Settings discovery. The portable manifest still launches `gitpulse-mcp` from PATH; this host's Codex MCP registration uses the absolute installed path so desktop, CLI, and IDE launches do not depend on shell initialization. Verified with a fresh Codex process that loaded `gitpulse@gitpulse`, invoked `gitpulse_insights`, and received the live branch and change count.
- **`npm run mcp:install` and `npm run mcp:doctor`.** The MCP manifests spawn the bare token `gitpulse-mcp` off PATH — correct for a published plugin, but it means the server a client actually connects to is whatever is on PATH, which no build step owned. `mcp:install` puts it there through `cargo install`, so the binary is tracked and refreshable. `mcp:doctor` completes a real handshake and compares the version the server reports against this tree's, keeping *absent*, *unresponsive* and *stale* distinct from *matching* — the first of those is the one a naive check would report as a silent pass. Deliberately not in `ci:local`: CI has no reason to install the server, and a check that cannot run there must not be made to look like one that passed.
- **A repository that pins its own toolchain is told how to honour that pin.** Go, Swift, .NET and Dart still refuse when their runtime is absent — installing a language runtime is a host-wide change with no bounded, reversible command, and a coverage panel does not get to make that trade for you. But "install Go, then rescan" is a poor answer for a checkout that has already written down which Go it wants. When `mise.toml`, `.mise/config.toml` or `.tool-versions` is present, the refusal names the pin and the one command that honours it, and it names only a manager actually on PATH — a mise-only config never suggests asdf, which cannot read it. GitPulse still does not run it: the command writes outside the repository, so it stays on your side of the line.
- **Line count, coverage and storage now track the repository instead of the moment a panel was opened.** All three were one-shot fetches keyed on the repository *path* changing and nothing else, so a day of editing left the headline LOC number, the coverage report and the disk usage exactly as they were when the tab was first shown — with nothing on screen saying so. Meanwhile the backend already emitted `repo-changed` on every settled write and only `repoStore` listened. A new metric layer (`src/lib/metrics/freshness.ts`) owns freshness for all three: one measurement serves every panel, the watcher revalidates it, and each metric carries its own debounce and minimum interval derived from what its command actually costs — 20 s for LOC, 30 s for coverage, 120 s for the storage walk, so a build writing continuously into `target/` cannot pin a 20-second tree scan. Change count needed none of this: `cmd_branch_stats` was already refetched by `handleRepoChanged`, and re-measuring it here would have run the same git subprocesses twice per change.
- **A value that could not be refreshed no longer looks refreshed.** A failed revalidation keeps the last good report — panels must not blank out on a transient error — but the snapshot carries `value` and `stale` independently, and every panel reads both. Storage shows an "out of date" badge, the Pulse LOC tile degrades to *partial*, and a truncated or stale reading is never recorded as a point on the line-count trend.
- **C/C++ coverage, via an out-of-tree instrumented CMake build.** This family used to be a flat dead end on the grounds that GitPulse cannot add coverage flags to a project's build files. The premise was right and the conclusion too strong: CMake takes compiler and linker flags on the *configure command line*, into a *separate* build directory, so `cmake -S . -B build-gitpulse-coverage -DCMAKE_C_FLAGS=--coverage` → `cmake --build` → `ctest --test-dir` → `gcovr --lcov` produces coverage without touching `CMakeLists.txt` or the developer's own `build/`. gcovr installs into a project-local virtualenv, exactly as pytest already did. Make-only projects stay a dead end and say why: `make CFLAGS=--coverage` replaces a project's own flags rather than adding to them.
- **Storage now reports a reclaim audit, not just sizes.** The report published raw numbers and left every judgement to the reader — `gc_recommended` was a bare boolean, prunable worktree admin was not detected at all, and nothing said how many bytes were actually recoverable. Each row now carries the action that reclaims it, whether the bytes were measured or estimated, and whether a human has to decide. The headline counts *measured and safe* bytes only: estimates (a repack's saving depends on the content) and items needing review (committed build output, the reflog, a large file that may be someone's dataset) are carried as separate figures rather than folded into a total the repository cannot deliver. New detection: `.git/worktrees/<name>` left behind by a worktree deleted with `rm -rf`, which the old report counted as space belonging to a live worktree.
- **Manvi Control Plane & Operator Panel**:
  - `ManviHarnessPane`, `ManviOpsPanel`, and `HarnessBadge` integration for real-time agent session monitoring, task attribution, and operation gating.
  - Dedicated harness store (`harnessStore.ts`) with lease tracking, task status synchronization, and worktree association.
- **Durable WAL SQLite Ledger & Redaction**:
  - Embedded WAL SQLite database for durable append-only event logging across repositories.
  - Sensitive credential and secret redaction (`ledger/redact.rs`) before persisting mutation records.
  - Idempotent catch-up replay of agent transcripts and reflogs for automated attribution even when the app is closed via `gitpulsed`.
- **Diagnostics & Health Reporting**:
  - In-app Diagnostics modal displaying real-time system metrics, IPC command performance, crash logs, open file descriptor usage, and environment context.
  - Machine-readable and exportable diagnostics report generator for troubleshooting.
- **Enhanced Multi-Tab File Viewer & Editing**:
  - Multi-file editor tab management (`editorTabs.ts`) with persistent draft preservation across workspace switches (`editorDraftRegistry.ts`).
  - Serial file saving queue (`serialSave.ts`) preventing write collisions and index locking.
  - Interactive merge conflict editor (`ConflictEditor.svelte`) with visual diff resolution and instant staging.
  - MarkDev viewer and rich media viewers for markdown and media asset inspection.
- **LivePulse Analytics Dashboard**:
  - Dynamic interactive pulse dashboard (`LivePulseDashboard.svelte`) and export modal (`PulseExportModal.svelte`).
- **IPC & Wire-Type Safety**:
  - Expanded IPC surface to 136 verified Rust `cmd_*` handlers with zero untracked orphans.
  - 762 wire-type contract fields strictly synchronized between Rust Serde structs and TypeScript interfaces across 48 contracts.
- Automatic macOS glass styling for window chrome, sidebar, menus, and dialogs; fluid view-selection and dialog transitions with reduced-motion, reduced-transparency, and contrast fallbacks. In-app glass preserves existing distribution options.

### Changed

- **Fifteen views are four.** The header had grown a button per panel — four tabs plus an *Inspect* and a *More* dropdown — and most of what sat behind them was not a destination at all. Diff carried its own commit picker so you would not have to walk back to Graph for the commit you had just selected; Blame carried its own explorer rail *and* its own path box so you would not have to walk back to Files for the file you already had open. Those pickers are the tell: a tab that has to rebuild the previous tab's context is a lens on a shared subject, not a place. Each subject now owns one view, and its lenses are **sections** switched by a segmented control inside it, so the subject survives the switch. **Work** (Overview · Resolve · Remote · Stack · Policy) shares the worktree row; **Code** (Explorer · Blame) shares `selectedFilePath`; **History** (Graph · Diff · Reflog) shares `selectedCommitId`; **Insights** (Pulse · Coverage · Health · Storage) shares the repository. The terminal became a dock beneath whichever view is on screen — the PTY always had to outlive a view switch, so it was already mounted once and hidden thereafter, which is a dock wearing a tab's clothes. Fleet stays workspace-scoped and is deliberately not a view.
- **A retired view lands where its content went, not at the start of the app.** Sessions persist a `viewTab`, and eleven of those ids no longer exist. `migrateViewTab` used to send every unrecognised id to Work, which would have stranded anyone whose last session was on Diff, Coverage or Blame. Retirements are a map now (`RETIRED_VIEWS`), each naming the view *and the section* its content became, so a session written by 0.0.5 reopens on Code showing **Blame**, not on Code's default pane — landing on the right view showing the wrong thing reads to the user as the content having been deleted. The same map drives the tests: the check that every retired view kept a command-palette door is derived from it rather than hand-listed, so retiring a view without giving it a door fails the suite instead of silently removing the only route a keyboard user had.
- **The header's dropdown machinery is deleted, not left standing beside the tabs.** Menus existed because fifteen views could not fit a title bar; four can, so the last group emptied and the dropdown branch became unreachable. Rather than keep a grouping layer with one group, the portal, the capture-phase dismissal, the `viewNav` group layer and `menuGroup` on every registration are gone — four regression tests about *dismissing* that menu were replaced by one asserting it stayed deleted, since a reintroduced menu would bring those regressions back with it. View-hiding in Settings is unaffected and now renders one flat list instead of headings describing a tabs-versus-menu distinction that no longer exists. Digit accelerators close up to ⌘1–⌘3 with no gap, which the native menu asserts.
- **The language strip became a status-bar segment.** It was a 32px full-width bar that re-fetched `cmd_get_language_stats` on its own, next to a comment in the metric registry saying the headline LOC number and the language bar are two readings of one scan "and deriving them separately is how they came to disagree". It reads `locMetric` now, so the two cannot drift, its failures land in diagnostics instead of blanking silently, and the breakdown moved into a popover — reclaiming a strip that cost every session and paid occasionally.
- **Stack draws the chain as a chain.** A stack *is* its shape, and a flat list with "based on X" on every row made the reader rebuild it in their head. Rows are a tree now, each joined to what the branch list already knows: commits ahead of its parent, commits behind the default branch, tracking state (`↑`/`↓`, `upstream gone`, or `untracked` — never `0↑ 0↓`, which is what a pushed and current branch looks like), and when it last moved and by whom. A branch the progressive stats pass has not measured contributes nothing rather than a confident zero.
- **Updating a stack carries the stack.** Rebasing one branch moves every branch above it off the commit it was cut from — and, because the hierarchy is tip-anchored, moves them out of the tree at the same time, so a single restack stranded the rest of the stack invisibly. The plan is computed from the tree on screen *before* the first rewrite, which is the last moment those fork points exist; the confirmation names every branch it will touch, because "restack 4 branches" does not say which four and this rewrites commits on all of them. Steps run parent-before-child, each an independently gated and independently rolled-back `cmd_restack`, and a cascade that stops names what moved and what did not.
- **Work's Overview says where you are standing.** It described every worktree in flight and never the one checked out in front of the reader — not the branch, not whether it had drifted from its remote, not what was uncommitted in it. A strip above the rows carries the branch, its tracking and base comparison, and the working tree split into staged, unstaged and conflicted, with the parked operation getting its own line into Resolve. A branch the branch list has not reached yet reads *"sync not measured yet"* rather than as parity with a remote nobody has asked about, and an operation probe that could not run says so instead of leaving the same empty space as an idle worktree.
- **Overview's counts became doors.** "3 blocked" over a list sorted by weight was a number the reader then had to go find. Each tile selects exactly the rows it counted — strip and list share one predicate, so a tile saying three can never sit above a list showing none of them — and a filter box matches on branch, path, task and pull request. Rows carry the age of the most recent commit on their branches, because a worktree nobody has touched in three weeks and one from ten minutes ago read identically without it and want opposite remedies. A filter matching nothing says so and offers to clear itself, rather than borrowing the wording of a repository with nothing in flight; narrowing is dropped on a repository switch.
- **Remote is two columns, not one ragged grid.** Five listings shared a grid whose rows are as tall as their tallest cell, so twenty open pull requests left a screen of white space beside a three-line releases card — and Workflows sat a grid row away from the runs it produces. Pull requests and issues take the wide column because they are what a reader acts on; workflows, runs and releases sit together in a CI rail. The queue's own counts are the way into it (`All / Awaiting review / Failing / Drafts`, each filtering the list it counted, plus a search across number, title and both refs), issues carry when they were last updated and are searchable, runs carry their age and narrow to the checked-out branch, and the header stamps how long ago the context was fetched — a listing with no timestamp reads as current however long it has been sitting there. *Failing* means a red verdict only: a run still going and a repository whose checks never start are neither passing nor failing, and neither is folded into the other. The CI:local report is a card the reader folds up or dismisses instead of a full-width banner that pushed every listing down and could not be put away.
- **The diff page is rebuilt around the diff itself, not around the last thing you clicked.** The header printed `selectedFilePath` whatever the body held, so a commit diff was labelled with one file's name, one file's language icon and the *whole commit's* line count — `.github/workflows/codeql-analysis.yml`, `2,405 lines`, above a body showing `server.go`. Identity is parsed from the diff now (`diff/outline.ts`): the title is the file's path when the diff covers exactly one and `N files` when it does not, the churn is `+19,250 −2,217` read off the diff's own lines, and the language badge is dropped entirely for a multi-file diff rather than borrowed from whichever file happened to be selected. Below it a context strip names the file, hunk and enclosing function the reader is *currently inside*, updated as the list scrolls, so a 200-file commit stops being 25,000 anonymous lines. The file stepper reads `4/200` instead of `–/26`.
- **Split view puts a replaced line beside its replacement.** The old builder walked the line list holding one pending deletion, so a block of D deletions and A additions came out as D−1 rows with an empty right column, one paired row, then A−1 rows with an empty left — the two sides offset by the size of the block, which is exactly the case split view exists for. Pairing is now a shared model (`diff/rowModel.ts`) that both layouts read: row *k* of a replacement block holds `del[k]` beside `add[k]`, the longer side spills into rows with one empty cell, context is the same object on both sides, and file headers and hunk headers span both columns instead of leaving a column-height hole. The same model backs the unified list, so the two views can no longer disagree about which line replaced which — the intra-line word-diff highlight used to depend on which view you had opened first.
- **One horizontal scrollbar for the diff, not one per row.** Every row was its own scroll container, so a wide diff drew a grey bar under each line, the rows scrolled independently of one another, and the line-number gutter scrolled away with the code. The rows now share the list's single scroller: the gutter is `position: sticky` with an opaque backing (a translucent tint let code slide visibly underneath it), and `VirtualList` grew an opt-in `contentWidth` so a row's background tint spans the full content width rather than stopping at the viewport edge when scrolled right.
- **Diff rows are syntax-highlighted, in each file's own language.** The file viewer beside it has had a tokenizer the whole time; the diff printed one colour per line type. Three overlapping layers — syntax, the word diff's changed spans, and the search hit — do not nest, so they are flattened into one span list per line (`diff/highlight.ts`), cached per line object and skipped above 2,000 characters. Crucially the language is resolved per *section*: a commit diff is a stack of files in different languages, and one global language coloured a 200-file commit's Rust with the JSON tokenizer, so `//` comments came out as plain text and the commas were confidently picked out as punctuation.
- **The minimap maps the list that is on screen.** It built its ticks from the unified line list and then wrote the resulting offset into whichever pane was showing, so in split view — a different list of a different length — every click landed off by the ratio between the two. It also mapped a click to `ratio × contentHeight`, which top-aligns: clicking the last tick scrolled past the end, clamped, and left the thing you aimed at off screen. It now takes the tones of the list actually being drawn and centres the target, and it draws the viewport band and the file boundaries that turn a decoration into a map. A bucket holding both additions and deletions is a modification, not growth.
- **The file rail tells its files apart.** Two hundred rows of `manuscript_citation_hy…` and `manuscript_citation_m…` name nothing. Rows are disambiguated against each other (the shared `disambiguateLabels`), so each shows the shortest directory prefix that makes it unique; there is a filter with a live `33 of 200 files` count, a list/tree toggle that reuses the repository file-tree builder, a drag- and keyboard-resizable width (a real ARIA window splitter: arrows step, Home/End jump to the bounds), and virtualization past 60 rows so a 200-file commit renders 44 buttons rather than 200.
- **Find in a diff is the file viewer's search, hardened.** Both had their own loop; they are now one module (`text/lineSearch.ts`). It refuses a pattern whose nesting can backtrack catastrophically instead of running it — `(a+)+c` against 28 characters took **111 seconds** in the old path, and a JavaScript regex cannot be interrupted once started — bounds the scan with a deadline checked every 256 lines, caps the match list, and reports `2 of 5+` rather than pretending the cap is the total. `⌘F` now belongs to the diff when the diff is what is on screen, instead of always opening the commit filter.
- **The frame survives an empty diff, an image, and a fetch in flight.** Each of those used to replace the whole pane, so a clean merge or a `.png` left no way to reach the next file except by leaving for the Graph. The rail, toolbars and file stepper are now outside the branch. A diff being fetched is a first-class state (`selectedDiffPending`) rather than the previous file's rows sitting there looking current, and the wait is announced — the region reports `aria-busy` and the message is a live status, because a spinner is a picture of nothing to a screen reader.

### Fixed

- **Release notes for this tag would have failed to publish.** The 0.0.5 changelog section is 54 KB, past GitHub Actions' 48 KB cap on an environment-file variable. The workflow had captured it into `GITHUB_ENV` and handed it to `tauri-action` as `releaseBody`, which would have failed after every platform had already built. Preflight now asserts the section exists; the verify job writes it with `gh release edit --notes-file`. The v1 updater-json input is `uploadUpdaterJson` (the v0 name was ignored, so the default remained on).
- **Language mix was ordered by category, not by share.** The backend sorted programming languages ahead of higher-volume markup and data files, and the status-bar picker kept that order after preferring them for display slots, so a repository of HTML 40% / TypeScript 35% / CSS 15% / Rust 10% was labelled TypeScript and drawn as `35% → 10% → 40% → 15%`. Stats now sort by code lines (language name as a tie-break). The picker still keeps programming languages on the bar when lockfiles and markup would otherwise crowd them off, then sorts the shown list by percentage with Other last, so the dominant label is the language with the highest share among what is drawn.
- **The commit graph drew branches it had no name for.** The history walk asked git for `--all` — every namespace under `refs/` — while the ref listing read only `refs/heads`, `refs/remotes` and `refs/tags`. Anything else opened a lane nothing in the UI could label. That is not a corner case: agent harnesses keep a ref per turn (`refs/cmux/last-turn/*`, `refs/codex/turn-diffs/*`), `git maintenance` writes `refs/prefetch/remotes/*`, CI mirrors write `refs/pull/*`. On one repository here, 18 turn-checkpoint refs — each a stash-shaped pair forked from the *same* base commit — turned 65 commits of straight history into 101 rows and 35 lanes: 34 anonymous rails descending thirty-odd rows to a shared parent far below the fold, and at the default graph width 21 of those rows drew their node off-canvas with nothing on screen to say so. The lane solver was not at fault and is unchanged; its output was internally consistent throughout. Which refs the graph is about is now one decision (`graph/ref_scope.rs`) answering both the walk and the labels, with a contract test pinning that they agree — the drift that made unnameable lanes possible cannot recur. The default scope is branches, remote-tracking branches, tags and HEAD; **All refs** in Settings → Graph restores the old reach and labels those refs by their full path instead of leaving them blank. Same repository, default scope: 65 rows, 8 lanes, every node on screen.
- **History the graph does not draw is now reported rather than simply absent.** A narrower walk that says nothing is the same failure as a check that could not run reporting a pass. Each load counts the commits reachable only from refs outside the walked set and names the namespaces holding them — *"36 commit(s) reachable only from refs outside branches, remotes and tags are not drawn. Those refs live in: refs/archive/\* (1 ref(s)), refs/cmux/\* (18 ref(s))"* — as a diagnostics breadcrumb, not a banner. It stays silent when nothing is missing, including the common case of a custom ref that merely points at a commit already on a branch: that commit is drawn, so there is nothing to report. Both probes are bounded, and the ref scan runs only when the commit probe has already found something.
- **Hardening pass over the ref scope, driven by tests written to break it.** Six defects, each now covered by a test that fails against the code as it stood. (1) The named-ref test matched a string prefix, not path components, so `refs/headsfoo/x`, `refs/tags-archive/x` and friends were classified as branches git does not walk — their commits were neither drawn *nor* reported, the worst of both. The classifier is now checked against git itself over a table of adversarial names rather than against our belief about `--branches`. (2) That misclassification could leave the report claiming hidden commits with no namespace behind them, printing a sentence that trailed off after "live in:". (3) The bounded namespace list was ordered alphabetically, so a repository with ten tiny namespaces and one holding ten thousand refs named the ten and hid the one that explained the graph; it ranks by size now. (4) `refs/stash` was described as `refs/stash/*`, a directory it does not have. (5) The all-refs scope produced one decoration per ref with no ceiling — a CI mirror's `refs/pull/*` would have shipped six figures of chips over IPC on every graph load. It is capped, and the cap is *reported*, which also closes a pre-existing hole: tags have been silently truncated at 200 since the cap was written, so a repository with 250 of them showed 200 chips and said nothing. (6) A 209-character agent-checkpoint ref path drawn whole pushed the commit summary off the row; chips fold to the namespace and keep the full path in the title.
- **The "Refs drawn" setting did nothing.** Changing it updated the preference and stopped there: the graph's fetch scheduler keys requests on path, revision and query, so the key never moved, the scheduler saw a request it had already served, and nothing reloaded until an unrelated event happened to refresh the pane. The scope is part of the request identity now. The scheduler's own 200-iteration fuzz harness could not have caught this — its no-loss invariant compared the settled load's key against the latest key, both from the same key function, so a key that fails to distinguish two different requests satisfied it trivially. It now compares the request itself, and reproduces the bug at seed 1.
- **A degradation that appeared while history stood still was never reported.** `loadGraph` short-circuits on a structurally identical payload to keep canvas caches alive, and that return came *before* warnings were handled. Warnings are not part of the rendered-history signature, so a ref listing that started failing, or a namespace that started hiding commits, was silently swallowed on every quiet repository. Whether history changed and whether the load degraded are two different questions, and they are asked in that order now. Warnings are also logged when the SET changes rather than on every load: the watcher reloads on every settled write, the diagnostics ring only coalesces *consecutive* repeats, and two persistent warnings alternate — filling the ring with the same pair forever and burying everything else.
- **The real-repository smoke check labelled under a different scope than it walked.** It walked under the scope being tested and then called `list_ref_decorations` with `RefScope::Named` hard-coded, reproducing the original defect inside the harness meant to detect it: an all-refs dump of MarkDev showed 35 lanes and 7 labels. Same scope on both sides now — that dump carries 26 refs, and every lane-opening tip has one.
- **Pulse metrics counted machine-written commits as work.** The analytics walk was the same `--all`, so on a repository with agent-harness namespaces every contributor and churn figure included commits no person wrote — a metric measuring the tooling. It now walks the same named set as the graph.
- **The real-repository smoke check ran a walk the app does not perform.** `real_repo_smoke.rs` shelled out to its own `git log --all`, making it a *third* independent copy of "which refs the graph is about" — so it could not have caught this, and its committed fixtures described a pipeline that no longer existed. It goes through `GitReader` now.
- **`parse().unwrap_or(0)` made three more counts read as zero when they were enormous.** Same class as the `--shortstat` bug and found by sweeping for it: `git rev-list --left-right --count` (a wildly diverged branch reporting as *in sync*), `git count-objects -v` (the largest repositories reporting as holding no git data), and the three `--numstat` parse sites. All now saturate through one shared helper that keeps the other half of the rule intact — `--numstat` writes `-` for a binary file, and there zero really is the right answer, so text that is not a number stays absent rather than saturating to the maximum. (`cvss_to_severity` was checked too and is already correct: an unparseable score falls back to `high`, not to zero.)
- **A metric subscription could attach to a cell that had just been evicted.** Opening one more repository than the tracking bound, while every existing entry was being watched, evicted the cell that had just been created — the only one with no listeners yet, because `subscribe` registers its listener after the cell exists. The subscriber then held a reference to something no longer in the map: it never fired again, and the panel read *idle* forever. The bound is now soft, and the cell being created is never a candidate. Found by a randomized soak test, not by a hand-written case.
- **Two watcher tests carried their own 8-second budget instead of the suite's shared one.** `panicking_on_change_cannot_leak_the_watch_slot` failed once under `cargo test --workspace` and passed 3/3 in isolation: FSEvents delivery plus the 400 ms debounce stretches far past its idle latency when the whole workspace runs at once, which the neighbouring test already documents and allows 20 s for. Both now use `PRIME_DEADLINE`, raised to match. Costs nothing on a passing run — every user is a loop that breaks on success — and only lengthens how long a genuinely broken backend takes to be declared broken.
- **The repository's headline line count was wrong for every language with block comments.** `LocCounter` classified a line by one test — does it start with this language's single comment prefix — so a four-line `/* … */` counted as four lines of *code*, a Python module docstring counted as code, and a CSS or HTML comment counted exactly one comment line (the opener) with the rest as code. The `_ => "//"` catch-all was also wrong for PowerShell, CMake, Git Config, GDScript, OCaml, PureScript and WebAssembly, and a UTF-8 BOM hid the first comment of any file an editor had written one into. Measured on GitPulse's own source: 10,557 of 188,004 "code" lines — 5.6%, across 339 of 719 files — were comments. Replaced with a per-language scanner that tracks block-comment nesting, docstrings and string literals, so a `"/*"` inside a string can no longer open a comment that swallows the rest of the file. The bound that makes it safe: a single-line string cannot cross a newline, so one unbalanced apostrophe in YAML prose can no longer reclassify every comment below it. `language.rs` no longer keeps a second comment table that could disagree with the first — it did, returning `Some("/*")` for CSS, a *block* opener applied as a line prefix.
- **Go, JavaScript and PHP coverage claimed a tool was ready without ever probing it.** Go was the plain case: it was the only ready-producing planner in the file that probed nothing at all, so a `go.mod` on a machine without the Go toolchain published a Run button that failed at spawn — a check that never ran, reported exactly like a check that ran and passed. JavaScript emitted `npm run …` and PHP emitted `vendor/bin/phpunit` on the same unexamined assumption. All three now probe, and a shared test asserts no planner may return a plan that is simultaneously "ready" and unrunnable.
- **A `git diff --shortstat` count too large for `usize` parsed as zero.** `unwrap_or(0)` meant the largest possible diff reported as *no change* — a reading a caller cannot tell apart from a genuinely empty diff. Counts now saturate.
- **Credentials named by a JSON object key reached the ledger, the durable log and the diagnostics report in full.** Both redactors — `ledger/redact.rs` (write path for ledger rows, every `logging.rs` line, and `gitpulsed`) and `diagnostics.ts` (the copyable report) — traversed JSON objects by value and discarded the key. An opaque token therefore matched no pattern and was written through unchanged, so `{"access_token": "…"}`, the shape of every OAuth response and most API error bodies, was stored and displayed intact while the identical secret one syntax away (`access_token=…`, `--access-token …`) was redacted. Object keys are now consulted against the same credential-name table the CLI-flag path already used, normalized across `client_secret`, `clientSecret`, `X-Api-Key` and `ACCESS_TOKEN`, with compound names such as `github_token` covered by suffix and non-credential names such as `public_key` and `cache_key` deliberately left alone. Non-string values under a credential key fail closed rather than being recursed into.
- **A credential used as a JSON object key was never scanned at all.** The other half of the same blindness: a vendor-shaped token in key position — a cache or rate-limit map keyed by the credential — was emitted verbatim while the same token in value position was redacted. Keys are now scanned through the same boundary, and a rename that would collide with an existing key is disambiguated rather than allowed to overwrite, so no entry is silently dropped.
- **The two credential-name tables had nothing binding them together.** `SECRET_FIELD_NAMES` exists once in Rust and once in TypeScript, and `redact.rs`'s own comment warns that drifting tables are "discovered by the leak" — but no contract test compared them. `scripts/diagnostics-contract.test.ts` now derives both lists from the source that owns them and fails on any divergence, on a missing key-consult or key-scan on either side, and on the bare word `key` entering the suffix table (which would redact `public_key` and `cache_key` and gut the report).
- **Discarding an untracked file was gated and recorded as a modification, not a deletion.** `cmd_discard_changes` declared `op = "modify"` unconditionally, but `GitWriter::discard_changes` runs both `git restore` and `git clean -f` against the path: for a tracked file the restore acts, for an **untracked** one the clean acts and the file is removed. `op` is sent to the policy sidecar as `policy.check.file`'s `op` and recorded in the ledger as `file.<op>`, so every discard of an untracked file asked the gate to judge — and the durable record to state — a gentler act than the one that ran. The operation is now resolved from the index via a new `GitReader::is_tracked` (`:(literal)` pathspec, so a path of `*` cannot be answered for by some other file), and an unreadable index fails closed to `delete` rather than to the gentler claim.
- **Two new contracts bind the gate to the command that actually runs.** `command-policy-contract.test.ts` proved a gate was *present*; nothing proved it was told the truth. `file-gate-fidelity-contract.test.ts` derives the destructive writers from source and fails when a command that may delete declares a fixed `modify`/`write`/`create`. `command-gate-fidelity-contract.test.ts` compares, for 17 guarded commands, every literal flag handed to `guard()` against the flags its `GitWriter` can actually pass — following private helpers such as `commit_inner` transitively — and requires every command it cannot compare to be documented as derived, so a new command can neither drift nor fall silently out of the contract. Audited all 38 guarded commands: no argv drift existed beyond the discard case above.
- **The five local-AI features were exercised by no test in CI.** `generate_commit_message`, `explain_commit`, `suggest_branch_name`, `fix_health` and `coverage_report` were reachable only through `local_ai_live.rs`, which is opt-in behind `GITPULSE_LIVE_AI=1` and needs a real model server — so 482 lines of `ai/mod.rs`, including prompt assembly, the token budget and the reply path, ran in no automated check. They are now driven end to end against a loopback model server over a real socket, with the MANVI binary forced absent so the assertions land on the *degraded* path — the ordinary case for a user who has never installed the harness. The pipeline must still produce a result AND say the harness never parsed the reply: degrading is correct, degrading silently is not. The first version of this test was itself machine-dependent — a real `manvi` on the developer's PATH answered `chat.prepare`/`chat.settle`, so it silently exercised the harness-present path and asserted nothing about the degraded one; the binary override makes the outcome the same on every machine.
- **Every codeintel read surface reported success on a repository whose code map was never built.** `search`, `impact`, `dependencies`, `dead_symbols` and `trace_between` opened the devmap database, found no indexed generation, and returned `available: true` with an empty list — so a repository mid-index answered "no callers", "no dependencies" and "no dead symbols", which reads as verified-clean rather than not-yet-known. `status()` reported the *same* repository as unavailable at the same moment. All five now go through a new `open_indexed_store` that requires a generation; `status` deliberately keeps the looser gate so it can still tell "no database", "no generation yet" and "database unreadable" apart, since those call for three different actions.
- **Nothing stopped two native menu items from claiming the same accelerator.** A collision is silent — muda binds one item and the other's shortcut simply never fires — and `build_native_menu` cannot be unit tested to catch it: `muda::MenuChild` can only be constructed on the main thread, so calling it from a test harness panics in the platform layer (verified by running it, not assumed from the comment). `view-menu-contract.test.ts` now derives every accelerator from the menu source, resolving `&str` constants and skipping `PredefinedMenuItem` title arguments, and fails on any duplicate. It is cfg-aware, because Settings binds `CmdOrCtrl+,` twice on purpose — once under `cfg(target_os = "macos")` and once under `cfg(not(...))` — and those never coexist in one binary.
- **Redaction cost is now linear in the number of object keys.** Disambiguating a redacted key that collides with another probed for a free name linearly from `#2`, which is quadratic on precisely the input that is cheapest to construct: N distinct tokens of equal length all redact to identical text, so key *n* paid *n* probes. Measured at 20,000 such keys: 31s before, 277ms after, with all 20,000 entries preserved. Guarded in both languages by a budget that always runs.
- **A complexity check silently skipped itself on fast machines and failed on loaded ones.** `markDevParser`'s quadratic-growth test compared wall-clock timings behind `if (small > 5)`, so when the small case rounded under 5 ms the assertion never ran and the test reported green having asserted nothing; when the machine was loaded the same tiny denominator made the ratio explode and the build failed on machine speed rather than on complexity (observed 13.7 against a threshold of 12, with the correct implementation). The always-running absolute budget is the real guard — measured, the unbounded pattern misses it by 2.5x — and complexity is now asserted structurally: every asymmetric bracket scan (`[^\]]`, `[^)]`) must carry an explicit bound, while the symmetric delimiters that fail fast are correctly left alone.
- **Timing-based tests failed on a busy machine, for reasons that had nothing to do with the code.** Ten suites asserted absolute wall-clock budgets, and seven more relied on Vitest's 5-second default timeout; both encode the speed of the machine they were written on. Measured under a concurrent build (load average 45 on 18 cores): ten test files failed, `GraphRendering.rails` taking 31,420 ms where it takes 2,198 ms on a quiet machine — a 14x spread on an identical tree, and every failure a false alarm. Raising the numbers would have bought quiet by weakening the guard on a fast machine, so budgets are now expressed as multiples of work the machine can do *right now*: `src/lib/__tests__/perfBudget.ts` times a fixed-instruction reference loop immediately after the measured work, and the ratio cancels the machine out of the assertion, leaving the algorithmic claim the test actually means. The unit counts were read off a `GITPULSE_PERF_REPORT=1` run rather than guessed — the tightest case had only 3.6x headroom and is now at 11x. Stress and fuzz cases whose assertions are invariants rather than speed carry an explicit `STRESS_TIMEOUT_MS` instead, which weakens no check: a real non-termination still fails, just later. Verified by saturating the machine to load average 117 with 54 CPU hogs on 18 cores and running the whole suite: 3,355 of 3,355 passed.
- **`build_native_menu` is now reachable from a test, and the recent-repositories branch with it.** `muda::MenuChild` can only be constructed on the process main thread, and a libtest harness runs every case on a worker — so the largest function in the desktop module, carrying every menu entry and accelerator, ran in no test. The constraint is on the thread, not on testability: `src-tauri/tests/native_menu_main_thread.rs` is declared `harness = false`, giving it a `fn main` that *is* the main thread. Reaching the populated branch also meant extracting `set_recent_menu` from `cmd_set_recent_menu`, whose `#[tauri::command]` signature had bound the cap, the state write and the menu rebuild to the concrete Wry handle no test can construct; the command is now the thin wrapper it should have been, and the cap, its ordering, degenerate paths and the return to the empty placeholder are all covered.
- **The plugin manifest advertised a version the binary did not have, and the release gate could not see it.** `plugin/plugin.json` said `0.0.4` while `package.json`, `package-lock.json`, `tauri.conf.json`, `Cargo.toml` and `Cargo.lock` all said `0.0.5`; `check:release` gated exactly those five files and printed *OK: all version sources agree on 0.0.5* while the drift sat one directory away. The MCP binary answers `initialize` with the crate version, so a client would have recorded an 0.0.4 install against an 0.0.5 server with nothing in the handshake to reveal it — confirmed by the install, which now records 0.0.5 only because the manifest was corrected first.
- **The release gate now *discovers* plugin manifests instead of naming them.** One package ships a manifest per agent client (`plugin.json`, `.claude-plugin/plugin.json`, `.codex-plugin/plugin.json`) and that set grows whenever a client is added, so a hand-maintained list stops covering the newest manifest — the one most likely to be wrong. The gate walks `plugins/<name>/`, requires `plugin.json` in each package so a deletion cannot read as "nothing to check", fails closed when no package exists at all, and checks every optional client manifest it finds. It went from 6 version sources to 9 without a path being added by hand, the Codex manifest among them.
- **`gitpulse-mcp` on PATH was an untracked copy that would have gone stale in silence.** The binary at `~/.cargo/bin/gitpulse-mcp` had been placed by hand: byte-identical to the release build at the time, but absent from Cargo's install records, so nothing tied it to the repo and the next rebuild would have left the connected server serving an older tree while still answering handshakes normally. `cargo install` reported it as replacing package `unknown`, confirming the missing provenance. It is now a tracked install, refreshable with `npm run mcp:install` and checkable with `npm run mcp:doctor`.
- **A Claude Code manifest under `plugin/` could never have been committed.** `.gitignore`'s broad `.claude*` rule matches `.claude-plugin/` at any depth, and only the root marketplace and the canonical package carry negations — so a `.claude-plugin/plugin.json` placed beside the legacy package was invisible to git and would have been absent from a fresh clone, failing there as "missing manifest" rather than "ignored file", far from the cause. The package converged on the one canonical directory, and `plugin-contract.test.ts` now asserts that every file under a marketplace source survives `git check-ignore`.
- **The contract-test table's exemption list is derived rather than hand-kept.** `documented-counts-contract.test.ts` held a literal set of "tests that belong to a script", so every new script test had to be added by hand or the table would demand a contract row for a plain unit test. A `foo.test.ts` beside a `foo.mjs` is now recognized as that script's unit test, with `vite-config` — whose subject is `vite.config.ts` — the one documented exception.
- **Blame had two ways to name a file, and one of them could disagree.** It carried a path box because it was reachable with nothing selected; the store's `selectedFilePath` was the other. As a section of Code — with Explorer one click away and sharing that selection — the box is gone. Its one irreplaceable job came back explicitly: retrying a failed blame used to mean re-typing the path and pressing Enter, and is now a **Retry** button in the error state.
- **A latent startup panic in the native View menu.** The menu was built from nine hand-unrolled indexes into `VIEW_TAB_BINDINGS`, so shortening that list — exactly what consolidation does — would have panicked at launch, and lengthening it would have dropped the extra view with nothing to say so. It is built from the list itself now.
- **A stale-session race in `applyToSession`.** Callers spread a session captured *before* an await and wrote it back after, so a concurrent update landing in between was silently overwritten. It accepts a patch function receiving the live session, and the three call sites that switch to History's diff section use it.
- Exclude iPhones, iPads, and desktop-mode iPads from Mac-specific window chrome and appearance.
- **The Stack page could only ever show stacks that needed nothing done to them.** `build_stack_hierarchy` records a parent only while a branch's first-parent walk lands on another branch's *literal current tip*, so one extra commit on `feat-a` made `feat-b` report `main` as its base and the stack silently became two siblings. The button was the wrong way round in both directions: **Restack** was offered exactly when it was a no-op — the branch already sat on its parent's tip — and hidden exactly when it was needed. This is not a gap in the backend to close by inference. Git stores no "cut from" edge, and once the parent moves nothing on disk distinguishes a drifted child from an unrelated branch sharing history; the two are structurally symmetric, and picking a direction would be fabricated hierarchy. So the page states the limit instead, on every populated stack rather than only on the empty one, and lists the local branches the walk placed nowhere under **On no stack** — a stack that has fallen apart must not read as a repository that never had one.
- **A cascading restack replays each child from the parent tip the stack was read at, not from a recomputed one.** Once a parent is rebased, `merge-base(parent, child)` has collapsed back to the trunk, so replaying from it tells git to re-apply the parent's own commits on top of the parent. `merge-base --fork-point` normally rescues that from the parent's reflog — and does not in a fresh clone, in a bare repository (`core.logAllRefUpdates` defaults off there), or once `gc.reflogExpire` has run, which is the ordinary state of a long-lived stack. `cmd_restack` takes an optional `fork_point`, refuses one that is not an ancestor of the branch rather than quietly widening the rewrite the caller planned, and is covered by a test that builds exactly that repository: with the reflog expired and the parent's commits revised during the update, the computed plan drags the parent's stale pre-image into the child and conflicts on a file the child never touched.
- **A cascade that stopped part-way no longer erases its own report.** The failure path set a banner naming which branches had been rebased and which were still on their old base, then reloaded the tree — and the reload cleared the banner on the way past, leaving a half-rebased repository with a screen that said nothing had happened. Clearing belongs to the next attempt, which does it before its first await; a watcher tick is not an attempt.
- **`gp-pill` was written by a dozen call sites across the Remote, MANVI and Stack panes and defined nowhere.** Every one of them rendered as bare inline text, with the `!bg-…`/`!text-…` overrides beside them landing on nothing. Defined once in `app.css` rather than replaced at each call site.
- **CI verdicts carried one theme's shade.** `text-green-400` / `text-red-400` / `text-amber-400` are tuned for the dark theme and sit near 2:1 against the light theme's near-white card — on precisely the labels a reader opens the page to check. Every verdict carries both shades now, in the panel and in `ciStepClass`.
- **Three copies of the git path parser disagreed.** `patchBuilder` and `wordDiff` each carried their own unquoting and prefix-stripping, and octal escapes in a quoted path were decoded as *characters* rather than as bytes, so `"sp ace/\303\251.ts"` came out mangled instead of as `sp ace/é.ts`. There is one parser now (`diff/gitPaths.ts`), decoding octal escapes as UTF-8 bytes and splitting a bare/bare `diff --git` header at the ` b/` where both sides name the same file.
- **A source file with a raw NUL byte is invisible to search.** ripgrep and `grep` sniff for NUL, classify the whole file as binary and skip it in silence, so a search for a symbol that *is* in the file reports that the file does not use it. `DiffViewer.svelte` carried four (cache keys joined on a literal NUL), and `fileRail.ts`, `FleetView.svelte` and `operation.test.ts` one each. All five are written as escapes now, and a new `greppable-source-contract` walks the tree so the next one fails the suite instead of quietly shrinking every future search.
- **The shortcuts modal still listed `⌘1–9` for nine views that no longer exist.** It reads `⌘1–3 … Code, History, Insights`, matching what the native menu actually binds, and gained the diff's own chord list.

## [0.0.4] - 2026-09-03

### Fixed

- **Storage report accuracy & hardening**:
  - **Premature truncation resolved**: Raised per-directory entry limits inside build artifact directories from 4,000 to 100,000, preventing Cargo dependency directories (`target/debug/deps`) with > 4,000 files from prematurely tripping scan truncation.
  - **Unix hard link deduplication**: Scoped `(st_dev, st_ino)` tracking on Unix for files with `nlink > 1`, ensuring Cargo hard links (`deps/libfoo-hash.a` to `libfoo.a`) are counted exactly once, eliminating gigabytes of phantom disk usage.
  - **Monolithic container roll-up**: Container build directories (`target`, `node_modules`, `.venv`) roll nested build outputs (`debug/build`, `.../out`) up into the parent scope rather than fragmenting into dozens of child rows.
  - **Source-tree false positive protection**: Paths inside `src/` no longer match generic build or cache directory names (e.g. `src/lib/coverage` remains recognized as source code rather than an unignored cache).
  - **Single-pass worktree traversal**: Merged large-file collection directly into the worktree walker using `WorktreeWalkContext`, eliminating the redundant second walk and halving disk I/O.
  - **Developer and agent caches classified**: Recognized `.devcouncil`, `.gitnexus`, `.claude`, `.cursor`, `.agents`, `.gemini`, and `.antigravity` under cache artifacts.

- **Windows: cloning a repository failed.** The clone destination was resolved with `canonicalize`, which on Windows always answers with a verbatim `\\?\C:\...` path. git refuses that as a working tree (`could not create work tree dir ...: Invalid argument`), and the prefix leaked into the refusal text users saw. Resolution now produces a spelling external tools accept.
- **Windows: cloning into an existing directory resolved onto the source repository.** The clone's directory name was derived by splitting the URL on `/` alone, so a local Windows path (`C:\src\repo`) survived whole and the drive-colon split returned a *rooted* `\src\repo` — and joining a rooted path discards the destination. Both path separators are now split on, and the derived name is guaranteed to be a single component.
- **Windows: external tools resolved to the wrong file.** Tool lookup tried the bare program name before any executable suffix, so `npm` matched Node's extension-less shell script instead of `npm.cmd` and failed with "%1 is not a valid Win32 application". Suffixed spellings are now tried first, in the order Windows itself uses.

### Changed

- CI runs the Rust suite with `--no-fail-fast`. It previously stopped at the first failing test binary, so a failure in the library suite silently skipped every integration suite — 43 binaries that had never run on Windows at all — while reporting a single failure. A check that could not run must not read the same as one that passed.

## [0.0.3] - 2026-09-03

### Added

- **Pulse view** (`pulse`): local contribution heatmap, streaks and after-hours punch card, weekly line changes, reconstructed LOC trend, churn-by-extension, commit hygiene, churn×coverage hotspots, knowledge/bus-factor, code age, and tag-based DORA. One bounded `git log --numstat` walk plus optional blame/tag scans. Truncation, payload-budget cuts, and failed language scans are visible states, never a quiet `0`.
- MCP 2.0 (`2026-07-28`) on `gitpulse-mcp`: mandatory `server/discover`, per-request `_meta` (protocol version + client capabilities), `resultType` on results, cacheable `tools/list` (`ttlMs` / `cacheScope`). Dual-era: legacy `initialize` still answers 2024-11-05 / 2025-11-25 clients.
- Agent Plugins 1.0 package at `plugin/` (`plugin.json`, `mcp.json`, skills). Settings copies the manifests; Work view surfaces agent-session counts and overlapping dirty files.
- Read-only insight tools: `gitpulse_insights`, `gitpulse_active_changes`, `gitpulse_collision_risk`, `gitpulse_change_context`, `gitpulse_codeintel_dead_symbols`.
- Work view insight strip and collision banner. Health view states a failed dead-code check separately from “no unreferenced symbols”.

- GitHub panel lists open issues (already fetched by `cmd_github_context`) and a **New pull request** action that opens GitHub's compare form for the current branch onto the default branch.
- Cherry-pick and revert from the commit context menu, using the store commands that previously had no discoverable UI.
- Remotes panel: add, rename, set URL, prune, and remove, with a two-step confirm that names the cost for prune/remove/set-url.
- Tag create/delete/checkout from the branch list. A capped or unreadable tag list says so instead of looking like the whole history.
- Submodule sync and deinit (working-copy remove) alongside initialize. Deinit never passes `--force`.
- Zero-dependency vector language logo icon system covering 34+ programming languages, configuration formats, and markup types (`LanguageLogo.svelte`, `languageLogos.ts`).
- Integrated language logos across LanguageBar, FileTreePanel, FileViewer editor tabs, Sidebar staged/unstaged changes, CommitDetails changed files list, DiffViewer toolbar, LivePulse dashboard, and CommandPalette symbol/file searches.
- File path hierarchy formatting (`formatPathParts`) in Sidebar and CommitDetails, dimming directory paths and highlighting filenames for improved scannability.
- Interactive LanguageBar pills that switch directly to the Files tab and dispatch custom filter events.
- Diff view file rail and commit picker (`DiffFileRail.svelte`, `commitRail.ts`): browse changed files and move between recent commits directly within the Diff view without returning to the Graph view, with uncommitted changes prioritized, commit truncation indicators, and zero IPC overhead.

- Control plane: GitPulse now records what agents do to a repository and judges it.
  A durable WAL SQLite ledger at the Rust guard seam records every mutation with the
  verdict it ran under, redacted before insert. Worktrees bind to DevCouncil tasks so
  a write outside a task's plan is refused and recorded. Agent transcripts and the
  reflog are replayed idempotently on open, and by `gitpulsed` on an interval, so the
  history is attributed even for sessions run with the app closed.
- Work view (`F10`): tasks, worktrees, pull requests, workflow runs, policy verdicts
  and grants joined into one row per task. Each of its five sources reports whether
  it could be read, and a verdict the build cannot parse is counted as unreadable
  rather than allowed.
- Git-native provenance. A completed `CI:local` run against a clean working tree is
  recorded as a verification note under `refs/notes/gitpulse/`, and branches, pull
  requests and commits carry a freshness badge that decays with distance from the
  default branch. A commit whose notes could not be read is never shown as verified,
  and an unverified commit at the tip is never shown as fresh.
- Code intelligence answered in-process from DevCouncil's persisted map — impact,
  symbol search and dead-code detection — with no daemon and no parser. The Health
  view states whether a code graph exists at all, so three features going quiet is
  distinguishable from a graph that looked and found nothing.
- `gitpulse-mcp`, an MCP server exposing the control plane read-only to an agent,
  held in step by a contract deriving both its advertised tools and its dispatch arms
  from its own source.
- A crash now leaves evidence behind. The backend's diagnostics ring was memory-only,
  so the panic hook recorded the one entry explaining a crash into a buffer that died
  with the process producing it. Entries are now also appended to a per-binary log
  under the platform log directory (`GITPULSE_LOG_DIR` overrides it), rotated at 1 MB
  across two generations, and read back through `cmd_diagnostic_persisted_log` — so
  after a relaunch the previous session's last words are still there. The panic hook
  also records a bounded backtrace, and the release profile now strips debuginfo only,
  keeping the symbols that make those frames name anything. Nothing leaves the machine.
- `gitpulsed` and `gitpulse-mcp` install the logger and the panic hook the GUI installs.
  Both ran with neither: a panic in either left a closed pipe or a stalled ingest loop
  and no record anywhere of why. `scripts/diagnostics-contract.test.ts` derives the
  binary list from `Cargo.toml`, so a fourth binary cannot join them silently.
- Failed clones and rebases reach the diagnostics report. Both modals caught their
  errors, showed a banner and recorded nothing, leaving `clone` and `rebase` declared
  in `PanelSource` and used by no one; the contract test now fails on any panel source
  that is declared and silent.
- IDE-style file viewer, promoted to the primary work tab.

### Changed

- Pulse export card rewritten so it can be read away from the app: each tile
  states what its number means instead of carrying a bare label, tiles are
  grouped by where the number comes from (commit log vs. blame and working
  tree), and each caveat sits on the tile it applies to — `CAPPED` commit scan,
  `PARTIAL` language or blame scan. The card also carries an accessible
  `<title>`/`<desc>`, emits pure ASCII, namespaces its stylesheet so inlining it
  cannot restyle the host page, and no longer depends on CSS features
  (`text-transform`, geometry `rx`) that standalone SVG renderers ignore.

- Commit graph: the default branch is one straight rail. The lane solver now
  reserves the default branch's first-parent chain (`main`, or the repository's
  own default; `origin/main` when it is ahead of the local branch; HEAD when
  none of those is loaded) before walking any row and pins it to the leftmost
  column in one colour for the whole loaded window. Previously whichever chain
  reached a shared ancestor first in `--topo-order` owned it, and because git
  lists a merged feature's commits above the main commits they forked from,
  `main` jogged into the feature's column at every such merge. Feature chains
  now always close into the mainline column; at a window cut the rail ends with
  a stub instead of continuing into a merged-in branch, so rows keep their
  columns when older history is loaded. Rows carry `is_mainline`, the payload
  carries `mainline_id` and `mainline_name`, and the graph tooltip and the
  keyboard-focus announcement name the rail.
- Commit filters run in the backend and keep the graph connected. Every
  filter term (`author:`, `sha:`, `type:` and `fix:`-style prefixes, free
  text, and `path:`) is now applied by `cmd_get_commit_graph`. Previously only
  `path:` reached git; the other terms removed rows in the client after lanes
  were solved, so a filtered graph was a field of fading stubs. A dropped
  commit now hands its lineage to its children — the parent rewriting git does
  for `--parents` with a pathspec — so survivors connect to their nearest kept
  ancestors, a survivor whose ancestors were all dropped becomes a root of the
  filtered view, and the straight mainline re-anchors on the first survivor of
  the default branch's chain and keeps its name. A filter or branch change
  over cached rows shows the progress bar while the new view loads, and a
  query that differs only in whitespace never re-walks history.

- Work view keys on worktrees when there is no DevCouncil task store, so a repository driven by Claude Code, Cursor, or by hand is one row per checkout instead of a single "Not bound to a task" bucket. Remotes, stash and submodules fold into a collapsed section on that screen; the separate Repo view is gone.
- Agent worktrees are recognised by the `/.<agent>/worktrees/` layout, not only Claude Code's `.claude/` directory. Git's own `.git/worktrees/` metadata is never labelled an agent session.
- `gitpulse_status` reports worktrees, matching the description it already advertised.
- GitPulse builds from a checkout of GitPulse. The eight Rust crates it links from
  Manvi and DevCouncil are vendored under `src-tauri/vendored/` instead of reached by
  relative path, so a lone clone no longer needs two sibling repositories present.
  `npm run vendor:check` reports edits made here and drift from upstream, and says
  "not compared" rather than "matches" when a sibling is absent.
- Coverage floors are enforced rather than merely reported. `npm run check:coverage`
  validates both LCOV reports structurally before trusting any number and applies
  explicit floors (frontend 90% lines / 85% branches, Rust 80% lines). An unparseable
  report exits `2`, distinct from `1` for a missed floor, so a check that could not
  run never reports the same result as one that ran and passed.
- Workflow linting via `npm run check:workflows`. `release.yml` runs only on a `v*`
  tag, so nothing else in CI ever read it; actionlint now covers all workflows in
  both `ci.yml` and `ci:local`.
- The IPC type contract checker compares wire types, not just field names. A shared
  field whose normalized Rust type or backend-required presence disagrees with its
  TypeScript declaration is now a failure.
- Opt-in release checks: GitPulse can check for a newer tag when asked. It does not
  auto-update and does not phone home on its own.
- Coverage tooling: missing toolchains are installed on request, completeness
  reporting is hardened, and reports can be copied out persistently.
- Repository recovery: GitPulse now identifies parked merge, rebase, cherry-pick,
  revert, `am`, and bisect operations and offers the appropriate continue, abort,
  or skip path instead of treating a conflicted repository as idle.
- Repository surfaces: inspect and manage remotes, browse and safely act on stashes,
  inspect and initialize submodules, and coordinate workspace-wide fetch/pull
  actions with a work-in-progress summary.
- Branch health verdicts in the sidebar. Each branch is classified from data already
  fetched — upstream gone, merged, diverged, stale, behind, unpublished — and only
  branches worth acting on draw an indicator, so the exceptions stay visible. The
  staleness threshold is a parameter with a documented default rather than a fixed
  number.
- Pull-request review velocity in the GitHub panel: how long each pull request has
  been open, how long it waited for its first review, and a median across the queue.
  Drafts are excluded and the median is used, so one pull request left open for a year
  does not become the headline figure.
- A commit cadence sparkline in the status bar, bucketed by local calendar days so a
  daylight-saving transition does not shift the boundaries. It reads the commits the
  graph already loaded and costs no extra fetch.
- Developer tooling: every script entry point answers `--help` with usage and exits 0,
  the contract checkers and the coverage floor checker emit `--json` for machines, and
  report columns align from their labels instead of hand-counted padding.
- A dev container (`.devcontainer/`) that installs the same Linux dependencies CI uses
  plus actionlint and cargo-llvm-cov, so `npm run ci:local` is runnable in it.
- Native Git mutations (`stage`, `unstage`, `fetch`, `stash save`, `stash pop`) route
  through the harness write gate and return the policy verdict alongside their output.
- Stash actions are reverified against both the stash index and object ID under the
  repository lock, so concurrent worktrees cannot target the wrong entry.
- Repository refreshes surface watcher failures and perform a compensating full poll,
  so stale state is not mistaken for a healthy watch. Git operations also use a
  non-interactive editor to prevent repository configuration from causing hangs.
- Dependency health parsing preserves the dependency type across the different audit
  shapes emitted by supported npm versions.
- The release workflow verifies draft assets against an exact per-platform manifest
  instead of matching filename patterns, and preflight runs every contract gate.

### Fixed

- Python coverage could not run on Windows: GitPulse refused every real
  project virtualenv there. Two causes. `resolve_on_path` joined a bare
  program name, so it never matched `python3.exe` and the PATH-identity check
  could not succeed on Windows at all; it now also tries the `.exe` spelling
  (only `.exe`, so it cannot resolve a `.bat`/`.cmd` shim). And the trust rule
  refused any interpreter resolving inside the repository — which on Windows is
  every virtualenv, because `venv` does not symlink the interpreter out as it
  does on Unix. Measured on CPython 3.12.10: it installs a 274,424-byte
  launcher where the base interpreter is 104,952, byte-identical to
  `<install>\Lib\venv\scripts\nt\python.exe`. A repository-resident
  interpreter is now admitted, but only when its bytes equal the host
  interpreter or a launcher that host installation ships, found by scanning
  that directory rather than assuming a file name. `pyvenv.cfg` must exist as
  the virtualenv marker but is never read: it is repository content, and
  nothing a repository writes should nominate the bytes GitPulse executes.
- Submodule pathspec validation was fail-open on Windows. The rooted-path
  refusal was built on `Path::is_absolute`, which is false for
  `/absolute/path` there (no drive), so a pathspec refused on Unix reached
  argv on Windows; the traversal check split on `/` only, so
  `vendor\..\..\etc` passed it on both. Rooting is now tested directly
  (leading separator, drive prefix) and both separators are split.
- Watcher: an event naming the git directory itself now classifies as
  noise. It says only that something under it moved, which the recursive
  watch on that directory already reports in detail. Windows delivers that
  event for every git-internal write via the non-recursive worktree-root
  watch, so lockfile churn alone was reading as repository change there.
- Eight Windows-only test failures that the newly-running Rust job exposed:
  a Windows path embedded unescaped in a JSON fixture, `/`-pinned path
  assertions, POSIX-only filename bytes (`*`, `"`, `?`) that the Win32
  filename parser rejects outright, and `core.autocrlf` rewriting a fixture
  on checkout.
- Release asset manifest updated for `tauri-action@v1`, which versions the
  macOS updater archive (`GitPulse_0.0.3_universal.app.tar.gz`) where v0
  emitted it bare. All three build jobs were green and had uploaded a
  complete set, so the manifest check was the only thing that noticed.
- The Windows Rust jobs had never compiled. `Rust Cargo Clippy` and
  `Rust Unit & Integration Tests` sat behind the Vitest step that failed
  first, so a step that never ran had been reading as a step that passed.
  Three tests called `std::os::unix::fs::symlink` outside any `cfg(unix)`,
  and `sandbox_security` imported `git_text` for a Unix-only caller. The
  two symlink-only coverage tests are now Unix-gated; the pytest `--ignore`
  confinement test keeps its absolute and `..` cases on Windows and gates
  only the symlinked one, so the contract is still checked there.
- The export card no longer renders an unmeasured metric as `0`. A failed
  language scan, and a blame scan that has not completed, now reach the card as
  null and render as an em dash with the reason, matching what the Pulse view
  already said on screen.
- The card's commit count and its active-day count now come from one
  population. With an author filter applied it previously paired the whole
  scan's commit total with that one author's active days.
- Windows CI: three `scripts/*.test.ts` suites failed there only. Two used a
  `file:` URL's `pathname` as a filesystem path, which is "/D:/a/repo/..." on
  Windows — one threw ENOENT on a doubled drive letter, the other silently
  scanned nothing and asserted against an empty list. The third compared a
  `path.relative` result against a slash-separated expectation. Repo-relative
  paths in the IPC contract report are now slash-form on every platform, and
  `portable-paths.contract` fails the build if the `pathname` shape returns.
- macOS CI: the grandchild-holding-pipes regression test budgeted 8s for a
  span that is two `DRAIN_JOIN_GRACE` windows plus `spawn_gate()` queueing,
  which parks with no timeout and is unbounded under the parallel harness. It
  took 8.9s on the runner. The budget is now expressed in terms of the grace
  constant plus a scheduling allowance, still far below the 30s that would
  mean the hang it guards against had returned.

- Resource exhaustion under multi-repository fan-out. Nothing bounded how many
  child processes the git engine kept alive at once, and a GUI launch inherits a
  soft `RLIMIT_NOFILE` of 256 from launchd. A workspace-wide fetch refreshed up
  to 64 repositories with a plain `Promise.all`, each refresh issuing five
  git-spawning commands, so hundreds of `git` processes and their pipe
  descriptors, drain threads and output buffers existed simultaneously. The
  process ran out of descriptors and every later spawn failed with
  `Too many open files (os error 24)` — a state it never recovered from, because
  the UI retried into the same wall. Three changes close it: `engine::git_cli`
  now admits at most `2 x cores` (4-16) concurrent children through a spawn gate;
  startup raises the soft descriptor limit toward 16384 and says plainly in the
  log when it could not; and every IPC fan-out goes through one bounded pool
  (`lib/async/pool.ts`) instead of `Promise.all`.
- `ci_local`'s working-tree and HEAD probes spawned `git` directly, bypassing the
  engine's timeout, output cap, environment hardening, and the new spawn gate.
- Unbudgeted IPC payloads. `MAX_OUTPUT_BYTES` is a 64 MiB backstop against a
  runaway process, and the diff, blame and file-content readers were treating it
  as a payload size. Measured on one real commit that rewrote a 400k-line file:
  a 43.7 MB diff cost 144 MB of RSS in the backend (bytes, lossy `String` copy,
  then JSON) and 346 MB in the webview (string plus 533k parsed row objects) —
  ~490 MB for one click, on a viewer that renders at most 300k rows of it. The
  new `engine::budget` module gives every content-driven payload a budget taken
  from what its surface can render (diffs 8 MiB, blame 16 MiB, file content
  8 MiB), cut on a line boundary so no half-row parses as a whole one. The same
  commit now costs 37 MB and 136 MB. Diffs carry a `truncated` flag end to end:
  the viewer says which cut happened and disables hunk staging, because staging
  from a prefix stages less than the rows on screen imply.
- `stash show -p` was the one diff read still crossing IPC unbudgeted.
- Startup bundle. The plugin/MCP, insights and Work-view pass pushed the entry
  chunk to 853 KB, past the 780 KB ceiling the `gitpulse-bundle-budget` plugin
  enforces. The comparison that ceiling's own comment prescribes — vendor chunks
  unchanged means app code, changed means a leaked dependency — said app code,
  so the fix was to stop shipping views nobody has opened rather than to raise
  the number. Eleven tab views (Coverage, Health, Storage, Terminal, Code stack,
  GitHub, Manvi ops, Reflog, Blame, Conflict editor, Pulse) now load as their own
  chunks through a new `LazyView`, which caches each resolved view so only the
  first visit shows a pending state, and names the view if its chunk fails
  instead of leaving a blank pane. Work stays eager: it is the default tab, so
  deferring it would only add a round trip to launch. Entry chunk 853 → 543 KB,
  and because `TerminalPanel` went with them the 334 KB xterm runtime left
  startup entirely — 204 KB transferred on launch, down from ~590 KB. The split
  is pinned by `src/App.test.ts` so a plain import cannot quietly undo it.
- A latent race in the test suite. The harness sidecar is one process-global
  slot, so a test that installs a recording or refusing fake installs it for
  every thread — and only one of the six tests that reach it serialized. The
  observed failure was a scope assertion reading another test's request frame,
  but the same race passes just as easily: an "allow everything" fake makes a
  gating assertion succeed while proving nothing. Serialization now happens at
  the consumer funnel (`call_policy`) rather than being each test's to remember,
  through a reentrant guard that `set_test_binary` takes by reference, so
  installing a fake without holding it does not compile.

- Diff viewer word wrap: word wrap now opts out of fixed-height row windowing (`virtualize={false}` up to `WRAP_MAX_LINES`) so wrapped lines render in natural flow without clipping, line overlap, or pushing split-view columns off-screen.
- Diff sidebar commit picker component test suite (`DiffFileRail.test.ts`).
- A parked merge/rebase on a task-keyed Work row is shown and sorts first. Task mode previously left `operation` null, so a DevCouncil repository mid-rebase rendered as idle.
- An operation probe that throws degrades the Work screen rather than looking like an idle worktree. Bare worktrees no longer steal probe slots from later checkouts.
- A persisted `repo` view tab opens Work (its successor), not Graph.
- Work view refreshes when the repository's status generation changes, so a parked rebase or dirty count cannot sit stale next to a sidebar that already updated.
- Removing a worktree never passes `--force` for an unscanned tree (`dirty_files === null` is not zero). A scanned dirty tree is force-removed only after the armed confirm names the discard cost.
- Menu and palette "Pop stash" pop the listed top entry by object id through `cmd_stash_action`. The unaddressed `git stash pop` of `stash@{0}` is no longer on that path.
- A newly opened repository, and a restored tab with no saved view, lands on Work. The commit-search bar is shown only on Graph, Diff, Blame, Stack, and Reflog. ⌘F and native Search Commits switch to Graph from Work (and other non-filter views) instead of no-opping; Files still uses ⌘F for in-file search.
- `cmd_list_tags`, `cmd_list_remotes`, and `cmd_list_submodules` return a truncated flag. A listing cut by the cap is no longer indistinguishable from a complete one.
- The shortcuts cheat sheet lists Open (`⌘O` / `⌘T`), Clone (`⌘⇧O`), and Work (`F10`) to match the native menu.
- MCP `gitpulse_task_view` requires only `repo_path`, matching the handler.
- A failed clone no longer claims a cleanup it did not perform. git materializes
  `<dest>/.git` before transferring objects, so a failed clone leaves a skeleton that
  blocks every retry; the error said it had removed that skeleton whether or not the
  removal succeeded, sending the user into a retry that dies at the existence check
  with "Already cloned at ..." having just been told the path was clear. The message
  now reports the removal that happened, and names the leftover path when it could not.
- Accessibility: the commit context menu is reachable by keyboard (ContextMenu key
  and Shift+F10), and seven modal dialogs no longer suppress a11y rules to keep an
  event-plumbing click handler. Remaining suppressions state why they are correct.
- `SettingsModal` and `DiagnosticsModal` called an optional `onClose` without a guard.
- macOS: the application exits when the main window is closed.
- Terminal and diagnostics failures preserve their full context instead of truncating
  it across builds.
- Dependency coverage is reported accurately in the health panel.
- File-status churn warnings now remain visible in the UI with an uncertainty marker
  and explanation instead of looking like verified counts.
- GitHub remote credentials are stripped before URLs or CLI arguments are displayed
  or used, while remotes containing userinfo remain discoverable without exposing it.
- Syntax highlighting and tokenization are bounded so pathological files terminate
  without freezing or exhausting the process.
- The architecture diagrams no longer imply a direct Tokio dependency. Tokio reaches
  the build transitively through Tauri; `rayon` is the only direct concurrency
  dependency, and blocking work leaves the IPC thread via
  `tauri::async_runtime::spawn_blocking`.
- Windows clippy warnings from dead code and unused imports in the test harness.

### Removed

- The unused branch-folding engine and topology index, and the client-side
  copy of the filter language. The graph payload no longer carries `folds`
  (nothing ever read it); older payloads that still carry the field
  deserialize as before.

### Internal

- Dependabot groups merged: GitHub Actions (`actions/checkout` v4 → v7,
  `actions/setup-node` v4 → v7, `actions/upload-artifact` v4 → v7,
  `tauri-apps/tauri-action` v0 → v1) and Cargo (`rfd` 0.15 → 0.17, `base64`
  0.22 → 0.23). The npm group is held: it raises `typescript` to 7, which no
  released `svelte-check` accepts, and `tailwindcss` to 4, whose PostCSS
  plugin moved to a separate package and whose theme model the 65 components
  using `surface`/`textPrimary`/`accent` would have to migrate to.

- Integration coverage for the `terminal`, `github`, `updates`, and `desktop` modules,
  which had inline tests but nothing exercising them through their public surface
  against real repositories and real child processes.
- The Vite build-caching question (sharing `dist/` across CI legs) was investigated and
  declined; the measurements and the reasoning are recorded above the build step in
  `ci.yml`.
- Cross-language contract coverage now includes command registration and arguments,
  serde variants, events, GitHub CLI fields, and repository-surface payloads, with
  integration and stress suites exercising real repositories and child processes.

## [0.0.2] - 2026-08-26

Initial tagged release: the Rust/Tauri 2 backend, the Svelte 5 frontend, the commit
graph renderer, and the cross-language contract checks that guard the IPC boundary.

[Unreleased]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.2...HEAD
[0.2.0-beta.2]: https://github.com/bharathvbcr/GitPulse/compare/v0.2.0-beta.1...v0.2.0-beta.2
[0.2.0-beta.1]: https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1
