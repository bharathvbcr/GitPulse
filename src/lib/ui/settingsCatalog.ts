import {
  SETTINGS_SECTIONS,
  type SettingsSectionId,
} from "./settingsSections";
import type { InterfacePrefs } from "../stores/interfaceStore";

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
  /** Sub-tab id when this setting lives inside a multi-domain category. */
  readonly subTab?: string;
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
  { id: "status-icon", section: "workspace", subTab: "layout", label: "Menu bar status icon",
    keywords: "tray background close hide window repository conflicts menu bar stash pulse fleet terminal dock launch login autostart counts" },
  // macOS-only: the activation-policy path behind it is compiled only there,
  // and Windows and Linux have no Dock to hide.
  { id: "hide-dock", section: "workspace", subTab: "layout", label: "Hide Dock icon while closed",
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
  { id: "status-icon-counts", section: "workspace", subTab: "layout", label: "Show counts beside the icon",
    keywords: "tray title counts conflicts changed menu bar" },
  { id: "launch-at-login", section: "workspace", subTab: "layout", label: "Open at login",
    keywords: "autostart launch agent login item startup background" },
  {
    id: "session-alerts",
    section: "agents",
    label: "Agent session notifications",
    keywords: "notification notifications banner alert agent session terminal claude codex bell osc permission idle finished quiet hours sound hook socket attention desktop notify",
  },
  { id: "bell-asks", section: "agents", label: "Count a terminal bell as waiting for you", keywords: "bell osc notice signalled needs you waiting codex cursor hookless tray board count" },
  {
    id: "agent-defaults",
    section: "agents",
    label: "Agent launch defaults",
    keywords: "agent default permission mode terminal launch claude codex grok antigravity skip permissions bypass sandbox plan ask accept edits preapproved auto review dangerously authority yolo",
  },
  { id: "agent-live-runs", section: "agents", label: "Agents running at once", keywords: "concurrent parallel simultaneous many multiple agents sessions tasks attempts at once limit capacity managed manvi worktree" },
  { id: "terminal-sessions", section: "agents", label: "Terminal sessions open at once", keywords: "terminal sessions shells tabs pty open at once concurrent parallel many limit capacity maximum console agent tabs task terminals" },
  { id: "keep-terminals", section: "agents", label: "Keep managed agent runs running when Waylode quits", keywords: "terminal host ptyd keep running survive quit crash restart detach reattach background sessions agents persist outlive managed manvi codex claude runs adopt" },
  { id: "agent-shell-reads", section: "agents", label: "Allow agents to read repository shell outputs", keywords: "terminal shell output read inspect mcp agent logs errors stdout scrollback user shells opt in" },
  { id: "agent-setting-sources", section: "agents", label: "Claude Code settings files", keywords: "claude settings sources setting-sources project local user settings.json settings.local.json hooks allow list permissions repository trust power advanced" },
  { id: "agent-models", section: "agents", label: "Agent models", keywords: "model models claude antigravity agy codex grok opus sonnet haiku fable opusplan gemini effort reasoning thinking fallback advisor routing --model --effort --fallback-model advisorModel" },
  { id: "custom-launchers", section: "agents", label: "Custom CLI launchers", keywords: "custom cli launchers tools.json byo acp opencode gemini goose cursor agent harness" },
  { id: "workspace-importer", section: "updates", subTab: "support", label: "Import from Cursor, VS Code, or GitKraken", keywords: "import workspace cursor vscode code-workspace gitkraken mcp claude codex migrate" },
  { id: "diagnostics-bundle", section: "updates", subTab: "support", label: "Redacted diagnostics support bundle", keywords: "diagnostics bundle support export dc-redact redacted logs troubleshooting" },
  { id: "crash-reports", section: "updates", subTab: "support", label: "Offer to report crashes", keywords: "crash report quit unexpectedly panic privacy diagnostics github issue send" },
  { id: "hygiene-defaults", section: "git", subTab: "hygiene", label: "Hygiene defaults", keywords: "repository hygiene default retention days inherit override per repository shared cache review weekly all repositories scope storage preview" },
  { id: "global-cleaner", section: "git", subTab: "hygiene", label: "Global build cleaner", keywords: "repository hygiene storage disk cache clean cleanup schedule scheduled retention exclusions roots cargo go build artifacts reclaim worktree worktrees stale prune clone clones budget target idle disk space per-project vetoes" },
  {
    id: "awake-session-control",
    section: "system",
    subTab: "awake",
    label: "Keep Awake session",
    keywords: "keep awake lid closed sleep caffeinate start stop extend end timer ventilation bag surface",
    requires: "macos",
  },
  {
    id: "awake-setup",
    section: "system",
    subTab: "awake",
    label: "Privileged lid-closed setup",
    keywords: "sudoers pmset disablesleep install uninstall backstop launchagent privileged setup",
    requires: "macos",
  },
  {
    id: "awake-default-duration",
    section: "system",
    subTab: "awake",
    label: "Default Keep Awake duration",
    keywords: "duration timer minutes hours 30m 1h 2h 4h 8h awake",
    requires: "macos",
  },
  {
    id: "awake-auto-agents",
    section: "system",
    subTab: "awake",
    label: "Auto-keep-awake while agents run",
    keywords: "auto agents running cap grace idle automatic awake",
    requires: "macos",
  },
  {
    id: "awake-keep-screen",
    section: "system",
    subTab: "awake",
    label: "Keep screen on & unlocked",
    keywords: "screen display awake unlocked assertion prevent user idle",
    requires: "macos",
  },
  {
    id: "awake-tray-countdown",
    section: "system",
    subTab: "awake",
    label: "Show countdown in menu bar",
    keywords: "tray menu bar countdown timer remaining awake",
    requires: "macos",
  },
  {
    id: "awake-darken-display",
    section: "system",
    subTab: "awake",
    label: "Darken display & keyboard on lid close",
    keywords: "darken dim display brightness keyboard backlight lid close clamshell refused",
    requires: "macos",
  },
  {
    id: "awake-lock-screen",
    section: "system",
    subTab: "awake",
    label: "Lock screen on lid close",
    keywords: "lock screen security login lid close clamshell",
    requires: "macos",
  },
  {
    id: "awake-mute-audio",
    section: "system",
    subTab: "awake",
    label: "Mute audio on lid close",
    keywords: "mute audio speakers volume output device waiting disconnected lid close",
    requires: "macos",
  },
  {
    id: "awake-low-power",
    section: "system",
    subTab: "awake",
    label: "Low Power Mode on lid close",
    keywords: "low power mode lpm battery lid close pmset",
    requires: "macos",
  },
  {
    id: "awake-freeze-apps",
    section: "system",
    subTab: "awake",
    label: "Freeze background apps on lid close",
    keywords: "freeze pause sigstop slack discord whatsapp apps picker protect agent list lid close",
    requires: "macos",
  },
  {
    id: "awake-docker-rule",
    section: "system",
    subTab: "awake",
    label: "Docker idle rule",
    keywords: "docker container socket pause freeze idle lid close",
    requires: "macos",
  },
  {
    id: "awake-app-nap",
    section: "system",
    subTab: "awake",
    label: "Disable App Nap for agent apps",
    keywords: "app nap nsappsleepdisabled cfpreferences background throttling agents",
    requires: "macos",
  },
  {
    id: "awake-battery-floors",
    section: "system",
    subTab: "awake",
    label: "Battery safety floors",
    keywords: "battery percentage floor low power mode end sleep shutdown protection",
    requires: "macos",
  },
  {
    id: "awake-thermal-rules",
    section: "system",
    subTab: "awake",
    label: "Thermal safety rules",
    keywords: "thermal heat temperature nominal fair serious critical hold timeout lid closed",
    requires: "macos",
  },
  {
    id: "awake-browser-throttling",
    section: "system",
    subTab: "awake",
    label: "Browser occlusion throttling",
    keywords: "browser chrome arc brave edge vivaldi comet occlusion backgrounding flags relaunch",
    requires: "macos",
  },
  {
    id: "awake-hotspot",
    section: "system",
    subTab: "awake",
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
    section: "workspace",
    subTab: "layout",
    label: "Status bar",
    keywords: "bottom bar footer branch cadence shortcuts hide compact",
  },
  {
    id: "diagnostics-button",
    section: "workspace",
    subTab: "layout",
    label: "Diagnostics button",
    keywords: "errors warnings header toolbar log troubleshoot",
  },
  {
    id: "header-labels",
    section: "workspace",
    subTab: "layout",
    label: "Header button labels",
    keywords: "open clone title bar words icons text only automatic width narrow compact labels",
  },
  {
    id: "repo-tabs",
    section: "workspace",
    subTab: "layout",
    label: "Hide repository tabs when alone",
    keywords: "tab strip repositories single hide chrome",
  },
  {
    id: "stack-worktree-tabs",
    section: "workspace",
    subTab: "layout",
    label: "Stack worktree tabs",
    keywords: "tab strip worktrees agents repository checkouts stack group switcher fatigue clutter",
  },
  {
    id: "collapse-inactive-group-tabs",
    section: "workspace",
    subTab: "layout",
    label: "Collapse inactive tabs in groups",
    keywords: "tab strip repository groups collapse minimize inactive active focus clutter shells terminals",
  },
  {
    id: "collapse-inactive-include-shells",
    section: "workspace",
    subTab: "layout",
    label: "Collapse tabs with active shells",
    keywords: "tab strip repository groups shells terminals active background collapse inactive focus clutter",
  },
  {
    id: "language-bar",
    section: "workspace",
    subTab: "layout",
    label: "Language mix",
    keywords: "languages breakdown status bar percentage code markdown notes prose options",
  },
  {
    id: "harness-badges",
    section: "workspace",
    subTab: "layout",
    label: "Manvi status",
    keywords: "manvi policy checks harness local model chips status badges title bar status bar footer header hide show toolbar agents",
  },
  {
    id: "view-visibility",
    section: "workspace",
    subTab: "views",
    label: "Views in the header",
    keywords: "tabs nav navigation hide show work history files health insights fleet",
  },
  {
    id: "features-views",
    section: "workspace",
    subTab: "features",
    label: "Turn views off",
    keywords: "disable enable turn off mavi code history insights feature enablement doors palette menu shortcut",
  },
  {
    id: "features-sections",
    section: "workspace",
    subTab: "features",
    label: "Turn sections off",
    keywords: "disable enable turn off remote tasks map diff coverage health storage section lens chord",
  },
  {
    id: "features-surfaces",
    section: "workspace",
    subTab: "features",
    label: "Turn surfaces off",
    keywords: "disable enable turn off fleet tasks agents plane surface header palette menu shortcut",
  },
  {
    id: "features-hide",
    section: "workspace",
    subTab: "features",
    label: "Hide interface elements",
    keywords: "hide terminal dock manvi badge host load gauge status bar interface element",
  },
  {
    id: "features-background",
    section: "workspace",
    subTab: "features",
    label: "Turn background work off",
    keywords: "disable stop ci watch verification sweep code map live refresh devmap polling gh github actions background worker",
  },
  {
    id: "graph-width",
    section: "git",
    subTab: "graph",
    label: "Graph width",
    keywords: "balanced wide full viewport lanes columns size",
  },
  {
    id: "ref-scope",
    section: "git",
    subTab: "graph",
    label: "Refs drawn",
    keywords: "branches remotes tags namespaces all named checkpoints prefetch",
  },
  {
    id: "graph-avatars",
    section: "git",
    subTab: "graph",
    label: "Author avatars",
    keywords: "initials badges gutter author who committed",
  },
  {
    id: "github-avatars",
    section: "git",
    subTab: "graph",
    label: "GitHub profile pictures",
    keywords: "avatar photo picture github gravatar author who committed network gh",
  },
  {
    id: "diff-layout",
    section: "git",
    subTab: "diff",
    label: "Default diff layout",
    keywords: "unified split side by side inline two column compare",
  },
  {
    id: "diff-wrap",
    section: "git",
    subTab: "diff",
    label: "Wrap long lines by default",
    keywords: "word wrap soft wrap reflow long lines horizontal scroll",
  },
  {
    id: "diff-syntax",
    section: "git",
    subTab: "diff",
    label: "Syntax highlighting by default",
    keywords: "colour color tokens language highlight code",
  },
  {
    id: "diff-whitespace",
    section: "git",
    subTab: "diff",
    label: "Ignore whitespace by default",
    keywords: "whitespace indentation reindent blank spaces tabs noise",
  },
  {
    id: "tab-width",
    section: "git",
    subTab: "diff",
    label: "Tab width",
    keywords: "tab size indent indentation columns spaces 2 4 8",
  },
  {
    id: "preferred-editor",
    section: "git",
    subTab: "diff",
    label: "External editor",
    keywords: "open in editor external ide vs code vscode antigravity cursor zed line goto launch preferred default auto",
  },
  {
    id: "auto-github-alerts",
    section: "git",
    subTab: "analysis",
    label: "Check GitHub alerts on launch",
    keywords: "dependabot code scanning codeql github security gh alerts launch automatic",
  },
  {
    id: "auto-coverage",
    section: "git",
    subTab: "analysis",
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
    keywords: "isolation sandbox posture native contained container seatbelt bwrap docker podman orbstack apple microvm devcontainer enterprise floor egress",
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
    keywords: "lappi decision model commit type conventional ambiguous classifier suggest record caller data local held out privacy socket qd",
  },
  {
    id: "host-load",
    section: "system",
    subTab: "host-load",
    label: "Host load",
    keywords: "host load memory pressure swap compressor thrash sessions agents sampler sensor governor kill switch memguard orphan crash stability reset defaults thresholds command gate hook heavy build test cargo refuse advise enforce",
  },
  {
    id: "idle-memory",
    section: "system",
    subTab: "host-load",
    label: "Idle memory efficiency",
    keywords: "idle memory efficiency shed shedding hibernate hibernation webview gpu webgl ram footprint background balanced aggressive off ptyd wake skeleton",
  },
  {
    id: "host-load-swap",
    section: "system",
    subTab: "host-load",
    label: "Host load: swap used",
    keywords: "host load swap memory spill disk refuse launches slow background governor threshold crash hang overloaded",
  },
  {
    id: "host-load-compressor",
    section: "system",
    subTab: "host-load",
    label: "Host load: memory compressor",
    keywords: "host load compressor segment limit full thrash memory refuse launches slow background governor threshold panic",
  },
  {
    id: "host-load-cpu",
    section: "system",
    subTab: "host-load",
    label: "Host load: CPU load",
    keywords: "host load cpu load average per core busy processes refuse launches slow background governor threshold",
  },
  {
    id: "host-load-thermal",
    section: "system",
    subTab: "host-load",
    label: "Host load: heat",
    keywords: "host load thermal heat hot temperature throttle fan serious critical refuse launches slow background governor",
  },
  {
    id: "host-load-battery",
    section: "system",
    subTab: "host-load",
    label: "Host load: battery power",
    keywords: "host load battery power mains laptop unplugged save energy slow background governor",
  },
  {
    id: "host-load-disk",
    section: "system",
    subTab: "host-load",
    label: "Host load: free disk space",
    keywords: "host load disk space free full storage low gib refuse launches slow background governor threshold swap memory automatic floor",
  },
  {
    id: "host-load-disk-fill",
    section: "system",
    subTab: "host-load",
    label: "Host load: disk filling fast",
    keywords: "host load disk filling fast fill rate falling minutes until full projection coverage build output refuse launches slow background governor horizon",
  },
  {
    id: "host-load-disk-coverage",
    section: "system",
    subTab: "host-load",
    label: "Host load: coverage build headroom",
    keywords: "host load coverage build headroom cargo llvm-cov instrumented output free disk refuse command gate hook gib",
  },
  {
    id: "watch-scope",
    section: "system",
    subTab: "host-load",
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
    id: "manvi-steward",
    section: "agents",
    label: "Manvi system steward",
    keywords: "manvi steward monitor system stats periodic interval cloud local message agents slow critical throttle pace clean storage cargo cache disk memory pressure global repository override",
  },
  {
    id: "external-tools",
    section: "agents",
    label: "DevMap and Manvi",
    keywords: "devmap manvi install update cargo go checks harness code map cli binary toolchain",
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
    subTab: "releases",
    label: "Check for new releases",
    keywords: "update updates version release github network automatic",
  },
  {
    id: "update-betas",
    section: "updates",
    subTab: "releases",
    label: "Include beta releases",
    keywords: "update beta prerelease pre-release channel preview early release version",
  },
  {
    id: "workspace-chrome",
    section: "workspace",
    subTab: "layout",
    label: "Workspace layout & status bar widgets",
    keywords: "sidebar left right zen mode focus distraction free status bar widgets language cadence host load manvi palette shortcuts",
  },
  {
    id: "view-sections",
    section: "workspace",
    subTab: "views",
    label: "View order, sections & global surfaces",
    keywords: "reorder header tabs hide sections fleet agents tasks work remote code map insights pulse coverage health storage",
  },
  {
    id: "mods-manager",
    section: "workspace",
    subTab: "mods",
    label: "Installed mods & Safe Mode",
    keywords: "mods plugin extension safe mode css palette command slot sha256 consent enable install bundle",
  },
  {
    id: "terminal-dock",
    section: "terminal",
    label: "Terminal dock & default new tab",
    keywords: "terminal dock bottom right placement position launcher default new tab session type shell agent",
  },
  {
    id: "terminal-type",
    section: "terminal",
    label: "Terminal font size & scrollback",
    keywords: "terminal font size text scrollback rows lines buffer history shell agent session memory ram console output scroll back",
  },
  {
    id: "terminal-input",
    section: "terminal",
    label: "Terminal input & rendering",
    keywords: "terminal copy select selection auto copy clipboard xterm option alt meta keyboard layout smooth wheel scroll glide webgl gpu renderer hardware acceleration screen reader voiceover accessibility a11y prompt box composer dictation proofreading agent shell console",
  },
  {
    id: "profiles-presets",
    section: "workspace",
    subTab: "profiles",
    label: "Workspace presets",
    keywords: "preset presets full agentic pure git minimal workspace profile apply",
  },
  {
    id: "profiles-portable",
    section: "workspace",
    subTab: "profiles",
    label: "Portable profile export & import",
    keywords: "export import profile json tools.json backup restore portable share copy settings",
  },
  {
    id: "update-now",
    section: "updates",
    subTab: "releases",
    label: "Check now",
    keywords: "update manual check release version now",
  },
];

