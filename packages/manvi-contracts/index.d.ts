export interface ServeOpsField {
  type: string;
  required: boolean;
  fields?: Record<string, ServeOpsField>;
  items?: ServeOpsField;
}

export interface ServeOpsSchema {
  protocol: number;
  ops: { always: string[]; optional: string[] };
  types: Record<string, ServeOpsField>;
}

export declare const SERVE_OPS_SCHEMA_PATH: string;
export declare function readServeOpsSchemaText(): string;
export declare function readServeOpsSchema(): ServeOpsSchema;
