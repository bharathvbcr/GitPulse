// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Documented one-liners for DevCouncil components and Manvi.
 *
 * Native Go/Rust binaries only — there is no uv / Python install path.
 * The in-app ladder installs `devmap` or `manvi`; this module also powers the
 * bulk / selective Terminal and Copy command paths in the setup wizard.
 */
import { devmap_rev, manvi_rev } from "../../../sidecar-pins.json";
import type { HostOS } from "../platform";
import type { InstallRung } from "./externalTools";

export const PUBLIC_DEVCOUNCIL_GIT = "https://github.com/bharathvbcr/DevCouncil.git";
export const PUBLIC_MANVI_GIT = "https://github.com/bharathvbcr/Manvi.git";
/**
 * Remote installs build the revisions this app was built against. The newest
 * DevCouncil can write a code map this build cannot read. `sidecar-pins.json`
 * is the file `src-tauri/build.rs` compiles its own pins from.
 */
export const MANVI_GO_INSTALL =
  `go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@${manvi_rev}`;

/**
 * What a Manvi checkout installs: `manvi`, and the launcher that pairs a Claude
 * key with its workspace. `go install` refuses every package when a plain path
 * is missing, but only warns when a `...` pattern matches nothing, so a checkout
 * from before the launcher still installs `manvi`.
 */
const MANVI_PACKAGES = ["./cmd/manvi", "./cmd/anthropic-account..."];

/** Wall-clock budget matching the in-app install deadline (20 minutes). */
export const INSTALL_TIMEOUT_SECS = 1200;

export type DevcouncilPreset = "devmap" | "analysis" | "all";

export const DEVCOUNCIL_PRESETS: {
  id: DevcouncilPreset;
  label: string;
  detail: string;
}[] = [
  {
    id: "devmap",
    label: "Code map only (DevMap)",
    detail: "Standalone code-intelligence CLI. Waylode Map needs only this.",
  },
  {
    id: "analysis",
    label: "Analysis suite",
    detail: "DevMap, dcstore, dcverify and dcgrep commands (recommended for Manvi).",
  },
  {
    id: "all",
    label: "Full DevCouncil",
    detail: "Go host (devcouncil / dev) plus the analysis suite (local checkout required).",
  },
];

export interface InstallCommandInput {
  preset: DevcouncilPreset;
  /** Absolute DevCouncil checkout, when Waylode has detected one. */
  sourceCheckout: string | null;
  windows?: boolean;
}

export interface ManviInstallCommandInput {
  /** Absolute Manvi checkout, when Waylode has detected one. */
  sourceCheckout: string | null;
  windows?: boolean;
}

export interface InstallCommand {
  command: string;
  /**
   * Direct argv for `cmd_terminal_run`, bypassing POSIX `tokenizeCommand`.
   * Preserves Windows paths containing apostrophes that PowerShell
   * single-quoting escapes as `''`.
   */
  argv?: string[];
  label: string;
  timeoutSecs: number;
  /** True when the command is a single argv-runnable line (Console can run it). */
  runnable: boolean;
  /** Clarification shown when no single terminal command applies or extra steps are required. */
  note?: string;
}

export interface PrereqRemediation {
  label: string;
  installHint: string;
  command?: string;
}

export const PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via rustup, then restart Waylode so PATH refreshes.",
    command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. On macOS, install Xcode Command Line Tools.",
    command: "xcode-select --install",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go (matching go.mod) via Homebrew or go.dev/dl/, then reopen Waylode.",
    command: "brew install go",
  },
  curl: {
    label: "curl",
    installHint: "Required only when fetching prebuilt GitHub release archives.",
  },
};

export const WINDOWS_PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via winget or rustup-init.exe, then reopen Waylode so PATH refreshes.",
    command: "winget install --id Rustlang.Rustup -e",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. Install Visual Studio Build Tools (Desktop development with C++).",
    command: "winget install --id Microsoft.VisualStudio.2022.BuildTools -e",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go (matching go.mod) via winget or go.dev/dl/, then reopen Waylode.",
    command: "winget install --id GoLang.Go -e",
  },
  curl: {
    label: "curl",
    installHint: "Ships with Windows 10/11 (curl.exe); required only when fetching prebuilt GitHub release archives.",
  },
};