const LAYOUT_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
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
];

const VIEWS_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "hiddenViews",
  "hiddenSections",
  "hiddenSurfaces",
  "viewOrder",
];

const GRAPH_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "graphWidthMode",
  "graphRefScope",
  "showGraphAvatars",
  "showGithubAvatars",
];

const DIFF_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "diffLayout",
  "diffWordWrap",
  "diffSyntaxHighlight",
  "diffIgnoreWhitespace",
  "tabWidth",
];

const ANALYSIS_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "autoRunCoverage",
  "autoScanGithubAlerts",
];

const RELEASES_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "checkForUpdates",
  "includeBetaUpdates",
];

const SUPPORT_RESET_FIELDS: ReadonlyArray<keyof InterfacePrefs> = [
  "offerCrashReports",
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
  workspace: [...LAYOUT_RESET_FIELDS, ...VIEWS_RESET_FIELDS],
  git: [...GRAPH_RESET_FIELDS, ...DIFF_RESET_FIELDS, ...ANALYSIS_RESET_FIELDS],
  terminal: [
    "terminalDockPosition",
    "terminalFontSize",
    "terminalScrollback",
    "terminalAgentScrollback",
    "terminalLauncher",
    "terminalOptionAsMeta",
    "terminalCopyOnSelect",
    "terminalAgentComposer",
    "terminalSmoothWheel",
    "terminalGpu",
    "terminalScreenReader",
  ],
  updates: [...RELEASES_RESET_FIELDS, ...SUPPORT_RESET_FIELDS],
};

