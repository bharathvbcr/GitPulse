# Install and update Waylode

[Documentation index](README.md) · [Getting started](GETTING_STARTED.md) · [Onboarding & permissions](ONBOARDING.md)

<!-- BEGIN GENERATED: gitpulse-install-release-status -->
The latest published GitHub pre-release is [`v0.2.0-beta.1`](https://github.com/bharathvbcr/GitPulse/releases/tag/v0.2.0-beta.1) (macos only). `v0.2.0-beta.2` (adding macos, windows, linux installers) is not yet published on GitHub Releases; see [Releases](https://github.com/bharathvbcr/GitPulse/releases) for current downloads.
<!-- END GENERATED: gitpulse-install-release-status -->

`v0.2.0-beta.2` is the first beta with Windows and Linux installers; `v0.2.0-beta.1` has macOS files only, named `GitPulse_0.2.0-beta.1_universal`.
From beta.2, a beta has these installers, named `Waylode_0.2.0-beta.2_<platform>.<ext>`:

| Machine | Download |
| --- | --- |
| Mac with Apple silicon (M1 or later) | `Waylode_0.2.0-beta.2_aarch64.dmg` |
| Windows, x64 (Intel or AMD) | `Waylode_0.2.0-beta.2_x64-setup.exe`, or `Waylode_0.2.0-beta.2_x64_en-US.msi` |
| Windows, arm64 | `Waylode_0.2.0-beta.2_arm64-setup.exe`, or `Waylode_0.2.0-beta.2_arm64_en-US.msi` |
| Linux | `Waylode_0.2.0-beta.2_amd64.deb`, `_arm64.deb`, `_amd64.AppImage` or `_aarch64.AppImage` |

On Windows, either installer works; the `-setup.exe` is the usual choice. To
see which Windows you have, open Settings, System, About, and read "System type".
Choose an asset from the selected release; repository manifests describe the
checkout and do not establish which release is publicly available.

## Platform packages

| Platform | Release target | Package |
| --- | --- | --- |
| macOS | Apple silicon (`arm64`); there is no version for Intel Macs | `.dmg` |
| Linux | `x86_64` and `aarch64`; Ubuntu 22.04 build baseline, glibc 2.35+ | `.AppImage`, `.deb` (`.rpm` on stable releases) |
| Windows | `x64` and `arm64`; Windows 10/11 | `.msi`, `.exe` |

These are the release workflow's targets. Check that the chosen release includes
the asset for your machine. Building an installer does not establish that every
workflow has been tested on that platform.

> [!NOTE]
> Waylode is developed and hand-tested on macOS. Windows and Linux builds are
> produced and covered by the automated suites. Windows has also had one
> scripted run on Windows 11 x64 and Linux has had none by hand; see
> [Windows](#windows) for exactly what was and was not exercised. Some features are deliberately macOS-only — desktop
> notifications among them — and others are simply untried elsewhere.
> [Platform coverage](https://github.com/bharathvbcr/GitPulse/blob/90362c2eaee356294574da6427a637c048fbcf18/docs/QUALIFICATION.md#platform-coverage) lists which is which.

Git must be installed and available to the app. For native build dependencies,
see [Contributing](../CONTRIBUTING.md).

### macOS

With [Homebrew](https://brew.sh), from the first notarized release on:

```sh
brew tap bharathvbcr/waylode https://github.com/bharathvbcr/GitPulse
brew trust --cask bharathvbcr/waylode/waylode
brew install --cask waylode
```

Homebrew asks you to trust any cask outside its own repositories once, which is the second line.
The cask installs `Waylode.app` and links `waylode-mcp`, `waylode-hook` and
`waylode-ptyd` onto your `PATH`. Only a release that Apple has notarized gets a
cask, so 0.2.0-beta.1 is not available this way. While Waylode has no stable release the
cask follows the newest beta; after that it follows stable releases only. To update through Homebrew, run `brew upgrade --cask waylode`.

To install by hand, open the DMG and drag Waylode into Applications, then open it from Applications,
Finder, or Spotlight. From 0.2.0-beta.2, the release workflow signs the app and the
DMG with a Developer ID, has Apple notarize both, and staples the tickets
(`.github/workflows/sign-installers.yml`). macOS asks once whether to open an app
downloaded from the internet; no other step is needed.

To check a copy yourself:

```sh
spctl -a -vv /Applications/Waylode.app
xcrun stapler validate /Applications/Waylode.app
```

The first should report `accepted` and `source=Notarized Developer ID`. If it does not,
download the DMG again from the release page instead of overriding the warning. An app
you built yourself is not notarized, so it will not pass.

**Installing 0.2.0-beta.1.** That release is ad-hoc signed, not notarized, and installs
under the old name, `GitPulse.app`. Gatekeeper warns on first launch that it cannot check
the app for malware. If you choose to trust it, try to open it once, then go to System
Settings, Privacy & Security, scroll to the Security section, and choose **Open Anyway**.
(On macOS versions before Sequoia, Control-click the app and choose Open instead.) Or
remove its quarantine attribute, which does not verify or notarize the app:

```sh
xattr -dr com.apple.quarantine /Applications/GitPulse.app
```

To let Claude Code or Codex use Waylode's MCP tools, open
**Settings → Agents → Connect your agent** once Waylode runs from
Applications. The `waylode-mcp` and `waylode-hook` binaries ship inside
`Waylode.app/Contents/MacOS/`; connecting links them into `~/.local/bin` and
registers the MCP server through each agent's own CLI, after showing you the
plan. On macOS the links are symbolic links into the app, so they follow the app
when you update it. The command line, `wl`, is in the same folder and is not linked: run it as
`/Applications/Waylode.app/Contents/MacOS/wl`. Connecting does not install Waylode's Claude Code plugin, which is what
wires its hooks; **Copy setup prompt** includes the plugin's install commands,
and its hooks find `waylode-hook` only when `~/.local/bin` is on your shell's
`PATH`. The plugin also provides the `waylode` server, so use the plugin or
the direct registration, not both: when the plugin is enabled, Connect marks
the Claude Code registration done instead of adding a second server. A
registration or link from an older setup (for example a `cargo install` copy
in `~/.cargo/bin`) is left alone, and the plan shows the commands to switch it.
Connecting is refused while macOS runs the app from a temporary App
Translocation location (opened straight from the DMG or Downloads); move it to
Applications first. `bun run mcp:install` is only for building these binaries
from a source checkout.

#### First launch, App Translocation & macOS permissions

- **Move `Waylode.app` to `/Applications` before launching.** When an app downloaded
  from the internet is opened straight from a mounted `.dmg` or `~/Downloads`, macOS
  Gatekeeper mounts it under a randomized read-only `/private/var/folders/.../AppTranslocation/...`
  path. Running translocated breaks macOS TCC permission persistence across launches
  and prevents **Settings → Agents → Connect your agent** from writing durable
  `~/.local/bin` CLI symlinks.
- **Asks for no macOS permissions at launch.** Waylode never triggers macOS TCC dialogs on
  startup. Folder access (Desktop, Documents, Downloads) is requested by macOS only
  when you pick a repository inside one of those directories; Notifications, Full Disk
  Access (optional), Automation, and Login Items remain opt-in or on-demand.
- **Inspect and fix grants in one panel.** Open **Settings → Privacy & Permissions**
  (or **Help → Privacy & Permissions…**) to check live bundle location/App Translocation
  status, see your signing identity, inspect live macOS permission states with System
  Settings deep-link actions, manage/revoke Trusted Repositories, and review the
  capabilities Waylode does not request (never requests Camera, Microphone, Screen Recording,
  Accessibility/keylogging, or Contacts/Calendar/Photos; local-first with no analytics
  dependency added — full network audit pending).
- **Signing identity behavior:** Developer ID / Apple Development signed builds keep a
  stable team + bundle identity so macOS TCC permissions and LaunchAgent pins persist
  across upgrades. Ad-hoc signed builds (0.2.0-beta.1, and local builds without a certificate) bind TCC and
  LaunchAgent pins to each build's code hash, so macOS treats a replaced ad-hoc build
  as a new identity and may prompt again for protected folders or Automation. See
  [Onboarding and permissions](ONBOARDING.md) for the full matrix.

#### Signing local builds

On macOS, `bun run tauri build` signs with a team identity when your login
keychain has one: a **Developer ID Application** certificate first, otherwise
an **Apple Development** certificate. It prints the identity it chose. With
neither it signs ad-hoc. It never notarizes. To choose for yourself,
set Tauri's own variable, which always wins: `APPLE_SIGNING_IDENTITY=-` for an
ad-hoc build, or a certificate's name or SHA-1 hash from
`security find-identity -v -p codesigning`. The lookup is skipped when `CI` is
set.

A team signature keeps the same identity across rebuilds, so the cleaner agent
and macOS privacy permissions keep recognising each new build. The first build
signed this way is a new identity to macOS, so it may ask for permissions such
as Automation again, once. Local builds use the hardened runtime that Tauri
enables for every non-ad-hoc signature. An Apple Development signature is for
your own Mac: Gatekeeper refuses it on others, so share Developer ID builds
only.

#### Replacing an installed build

macOS pins each LaunchAgent it loads at login to the signature of the program
the agent starts. For a team-signed build that pin is the team and signing
identifier, which a rebuild keeps. An ad-hoc signature has no team identity, so
the pin is that build's code hash, and every new build has a different one. If
you replaced an ad-hoc Waylode, or replaced one build with another signed by a
different identity, while **Also run when Waylode is closed** was on, the cleaner
agent's next run (within 60 seconds) is killed before any Waylode code runs.
macOS saves a `waylode-*.ips` report with "Launch Constraint Violation" and may
show "waylode quit unexpectedly". The Waylode window is not affected. launchd
then re-pins the agent to the new build, and the run after that succeeds. The
launch-at-login agent starts only at login, so it does not hit this within a
session.

To avoid the refused run when installing such a build, unload the cleaner agent
before you replace the app and load it again afterwards:

```sh
launchctl bootout "gui/$(id -u)/dev.vbcr.waylode.hygiene"
# replace /Applications/Waylode.app here
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/dev.vbcr.waylode.hygiene.plist
```

`bootout` stops a cleaner run that is in progress at that moment. An agent
loaded with `bootstrap` is not pinned for the rest of that login session; macOS
pins it again when it loads the agent at the next login. Skip both commands if
the agent is not installed.

#### Upgrading from pre-rename bundle identifiers (`dev.vbcr.gitpulse`, `com.gitpulse.desktop`)

Waylode's bundle identifier is now `dev.vbcr.waylode`. The first launch
copies the page's website data (`~/Library/WebKit/dev.vbcr.gitpulse/WebsiteData`
or `~/Library/WebKit/com.gitpulse.desktop/WebsiteData`)
to the new identifier, moves a saved Claude API key to its new Keychain item,
migrates the profile directory (`~/Library/Application Support/Waylode` from
`~/Library/Application Support/GitPulse` if present), and replaces the cleaner
agents `dev.vbcr.gitpulse.hygiene` and `com.gitpulse.hygiene` with
`dev.vbcr.waylode.hygiene`. The old website data is left in place, so a
downgrade still finds it; delete it when you no longer need it. Your repositories
and launch-at-login entry do not depend on the identifier. macOS treats the
renamed app as a new app, so it asks again for notifications and for access to
Desktop, Documents and Downloads, and a Full Disk Access grant has to be given
again.

The profile comes over once, by copying; the `GitPulse` folder is never changed.
Where that folder holds links, for example to your dotfiles, Waylode gets copies of
the content and tells you which, so link them again if you want to keep them there.
Approvals of repositories and hooks come only on that first run, into a profile
Waylode has not used. When the profile was not brought over, or Waylode's own
was already in use, Waylode asks for them again. The build cleaner's settings are
the exception: whenever Waylode has none, it takes those in `GitPulse/hygiene`.
Where nobody can be asked, `WAYLODE_GITPULSE_PROFILE=bring` or `keep` answers.

#### Quitting

Cmd-Q, Dock → Quit, the status menu's Quit item, and a Quit Apple event
(`osascript -e 'quit app id "dev.vbcr.waylode"'`) all go through the same
confirmation. Waylode asks first when Git actions are still running, editor saves
are in flight, or editor drafts are unsaved, and quits immediately otherwise.
A logout or restart waits while Waylode asks, then continues if you quit, or
stops if you choose to keep working.

- **Quit again to force it.** A second Quit while the confirmation is open
  quits at once without asking.
- **A window that cannot answer does not block quitting.** If the window does
  not respond to a quit within 3 seconds, for example because its page crashed,
  is reloading, or has hung, Waylode quits.
- **A crashed window reloads itself.** If the window's web content crashes,
  Waylode reloads it and records the crash in the log. When crashes repeat,
  Waylode waits longer before each reload, up to 30 seconds.

A script or agent that quits Waylode with an Apple event needs macOS Automation
permission for the program that sends it, such as Terminal or an agent's own
binary. The first time, macOS shows a consent dialog. Until someone answers it, the
event never reaches Waylode and `osascript` fails with `AppleEvent timed out
(-1712)`. Waylode cannot see or answer that dialog. Allow or deny it, or change
it later in System Settings → Privacy & Security → Automation.

#### Local builds and duplicate registrations

`bun run tauri build` leaves a complete `Waylode.app` in
`src-tauri/target/release/bundle/macos/`, and Spotlight registers every app bundle
it indexes. That copy then competes with the installed one for "Open with",
`open -a Waylode`, and `.git` file associations. Building the DMG also mounts it
under `/Volumes/dmg.*`, which can leave a registration for each mount that no
longer exists.

After you copy a build into Applications, unregister the build copy and refresh
the installed one:

```sh
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
"$LSREGISTER" -u src-tauri/target/release/bundle/macos/Waylode.app
"$LSREGISTER" -f /Applications/Waylode.app
"$LSREGISTER" -dump | grep -E '^path: .*Waylode\.app'
```

Spotlight re-registers the build copy the next time it indexes `target/`. To stop
that, use one of these:

- Add `src-tauri/target` to System Settings → Spotlight → Search Privacy. This
  also keeps the large build tree out of the index.
- Delete `src-tauri/target/release/bundle/macos/Waylode.app` after installing it.
  The DMG beside it is the artifact to keep.

`lsregister -gc` compacts the database. It is not established here whether it also
drops the stale `/Volumes/dmg.*` records.

### Windows

**Download.** Take the `x64` file on an Intel or AMD PC and the `arm64` file on an
Arm PC such as a Snapdragon laptop or Windows on a Mac VM. Each architecture has an
NSIS `-setup.exe` and a `.msi` (an MSI's version is `0.2.0.2`, see
[Versions and channels](#versions-and-channels)).
Verify the file against `SHA256SUMS.txt` first (see [Verifying downloads](#verifying-downloads)).

**SmartScreen.** The Windows installers are not code-signed yet: the release workflow
has an Authenticode step, but no certificate is set up for it. Windows therefore shows "Windows protected your PC" when you run one. Choose
**More info**, then **Run anyway**. Your browser may also warn when it downloads
the file; keep it. If you downloaded it somewhere that marks it as from the
internet, right-click the file, choose Properties, and tick Unblock to skip the
prompt.

**Install.** Run the installer and follow its prompts. The `-setup.exe` lets you
choose an install for you alone, under `%LOCALAPPDATA%`, or for everyone on the PC,
which needs administrator rights
([Tauri: Windows installer](https://v2.tauri.app/distribute/windows-installer/)).
Whether the MSI installs per user or for the whole machine is not established here.
A scripted run of the NSIS installer put the app under `%LOCALAPPDATA%\Waylode`.
Open Waylode from the Start menu, then choose a repository. Git must be installed.

**WebView2.** Waylode draws its window with the Microsoft Edge WebView2 runtime.
The repository sets no `webviewInstallMode`, so the installers use Tauri's
default, `downloadBootstrapper`: the installer downloads the WebView2 runtime
when it is missing, which needs an internet connection during install. Windows 11
and up-to-date Windows 10 normally have the runtime already. If you install on a
machine with no internet and no runtime, Waylode will not start; install the
Evergreen runtime from Microsoft first.

**Connecting agents.** On Windows, open **Settings → Agents → Connect your agent**. It
links or copies `waylode-mcp` and `waylode-hook` into `%USERPROFILE%\.local\bin` and
registers the server. After an update, connect again, because a copy does not follow the
app. Tracked in [issue #97](https://github.com/bharathvbcr/GitPulse/issues/97).

**Upgrading while an agent is connected.** The `-setup.exe` closes no helper program.
One that is running (`waylode-mcp.exe`, `wayloded.exe` and the others) is moved aside
to a file ending `.waylode-old`, and the new one takes its place. An agent that was
already connected keeps running the old one until you restart that agent. The next
install deletes the old file. The `.msi` does none of this. This was written from the
installer's source and has not been run on Windows.

**An older install under the old name (`GitPulse`).** The `-setup.exe` removes one that
was installed by its own `-setup.exe`. When only the old app's uninstall entry is left
to say where it is, the installer asks first. A silent install, or an update started
from the app, leaves the old app alone in that case.

The schema rule under [Updates](#updates) still applies to a `waylode-mcp` you built
or installed yourself: one older than the app cannot read a newer profile.

**Uninstall.** Open Settings, Apps, Installed apps, find Waylode, and choose
Uninstall. A helper program an agent is still running is moved to your temporary
folder rather than closed, and stays there until you delete it. It is not established here whether uninstalling also removes Waylode's
profile folder; delete it yourself if you want your data gone.

**Known limits of this beta.**

- The Windows installers are unsigned, so SmartScreen warns on every new download.
- Neither the `-setup.exe` nor the `.msi` is installed by any CI job: the release
  workflow only opens them with 7-Zip to check their contents (`release.yml`, the
  verify step), and no workflow runs an installer. The MSI is the less
  exercised of the two.
- **What was exercised.** On one Windows 11 x64 machine, scripted over a remote
  shell and not clicked through by a person, a pre-release build of 0.2.0-beta.2
  (not the final tagged tree) was built into the NSIS installer and the MSI. The
  installed app (from the NSIS installer) started twice, once with a repository, stayed
  running for 30 seconds each time, closed cleanly on a close request, and opened no
  console window. A scripted desktop run of a development build of the tree just
  before the version bump covered cold start, a repository watcher diff, a terminal
  round trip, a second launch handing off to the first instance, and clean shutdown.
- **What was not exercised.** The MSI was built and its name and version checked, but
  never installed. Windows on Arm (arm64) was never run. The interface was not walked
  by hand, and the SmartScreen prompt was not seen in that run. Connect and agent hooks
  on Windows were not exercised. Uninstalling is not covered by what this page
  rests on. The automated suites (Windows build and test shards and a desktop job
  that drives the compiled app through WebView2; see
  [Cross-platform testing](CROSS_PLATFORM_TESTING.md)) cover the rest.
- Hooks and setup commands that run through `cmd /C` accept only plain words
  (see the CHANGELOG, 0.2.0-beta.2, Changed).
- Some features are macOS only, desktop notifications among them.

### Linux

Install the `.deb` with your distribution's package tools, or mark the
AppImage executable and run it. Then open Waylode and choose a repository. See
[Troubleshooting](../wiki/Troubleshooting.md) for missing Git or native libraries.

## Git version

Waylode needs Git 2.36 or newer. With Git 2.48 or newer, creating a worktree sets
`extensions.relativeWorktrees` on the repository. That stays after the worktree is
removed, and Git older than 2.48 then refuses to open the repository. If you also
use an older Git on the same repository, read
[Relative worktree links and older Git](ZERO_COPY_AGENTIC_WORKTREES.md#relative-worktree-links-and-older-git),
which has the steps to undo it.

Git 2.49 or newer is faster where many merges are checked at once: landing a queue
of branches, predicting merges, and the pre-push check. With an older Git, Waylode
starts one Git process for each merge.

## Optional tools

| Tool | Adds |
| --- | --- |
| GitHub CLI (`gh`) | GitHub pull requests, issues, Actions, releases, and security alerts; authenticate with your own account |
| DevMap (`devmap`) | Code intelligence and Code → Map |
| DevCouncil analysis suite (`dcstore`, `dcverify`, `dcgrep`, `dcredact`) | Task/lease store, deterministic rigor gates, ignore-aware search, and secret redaction used by Manvi |
| Manvi (`manvi`) | Policy gates for git mutations, profile workbench, and local/cloud agent runs |
| Local model server | Built-in AI assistance through a configured loopback endpoint (`Ollama`, `LM Studio`, `vLLM`, `llama.cpp`, `Jan`) |
| `secret-tool` (Linux; the `libsecret-tools` package on Debian and Ubuntu) | Saving forge and tracker tokens, and Manvi's Claude API key, in the desktop keyring |
| Apple Intelligence | Optional task title/description drafting on supported Mac hardware, OS, settings, and builds |

### Setting up DevCouncil and Manvi

Open **Help → Set Up Optional Tools** (or **Settings → Agents → DevMap and Manvi**) to run the guided setup wizard, or install from a terminal:

- **DevMap only (Cargo, no local clone required):**
  ```sh
  cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force devmap-cli
  ```
- **DevCouncil analysis suite (`devmap`, `dcstore`, `dcverify`, `dcgrep`, `dcredact` — recommended with Manvi):**
  ```sh
  git clone https://github.com/bharathvbcr/DevCouncil.git
  bash DevCouncil/scripts/install.sh analysis
  ```
- **Manvi (requires Go matching `Manvi/manvi/go.mod`):**
  ```sh
  go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@latest
  manvi use local   # or: manvi use cloud
  manvi doctor
  ```

Waylode resolves `devmap` and `manvi` from `WAYLODE_DEVMAP_BIN` / `WAYLODE_MANVI_BIN` (and legacy `GITPULSE_*_BIN`), saved tool configuration, `~/.local/bin`, `~/.cargo/bin`, `~/go/bin`, and `PATH`. Tool installation is separate from GitHub authentication and provider setup.

The wizard's **Check** step also has a closed list, **Other tools Waylode can use**: Git, the GitHub CLI,
Rust, a C compiler, Go, Bubblewrap (Linux), Claude Code and Codex. Opening it looks for each one and shows
the command that installs it. **Install** is offered only for `brew install`, `npm install -g` and Apple's
`xcode-select --install`, and a system dialog shows the exact command first. Commands that need administrator
rights, `winget`, or a script piped into a shell are there to copy, and Waylode never runs them.

Setup can also install a ready-made `devmap` or `manvi`, if this version pins one or
could check its signature. When it has no key for that, Setup, Settings and
`waylode doctor` say that it cannot check signed downloads, and it does not offer them.
Waylode checks whether a helper you installed another way runs and fits this version,
not who made it.

To build every component from source and wire up the MCP servers, see [Build from source](BUILD_FROM_SOURCE.md).

A missing tool is reported as unavailable. A missing policy check is **unchecked**,
not a successful policy verdict. See [Module integration](MODULE_INTEGRATION.md)
and [Security](SECURITY.md).

## Versions and channels

Waylode releases come on two channels:

- **Stable**, tagged `vX.Y.Z` and published as an ordinary GitHub release.
- **Beta**, tagged `vX.Y.Z-beta.N` and published as a GitHub pre-release. A beta
  comes before the stable release of the same number: `0.2.0-beta.1`, then
  `0.2.0-beta.2`, then `0.2.0`.

Versions are below 1.0 while only macOS is tested. Windows and Linux builds are
produced but not yet tested, and 1.0.0 is kept for the first release tested on
all three. Releases numbered `v0.0.2` to `v1.3.1` under the earlier numbering
have been withdrawn; [CHANGELOG.md](../CHANGELOG.md) keeps their history.

On Windows, a beta's `.msi` carries the version `X.Y.Z.N`, because the MSI
format allows only numbers. On Linux, a beta ships `.deb` and `.AppImage`
installers only, because RPM forbids hyphens in package versions and the
bundler has no separate RPM version override; `.rpm` installers ship on stable
`X.Y.Z` releases.

## Verifying downloads

Every release attaches `Waylode_<version>_SHA256SUMS.txt` listing the SHA-256
digest of every installer and SBOM. Download the checksums file beside your
installer and verify before opening:

- **macOS:**
  ```sh
  shasum -a 256 -c --ignore-missing Waylode_<version>_SHA256SUMS.txt
  ```
- **Linux:**
  ```sh
  sha256sum -c --ignore-missing Waylode_<version>_SHA256SUMS.txt
  ```
- **Windows (PowerShell):**
  ```powershell
  Get-FileHash Waylode_<version>_x64_en-US.msi -Algorithm SHA256
  # Compare the Hash against the matching line in Waylode_<version>_SHA256SUMS.txt
  ```

## Updates

Updates are manual downloads. **Settings → Updates** provides:

- An opt-in periodic release check, off by default.
- **Include beta releases**, off by default: whether a check may also announce
  a beta. A beta build with it off is still told about the stable release that
  follows it.
- **Check now**, which makes one check on demand.
- A link to the release page when an update is found.

The check fetches the signed manifest of the update channel from GitHub over
HTTPS, at most once a day for the periodic path. The address names the channel
(stable or beta); no token is sent. It does not download or install a binary. A failed check reports
that it could not check, rather than claiming the app is up to date.

**Upgrading a profile that has opened a newer task store.** The DevCouncil task
store (dc-store) migrates one way: a profile migrated to a newer schema cannot be
read back by a host built against an older one.
<!-- BEGIN GENERATED: gitpulse-install-schema-compat -->
(The `dc-store` vendored in this tree is store schema 12 with workbench schema 20; DevMap requires `MIN_READER_SCHEMA_VERSION` 48 and host contract 4.)
<!-- END GENERATED: gitpulse-install-schema-compat -->
Waylode, Manvi and DevCouncil
share that profile, so update all three together, built from the same dc-store
schema, before any of them opens it. A connected app install updates the
`waylode-mcp` and `waylode-hook` it links along with the app; a source build
must reinstall them (`bun run mcp:install`). A binary built against an older
schema refuses the migrated profile. The release notes in the CHANGELOG record each schema change.
After updating, `bun run check:schema-parity` asks each installed reader which
schemas it reads, including the app's bundled server, and names any that were
left behind.

## Build from source

Follow [Contributing](../CONTRIBUTING.md) for platform toolchains and verification.
The short path, after installing its prerequisites, is:

```sh
git clone https://github.com/bharathvbcr/GitPulse.git
cd GitPulse
bun install --frozen-lockfile
git config core.hooksPath .githooks
bun run tauri dev
```

Use `bun run tauri build` for host-platform bundles. `bun run build` builds only
the frontend; it is not an installer or a native qualification run.
