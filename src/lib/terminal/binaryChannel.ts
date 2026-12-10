import { invoke } from "@tauri-apps/api/core";

/**
 * Header size in bytes for each packed frame returned by
 * `cmd_terminal_fetch_channel_frame`:
 * `[u32_le callback_id][u32_le index][u32_le byte_len]`.
 */
export const BINARY_FRAME_HEADER_BYTES = 12;

export interface BinaryChannelFrame {
  callbackId: number;
  index: number;
  payload: ArrayBuffer;
}

interface TauriInternalsLike {
  runCallback?: (id: number, data: { message: ArrayBuffer; index: number }) => void;
}

interface WaylodeChannelWindow {
  __TAURI_INTERNALS__?: TauriInternalsLike;
  __WAYLODE_DRAIN_CHANNELS__?: () => void;
}

/**
 * Unpacks a binary batch returned by `cmd_terminal_fetch_channel_frame` into
 * ordered `(callbackId, index, payload)` frames without JSON deserialization.
 */
export function unpackBinaryChannelFrames(buffer: ArrayBuffer): BinaryChannelFrame[] {
  const bytes = new Uint8Array(buffer);
  const view = new DataView(buffer);
  const frames: BinaryChannelFrame[] = [];
  let offset = 0;

  while (offset + BINARY_FRAME_HEADER_BYTES <= bytes.byteLength) {
    const callbackId = view.getUint32(offset, true);
    const index = view.getUint32(offset + 4, true);
    const byteLen = view.getUint32(offset + 8, true);
    offset += BINARY_FRAME_HEADER_BYTES;
    if (offset + byteLen > bytes.byteLength) {
      break;
    }
    // Slice produces a tight ArrayBuffer for Tauri's Channel.onmessage contract.
    const payload = buffer.slice(offset, offset + byteLen);
    offset += byteLen;
    frames.push({ callbackId, index, payload });
  }

  return frames;
}

/**
 * Creates a coalesced async drainer bound to a fetcher and callback dispatcher.
 * Separated from `window` so Node/Vitest tests can verify ordering and coalescing.
 */
export function createBinaryChannelDrainer(
  fetchBatch: () => Promise<ArrayBuffer>,
  dispatch: (callbackId: number, payload: ArrayBuffer, index: number) => void,
): () => void {
  let inFlight = false;
  let pending = false;

  const drain = async (): Promise<void> => {
    if (inFlight) {
      pending = true;
      return;
    }
    inFlight = true;
    try {
      do {
        pending = false;
        while (true) {
          const batch = await fetchBatch();
          if (!batch || batch.byteLength === 0) {
            break;
          }
          const frames = unpackBinaryChannelFrames(batch);
          for (const frame of frames) {
            dispatch(frame.callbackId, frame.payload, frame.index);
          }
        }
      } while (pending);
    } catch (error) {
      console.error("[terminal/binaryChannel] drain failed:", error);
    } finally {
      inFlight = false;
    }
  };

  return () => {
    void drain();
  };
}

let installed = false;

/**
 * Installs `window.__WAYLODE_DRAIN_CHANNELS__` so Rust's
 * `binary_channel_interceptor` can wake the webview with a single tiny eval and
 * pull all queued raw PTY frames in binary `ArrayBuffer` batches.
 */
export function installBinaryChannelDrain(): void {
  if (installed || typeof window === "undefined") {
    return;
  }
  installed = true;
  const win = window as unknown as WaylodeChannelWindow;
  const trigger = createBinaryChannelDrainer(
    () => invoke<ArrayBuffer>("cmd_terminal_fetch_channel_frame"),
    (callbackId, payload, index) => {
      win.__TAURI_INTERNALS__?.runCallback?.(callbackId, {
        message: payload,
        index,
      });
    },
  );
  win.__WAYLODE_DRAIN_CHANNELS__ = trigger;
  // Drain any frames queued before module initialization completed.
  if (win.__TAURI_INTERNALS__?.runCallback) {
    trigger();
  }
}