export const SUBTAB_RESET_FIELDS: Readonly<
  Record<string, ReadonlyArray<keyof InterfacePrefs>>
> = {
  "workspace:layout": LAYOUT_RESET_FIELDS,
  "workspace:views": VIEWS_RESET_FIELDS,
  "git:graph": GRAPH_RESET_FIELDS,
  "git:diff": DIFF_RESET_FIELDS,
  "git:analysis": ANALYSIS_RESET_FIELDS,
  "updates:releases": RELEASES_RESET_FIELDS,
  "updates:support": SUPPORT_RESET_FIELDS,
};

/**
 * Resolves the `InterfacePrefs` fields reset by "Reset section" for the active
 * category or sub-tab. Multi-domain categories scope to the active sub-tab so
 * resetting Layout does not clobber Views, and sub-tabs without `InterfacePrefs`
 * fields return `undefined`.
 */
export function resetFieldsFor(
  section: SettingsSectionId,
  subTab?: string,
): ReadonlyArray<keyof InterfacePrefs> | undefined {
  if (subTab !== undefined) {
    return SUBTAB_RESET_FIELDS[`${section}:${subTab}`];
  }
  return SECTION_RESET_FIELDS[section];
}

function isLayoutModified(prefs: InterfacePrefs): boolean {
  return (
    prefs.sidebarSide !== "left" ||
    prefs.zenMode ||
    prefs.statusBarMode !== "full" ||
    !prefs.statusBarWidgets.language ||
    !prefs.statusBarWidgets.cadence ||
    !prefs.statusBarWidgets.host_load ||
    !prefs.statusBarWidgets.manvi
  );
}

