// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  SETTINGS_SECTIONS,
  type SettingsSectionId,
} from "./settingsSections";
import { DEFAULT_INTERFACE_PREFS, type InterfacePrefs } from "../stores/interfaceStore";

/**
 * A host capability a setting cannot work without.
 *
 * Named rather than boolean so the reason a control is absent is legible at the
 * definition, and so the check is made once here instead of as a platform
 * conditional scattered through the modal's markup.
 */
export type SettingRequirement =
  | "dockHiding"
  | "appleIntelligence"
  | "macos"
  | "nativeMaterial"
  | "liquidGlass"
  | "highRefresh";

export interface SettingEntry {
  readonly id: string;
  readonly section: SettingsSectionId;
  /** The control's own label, as the reader sees it. */
  readonly label: string;
  /**
   * Words a reader might search that the label does not contain — synonyms,
   * the vocabulary of other Git clients, and the thing the setting affects.
   */
  readonly keywords: string;
  /**
   * Host capability this setting needs. Absent means every host has it.
   *
   * A setting whose requirement is unmet is hidden rather than disabled: a
   * greyed switch invites a reader to hunt for what would enable it, and on a
   * platform where the implementing code does not exist, nothing will.
   */
  readonly requires?: SettingRequirement;
}

/**
 * Every individual setting on the page, so the filter box can find one.
 *
 * The rail catalog answers "which categories exist"; this answers "which
 * controls exist", which is the question a reader hunting for one switch is
 * actually asking. Grouping alone stopped being enough at roughly thirty
 * controls: knowing that word wrap lives under "Diff & code" requires already
 * knowing GitPulse's taxonomy.
 *
 * Each `id` is also stamped on the control's row as `data-setting`, and
 * SettingsModal.test.ts compares the two lists in both directions — a control
 * added without an entry is unfindable by search, and an entry with no control
 * is a filter result that hides everything. Neither can ship.
 */