export const LINUX_PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via rustup, then restart Waylode so PATH refreshes.",
    command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. Install build-essential (Debian/Ubuntu) or gcc.",
    command: "sudo apt-get update && sudo apt-get install -y build-essential",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go (matching go.mod) via your package manager or go.dev/dl/, then reopen Waylode.",
    command: "sudo apt-get update && sudo apt-get install -y golang-go",
  },
  curl: {
    label: "curl",
    installHint: "Required only when fetching prebuilt GitHub release archives.",
    command: "sudo apt-get update && sudo apt-get install -y curl",
  },
};

/** Returns OS-appropriate prerequisite remediation hints and copyable commands. */
export function prereqRemediationFor(os: HostOS): Record<string, PrereqRemediation> {
  if (os === "windows") return WINDOWS_PREREQ_REMEDIATION;
  if (os === "linux") return LINUX_PREREQ_REMEDIATION;
  return PREREQ_REMEDIATION;
}

export const RUNG_LABELS: Record<InstallRung, { title: string; detail: string }> = {
  already_on_path: {
    title: "Already installed",
    detail: "Resolved from environment override, saved config, or PATH",
  },
  prebuilt_release: {
    title: "Prebuilt release",
    detail: "Checksum-verified archive pinned in waylode-dist-manifest.json and downloaded into Waylode's bin folder",
  },
  local_checkout: {
    title: "Build from local checkout",
    detail:
      "Builds from the source folder you set. If none is set, clone one in the Source step, or set WAYLODE_DEVCOUNCIL_ROOT or WAYLODE_MANVI_ROOT to its folder. Waylode itself has to see the variable: on macOS, an app started from the Dock does not see one from a shell profile",
  },
};

export interface QuickCheckCommand {
  label: string;
  command: string;
  detail: string;
}

export const DEVCOUNCIL_NEXT_STEPS: QuickCheckCommand[] = [
  {
    label: "Verify binary & schema",
    command: "devmap doctor --json",
    detail: "Prints store schema compatibility and checks PATH shadowing.",
  },
  {
    label: "Index a repository",
    command: "devmap build --manifest",
    detail: "Builds the SQLite code map and its overview file.",
  },
  {
    label: "Preview agent MCP wiring",
    command: "devmap integrate claude --dry-run",
    detail: "Inspect what Claude Code / Cursor / Codex integration would write.",
  },
];

export const MANVI_NEXT_STEPS: QuickCheckCommand[] = [
  {
    label: "Inspect configuration & gates",
    command: "manvi doctor",
    detail: "Verifies dcstore, dcverify, dcgrep, DevMap, and provider readiness.",
  },
  {
    label: "Switch all apps to local models",
    command: "manvi local && manvi use local",
    detail: "Finds Ollama/LM Studio/vLLM/llama.cpp and persists local mode.",
  },
  {
    label: "Switch all apps to Claude API",
    command: "manvi use cloud",
    detail: "Configures Manvi to use Anthropic via your configured key.",
  },
];

function quoteUnix(path: string): string {
  return `'${path.replace(/'/g, `'\\''`)}'`;
}

function quoteWin(path: string): string {
  return `'${path.replace(/'/g, "''")}'`;
}

function joinUnix(root: string, ...parts: string[]): string {
  return [root.replace(/\/+$/, ""), ...parts].join("/");
}

function joinWin(root: string, ...parts: string[]): string {
  return [root.replace(/[\\/]+$/, ""), ...parts].join("\\");
}

function unsafePath(path: string): boolean {
  return /[\0\n\r]/.test(path);
}

const CARGO_INSTALL_DEVCOUNCIL =
  `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --rev ${devmap_rev} --locked --force`;
const REMOTE_DEVMAP = `${CARGO_INSTALL_DEVCOUNCIL} devmap-cli`;
const REMOTE_DCSTORE = `${CARGO_INSTALL_DEVCOUNCIL} --bin dcstore dc-store`;
const REMOTE_DCVERIFY = `${CARGO_INSTALL_DEVCOUNCIL} --bin dcverify dc-verify`;
const REMOTE_DCGREP = `${CARGO_INSTALL_DEVCOUNCIL} --bin dcgrep dc-grep`;

