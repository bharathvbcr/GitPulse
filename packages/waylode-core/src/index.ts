export * from "./protocol/types";
export * from "./protocol/workspaceStream";
export * from "./agents/paths";
export * from "./agents/vocabulary";
export * from "./agents/capabilities";
export * from "./agents/plane";
export * from "./diff/wordDiff";
export * from "./client/ControlPlaneClient";

// Both the wire protocol and the agent plane define a `ProbeGap`. The root
// entry keeps the agent-plane shape it has always exported; the wire shape
// (snake_case, with `id`) is available from `@waylode/core/protocol`.
export type { ProbeGap } from "./agents/plane";
