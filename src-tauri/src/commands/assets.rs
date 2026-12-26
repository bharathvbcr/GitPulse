// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read-only commands behind the asset viewer: audio, video, game files and
//! the other binaries the text viewer cannot show.
//!
//! `folder` says `root_path` is a folder being browsed, not a repository.

use super::*;
use crate::asset::AssetInspection;
use crate::engine::asset_read;
use crate::engine::process::read_cancel::{self, ReadCancel};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Previews that hold a whole file, and what it decodes to, made at once.
const PREVIEW_SLOTS: usize = 2;
/// Previews that may wait for a slot. The next one is refused.
const PREVIEWS_WAITING: usize = 16;
/// How often a waiting preview looks whether it is still wanted.
const WANTED_CHECK: Duration = Duration::from_millis(50);

const TOO_MANY_PREVIEWS: &str = "Too many previews are waiting. Try again in a moment.";

/// The one gate the byte, texture and model previews pass.
struct PreviewGate {
    slots: Arc<Semaphore>,
    waiting: AtomicUsize,
}

/// A place in the wait, given back however the wait ends.
struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl PreviewGate {
    fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(PREVIEW_SLOTS)),
            waiting: AtomicUsize::new(0),
        }
    }

    fn global() -> &'static Self {
        static GATE: std::sync::OnceLock<PreviewGate> = std::sync::OnceLock::new();
        GATE.get_or_init(Self::new)
    }

    /// A slot, in the order asked for. A preview that `cancel` says nobody wants
    /// any more leaves the wait and gets none.
    async fn admit(
        &self,
        cancel: Option<&ReadCancel>,
    ) -> Result<OwnedSemaphorePermit, CommandError> {
        let unwanted = || cancel.is_some_and(ReadCancel::is_cancelled);
        let slot = match Arc::clone(&self.slots).try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) => {
                let before = self.waiting.fetch_add(1, Ordering::AcqRel);
                let _place = Waiting(&self.waiting);
                if before >= PREVIEWS_WAITING {
                    return Err(CommandError::plain(TOO_MANY_PREVIEWS));
                }
                let next = Arc::clone(&self.slots).acquire_owned();
                tokio::pin!(next);
                loop {
                    if unwanted() {
                        return Err(read_cancel::cancelled());
                    }
                    if let Ok(slot) = tokio::time::timeout(WANTED_CHECK, &mut next).await {
                        // The gate is never closed, so acquiring cannot fail.
                        break slot.map_err(|_| CommandError::plain(TOO_MANY_PREVIEWS))?;
                    }
                }
            }
        };
        if unwanted() {
            return Err(read_cancel::cancelled());
        }
        Ok(slot)
    }

    /// Runs `body` off thread once a slot is free. The slot goes with the work,
    /// which runs on when its caller's future is dropped, and is given back when
    /// it returns, fails or panics.
    async fn run<F>(
        &self,
        command: &'static str,
        request_id: Option<String>,
        body: F,
    ) -> Result<Vec<u8>, IpcError>
    where
        F: FnOnce() -> Result<Vec<u8>, CommandError> + Send + 'static,
    {
        let read = ReadScope::open(request_id.as_deref());
        let slot = self.admit(read.flag()).await;
        off_thread_for(command, move || {
            let _slot = slot?;
            body()
        })
        .await
    }
}

/// What a binary file is, read from its headers.
#[tauri::command(async)]
pub async fn cmd_inspect_asset(
    root_path: String,
    file_path: String,
    folder: bool,
) -> Result<AssetInspection, IpcError> {
    off_thread(move || asset_read::inspect_asset(&root_path, &file_path, folder)).await
}

