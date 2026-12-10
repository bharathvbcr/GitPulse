//! Where one session's output goes.
//!
//! Output used to be a global `terminal-output` event: every chunk base64
//! encoded, wrapped in JSON, spliced into a generated script and evaluated in
//! every webview, whichever tab it was for. A session now owns an
//! [`OutputSink`], and a view that shows it hands over a per-session
//! `tauri::ipc::Channel` of raw bytes when it spawns or takes the session over
//! (`cmd_terminal_spawn`, `cmd_terminal_attach`, `cmd_workbench_launch_terminal`).
//!
//! What a channel does with a message is the framework's (`ipc/channel.rs`):
//! a message of 1024 bytes or more is queued and fetched by the page, so it
//! costs one small script plus one fetch and carries no base64; a shorter one
//! is evaluated as a JSON array of numbers. Messages are numbered, and the page
//! delivers them in order whatever order their fetches finish in.
//!
//! The sink is replaceable (a page that was reloaded, or a task terminal taken
//! over by the next view) and the reader always sends to the current one.
#[cfg(feature = "gui")]
use super::TerminalOutputPayload;
#[cfg(feature = "gui")]
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
#[cfg(feature = "gui")]
use base64::Engine;
#[cfg(feature = "gui")]
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(feature = "gui")]
use tauri::ipc::{CallbackFn, Channel, InvokeResponseBody};
#[cfg(feature = "gui")]
use tauri::{AppHandle, Emitter, Manager, Webview};

/// A view's channel for one session's output: raw bytes, then one marker.
#[cfg(feature = "gui")]
pub type OutputChannel = Channel<InvokeResponseBody>;

/// The message a channel carries after a session's last byte, before its exit
/// event. A page delivers channel messages in order, but an exit is an event
/// and overtakes bytes still being fetched; the marker tells the page every
/// byte has arrived, so it can hold the exit until then.
pub const END_OF_OUTPUT: &str = "\"end\"";

type SendFn = dyn Fn(&str, Frame<'_>) -> Result<(), String> + Send + Sync;

enum Frame<'a> {
    Bytes(&'a [u8]),
    End,
}

/// Where a session's reader sends what the program printed.
#[derive(Clone)]
pub struct OutputSink {
    send: Arc<SendFn>,
    /// Whether what this sink is sent reaches a terminal that answers the
    /// program's queries (a cursor-position request): a view's channel, or the
    /// terminal host's link to the app that holds the views. A sink nobody
    /// renders (an orchestrated child's discard, an in-process listener)
    /// leaves the reader to answer (see `cursor_query`).
    answers_queries: bool,
}

impl OutputSink {
    /// The page's channel, which is how a view receives output.
    #[cfg(feature = "gui")]
    pub fn channel(channel: OutputChannel) -> Self {
        Self {
            send: Arc::new(move |_, frame| {
                let body = match frame {
                    Frame::Bytes(data) => InvokeResponseBody::Raw(data.to_vec()),
                    Frame::End => InvokeResponseBody::Json(END_OF_OUTPUT.into()),
                };
                channel.send(body).map_err(|error| error.to_string())
            }),
            answers_queries: true,
        }
    }

    /// Re-emits each chunk as a `terminal-output` event
    /// `{id, data_b64, bytes}`, for a listener in this process: the tests and
    /// benches that count what a session sends. No view is attached through
    /// this; the end marker is not an event.
    #[doc(hidden)]
    #[cfg(feature = "gui")]
    pub fn events<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        let app = app.clone();
        Self {
            send: Arc::new(move |id, frame| match frame {
                Frame::Bytes(data) => app
                    .emit(
                        "terminal-output",
                        TerminalOutputPayload {
                            id: id.to_owned(),
                            data_b64: BASE64_STANDARD.encode(data),
                            bytes: data.len(),
                        },
                    )
                    .map_err(|error| error.to_string()),
                Frame::End => Ok(()),
            }),
            answers_queries: false,
        }
    }

    /// A sink over any transport: `send(session, Some(bytes))` for output and
    /// `send(session, None)` for the end marker. The terminal host's sink,
    /// which frames output to whichever app is connected, and the orchestrator's
    /// discard sink, which Windows builds too. Nothing behind it answers the
    /// program's queries unless [`relayed_to_views`](Self::relayed_to_views)
    /// says so.
    pub(crate) fn from_fn(
        send: impl Fn(&str, Option<&[u8]>) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            send: Arc::new(move |id, frame| match frame {
                Frame::Bytes(data) => send(id, Some(data)),
                Frame::End => send(id, None),
            }),
            answers_queries: false,
        }
    }

    /// This sink forwards to views that answer the program's queries
    /// themselves: the terminal host's link to the app.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn relayed_to_views(mut self) -> Self {
        self.answers_queries = true;
        self
    }

    /// Whether a view behind this sink answers the program's queries.
    pub(super) fn answers_queries(&self) -> bool {
        self.answers_queries
    }

    /// Delivers `data`, one message. `Err` is the transport's: the page is gone
    /// or its event loop refused, which the reader answers by shedding.
    pub(super) fn bytes(&self, session_id: &str, data: &[u8]) -> Result<(), String> {
        (self.send)(session_id, Frame::Bytes(data))
    }

    /// Says the session will send nothing more.
    pub(super) fn end(&self, session_id: &str) -> Result<(), String> {
        (self.send)(session_id, Frame::End)
    }
}