function isViewsModified(prefs: InterfacePrefs): boolean {
  return (
    prefs.hiddenViews.length > 0 ||
    prefs.hiddenSections.length > 0 ||
    prefs.hiddenSurfaces.length > 0 ||
    prefs.viewOrder.join(",") !== "work,mavi,code,history,insights"
  );
}

function isGraphModified(prefs: InterfacePrefs): boolean {
  return (
    prefs.graphWidthMode !== "balanced" ||
    prefs.graphRefScope !== "named" ||
    !prefs.showGraphAvatars ||
    !prefs.showGithubAvatars
  );
}

function isDiffModified(prefs: InterfacePrefs): boolean {
  return (
    prefs.diffLayout !== "unified" ||
    prefs.diffWordWrap ||
    !prefs.diffSyntaxHighlight ||
    prefs.diffIgnoreWhitespace ||
    prefs.tabWidth !== 4
  );
}

function isAnalysisModified(prefs: InterfacePrefs): boolean {
  return prefs.autoRunCoverage || !prefs.autoScanGithubAlerts;
}

export function isSectionModified(
  section: SettingsSectionId,
  prefs: InterfacePrefs,
  subTab?: string,
): boolean {
  switch (section) {
    case "workspace":
      if (subTab === "layout") return isLayoutModified(prefs);
      if (subTab === "views") return isViewsModified(prefs);
      if (subTab !== undefined) return false;
      return isLayoutModified(prefs) || isViewsModified(prefs);
    case "git":
      if (subTab === "graph") return isGraphModified(prefs);
      if (subTab === "diff") return isDiffModified(prefs);
      if (subTab === "analysis") return isAnalysisModified(prefs);
      if (subTab !== undefined) return false;
      return isGraphModified(prefs) || isDiffModified(prefs) || isAnalysisModified(prefs);
    case "terminal":
      return prefs.terminalDockPosition !== "bottom" || !prefs.terminalGpu;
    case "appearance":
      return (
        prefs.accent !== "blue" ||
        prefs.customAccent !== "" ||
        prefs.uiFontScale !== 1 ||
        prefs.density !== "comfortable" ||
        prefs.backdrop !== "none" ||
        prefs.customTheme !== null
      );
    case "updates":
      if (subTab === "releases") return prefs.checkForUpdates || prefs.includeBetaUpdates;
      if (subTab === "support") return !prefs.offerCrashReports;
      if (subTab !== undefined) return false;
      return prefs.checkForUpdates || prefs.includeBetaUpdates || !prefs.offerCrashReports;
    default:
      return false;
  }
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
  /** Matching sub-tab ids per multi-domain section, in declaration order. */
  readonly subTabsBySection: Readonly<Partial<Record<SettingsSectionId, readonly string[]>>>;
  /** Control ids to keep; empty and `all: false` means "nothing matched". */
  readonly settings: readonly string[];
}