export const SETTINGS_CATALOG: readonly SettingEntry[] = [
  { id: "status-icon", section: "layout", label: "Menu bar status icon",
    keywords: "tray background close hide window repository conflicts menu bar stash pulse fleet terminal dock launch login autostart counts" },
  // macOS-only: the activation-policy path behind it is compiled only there,
  // and Windows and Linux have no Dock to hide.
  { id: "hide-dock", section: "layout", label: "Hide Dock icon while closed",
    keywords: "dock accessory menu bar hide closed window", requires: "dockHiding" },
  {
    id: "keybindings-editor",
    section: "keybindings",
    label: "Keybindings editor & presets",
    keywords: "keybindings shortcuts keymap vim triage leader rebind chord conflict preset",
  },
  {
    id: "config-portability",
    section: "keybindings",
    label: "Export / import Waylode config JSON",
    keywords: "dotfiles export import config json backup keybindings editor notifications recipes",
  },
  { id: "status-icon-counts", section: "layout", label: "Show counts beside the icon",
    keywords: "tray title counts conflicts changed menu bar" },
  { id: "launch-at-login", section: "layout", label: "Open at login",
    keywords: "autostart launch agent login item startup background" },
  {
    id: "session-alerts",
    section: "agents",
    label: "Agent session notifications",
    keywords: "notification notifications banner alert agent session terminal claude codex bell osc permission idle finished quiet hours sound hook socket attention desktop notify",
  },
  { id: "mavi-ci-watch", section: "agents", label: "Tell me when CI finishes on a Manvi thread's branch", keywords: "ci github actions workflow run checks passed failed notification notify mavi thread branch worktree gh poll watch" },
  { id: "bell-asks", section: "agents", label: "Count a terminal bell as waiting for you", keywords: "bell osc notice signalled needs you waiting codex cursor hookless tray board count" },
  {
    id: "agent-defaults",
    section: "agents",
    label: "Agent launch defaults",
    keywords: "agent default permission mode terminal launch claude codex grok antigravity skip permissions bypass sandbox plan ask accept edits preapproved auto review dangerously authority yolo command deny rules block refuse forbid",
  },
  {
    id: "turn-checkpoints",
    section: "agents",
    label: "Capture agent turn checkpoints",
    keywords: "turn checkpoints snapshot snapshots restore rollback undo refs gitpulse turns history agent safety also capture mavi threads",
  },
  {
    id: "claim-guards",
    section: "agents",
    label: "Claim guards (shared & cross-worktree)",
    keywords: "claim guard collision guard shared worktree cross worktree concurrent edits stomp off ask enforce safety",
  },
  { id: "launch-guard", section: "agents", label: "Check races, campaigns and Codex threads against other agents' work", keywords: "race best of n campaign codex mavi thread launch guard preflight collision claim conflict unattended edit push refuse opt in" },
  { id: "agent-live-runs", section: "agents", label: "Agents running at once", keywords: "concurrent parallel simultaneous many multiple agents sessions tasks attempts at once limit capacity managed manvi worktree" },
  { id: "terminal-sessions", section: "agents", label: "Terminal sessions open at once", keywords: "terminal sessions shells tabs pty open at once concurrent parallel many limit capacity maximum console agent tabs task terminals" },
  { id: "keep-terminals", section: "agents", label: "Keep managed agent runs running when Waylode quits", keywords: "terminal host ptyd keep running survive quit crash restart detach reattach background sessions agents persist outlive managed manvi codex claude runs adopt" },
  { id: "agent-shell-reads", section: "agents", label: "Allow agents to read repository shell outputs", keywords: "terminal shell output read inspect mcp agent logs errors stdout scrollback user shells opt in" },
  { id: "mavi-manvi-threads", section: "agents", label: "Let the manvi program run chat threads (experimental)", keywords: "manvi mavi thread agent backend experimental serve model cloud local billing opt in" },
  { id: "mavi-remote", section: "agents", label: "Manvi: other agents and files on SSH hosts", keywords: "ssh host remote runner codex custom acp agent read list preview files folder server opt in" },
  { id: "mavi-claude", section: "agents", label: "Manvi: MCP servers and your own commands", keywords: "mavi mcp server reconnect reload plugins skills slash commands home folder personal claude opt in" },
  { id: "usage-limit-resume", section: "agents", label: "Continue Manvi threads after a usage limit resets", keywords: "usage limit rate limit quota reset resume auto-resume continue automatically unattended five hour weekly claude codex thread" },
  { id: "conversation-index", section: "agents", label: "Index saved agent conversations", keywords: "mavi conversation transcript history search index saved sessions claude codex terminal private copy delete opt in" },
  { id: "agent-delegation", section: "agents", label: "Let agents start other agent threads", keywords: "delegate delegation thread sub-agent subagent child spawn waylode_thread money spend tools.json mcp opt in" },
  { id: "agent-starts", section: "agents", label: "Agents that agents start: permissions and limits", keywords: "hold agents same permissions limit how many rate per minute task depth levels automatic checks verification loop runaway kickoff spawn child sub-agent subagent start permission mode plan preapproved escalate hold caller refuse agent_starts tools.json" },
  { id: "cursor-command-gate", section: "agents", label: "Check Cursor's shell commands", keywords: "cursor command gate check guard hook deny ask refuse shell bash plugin preToolUse policy manvi force push claude codex coverage" },
  { id: "agent-git-wrapper", section: "agents", label: "Record the session on commits from agent terminals", keywords: "git commit note provenance session attribution wrapper path terminal agent who made this commit" },
  { id: "compiler-cache", section: "agents", label: "Compiler cache for agent terminals", keywords: "compiler cache rust cargo rustc wrapper sccache build dependencies disk clear worktree" },
  { id: "spend-breakers", section: "agents", label: "Spend circuit breakers", keywords: "spend budget cost usd dollars cap daily session circuit breaker runaway limit tokens stop agents enforce block" },
  { id: "manvi-pr-review", section: "agents", label: "Review pull requests with Manvi", keywords: "manvi pull request pr review ai findings claude cost spend github send opt in" },
  { id: "agent-setting-sources", section: "agents", label: "Claude Code settings files", keywords: "claude settings sources setting-sources project local user settings.json settings.local.json hooks allow list permissions repository trust power advanced" },
  { id: "agent-models", section: "agents", label: "Agent models", keywords: "model models claude antigravity agy codex grok opus sonnet haiku fable opusplan gemini effort reasoning thinking fallback advisor routing --model --effort --fallback-model advisorModel" },
  { id: "custom-launchers", section: "agents", label: "Custom CLI launchers", keywords: "custom cli launchers tools.json byo acp opencode gemini goose cursor agent harness" },
  { id: "workspace-importer", section: "agents", label: "Import from Cursor, VS Code, or GitKraken", keywords: "import workspace cursor vscode code-workspace gitkraken github desktop sublime merge mcp claude codex migrate" },
  { id: "diagnostics-bundle", section: "agents", label: "Redacted diagnostics support bundle", keywords: "diagnostics bundle support export dc-redact redacted logs troubleshooting" },
  { id: "crash-reports", section: "agents", label: "Offer to report crashes", keywords: "crash report quit unexpectedly panic privacy diagnostics github issue send" },
  { id: "hygiene-defaults", section: "hygiene", label: "Hygiene defaults", keywords: "repository hygiene default retention days inherit override per repository shared cache review weekly all repositories scope storage preview" },
  { id: "global-cleaner", section: "hygiene", label: "Global build cleaner", keywords: "repository hygiene storage disk cache clean cleanup schedule scheduled retention exclusions roots cargo go build artifacts reclaim worktree worktrees stale prune clone clones budget target idle disk space per-project vetoes uncommitted dirty next vite gradle cmake python" },
  {
    id: "awake-session-control",
    section: "awake",
    label: "Keep Awake session",
    keywords: "keep awake lid closed sleep caffeinate start stop extend end timer ventilation bag surface",
    requires: "macos",
  },
  {
    id: "awake-setup",
    section: "awake",
    label: "Privileged lid-closed setup",
    keywords: "sudoers pmset disablesleep install uninstall backstop launchagent privileged setup",
    requires: "macos",
  },
  {
    id: "awake-default-duration",
    section: "awake",
    label: "Default Keep Awake duration",
    keywords: "duration timer minutes hours 30m 1h 2h 4h 8h awake",
    requires: "macos",
  },
  {
    id: "awake-auto-agents",
    section: "awake",
    label: "Auto-keep-awake while agents run",
    keywords: "auto agents running cap grace idle automatic awake",
    requires: "macos",
  },
  {
    id: "awake-keep-screen",
    section: "awake",
    label: "Keep screen on & unlocked",
    keywords: "screen display awake unlocked assertion prevent user idle",
    requires: "macos",
  },
  {
    id: "awake-tray-countdown",
    section: "awake",
    label: "Show countdown in menu bar",
    keywords: "tray menu bar countdown timer remaining awake",
    requires: "macos",
  },
  {
    id: "awake-darken-display",
    section: "awake",
    label: "Darken display & keyboard on lid close",
    keywords: "darken dim display brightness keyboard backlight lid close clamshell refused",
    requires: "macos",
  },
  {
    id: "awake-lock-screen",
    section: "awake",
    label: "Lock screen on lid close",
    keywords: "lock screen security login lid close clamshell",
    requires: "macos",
  },
  {
    id: "awake-mute-audio",
    section: "awake",
    label: "Mute audio on lid close",
    keywords: "mute audio speakers volume output device waiting disconnected lid close",
    requires: "macos",
  },
  {
    id: "awake-low-power",
    section: "awake",
    label: "Low Power Mode on lid close",
    keywords: "low power mode lpm battery lid close pmset",
    requires: "macos",
  },
  {
    id: "awake-freeze-apps",
    section: "awake",
    label: "Freeze background apps on lid close",
    keywords: "freeze pause sigstop slack discord whatsapp apps picker protect agent list lid close",
    requires: "macos",
  },
  {
    id: "awake-docker-rule",
    section: "awake",
    label: "Docker idle rule",
    keywords: "docker container socket pause freeze idle lid close",
    requires: "macos",
  },
  {
    id: "awake-app-nap",
    section: "awake",
    label: "Disable App Nap for agent apps",
    keywords: "app nap nsappsleepdisabled cfpreferences background throttling agents",
    requires: "macos",
  },
  {
    id: "awake-battery-floors",
    section: "awake",
    label: "Battery safety floors",
    keywords: "battery percentage floor low power mode end sleep shutdown protection",
    requires: "macos",
  },
  {
    id: "awake-thermal-rules",
    section: "awake",
    label: "Thermal safety rules",
    keywords: "thermal heat temperature nominal fair serious critical hold timeout lid closed",
    requires: "macos",
  },
  {
    id: "awake-browser-throttling",
    section: "awake",
    label: "Browser occlusion throttling",
    keywords: "browser chrome arc brave edge vivaldi comet occlusion backgrounding flags relaunch",
    requires: "macos",
  },
  {
    id: "awake-hotspot",
    section: "awake",
    label: "iPhone Hotspot failover",
    keywords: "iphone hotspot wifi tethering ssid keychain password location services failover",
    requires: "macos",
  },
  {
    id: "theme",
    section: "appearance",
    label: "Theme",
    keywords: "dark light system appearance colour color scheme night mode",
  },
  {
    id: "theme-gallery",
    section: "appearance",
    label: "Theme presets",
    keywords:
      "theme presets gallery templates skins looks hud neural reactor pure black oled amoled crimson red phosphor green synthwave paper amber crt blueprint midnight ide arctic solar dark daylight developer editor nebula orbital neon city hyperspace sci-fi space default remove clear reset no theme current look",
  },
  {
    id: "theme-file",
    section: "appearance",
    label: "My themes",
    keywords:
      "my themes saved library save current look delete remove theme import export file json custom share gitpulse-theme load palette colors base contrast",
  },
  {
    id: "appearance.logoStyle",
    section: "appearance",
    label: "Logo mark",
    keywords: "logo mark style icon badge way-arc folded-ribbon lode-compass brand",
  },
  {
    id: "appearance.logoPalette",
    section: "appearance",
    label: "Logo palette",
    keywords: "logo palette brand gradient cobalt lodestar oxblood gilded swatch",
  },
  {
    id: "accent",
    section: "appearance",
    label: "Accent color",
    keywords: "accent colour color highlight tint blue violet teal green amber rose brand custom hex picker contrast",
  },
  {
    id: "ui-scale",
    section: "appearance",
    label: "Text size",
    keywords: "zoom size text bigger smaller scale font magnify ui font scale",
  },
  {
    id: "font-ui",
    section: "appearance",
    label: "Interface font",
    keywords: "font family typeface type text ui interface sans local installed system",
  },
  {
    id: "font-mono",
    section: "appearance",
    label: "Code font",
    keywords: "font family typeface monospace code mono terminal diff editor local installed ligatures",
  },
  {
    id: "corner-style",
    section: "appearance",
    label: "Corner style",
    keywords: "corners radius rounded sharp soft round shape squircle pill",
  },
  {
    id: "material-intensity",
    section: "appearance",
    label: "Material intensity",
    keywords: "glass material translucent transparency opacity opaque thickness liquid plate vibrancy see through",
    requires: "nativeMaterial",
  },
  {
    id: "chrome-contrast",
    section: "appearance",
    label: "Hold title and status bar contrast",
    keywords: "contrast readable title bar status bar wallpaper glass text accessibility",
    requires: "nativeMaterial",
  },
  {
    id: "float-blur",
    section: "appearance",
    label: "Float blur",
    keywords: "blur menus popovers dialogs backdrop glass frosted radius background blur performance",
    requires: "nativeMaterial",
  },
  {
    id: "background-field",
    section: "appearance",
    label: "Background field",
    keywords: "background field hue color glow gradient blobs wallpaper tint vivid subtle off rotate",
    requires: "nativeMaterial",
  },
  {
    id: "wallpaper",
    section: "appearance",
    label: "Wallpaper",
    keywords:
      "wallpaper background image picture photo custom upload behind window desktop backdrop neural reactor hex circuit horizon crt scanlines blueprint nebula stars space orbit planet skyline city warp intensity strength fade dim brightness animate animated animation motion moving live video mp4 webm mov plugged battery",
    requires: "nativeMaterial",
  },
  {
    id: "transparency",
    section: "appearance",
    label: "Transparency",
    keywords: "reduce transparency opaque translucent glass accessibility solid auto system",
    requires: "nativeMaterial",
  },
  {
    id: "native-glass",
    section: "appearance",
    label: "Liquid Glass window",
    keywords: "liquid glass native window material macos 26 tahoe nsglasseffectview translucent vibrancy private api",
    requires: "liquidGlass",
  },
  {
    id: "high-refresh",
    section: "appearance",
    label: "120 Hz rendering",
    keywords: "120 hz 120hz refresh rate promotion frame rate fps 60 smooth animation display webkit private api",
    requires: "highRefresh",
  },
  {
    id: "density",
    section: "appearance",
    label: "Density",
    keywords:
      "density compact comfortable spacious rows spacing padding branch spacing lanes height graph tight airy",
  },
  {
    id: "motion",
    section: "appearance",
    label: "Reduce motion",
    keywords: "animation animations transition accessibility vestibular reduce motion",
  },
  {
    id: "timestamps",
    section: "appearance",
    label: "Timestamps",
    keywords: "date time relative absolute ago commit age when clock",
  },
  {
    id: "branch-rows",
    section: "appearance",
    label: "Sidebar branch rows",
    keywords:
      "branch list sidebar one two three line rows truncated truncate ellipsis name width churn lines changed author age density compact",
  },
  {
    id: "coach-marks",
    section: "appearance",
    label: "First-run coach marks",
    keywords: "tips hints onboarding tour tutorial reset",
  },
  {
    id: "walkthrough-replay",
    section: "appearance",
    label: "Guided walkthrough",
    keywords:
      "tour guided replay onboarding walkthrough tutorial restart again header title bar",
  },
  {
    id: "status-bar",
    section: "layout",
    label: "Status bar",
    keywords: "bottom bar footer branch cadence shortcuts hide compact",
  },
  {
    id: "diagnostics-button",
    section: "layout",
    label: "Diagnostics button",
    keywords: "errors warnings header toolbar log troubleshoot",
  },
  {
    id: "header-labels",
    section: "layout",
    label: "Header button labels",
    keywords: "open clone title bar words icons text only automatic width narrow compact labels",
  },
  {
    id: "repo-tabs",
    section: "layout",
    label: "Hide repository tabs when alone",
    keywords: "tab strip repositories single hide chrome",
  },
  {
    id: "stack-worktree-tabs",
    section: "layout",
    label: "Stack worktree tabs",
    keywords: "tab strip worktrees agents repository checkouts stack group switcher fatigue clutter",
  },
  {
    id: "collapse-inactive-group-tabs",
    section: "layout",
    label: "Collapse inactive tabs in groups",
    keywords: "tab strip repository groups collapse minimize inactive active focus clutter shells terminals",
  },
  {
    id: "collapse-inactive-include-shells",
    section: "layout",
    label: "Collapse tabs with active shells",
    keywords: "tab strip repository groups shells terminals active background collapse inactive focus clutter",
  },
  {
    id: "language-bar",
    section: "layout",
    label: "Language mix",
    keywords: "languages breakdown status bar percentage code markdown notes prose options",
  },
  {
    id: "harness-badges",
    section: "layout",
    label: "Manvi status",
    keywords: "manvi policy checks harness local model chips status badges title bar status bar footer header hide show toolbar agents",
  },
  {
    id: "view-visibility",
    section: "views",
    label: "Views in the header",
    keywords: "tabs nav navigation hide show work history files health insights fleet",
  },
  {
    id: "features-views",
    section: "features",
    label: "Turn views off",
    keywords: "disable enable turn off mavi code history insights feature enablement doors palette menu shortcut",
  },
  {
    id: "features-sections",
    section: "features",
    label: "Turn sections off",
    keywords: "disable enable turn off remote tasks map diff coverage health storage section lens chord",
  },
  {
    id: "features-surfaces",
    section: "features",
    label: "Turn surfaces off",
    keywords: "disable enable turn off fleet tasks agents plane surface header palette menu shortcut",
  },
  {
    id: "features-hide",
    section: "features",
    label: "Hide interface elements",
    keywords: "hide terminal dock manvi badge host load gauge status bar interface element",
  },
  {
    id: "features-background",
    section: "features",
    label: "Turn background work off",
    keywords: "disable stop ci watch verification sweep code map live refresh devmap polling gh github actions background worker",
  },
  {
    id: "graph-width",
    section: "graph",
    label: "Graph width",
    keywords: "balanced wide full viewport lanes columns size",
  },
  {
    id: "ref-scope",
    section: "graph",
    label: "Refs drawn",
    keywords: "branches remotes tags namespaces all named checkpoints prefetch",
  },
  {
    id: "graph-order",
    section: "graph",
    label: "Commit order",
    keywords: "commit order sort date topological main first head buried",
  },
  {
    id: "graph-columns",
    section: "graph",
    label: "Branch columns",
    keywords: "lane column placement layout compact current branch head beside main local remote",
  },
  {
    id: "ref-cap",
    section: "graph",
    label: "Branch & remote cap",
    keywords: "bounded ref scope limit 32 64 unlimited branches worktrees lanes",
  },
  {
    id: "linear-run-collapse",
    section: "graph",
    label: "Collapse linear runs",
    keywords: "virtualized linear run collapse large history performance 100k",
  },
  {
    id: "graph-avatars",
    section: "graph",
    label: "Author avatars",
    keywords: "initials badges gutter author who committed",
  },
  {
    id: "github-avatars",
    section: "graph",
    label: "GitHub profile pictures",
    keywords: "avatar photo picture github gravatar author who committed network gh",
  },
  {
    id: "diff-layout",
    section: "diff",
    label: "Default diff layout",
    keywords: "unified split side by side inline two column compare",
  },
  {
    id: "diff-wrap",
    section: "diff",
    label: "Wrap long lines by default",
    keywords: "word wrap soft wrap reflow long lines horizontal scroll",
  },
  {
    id: "diff-syntax",
    section: "diff",
    label: "Syntax highlighting by default",
    keywords: "colour color tokens language highlight code",
  },
  {
    id: "diff-whitespace",
    section: "diff",
    label: "Ignore whitespace by default",
    keywords: "whitespace indentation reindent blank spaces tabs noise",
  },
  {
    id: "tab-width",
    section: "diff",
    label: "Tab width",
    keywords: "tab size indent indentation columns spaces 2 4 8",
  },
  {
    id: "preferred-editor",
    section: "diff",
    label: "External editor",
    keywords: "open in editor external ide vs code vscode antigravity cursor zed line goto launch preferred default auto",
  },
  {
    id: "markdown-code-colors",
    section: "diff",
    label: "Color code in Markdown",
    keywords: "markdown readme fence code block syntax highlighting colour color language label notes",
  },
  {
    id: "markdown-math",
    section: "diff",
    label: "Typeset math in Markdown",
    keywords: "markdown readme math latex tex formula equation mathml typeset notes",
  },
  {
    id: "auto-github-alerts",
    section: "analysis",
    label: "Check GitHub alerts on launch",
    keywords: "dependabot code scanning codeql github security gh alerts launch automatic",
  },
  {
    id: "auto-coverage",
    section: "analysis",
    label: "Generate coverage automatically",
    keywords: "tests test suite coverage lcov cpu artifacts run",
  },
  {
    id: "mcp-plugin",
    section: "agents",
    label: "Agent plugin surface",
    keywords: "mcp codex plugin tools read-only agents claude grok antigravity agy protocol",
  },
  {
    id: "agent-isolation",
    section: "agents",
    label: "Runtime isolation level",
    keywords: "isolation sandbox posture native contained container seatbelt bwrap docker podman orbstack apple microvm devcontainer enterprise floor egress commit signing sign gpg openpgp ssh key hide .env dotenv secrets tokens credentials environment",
  },
  {
    id: "trusted-folders",
    section: "agents",
    label: "Trusted folders",
    keywords: "trusted folder trust approve repository repositories inside folder code directory later added hooks scripts tools agents revoke remove",
  },
  // macOS-only: on every other host the framework cannot exist, so the row
  // would be a permanent "unavailable" with nothing the reader could do.
  {
    id: "apple-intelligence",
    section: "agents",
    label: "Apple Intelligence",
    keywords: "on-device foundation models local drafting private offline mac apple intelligence task enhance",
    requires: "appleIntelligence",
  },
  {
    id: "lappi",
    section: "agents",
    label: "Lappi",
    keywords: "lappi decision model commit type pr triage conventional ambiguous classifier suggest record caller data local held out privacy socket qd",
  },
  {
    id: "host-load",
    section: "agents",
    label: "Host load",
    keywords: "host load memory pressure swap compressor thrash sessions agents sampler sensor governor kill switch memguard orphan crash stability reset defaults thresholds command gate hook heavy build test cargo refuse advise enforce",
  },
  {
    id: "idle-memory",
    section: "agents",
    label: "Idle memory efficiency",
    keywords: "idle memory efficiency shed shedding hibernate hibernation webview gpu webgl ram footprint background balanced aggressive off ptyd wake skeleton",
  },
  {
    id: "host-load-swap",
    section: "agents",
    label: "Host load: swap used",
    keywords: "host load swap memory spill disk refuse launches slow background governor threshold crash hang overloaded",
  },
  {
    id: "host-load-compressor",
    section: "agents",
    label: "Host load: memory compressor",
    keywords: "host load compressor segment limit full thrash memory refuse launches slow background governor threshold panic",
  },
  {
    id: "host-load-cpu",
    section: "agents",
    label: "Host load: CPU load",
    keywords: "host load cpu load average per core busy processes refuse launches slow background governor threshold",
  },
  {
    id: "host-load-thermal",
    section: "agents",
    label: "Host load: heat",
    keywords: "host load thermal heat hot temperature throttle fan serious critical refuse launches slow background governor",
  },
  {
    id: "host-load-battery",
    section: "agents",
    label: "Host load: battery power",
    keywords: "host load battery power mains laptop unplugged save energy slow background governor",
  },
  {
    id: "host-load-disk",
    section: "agents",
    label: "Host load: free disk space",
    keywords: "host load disk space free full storage low gib refuse launches slow background governor threshold swap memory automatic floor",
  },
  {
    id: "host-load-disk-fill",
    section: "agents",
    label: "Host load: disk filling fast",
    keywords: "host load disk filling fast fill rate falling minutes until full projection coverage build output refuse launches slow background governor horizon",
  },
  {
    id: "host-load-disk-coverage",
    section: "agents",
    label: "Host load: coverage build headroom",
    keywords: "host load coverage build headroom cargo llvm-cov instrumented output free disk refuse command gate hook gib",
  },
  {
    id: "watch-scope",
    section: "agents",
    label: "Watch scope",
    keywords: "watch scope narrow whole worktree fsevents fseventsd file events macos build target node_modules ignored folders cpu cargo nested worktrees",
    requires: "macos",
  },
  {
    id: "manvi-policy",
    section: "agents",
    label: "Manvi policy",
    keywords: "manvi policy connection gate guard reconnect protocol posture mutation approval blocked unguarded harness capability boundary scoped action runner interactive shell pty terminal health coverage ci local shortcuts",
  },
  {
    id: "local-model-servers",
    section: "agents",
    label: "Local model servers",
    keywords: "local model servers ollama lm studio llama.cpp vllm endpoint scan discover pick pin select model manvi claude anthropic api key keychain loopback chat completion tools context window",
  },
  {
    id: "auto-verify",
    section: "agents",
    label: "Verify finished tasks automatically",
    keywords: "verify verification finished done tasks automatically check claude manvi model diff acceptance criteria privacy consent off wave",
  },
  {
    id: "manvi-steward",
    section: "agents",
    label: "Manvi system steward",
    keywords: "manvi steward allow claude anthropic permission consent privacy monitor system stats periodic interval cloud local message agents slow critical throttle pace clean storage cargo cache disk memory pressure global repository override",
  },
  {
    id: "external-tools",
    section: "agents",
    label: "DevMap and Manvi",
    keywords: "devmap manvi install update cargo go checks harness code map cli binary toolchain",
  },
  {
    id: "integration-gitlab",
    section: "integrations",
    label: "GitLab token",
    keywords: "gitlab forge personal access token pat keychain credential secret merge request self-hosted host login sign in",
  },
  {
    id: "integration-bitbucket",
    section: "integrations",
    label: "Bitbucket token",
    keywords: "bitbucket forge app password token keychain credential secret pull request login sign in",
  },
  {
    id: "integration-linear",
    section: "integrations",
    label: "Linear API key",
    keywords: "linear issue tracker api key token keychain credential secret import issues",
  },
  {
    id: "integration-jira",
    section: "integrations",
    label: "Jira API token",
    keywords: "jira atlassian issue tracker api token keychain credential secret site import issues",
  },
  {
    id: "organization-policy",
    section: "permissions",
    label: "Organization policy",
    keywords: "organization organisation enterprise company managed policy administrator admin locked enforced pinned mirror policy.json mdm",
  },
  {
    id: "permissions-environment",
    section: "permissions",
    label: "App install & signing identity",
    keywords: "applications bundle translocation quarantine code signing developer id ad-hoc unsigned persistence",
  },
  {
    id: "permissions-macos",
    section: "permissions",
    label: "Operating system permissions",
    keywords: "privacy security macos tcc files folders desktop documents downloads notifications full disk access automation login items system settings",
  },
  {
    id: "permissions-repo-trust",
    section: "permissions",
    label: "Trusted repositories",
    keywords: "repository trust revoke worktree checkout protected folder desktop documents downloads git safety",
  },
  {
    id: "permissions-privacy-label",
    section: "permissions",
    label: "What Waylode never requests",
    keywords: "privacy label nutrition camera microphone screen recording accessibility input monitoring keylogging contacts calendar photos telemetry analytics local-first",
  },
  {
    id: "update-check",
    section: "updates",
    label: "Check for new releases",
    keywords: "update updates version release github network automatic",
  },
  {
    id: "update-betas",
    section: "updates",
    label: "Include beta releases",
    keywords: "update beta prerelease pre-release channel preview early release version",
  },
  {
    id: "workspace-chrome",
    section: "layout",
    label: "Workspace layout & status bar widgets",
    keywords: "sidebar left right zen mode focus distraction free status bar widgets language cadence host load manvi palette shortcuts",
  },
  {
    id: "view-sections",
    section: "views",
    label: "View order, sections & global surfaces",
    keywords: "reorder header tabs hide sections fleet agents tasks work remote code map insights pulse coverage health storage",
  },
  {
    id: "mods-manager",
    section: "mods",
    label: "Installed mods & Safe Mode",
    keywords: "mods plugin extension safe mode css palette command slot sha256 consent enable install bundle",
  },
  {
    id: "extensions-manager",
    section: "extensions",
    label: "VS Code extensions",
    keywords: "vscode visual studio code vsix extension plugin marketplace theme snippet language install enable uninstall consent",
  },
  {
    id: "terminal-dock",
    section: "terminal",
    label: "Terminal dock & default new tab",
    keywords: "terminal dock bottom right placement position launcher default new tab session type shell agent splits after a restart reopen restore layout panes",
  },
  {
    id: "terminal-type",
    section: "terminal",
    label: "Terminal font size & scrollback",
    keywords:
      "terminal font size text scrollback scroll back rows lines buffer history shell console agent session memory ram output",
  },
  {
    id: "terminal-input",
    section: "terminal",
    label: "Terminal input & rendering",
    keywords:
      "terminal copy select selection auto mouse highlight clipboard option alt meta mac macos keyboard layout at sign german word motion escape b f smooth wheel scroll scrolling glide animate animation notch trackpad ligatures calt liga programming font webgl gpu renderer rendering hardware acceleration draw cpu performance glitch rust engine xterm worker thread fast memory screen reader voiceover accessibility a11y announce assistive agent prompt box composer input field message claude codex dictation voice typing proofread devtype writing tools send shell console mode nvda jaws orca",
  },
  {
    id: "terminal-browser",
    section: "terminal",
    label: "Browser: only open local addresses",
    keywords: "browser session pane web website internet url localhost loopback local only limit restrict block allow any site enterprise team policy security",
    requires: "macos",
  },
  {
    id: "profiles-presets",
    section: "profiles",
    label: "Workspace presets",
    keywords: "preset presets full agentic pure git minimal workspace profile apply",
  },
  {
    id: "profiles-folder",
    section: "profiles",
    label: "Sync settings through a folder",
    keywords: "sync settings folder dotfiles icloud dropbox syncthing computers machines devices share conflict",
  },
  {
    id: "profiles-portable",
    section: "profiles",
    label: "Portable profile export & import",
    keywords: "export import profile json tools.json backup restore portable share copy settings",
  },
  {
    id: "update-now",
    section: "updates",
    label: "Check now",
    keywords: "update manual check release version now",
  },
  {
    id: "update-oss-updater",
    section: "updates",
    label: "Release channel & signed updater",
    keywords: "update updater channel oss-stable oss-beta stable beta minisign signed verify stage staged apply readiness restart rollback swap backup ptyd headless",
  },
  {
    id: "licences",
    section: "updates",
    label: "Open-source licences",
    keywords: "about notice notices credits third-party licence licenses license mit apache tern xterm tauri copyright",
  },
];