function remoteCommands(preset: Exclude<DevcouncilPreset, "all">): string[] {
  if (preset === "devmap") return [REMOTE_DEVMAP];
  return [REMOTE_DEVMAP, REMOTE_DCSTORE, REMOTE_DCVERIFY, REMOTE_DCGREP];
}

function remoteChain(preset: Exclude<DevcouncilPreset, "all">): string {
  return remoteCommands(preset).join(" && ");
}

function windowsPowerShellChain(commands: string[]): string {
  return [
    "$ErrorActionPreference = 'Stop'",
    ...commands.map((cmd) => `${cmd}; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }`),
  ].join("; ");
}

export function buildDevcouncilInstallCommand(input: InstallCommandInput): InstallCommand {
  const windows = input.windows ?? false;
  const timeoutSecs = INSTALL_TIMEOUT_SECS;
  const label =
    input.preset === "devmap"
      ? "Install the code map (DevMap)"
      : input.preset === "analysis"
        ? "Install analysis suite"
        : "Install DevCouncil";

  const checkout = input.sourceCheckout?.trim() || null;
  if (checkout && unsafePath(checkout)) {
    return { command: "", label, timeoutSecs, runnable: false };
  }
  if (checkout) {
    if (windows) {
      const script = joinWin(checkout, "scripts", "install.ps1");
      const components =
        input.preset === "devmap"
          ? "devmap"
          : input.preset === "analysis"
            ? "analysis"
            : "all";
      return {
        command: `powershell -NoProfile -File ${quoteWin(script)} -Components ${components}`,
        argv: ["powershell", "-NoProfile", "-File", script, "-Components", components],
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    const installScriptPath = joinUnix(checkout, "scripts", "install.sh");
    const installScript = quoteUnix(installScriptPath);
    if (input.preset === "all") {
      return {
        command: `bash ${installScript}`,
        argv: ["bash", installScriptPath],
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    if (input.preset === "analysis") {
      return {
        command: `bash ${installScript} analysis`,
        argv: ["bash", installScriptPath, "analysis"],
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    return {
      command: `bash ${installScript} --only=devmap`,
      argv: ["bash", installScriptPath, "--only=devmap"],
      label,
      timeoutSecs,
      runnable: true,
    };
  }

  if (input.preset === "all") {
    return {
      command: "",
      label,
      timeoutSecs,
      runnable: false,
      note: "The DevCouncil Go host links Gusset via cgo and installs only from a local checkout (with Gusset beside it). Clone DevCouncil in the Source step, or choose Analysis suite / Code map only.",
    };
  }

  const chain = remoteChain(input.preset);
  if (windows) {
    const psScript = windowsPowerShellChain(remoteCommands(input.preset));
    return {
      command: `powershell -NoProfile -Command ${quoteWin(psScript)}`,
      argv: ["powershell", "-NoProfile", "-Command", psScript],
      label,
      timeoutSecs,
      runnable: true,
    };
  }
  if (input.preset === "devmap") {
    return { command: chain, label, timeoutSecs, runnable: true };
  }
  return {
    command: `bash -c ${quoteUnix(chain)}`,
    argv: ["bash", "-c", chain],
    label,
    timeoutSecs,
    runnable: true,
  };
}

export function buildManviInstallCommand(input: ManviInstallCommandInput): InstallCommand {
  const windows = input.windows ?? false;
  const timeoutSecs = INSTALL_TIMEOUT_SECS;
  const checkout = input.sourceCheckout?.trim() || null;

  if (checkout && unsafePath(checkout)) {
    return {
      command: "",
      label: "Install Manvi",
      timeoutSecs,
      runnable: false,
    };
  }

  if (checkout) {
    const moduleDir = windows ? joinWin(checkout, "manvi") : joinUnix(checkout, "manvi");
    const quoted = windows ? quoteWin(moduleDir) : quoteUnix(moduleDir);
    return {
      command: `go -C ${quoted} install ${MANVI_PACKAGES.join(" ")}`,
      argv: ["go", "-C", moduleDir, "install", ...MANVI_PACKAGES],
      label: "Install Manvi from local checkout",
      timeoutSecs,
      runnable: true,
    };
  }

  return {
    command: MANVI_GO_INSTALL,
    label: "Install Manvi via Go",
    timeoutSecs,
    runnable: true,
  };
}
