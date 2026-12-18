/**
 * Documented one-liners for DevCouncil components and Manvi.
 *
 * Native Go/Rust binaries only — there is no uv / Python install path.
 * The in-app ladder installs `devmap` or `manvi`; this module also powers the
 * bulk / selective Terminal and Copy command paths in the setup wizard.
 */
import type { InstallRung } from "./externalTools";

export const PUBLIC_DEVCOUNCIL_GIT = "https://github.com/bharathvbcr/DevCouncil.git";
export const PUBLIC_MANVI_GIT = "https://github.com/bharathvbcr/Manvi.git";
export const MANVI_GO_INSTALL_LATEST =
  "go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@latest";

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

export type HostOsKey = "macos" | "linux" | "windows";

const MACOS_PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via rustup without modifying shell rc files.",
    command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. On macOS, install Xcode Command Line Tools.",
    command: "xcode-select --install",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go (matching go.mod) via Homebrew or go.dev/dl/.",
    command: "brew install go",
  },
  curl: {
    label: "curl",
    installHint: "Required only when fetching prebuilt GitHub release archives.",
  },
};

const LINUX_PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via rustup without modifying shell rc files.",
    command: "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. Install build-essential or gcc.",
    command: "sudo apt-get install -y build-essential",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go via your distro package manager (or official tarball from go.dev/dl/).",
    command: "sudo apt-get install -y golang-go",
  },
  bwrap: {
    label: "Bubblewrap (bwrap)",
    installHint: "Required for Linux process sandbox isolation.",
    command: "sudo apt-get install -y bubblewrap",
  },
  curl: {
    label: "curl",
    installHint: "Required when fetching prebuilt GitHub release archives or rustup.",
    command: "sudo apt-get install -y curl",
  },
};

const WINDOWS_PREREQ_REMEDIATION: Record<string, PrereqRemediation> = {
  cargo: {
    label: "Rust / Cargo",
    installHint: "Install Rust & Cargo via winget or rustup.rs.",
    command: "winget install --id Rustlang.Rustup -e --source winget",
  },
  c_compiler: {
    label: "C compiler",
    installHint: "Required to compile tree-sitter grammars for DevMap. Install LLVM or Visual Studio Build Tools.",
    command: "winget install --id LLVM.LLVM -e --source winget",
  },
  go: {
    label: "Go toolchain",
    installHint: "Install Go via winget or go.dev/dl/.",
    command: "winget install --id GoLang.Go -e --source winget",
  },
  curl: {
    label: "curl",
    installHint: "Required only when fetching prebuilt GitHub release archives.",
  },
};

export const PREREQ_REMEDIATION_BY_OS: Record<HostOsKey, Record<string, PrereqRemediation>> = {
  macos: MACOS_PREREQ_REMEDIATION,
  linux: LINUX_PREREQ_REMEDIATION,
  windows: WINDOWS_PREREQ_REMEDIATION,
};

/** Default remediation table (macOS-oriented for backward compatibility). */
export const PREREQ_REMEDIATION: Record<string, PrereqRemediation> = MACOS_PREREQ_REMEDIATION;

/** Look up OS-appropriate prerequisite remediation copy and fallback command. */
export function getPrereqRemediation(
  name: string,
  os?: string | null,
): PrereqRemediation | undefined {
  const key: HostOsKey =
    os === "linux" ? "linux" : os === "windows" ? "windows" : "macos";
  return PREREQ_REMEDIATION_BY_OS[key][name] ?? PREREQ_REMEDIATION[name];
}

export const RUNG_LABELS: Record<InstallRung, { title: string; detail: string }> = {
  already_on_path: {
    title: "Already installed",
    detail: "Resolved from environment override, saved config, or PATH",
  },
  prebuilt_release: {
    title: "Prebuilt release",
    detail: "Checksum-verified archive downloaded into Waylode's bin folder",
  },
  toolchain_remote: {
    title: "Install via toolchain",
    detail: "Builds the pinned commit directly with Cargo or Go (no clone needed)",
  },
  local_checkout: {
    title: "Build from local checkout",
    detail: "Builds from a sibling or chosen local repository clone",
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

const REMOTE_DEVMAP = `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --locked --force devmap-cli`;
const REMOTE_DCSTORE = `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --locked --force --bin dcstore dc-store`;
const REMOTE_DCVERIFY = `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --locked --force --bin dcverify dc-verify`;
const REMOTE_DCGREP = `cargo install --git ${PUBLIC_DEVCOUNCIL_GIT} --locked --force --bin dcgrep dc-grep`;

function remoteChain(preset: Exclude<DevcouncilPreset, "all">): string {
  if (preset === "devmap") return REMOTE_DEVMAP;
  return [REMOTE_DEVMAP, REMOTE_DCSTORE, REMOTE_DCVERIFY, REMOTE_DCGREP].join(" && ");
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
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    const installScript = quoteUnix(joinUnix(checkout, "scripts", "install.sh"));
    if (input.preset === "all") {
      return {
        command: `bash ${installScript}`,
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    if (input.preset === "analysis") {
      return {
        command: `bash ${installScript} analysis`,
        label,
        timeoutSecs,
        runnable: true,
      };
    }
    return {
      command: `bash ${installScript} --only=devmap`,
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
    return {
      command: `powershell -NoProfile -Command ${quoteWin(chain.replace(/ && /g, "; "))}`,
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
      command: `go -C ${quoted} install ./cmd/manvi`,
      label: "Install Manvi from local checkout",
      timeoutSecs,
      runnable: true,
    };
  }

  return {
    command: MANVI_GO_INSTALL_LATEST,
    label: "Install Manvi via Go",
    timeoutSecs,
    runnable: true,
  };
}