export const SECTION_RESET_FIELDS: Partial<
  Record<SettingsSectionId, ReadonlyArray<keyof InterfacePrefs>>
> = {
  appearance: [
    "accent",
    "customAccent",
    "fontUi",
    "fontMono",
    "uiFontScale",
    "density",
    "radiusScale",
    "materialIntensity",
    "holdChromeContrast",
    "floatBlur",
    "fieldLevel",
    "fieldHue",
    "reduceMotion",
    "reduceTransparency",
    "backdrop",
    "wallpaperIntensity",
    "wallpaperMotion",
    "logoStyle",
    "logoPalette",
    "customTheme",
    "customThemeByAppearance",
    "timestampStyle",
  ],
  layout: [
    "showStatusIcon",
    "hideDockWhenClosed",
    "statusIconCounts",
    "headerLabels",
    "diagnosticsButton",
    "statusBarMode",
    "showLanguageBar",
    "codePercentageMode",
    "showHarnessBadges",
    "autoHideRepoTabs",
    "stackWorktreeTabs",
    "collapseInactiveGroupTabs",
    "collapseInactiveIncludeShells",
    "sidebarSide",
    "zenMode",
    "statusBarWidgets",
  ],
  views: ["hiddenViews", "hiddenSections", "hiddenSurfaces", "viewOrder"],
  terminal: [
    "terminalDockPosition",
    "terminalReopenSplits",
    "terminalFontSize",
    "terminalScrollback",
    "terminalAgentScrollback",
    "terminalLauncher",
    "terminalOptionAsMeta",
    "terminalCopyOnSelect",
    "terminalAgentComposer",
    "terminalSmoothWheel",
    "terminalGpu",
    "terminalRustEngine",
    "terminalLigatures",
    "screenReaderMode",
    "terminalScreenReader",
  ],
  graph: ["graphWidthMode", "graphRefScope", "graphOrder", "graphLaneLayout", "showGraphAvatars", "showGithubAvatars"],
  diff: ["diffLayout", "diffWordWrap", "diffSyntaxHighlight", "diffIgnoreWhitespace", "tabWidth", "markdownCodeColors", "markdownMath"],
  analysis: ["autoRunCoverage", "autoScanGithubAlerts"],
  updates: ["checkForUpdates", "includeBetaUpdates"],
};