/// A session's current sink.
pub(super) struct OutputSlot(Mutex<OutputSink>);

impl OutputSlot {
    pub(super) fn new(sink: OutputSink) -> Self {
        Self(Mutex::new(sink))
    }

    /// The sink to send to now. Cloned out so a send never runs under the lock.
    pub(super) fn current(&self) -> OutputSink {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// A view takes the session over: later output goes to `sink`.
    pub(super) fn replace(&self, sink: OutputSink) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = sink;
    }
}

/// Binary wire header length per packed channel frame:
/// `[u32_le callback_id][u32_le index][u32_le byte_len]`.
#[cfg(feature = "gui")]
pub const BINARY_FRAME_HEADER_BYTES: usize = 12;

/// Maximum packed bytes returned by a single `cmd_terminal_fetch_channel_frame`
/// drain call (2 MiB). If more frames remain, the frontend drainer loops
/// immediately without needing another `webview.eval`.
#[cfg(feature = "gui")]
const MAX_BINARY_DRAIN_BATCH_BYTES: usize = 2 * 1024 * 1024;

/// Safety cap on queued binary bytes per webview so a wedged webview cannot
/// grow unboundedly in RAM.
#[cfg(feature = "gui")]
const MAX_BINARY_WEBVIEW_QUEUE_BYTES: usize = 16 * 1024 * 1024;

/// Tiny JS trigger evaluated at most once per drain cycle to wake the shared
/// binary channel drainer in the webview.
#[cfg(feature = "gui")]
const BINARY_DRAIN_WAKE_JS: &str =
    "window.__WAYLODE_DRAIN_CHANNELS__&&window.__WAYLODE_DRAIN_CHANNELS__()";

#[cfg(feature = "gui")]
struct BinaryChannelFrame {
    callback_id: u32,
    index: u32,
    payload: Vec<u8>,
}

#[cfg(feature = "gui")]
#[derive(Default)]
struct WebviewBinaryQueue {
    frames: VecDeque<BinaryChannelFrame>,
    queued_bytes: usize,
    drain_scheduled: bool,
}

/// Shared binary fetch queue backing [`binary_channel_interceptor`].
///
/// Replaces Tauri's default `serde_json::to_string(&bytes)` + `webview.eval`
/// path for `InvokeResponseBody::Raw` frames of any size (including sub-1 KiB
/// bursts) with packed binary transfers fetched via
/// `cmd_terminal_fetch_channel_frame`. Strict per-channel `current_index`
/// ordering is preserved by forwarding every frame's `index` into Tauri's
/// `runCallback(callbackId, { message, index })`, while `InvokeResponseBody::Json`
/// frames (such as `END_OF_OUTPUT`) continue through Tauri's ordered delivery.
#[cfg(feature = "gui")]
#[derive(Default)]
pub struct BinaryChannelQueue {
    webviews: Mutex<HashMap<String, WebviewBinaryQueue>>,
}

