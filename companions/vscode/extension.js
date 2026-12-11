// Minimal VS Code MCP Server Definition Provider for Waylode.
// Discovers `waylode-mcp` on PATH (or ~/.local/bin/waylode-mcp) with progressive
// tool discovery enabled by default.

const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vscode = require("vscode");

function resolveWaylodeMcpCommand() {
  const localBin = path.join(
    os.homedir(),
    ".local",
    "bin",
    process.platform === "win32" ? "waylode-mcp.exe" : "waylode-mcp",
  );
  if (fs.existsSync(localBin)) {
    return localBin;
  }
  return "waylode-mcp";
}

function activate(context) {
  if (!vscode.lm || typeof vscode.lm.registerMcpServerDefinitionProvider !== "function") {
    return;
  }
  const disposable = vscode.lm.registerMcpServerDefinitionProvider("waylode.mcp", {
    provideMcpServerDefinitions() {
      return [
        new vscode.McpStdioServerDefinition("Waylode", resolveWaylodeMcpCommand(), [], {
          WAYLODE_MCP_PROGRESSIVE: "1",
          WAYLODE_MCP_PROFILE: "core",
        }),
      ];
    },
  });
  context.subscriptions.push(disposable);
}

function deactivate() {}

module.exports = { activate, deactivate };
