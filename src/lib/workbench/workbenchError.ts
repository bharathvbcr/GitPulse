export interface WorkbenchError {
  readonly code: string;
  message: string;
}

export class WorkbenchError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

export function explainError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error && typeof error.message === "string") return error.message;
  return typeof error === "string" ? error : "Task storage is unavailable. Try again.";
}
