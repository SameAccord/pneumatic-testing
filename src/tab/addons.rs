//! Per-tab state for the features added on top of the core actions: live network events
//! ([`crate::netevents`]), WebSocket routes ([`crate::websocket`]), video
//! ([`crate::video`]) and the private folder for large in-memory uploads
//! ([`crate::tab::FilePayload`]). Kept in one field so [`crate::Tab`] grows by one line.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::task::JoinHandle;

#[derive(Default)]
pub(crate) struct Addons {
    /// the network event hub, started on the first subscription
    pub(crate) net: tokio::sync::Mutex<Option<Arc<crate::netevents::Hub>>>,
    /// WebSocket interception, set up on the first route
    pub(crate) ws: tokio::sync::Mutex<Option<Arc<crate::websocket::WsRouter>>>,
    /// the video being recorded, if any
    pub(crate) video: Mutex<Option<crate::video::Recording>>,
    /// a private temporary folder holding uploads too large to hand over in memory
    pub(crate) upload_dir: Mutex<Option<PathBuf>>,
    /// background tasks to stop with the tab
    pub(crate) tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for Addons {
    fn drop(&mut self) {
        if let Ok(mut t) = self.tasks.lock() {
            for h in t.drain(..) {
                h.abort();
            }
        }
        // an unfinished video still gets its index, so it plays
        if let Ok(mut v) = self.video.lock()
            && let Some(rec) = v.take()
        {
            rec.abandon();
        }
        if let Ok(mut d) = self.upload_dir.lock()
            && let Some(dir) = d.take()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            tracing::debug!("upload folder {}: {e}", dir.display());
        }
    }
}