/** Whether two preference values are the same, looking inside lists and records. */
function sameValue(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return (
    keys.length === Object.keys(right).length &&
    keys.every((key) => Object.hasOwn(right, key) && sameValue(left[key], right[key]))
  );
}

/** Whether "Reset section" would change anything: any field it resets is off its default. */
export function isSectionModified(
  section: SettingsSectionId,
  prefs: InterfacePrefs,
): boolean {
  return (SECTION_RESET_FIELDS[section] ?? []).some(
    (field) => !sameValue(prefs[field], DEFAULT_INTERFACE_PREFS[field]),
  );
}

/**
 * Ids the host cannot support, given which capabilities it has.
 *
 * Passed to `matchSettings` so search agrees with the page: a reader on Windows
 * typing "dock" must not be shown a section that then renders nothing.
 */
export function unsupportedSettingIds(
  capabilities: Readonly<Record<SettingRequirement, boolean>>,
): ReadonlySet<string> {
  return new Set(
    SETTINGS_CATALOG.filter(
      (entry) => entry.requires !== undefined && !capabilities[entry.requires],
    ).map((entry) => entry.id),
  );
}

/** Lowercase words, empty for a blank query. */
function terms(query: string): string[] {
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter((term) => term.length > 0);
}

export interface SettingsMatch {
  /** True when no query is active, so callers can skip filtering entirely. */
  readonly all: boolean;
  /** Sections keeping at least one control (or matched by their own name). */
  readonly sections: readonly SettingsSectionId[];
  /** Control ids to keep; empty and `all: false` means "nothing matched". */
  readonly settings: readonly string[];
}

