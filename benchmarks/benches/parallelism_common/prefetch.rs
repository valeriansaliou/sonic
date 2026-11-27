// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// Copyright: 2026, Claude Sonnet 5.5 Medium
// License: Mozilla Public License v2.0 (MPL v2.0)

use crossbeam_channel::{Receiver, bounded};
use std::thread::{self, JoinHandle};

/// Cloneable handle: give one to each consumer thread.
pub struct Taker<T> {
    rx: Receiver<T>,
}

impl<T> Clone for Taker<T> {
    fn clone(&self) -> Self {
        Self {
            rx: self.rx.clone(),
        }
    }
}

impl<T> Taker<T> {
    /// Blocks until an item is ready. Returns `None` once the source is
    /// exhausted and the buffer is drained.
    pub fn take(&self) -> Option<T> {
        self.rx.recv().ok()
    }

    /// Non-blocking: `None` if the buffer is currently empty (or finished).
    pub fn try_take(&self) -> Option<T> {
        self.rx.try_recv().ok()
    }

    /// Number of items currently buffered.
    pub fn buffered(&self) -> usize {
        self.rx.len()
    }
}

impl<T> Iterator for Taker<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        Taker::take(self)
    }
}

/// Spawns a named `"loader"` thread that keeps up to `capacity` items ready.
///
/// `init` runs *on the loader thread* and builds the producer, so the dataset
/// handle / decoder doesn't need to be `Send`. The producer returns `None`
/// when the data is exhausted.
///
/// The loader stops when the producer returns `None` or when every `Taker`
/// has been dropped.
pub fn spawn_prefetcher<T, P>(
    capacity: usize,
    init: impl FnOnce() -> P + Send + 'static,
) -> (Taker<T>, JoinHandle<()>)
where
    T: Send + 'static,
    P: FnMut() -> Option<T>,
{
    let (tx, rx) = bounded(capacity);

    let handle = thread::Builder::new()
        .name("loader".into())
        .spawn(move || {
            let mut produce = init();
            while let Some(item) = produce() {
                // let t = std::time::Instant::now();
                let res = tx.send(item);
                // let waited = t.elapsed();
                // if waited > std::time::Duration::from_millis(10) {
                //     eprintln!("send blocked {waited:?}, queued={}", tx.len());
                // }
                if res.is_err() {
                    break;
                }

                // let mut item = item;
                // loop {
                //     match tx.try_send(item) {
                //         Ok(()) => break,
                //         Err(crossbeam_channel::TrySendError::Full(back)) => {
                //             item = back;
                //             std::hint::spin_loop();
                //         }
                //         Err(_) => return,
                //     }
                // }
            }

            // `tx` drops here, so takers drain the buffer and then see `None`.
        })
        .expect("failed to spawn loader thread");

    (Taker { rx }, handle)
}
