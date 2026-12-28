// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { ScanResult } from "../ai/scan";
import { extractLocalModels, isUsableLocalModel } from "./localModels";
import { canResumeConversation, providerLabel, supportsLiveModelSwitch, takesAttachments } from "./providers";
import { buildAgentModelOptions } from "./composerTriggers";
import { backendOf, readThreadRecords, THREADS_STORAGE_KEY } from "./threads";

describe("localModels and Manvi provider helpers", () => {
  it("filters embedding-only models when capabilities are known and deduplicates IDs", () => {
    const scan: ScanResult = {
      scanned: 2,
      capabilities: true,
      servers: [
        {
          base_url: "http://127.0.0.1:11434",
          runtime: "ollama",
          version: "0.6.0",
          models: [
            {
              id: "qwen2.5-coder:7b",
              context_window: 32768,
              context_window_source: "ollama",
              implausible_window: 0,
              capabilities_known: true,
              supports_tools: true,
              supports_reasoning: false,
              supports_vision: false,
              supports_completion: true,
            },
            {
              id: "nomic-embed-text:latest",
              context_window: 8192,
              context_window_source: "ollama",
              implausible_window: 0,
              capabilities_known: true,
              supports_tools: false,
              supports_reasoning: false,
              supports_vision: false,
              supports_completion: false,
            },
            {
              id: "llama3.3:70b",
              context_window: 0,
              context_window_source: "unknown",
              implausible_window: 0,
              capabilities_known: false,
              supports_tools: false,
              supports_reasoning: false,
              supports_vision: false,
              supports_completion: false,
            },
          ],
        },
        {
          base_url: "http://127.0.0.1:1234",
          runtime: "lmstudio",
          version: "",
          models: [
            {
              id: "qwen2.5-coder:7b",
              context_window: 32768,
              context_window_source: "lmstudio",
              implausible_window: 0,
              capabilities_known: true,
              supports_tools: true,
              supports_reasoning: false,
              supports_vision: false,
              supports_completion: true,
            },
          ],
        },
      ],
    };

    expect(isUsableLocalModel(scan.servers[0].models[0])).toBe(true);
    expect(isUsableLocalModel(scan.servers[0].models[1])).toBe(false);
    expect(isUsableLocalModel(scan.servers[0].models[2])).toBe(true);
    expect(extractLocalModels(scan)).toEqual([
      { id: "qwen2.5-coder:7b", label: null },
      { id: "llama3.3:70b", label: null },
    ]);
  });

  it("exposes Manvi local provider metadata and live model switch capabilities", () => {
    expect(providerLabel("manvi", null)).toBe("Manvi local");
    expect(supportsLiveModelSwitch("claude")).toBe(true);
    expect(supportsLiveModelSwitch("codex")).toBe(true);
    expect(supportsLiveModelSwitch("manvi")).toBe(true);
    expect(supportsLiveModelSwitch("acp")).toBe(false);
    expect(canResumeConversation("claude")).toBe(true);
    expect(canResumeConversation("codex")).toBe(true);
    expect(canResumeConversation("manvi")).toBe(false);
    expect(takesAttachments("manvi")).toBe(false);
  });

  it("includes Manvi local default and discovered models in & trigger options", () => {
    const opts = buildAgentModelOptions({
      codex: [{ id: "o3", label: null }],
      manvi: [{ id: "qwen2.5-coder:7b", label: null }],
    });
    expect(opts.some((o) => o.id === "manvi" && o.agent === "manvi" && o.isAgentDefault)).toBe(true);
    expect(opts.some((o) => o.id === "manvi:qwen2.5-coder:7b" && o.model === "qwen2.5-coder:7b")).toBe(true);
    expect(opts.some((o) => o.id === "codex:o3" && o.model === "o3")).toBe(true);
  });

  it("parses manvi ThreadRecords and preserves missing-backend backward compatibility as claude", () => {
    const raw = JSON.stringify([
      {
        key: "t-legacy",
        sessionId: null,
        title: "Legacy Claude",
        target: { kind: "local", root: "/tmp/repo" },
        mode: "ask",
        model: "sonnet",
        conversationId: null,
        createdAt: 1,
        lastActivityAt: 1,
        seenAt: 1,
        movedToTerminalAt: null,
      },
      {
        key: "t-manvi",
        sessionId: null,
        title: "Local Manvi",
        backend: "manvi",
        target: { kind: "local", root: "/tmp/repo" },
        mode: "ask",
        model: "qwen2.5-coder:7b",
        conversationId: null,
        createdAt: 2,
        lastActivityAt: 2,
        seenAt: 2,
        movedToTerminalAt: null,
      },
    ]);
    const storage = {
      getItem: (k: string) => (k === THREADS_STORAGE_KEY ? raw : null),
      setItem: () => {},
    };
    const records = readThreadRecords(storage);
    expect(records).toHaveLength(2);
    expect(backendOf(records[0])).toBe("claude");
    expect(records[0].backend).toBeUndefined();
    expect(backendOf(records[1])).toBe("manvi");
    expect(records[1].backend).toBe("manvi");
  });
});