function collectSubTabsBySection(
  entries: readonly SettingEntry[],
): Partial<Record<SettingsSectionId, readonly string[]>> {
  const bySection = new Map<SettingsSectionId, Set<string>>();
  for (const entry of entries) {
    if (!entry.subTab) continue;
    let set = bySection.get(entry.section);
    if (!set) {
      set = new Set<string>();
      bySection.set(entry.section, set);
    }
    set.add(entry.subTab);
  }
  const out: Partial<Record<SettingsSectionId, readonly string[]>> = {};
  for (const section of SETTINGS_SECTIONS) {
    if (!section.subTabs?.length) continue;
    const matched = bySection.get(section.id);
    if (!matched) continue;
    const ordered = section.subTabs.filter((tab) => matched.has(tab.id)).map((tab) => tab.id);
    if (ordered.length > 0) out[section.id] = ordered;
  }
  return out;
}

/**
 * Filters the catalog by every term in `query`.
 *
 * Terms are ANDed so a second word narrows rather than widens, which is what
 * typing more of a phrase is meant to do. A section or sub-tab whose own name
 * matches keeps all of its supported controls: searching "graph" should show
 * the Commit graph sub-tab intact, not just the rows with "graph" in their label.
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
      subTabsBySection: collectSubTabsBySection(supported),
      settings: supported.map((entry) => entry.id),
    };
  }

  const sectionText = new Map<SettingsSectionId, string>(
    SETTINGS_SECTIONS.map((entry) => [
      entry.id,
      `${entry.label} ${entry.summary}`.toLowerCase(),
    ]),
  );
  const subTabText = new Map<string, string>();
  const wholeSubTabs = new Set<string>();
  for (const section of SETTINGS_SECTIONS) {
    for (const sub of section.subTabs ?? []) {
      const key = `${section.id}:${sub.id}`;
      const text = `${sub.label} ${sub.id}`.toLowerCase();
      subTabText.set(key, text);
      if (words.every((word) => text.includes(word))) {
        wholeSubTabs.add(key);
      }
    }
  }
  const wholeSections = new Set<SettingsSectionId>(
    SETTINGS_SECTIONS.filter((entry) =>
      words.every((word) => (sectionText.get(entry.id) ?? "").includes(word)),
    ).map((entry) => entry.id),
  );

  const settings = supported.filter((entry) => {
    if (wholeSections.has(entry.section)) return true;
    const subKey = entry.subTab ? `${entry.section}:${entry.subTab}` : null;
    if (subKey && wholeSubTabs.has(subKey)) return true;
    const haystack =
      `${entry.label} ${entry.keywords} ${sectionText.get(entry.section) ?? ""} ${subKey ? (subTabText.get(subKey) ?? "") : ""}`.toLowerCase();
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
    subTabsBySection: collectSubTabsBySection(settings),
    settings: settings.map((entry) => entry.id),
  };
}
