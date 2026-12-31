# Organization policy

An administrator can decide some of Waylode's settings on a managed machine with
two local files. Both are part of Waylode Primary: no account, no server, and
nothing is sent anywhere. Install them with whatever already manages your
machines.

| File | Decides |
| --- | --- |
| `policy.json` | Updates, and settings the person may not change |
| `enterprise-isolation-floor.json` (signed) | The weakest isolation a session may run under |

Hosted policy distribution, central audit export, single sign-on and MDM builds
are not in this repository; see [Waylode Labs](LABS.md).

## Where the files go

| Platform | Directory |
| --- | --- |
| macOS | `/Library/Application Support/Waylode/managed/` |
| Linux | `/etc/waylode/` |
| Windows | `Waylode\managed\` in the machine's `ProgramData` folder |

On macOS and Linux the file, its directory and the directory above must belong to
root and not be writable by group or others. On Windows they must belong to an
administrator and be writable by no one else. A new folder in `ProgramData` normally
lets every user add files: turn off inheritance on `Waylode` and give `Users` read
access only. The file must not be a symbolic link. A `policy.json` that fails this,
or is not valid, is **rejected**. One exception: on Windows a file that does not
belong to an administrator is ignored, so a user cannot refuse the policy for everyone.
Waylode lists such a file as not in force.

`wl policy install <file>` puts a policy there with the right permissions. Run it as
an administrator, or with `sudo`. It does not install a policy that would be rejected,
and it does not repair folders: if others can change one that is there already, or
users cannot open it, it stops without changing it.

On Windows, run `wl.exe` by its full path, from a folder that only administrators can
change. A Waylode installed for all users has it in its folder, normally
`C:\Program Files\Waylode`. Without one, take it from the `waylode-cli` archive of a
stable or beta release (nightly releases have none) and unpack it in such a folder. Do
not run as administrator the copy of a Waylode installed for one user, normally in
`%LOCALAPPDATA%\Waylode`: that account can change it without being an administrator.

On Windows, a program that has the installed `policy.json` open, of any user, can
prevent that it is replaced. The command then fails, or waits for that program, and the
file stays as it was: close the program or restart the machine, and run it again.

If `ProgramData` itself is a link, because it was moved to another drive, the command
refuses it, since others may be able to change where the link leads. Waylode does read a
policy there. To put one in place yourself, first make sure that only administrators can
change or rename the link, the folder it leads to and the folder above that. Then give
the folders and the file the permissions above, and look at `wl policy status`.

## `policy.json`

```json
{
  "schema_version": 1,
  "updates_disabled": false,
  "pinned_channel": "oss-stable",
  "custom_update_base_url": "https://updates.example.com/waylode/",
  "locked_tool_config": {
    "mcp": { "terminal": false, "browser": false },
    "browser": { "local_only": true },
    "review_gate": { "default_on": true },
    "shared_checkout_guard": "enforce",
    "features": { "disabled": ["surface:fleet"] }
  }
}
```

| Key | Effect |
| --- | --- |
| `updates_disabled` | `true` blocks update checks and installs |
| `pinned_channel` | Fixes the update channel; the person cannot choose another |
| `custom_update_base_url` | Uses your own HTTPS address for updates |
| `locked_tool_config` | Locks settings, in the shape they have in `tools.json` |

### Settings you can lock

`wl policy --help` prints this list for the version you have.

| Setting | Value |
| --- | --- |
| `mcp.devmap` | `false` only: `WAYLODE_MCP_NO_DEVMAP` can hide these tools even when the setting is on |
| `mcp.tasks`, `mcp.terminal`, `mcp.worktrees`, `mcp.insights`, `mcp.browser`, `mcp.awake` | `true` or `false`: whether agents get that family of MCP tools |
| `mcp.delegation` | `false` only: an administrator may keep agents from starting threads, not turn it on for the person |
| `features.disabled` | Feature ids to turn off. The person can turn off more, not fewer. An id this version does not have is reported |
| `review_gate.default_on` | `true` or `false`. Repository overrides do not apply while it is locked |
| `browser.local_only` | `true` limits Browser sessions to this machine's addresses |
| `shared_checkout_guard`, `cross_worktree_claim_guard` | `"off"`, `"ask"` or `"enforce"` |
| `cursor_command_gate` | `true` or `false`: whether Waylode's Cursor plugin judges shell commands. The plugin has to be updated once from **Connect your agent** after this turns on |
| `launch_guard` | `true` or `false`: whether the agents of races and campaigns, and Codex threads in Manvi chat, are checked against other agents' work |
| `manvi_pr_review` | `false` only: whether pull requests offer a review by Manvi, which sends their changes to a model. An administrator may forbid it, not turn it on for the person |
| `ai_review_ended_runs` | `false` only: keeps finished agent runs from being sent to a model on their own, in every repository. A person can still ask for one review at a time |
| `agent_starts.hold_to_caller` | `true` or `false`: whether an agent is refused when it starts one that may do more than it can |
| `agent_starts.limits` | `true` or `false`: whether the limits on how many agents agents can start are on. The numbers are the person's |
| `commit_trailers.assisted_by` | `true` or `false` |
| `lappi.ask_on_ambiguous_commit_type`, `lappi.ask_on_pr_triage` | `true` or `false` |
| `lappi.record_caller_data` | `false` only: `LAPPI_COLLECT=0` can stop recording even when the setting is on |
| `turn_checkpoints.enabled` | `true` or `false` |
| `land_queue.post_land_restack` | `"off"` or `"suggest"`. A policy cannot turn automatic restacking on, because it rewrites the person's branches |
| `land_queue.auto_resolve_conflicts` | `false`: conflicts in single merges and restacks are not settled by rule, and agents and command lines cannot write what the rules settle in a checkout. A policy cannot turn it on, because it commits text nobody has read. See below for what it does not cover |

Any other setting is **not** locked and is reported as not in force. Its value still
replaces the one in `tools.json`, but something else may override it. The list is
short on purpose: a value that an environment variable or a single launch can
override is not accepted, so that a lock is never claimed where it would not hold.

The lock on `land_queue.auto_resolve_conflicts` covers single merges and restacks, and what
`waylode_resolve_conflicts` and `waylode conflict apply` would write in a checkout; both still
preview. While the policy cannot be applied, they write nothing either. In a repository a person
has approved, the lock does not stop landing a batch or the winner of a race, which settle
conflicts by the same rules and run the repository's checks on the result; `waylode_land_proposals`,
which lands the caller's own text after those checks; or a person settling a file in the app. More in [Security](SECURITY.md#settling-conflicts).

One exception: `auto_verify` and `manvi_steward.claude_allowed` can only be `false`.
A yes to sending something to a model is the person's, and a policy does not give it.

### How a lock behaves

- It applies in the app, in `waylode-mcp`, in the hooks and in `wl`. A changed
  policy is in force within about five seconds. A window that is already open may
  show the old value until it reads its settings again.
- Trying to change a locked setting is refused, and the message names the policy.
- The person's own value stays in their `tools.json` and applies again when the
  lock is removed.
- An unreadable `tools.json` does not lift a lock.

A lock governs Waylode. It does not stop a person from running other programs, or
a build of Waylode they changed themselves. Use operating system controls for that.

### When a policy is rejected

Waylode cannot tell what a rejected policy meant to lock. Until it is fixed:

- updates are blocked;
- agents do not get the MCP tools that a tool family can switch off;
- `tools.json` is not used, and safe defaults apply. The person's own choices still
  count where they are stricter, such as a guard set to `"enforce"`;
- the settings in the table above cannot be changed, and `tools.json` keeps their values.

A bad `schema_version`, `updates_disabled`, `pinned_channel` or
`custom_update_base_url`, or a `locked_tool_config` that is not an object, rejects
the whole file, so none of its locks hold. Run `wl policy check` before a rollout.

An unknown key, or an entry inside `locked_tool_config` that cannot be locked, does
not reject the policy. That entry is not in force, the rest is, and the entry is
listed wherever the policy is shown.

A value that a setting cannot have, such as `"mcp": { "terminal": "no" }`, does not
reject the policy either, so updates still work. But what it meant to lock is not
known: the other locks hold, `tools.json` is not used, and the same MCP tools are
refused until it is fixed.

## See what is in force

- **Settings → Privacy & Permissions → Organization policy** shows the policy file, what is locked, every
  entry that is not in force, and the isolation floor.
- `wl policy status` prints the same; `--json` is for your management tool. It
  exits 0 when there is no policy or all of it is in force, and 1 when the policy
  is rejected, part of it is not in force, or the floor cannot be verified. On
  Windows it also exits 1 when either file is ignored because it does not belong to
  an administrator.
- `wl policy check <file>` validates a file before you roll it out. It does not
  check ownership, because the file is not installed yet.

```bash
wl policy check ./policy.json && wl policy status --json
```

## Write a policy in the browser

**Open more controls in browser**, under **Organization policy** in Settings, opens a
page with more room than Settings has. On a machine without the app,
`wl policy console` serves the same page, without the logs.

- **This machine** shows what is in force, as Settings does.
- **Policy editor** has a control for every key and every setting you can lock. It
  starts from the installed policy, a file you open, or nothing. Waylode checks the
  policy as you edit, with the reader that will load it, and lists what differs from
  the installed one. Keys it has no control for are kept.
- **Activity** searches the egress and signing logs and exports them as CSV or JSON.

The page never changes the machine. A policy has to belong to root, so you download
the file and install it with your management tool, or with the commands shown.

It is served by Waylode on `127.0.0.1` and needs no network. The address works once
and for two minutes, other sites and other names for this machine are refused, and
it stops after 30 minutes without use or when Waylode quits. While you keep the page open, a
program running as you could read what it shows.

## The isolation floor

The floor is a separate file, signed with Ed25519 and verified against
`enterprise-isolation-pubkey.b64` in the same directory. It sets a minimum
isolation level, paths sessions may never read, and the domains an allowlist may
contain. If it is there but cannot be verified, new sessions are refused. The same
holds for a key the file format does not have, and for a read-denied path that is
not absolute (`~/` is allowed) or contains `..`.

What a floor can hold depends on the level a session runs at:

- **Native** has no sandbox, so read denials and the domain list do not apply. Set
  `min_posture` to `contained` or `container` when you use them; Waylode reports a
  floor that does not.
- **Contained**: Codex and Antigravity use their own sandboxes, which do not enforce
  the read denials or the domain list. Waylode says so on those sessions and does
  not refuse them.
- **Container**: on a default bridge network the domain list is advisory, because a
  program can connect without the proxy.

See [Security](SECURITY.md) for what each provider enforces.

**Settings → Agents → Runtime isolation level** has the egress log and the signing
log. Both are kept in memory only: entries are gone when the process that runs the
sessions ends, which on macOS and Linux is the terminal host.
