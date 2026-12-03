// Copyright 2026 GitPulse contributors
// SPDX-License-Identifier: Apache-2.0

//! Main-context receivers for the `async-channel` queues tao uses in place of
//! GLib's removed channel API. The receiver stays on its owning main context;
//! senders never execute GTK callbacks on another thread. Upstream spawns a bare
//! `while let Ok(..) = rx.recv().await` task per queue; this adapter keeps two
//! properties that loop does not have:
//!
//! - dispatch yields to the main context every 64 messages, so a continuous
//!   producer cannot starve GTK, and
//! - dropping the event loop aborts its receiver tasks, which closes their
//!   channels even while a window or portal thread still holds a sender.
use gtk::glib::{self, ControlFlow, MainContext, Priority};
use std::time::Duration;

/// A running receiver task. Dropping it aborts the task and closes the channel.
pub(crate) struct AttachedReceiver(glib::JoinHandle<()>);

/// Runs `callback` on `context` for every value received, until it returns
/// `ControlFlow::Break` or every sender is gone.
pub(crate) fn attach<T: 'static>(
    context: &MainContext,
    receiver: async_channel::Receiver<T>,
    mut callback: impl FnMut(T) -> ControlFlow + 'static,
) -> AttachedReceiver {
    AttachedReceiver(
        context.spawn_local_with_priority(Priority::DEFAULT, async move {
            let mut dispatched = 0;
            while let Ok(value) = receiver.recv().await {
                if callback(value) == ControlFlow::Break {
                    break;
                }
                dispatched += 1;
                // A continuous producer must not monopolize the GTK main context.
                if dispatched == 64 {
                    glib::timeout_future_with_priority(Priority::DEFAULT, Duration::ZERO).await;
                    dispatched = 0;
                }
            }
        }),
    )
}

impl Drop for AttachedReceiver {
    fn drop(&mut self) {
        // A GLib `JoinHandle` alone detaches on drop.
        self.0.abort();
    }
}