#[cfg(feature = "gui")]
impl BinaryChannelQueue {
    /// Enqueues one raw channel frame for `webview_label`.
    ///
    /// Returns `true` iff this enqueue transitioned `drain_scheduled` from
    /// `false` to `true`, signaling the caller to issue one coalesced wakeup
    /// `eval` in the webview.
    pub fn enqueue(
        &self,
        webview_label: &str,
        callback_id: u32,
        index: u32,
        payload: Vec<u8>,
    ) -> bool {
        let mut map = self.webviews.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(webview_label.to_owned()).or_default();
        while entry.queued_bytes.saturating_add(payload.len()) > MAX_BINARY_WEBVIEW_QUEUE_BYTES {
            let Some(dropped) = entry.frames.pop_front() else {
                break;
            };
            entry.queued_bytes = entry.queued_bytes.saturating_sub(dropped.payload.len());
        }
        entry.queued_bytes = entry.queued_bytes.saturating_add(payload.len());
        entry.frames.push_back(BinaryChannelFrame {
            callback_id,
            index,
            payload,
        });
        if !entry.drain_scheduled {
            entry.drain_scheduled = true;
            true
        } else {
            false
        }
    }

    /// Drains up to [`MAX_BINARY_DRAIN_BATCH_BYTES`] of queued frames for
    /// `webview_label` into a single packed binary buffer:
    /// `[u32_le callback_id][u32_le index][u32_le len][payload...]` repeated.
    pub fn drain_packed(&self, webview_label: &str) -> Vec<u8> {
        let mut map = self.webviews.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = map.get_mut(webview_label) else {
            return Vec::new();
        };
        if entry.frames.is_empty() {
            entry.drain_scheduled = false;
            return Vec::new();
        }
        let estimated = entry
            .queued_bytes
            .saturating_add(entry.frames.len() * BINARY_FRAME_HEADER_BYTES)
            .min(MAX_BINARY_DRAIN_BATCH_BYTES + BINARY_FRAME_HEADER_BYTES);
        let mut out = Vec::with_capacity(estimated);
        while let Some(front) = entry.frames.front() {
            let frame_wire_len = BINARY_FRAME_HEADER_BYTES + front.payload.len();
            if !out.is_empty() && out.len() + frame_wire_len > MAX_BINARY_DRAIN_BATCH_BYTES {
                break;
            }
            let frame = entry.frames.pop_front().expect("front existed");
            entry.queued_bytes = entry.queued_bytes.saturating_sub(frame.payload.len());
            out.extend_from_slice(&frame.callback_id.to_le_bytes());
            out.extend_from_slice(&frame.index.to_le_bytes());
            out.extend_from_slice(&(frame.payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&frame.payload);
        }
        if entry.frames.is_empty() {
            entry.drain_scheduled = false;
        }
        out
    }

    /// Drops any queued frames for a closed/unregistered webview.
    pub fn clear_webview(&self, webview_label: &str) {
        let mut map = self.webviews.lock().unwrap_or_else(PoisonError::into_inner);
        map.remove(webview_label);
    }

    /// Returns queued frame count for `webview_label` (for tests).
    #[cfg(test)]
    pub(crate) fn pending_frames(&self, webview_label: &str) -> usize {
        self.webviews
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(webview_label)
            .map_or(0, |q| q.frames.len())
    }
}

/// Custom Tauri `channel_interceptor` registered on `tauri::Builder`.
///
/// Routes all `InvokeResponseBody::Raw` frames into [`BinaryChannelQueue`] so
/// sub-1 KiB and multi-KiB terminal frames bypass `serde_json::to_string`
/// number arrays and per-frame `webview.eval`. Leaves `InvokeResponseBody::Json`
/// (including [`END_OF_OUTPUT`]) to Tauri's standard ordered delivery.
#[cfg(feature = "gui")]
pub fn binary_channel_interceptor<R: tauri::Runtime>(
    webview: &Webview<R>,
    callback: CallbackFn,
    current_index: usize,
    body: &InvokeResponseBody,
) -> bool {
    let InvokeResponseBody::Raw(bytes) = body else {
        return false;
    };
    let Some(queue) = webview.try_state::<BinaryChannelQueue>() else {
        return false;
    };
    if webview
        .app_handle()
        .get_webview_window(webview.label())
        .is_none()
    {
        queue.clear_webview(webview.label());
        return true;
    }
    let Ok(index) = u32::try_from(current_index) else {
        return false;
    };
    if queue.enqueue(webview.label(), callback.0, index, bytes.clone()) {
        let _ = webview.eval(BINARY_DRAIN_WAKE_JS);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sink over a real `Channel` whose messages land in a list.
    fn recording() -> (OutputSink, Arc<Mutex<Vec<InvokeResponseBody>>>) {
        let log: Arc<Mutex<Vec<InvokeResponseBody>>> = Arc::default();
        let into = log.clone();
        let sink = OutputSink::channel(Channel::new(move |body| {
            into.lock().unwrap().push(body);
            Ok(())
        }));
        (sink, log)
    }

    #[test]
    fn a_channel_carries_bytes_raw_and_the_end_as_one_marker() {
        let (sink, log) = recording();
        sink.bytes("term-1", b"\x1b[31mred\xff").unwrap();
        sink.end("term-1").unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        match &log[0] {
            InvokeResponseBody::Raw(bytes) => assert_eq!(bytes, b"\x1b[31mred\xff"),
            other => panic!("bytes were not raw: {other:?}"),
        }
        match &log[1] {
            InvokeResponseBody::Json(json) => assert_eq!(json, END_OF_OUTPUT),
            other => panic!("the end was not the marker: {other:?}"),
        }
        assert_eq!(
            serde_json::from_str::<String>(END_OF_OUTPUT).unwrap(),
            "end"
        );
    }

    #[test]
    fn a_view_that_takes_over_receives_what_follows_and_the_old_one_nothing() {
        let (first, first_log) = recording();
        let (second, second_log) = recording();
        let slot = OutputSlot::new(first);
        slot.current().bytes("s", b"a").unwrap();
        slot.replace(second);
        slot.current().bytes("s", b"b").unwrap();
        assert_eq!(first_log.lock().unwrap().len(), 1);
        assert_eq!(second_log.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_failing_channel_reports_instead_of_pretending_to_have_delivered() {
        let sink = OutputSink::channel(Channel::new(|_| Err(tauri::Error::WebviewNotFound)));
        assert!(sink.bytes("s", b"x").is_err());
    }

    #[test]
    fn binary_channel_queue_packs_frames_in_order_and_coalesces_wakeups() {
        let queue = BinaryChannelQueue::default();
        // First enqueue schedules one wakeup; subsequent enqueues before drain coalesce.
        assert!(queue.enqueue("main", 42, 0, b"echo".to_vec()));
        assert!(!queue.enqueue("main", 42, 1, vec![b'a'; 512]));
        assert!(!queue.enqueue("main", 99, 0, vec![b'b'; 2048]));
        assert_eq!(queue.pending_frames("main"), 3);

        let packed = queue.drain_packed("main");
        assert_eq!(queue.pending_frames("main"), 0);

        // Unpack and verify exact (callback_id, index, payload) order.
        let mut cursor = 0usize;
        let mut decoded = Vec::new();
        while cursor < packed.len() {
            let cb = u32::from_le_bytes(packed[cursor..cursor + 4].try_into().unwrap());
            let idx = u32::from_le_bytes(packed[cursor + 4..cursor + 8].try_into().unwrap());
            let len =
                u32::from_le_bytes(packed[cursor + 8..cursor + 12].try_into().unwrap()) as usize;
            cursor += BINARY_FRAME_HEADER_BYTES;
            let payload = packed[cursor..cursor + len].to_vec();
            cursor += len;
            decoded.push((cb, idx, payload));
        }
        assert_eq!(cursor, packed.len());
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0], (42, 0, b"echo".to_vec()));
        assert_eq!(decoded[1], (42, 1, vec![b'a'; 512]));
        assert_eq!(decoded[2], (99, 0, vec![b'b'; 2048]));

        // After draining to empty, the next enqueue schedules a fresh wakeup.
        assert!(queue.enqueue("main", 42, 2, b"tail".to_vec()));
        queue.clear_webview("main");
        assert_eq!(queue.pending_frames("main"), 0);
        assert!(queue.drain_packed("main").is_empty());
    }
}
