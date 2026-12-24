use super::{Saved, Saving, millis};
use agent_screen_store::Store;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio::sync::watch;

/// Writes the app's ledger. Each snapshot replaces one still waiting, and
/// `writing` covers taking a snapshot and writing it, so an older one never
/// lands after a newer one, whichever threads write.
pub(super) struct Saver {
    store: &'static Store,
    queue: Mutex<Queue>,
    writing: Mutex<()>,
    /// The number of the last snapshot whose write ended.
    landed: watch::Sender<u64>,
}

#[derive(Default)]
struct Queue {
    /// Numbers the snapshots, from 1.
    noted: u64,
    /// The last snapshot's displays, so an unchanged ledger isn't written
    /// again. None once its write failed.
    text: Option<String>,
    waiting: Option<Saving>,
}

impl Saver {
    pub(super) fn new(store: &'static Store) -> Arc<Self> {
        Arc::new(Self {
            store,
            queue: Mutex::default(),
            writing: Mutex::default(),
            landed: watch::Sender::new(0),
        })
    }

    /// Keep `displays` to write, unless they are the last ones noted.
    /// Whether nothing waited before, so no queued write will take them.
    pub(super) fn note(&self, displays: Vec<Saved>) -> bool {
        let Ok(text) = serde_json::to_string(&displays) else {
            return false;
        };
        let mut queue = self.queue.lock();
        if queue.text.as_ref() == Some(&text) {
            return false;
        }
        queue.noted += 1;
        queue.text = Some(text);
        let saving = Saving {
            saved_ms: Some(millis(std::time::SystemTime::now())),
            displays,
        };
        queue.waiting.replace(saving).is_none()
    }

    /// Write the newest snapshot, after any write under way.
    pub(super) fn write(&self) {
        let _writing = self.writing.lock();
        let (number, saving) = {
            let mut queue = self.queue.lock();
            let Some(saving) = queue.waiting.take() else {
                return;
            };
            (queue.noted, saving)
        };
        let _landing = Landing(self, number);
        if !self.store.put(&saving) {
            let mut queue = self.queue.lock();
            if queue.noted == number {
                queue.text = None;
            }
        }
    }

    pub(super) fn write_later(self: &Arc<Self>) {
        let saver = self.clone();
        self.store.later(move || saver.write());
    }

    pub(super) fn kept(&self) -> Kept {
        Kept(Some((self.queue.lock().noted, self.landed.subscribe())))
    }
}

/// Tells the waiting `Kept` that a write ended, on a panic too.
struct Landing<'a>(&'a Saver, u64);

impl Drop for Landing<'_> {
    fn drop(&mut self) {
        self.0.landed.send_replace(self.1);
    }
}

/// A ledger snapshot on its way to the store.
#[derive(Default)]
pub struct Kept(Option<(u64, watch::Receiver<u64>)>);

impl Kept {
    /// Wait until the store has written this snapshot or a newer one, or
    /// has failed to: a store that can't write never holds a reply back.
    pub async fn wait(self) {
        if let Some((number, mut landed)) = self.0 {
            // An error means the ledger is gone, and nothing will land.
            landed.wait_for(|&last| last >= number).await.ok();
        }
    }
}