/// The raw bytes of a file the webview can play or draw, up to 64 MiB.
#[tauri::command(async)]
pub async fn cmd_read_asset_bytes(
    root_path: String,
    file_path: String,
    folder: bool,
    request_id: Option<String>,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes = PreviewGate::global()
        .run("cmd_read_asset_bytes", request_id, move || {
            asset_read::read_asset_bytes(&root_path, &file_path, folder)
        })
        .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A game texture decoded to RGBA, for the formats no browser engine reads.
#[tauri::command(async)]
pub async fn cmd_read_asset_texture(
    root_path: String,
    file_path: String,
    folder: bool,
    request_id: Option<String>,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes = PreviewGate::global()
        .run("cmd_read_asset_texture", request_id, move || {
            asset_read::read_asset_texture(&root_path, &file_path, folder)
        })
        .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// A 3D model decoded to triangles.
#[tauri::command(async)]
pub async fn cmd_read_asset_model(
    root_path: String,
    file_path: String,
    folder: bool,
    request_id: Option<String>,
) -> Result<tauri::ipc::Response, IpcError> {
    let bytes = PreviewGate::global()
        .run("cmd_read_asset_model", request_id, move || {
            asset_read::read_asset_model(&root_path, &file_path, folder)
        })
        .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Holds a slot long enough for the others to pile up, counting how many do.
    fn counted(
        running: &Arc<AtomicUsize>,
        most: &Arc<AtomicUsize>,
    ) -> impl FnOnce() -> Result<Vec<u8>, CommandError> + Send + 'static {
        let (running, most) = (Arc::clone(running), Arc::clone(most));
        move || {
            most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(30));
            running.fetch_sub(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_more_previews_than_slots_are_made_at_once() {
        let gate = Arc::new(PreviewGate::new());
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let asked: Vec<_> = (0..10)
            .map(|_| {
                let gate = Arc::clone(&gate);
                let body = counted(&running, &most);
                tokio::spawn(async move { gate.run("cmd_read_asset_model", None, body).await })
            })
            .collect();
        for preview in asked {
            preview.await.unwrap().unwrap();
        }
        assert!((1..=PREVIEW_SLOTS).contains(&most.load(Ordering::SeqCst)));
        assert_eq!(gate.slots.available_permits(), PREVIEW_SLOTS);
        assert_eq!(gate.waiting.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_preview_that_fails_or_panics_gives_its_slot_back() {
        let gate = PreviewGate::new();
        for _ in 0..PREVIEW_SLOTS + 1 {
            gate.run("cmd_read_asset_model", None, || {
                Err(CommandError::plain("broken file"))
            })
            .await
            .unwrap_err();
            gate.run(
                "cmd_read_asset_model",
                None,
                || -> Result<Vec<u8>, CommandError> { panic!("broken decoder") },
            )
            .await
            .unwrap_err();
        }
        assert_eq!(gate.slots.available_permits(), PREVIEW_SLOTS);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_waiting_preview_nobody_wants_leaves_without_being_made() {
        let gate = Arc::new(PreviewGate::new());
        let held = Arc::clone(&gate.slots)
            .acquire_many_owned(PREVIEW_SLOTS as u32)
            .await
            .unwrap();
        let made = Arc::new(AtomicUsize::new(0));
        let ask = |id: &str| {
            let (gate, made, id) = (Arc::clone(&gate), Arc::clone(&made), id.to_string());
            tokio::spawn(async move {
                gate.run("cmd_read_asset_model", Some(id), move || {
                    made.fetch_add(1, Ordering::SeqCst);
                    Ok(Vec::new())
                })
                .await
            })
        };
        let gone = ask("preview-gate-gone");
        while !read_cancel::cancel("preview-gate-gone") {
            tokio::task::yield_now().await;
        }
        // It ends while every slot is still taken.
        tokio::time::timeout(Duration::from_secs(10), gone)
            .await
            .expect("it left the wait")
            .unwrap()
            .unwrap_err();
        assert_eq!(gate.waiting.load(Ordering::SeqCst), 0);
        drop(held);
        assert_eq!(made.load(Ordering::SeqCst), 0);
        assert_eq!(gate.slots.available_permits(), PREVIEW_SLOTS);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_wait_is_bounded() {
        let gate = PreviewGate::new();
        let _held = Arc::clone(&gate.slots)
            .acquire_many_owned(PREVIEW_SLOTS as u32)
            .await
            .unwrap();
        gate.waiting.store(PREVIEWS_WAITING, Ordering::SeqCst);
        let refused = gate.admit(None).await.unwrap_err();
        assert_eq!(refused.message(), TOO_MANY_PREVIEWS);
        assert_eq!(gate.waiting.load(Ordering::SeqCst), PREVIEWS_WAITING);
    }
}