/**
 * Filters the catalog by every term in `query`.
 *
 * Terms are ANDed so a second word narrows rather than widens, which is what
 * typing more of a phrase is meant to do. A section whose own name matches
 * keeps all of its controls: searching "graph" should show the Graph panel
 * intact, not just the two rows with "graph" in their label.
 */
export function matchSettings(
  query: string,
  unsupported: ReadonlySet<string> = new Set(),
): SettingsMatch {
  const supported = SETTINGS_CATALOG.filter((entry) => !unsupported.has(entry.id));
  const words = terms(query);
  if (words.length === 0) {
    return {
      all: true,
      sections: SETTINGS_SECTIONS.map((entry) => entry.id),
      settings: supported.map((entry) => entry.id),
    };
  }

  const sectionText = new Map<SettingsSectionId, string>(
    SETTINGS_SECTIONS.map((entry) => [
      entry.id,
      `${entry.label} ${entry.summary}`.toLowerCase(),
    ]),
  );
  const wholeSections = new Set<SettingsSectionId>(
    SETTINGS_SECTIONS.filter((entry) =>
      words.every((word) => (sectionText.get(entry.id) ?? "").includes(word)),
    ).map((entry) => entry.id),
  );

  const settings = supported.filter((entry) => {
    if (wholeSections.has(entry.section)) return true;
    const haystack =
      `${entry.label} ${entry.keywords} ${sectionText.get(entry.section) ?? ""}`.toLowerCase();
    return words.every((word) => haystack.includes(word));
  });

  const sections = new Set<SettingsSectionId>(settings.map((entry) => entry.section));
  return {
    all: false,
    // Ordered by the rail, not by match order, so filtering never reshuffles
    // the categories under the reader's cursor.
    sections: SETTINGS_SECTIONS.filter((entry) => sections.has(entry.id)).map(
      (entry) => entry.id,
    ),
    settings: settings.map((entry) => entry.id),
  };
}
