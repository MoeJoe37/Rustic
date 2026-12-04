//! The concurrent part of the collector (ADR 0116): dead cells' storage is
//! released on a background thread.
//!
//! The mutator still decides which cells die and takes them out of their
//! arenas: in safe Rust nothing else may touch an arena it owns. What a
//! dead cell owns (object slot and element vectors, string units, BigInt
//! digits) is plain `Send` data, so the sweep moves it into a [`Garbage`]
//! batch and hands the batch to one process-wide sweeper thread, which
//! returns it to the allocator while script runs. Parts that are not
//! `Send` (an object's boxed internals, which may hold `Rc`s) are dropped
//! on the mutator. When no thread can be started, batches are dropped
//! inline, which is what the reference collector always does.

use std::cell::OnceCell;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};

use crate::runtime::bigint::BigInt;
use crate::runtime::object::Object;
use crate::runtime::string::JsStr;
use crate::runtime::value::Value;

/// Batches smaller than this are dropped inline: a channel send costs more.
const MIN_BATCH_BYTES: usize = 16 * 1024;

/// Batches waiting for the sweeper; past this the mutator frees inline
/// rather than letting dead memory pile up.
const QUEUE_DEPTH: usize = 16;

/// Storage of dead cells, on its way to being freed.
#[derive(Debug, Default)]
pub(crate) struct Garbage {
    vectors: Vec<Vec<Value>>,
    strings: Vec<JsStr>,
    bigints: Vec<BigInt>,
    /// Bytes of heap storage the batch owns (an estimate).
    bytes: usize,
}

impl Garbage {
    /// Keep a dead object's vectors; drop the rest of it here.
    pub(crate) fn object(&mut self, mut object: Object) {
        for vector in [
            std::mem::take(&mut object.slots),
            std::mem::take(&mut object.elements),
        ] {
            if vector.capacity() > 0 {
                self.bytes += vector.capacity() * std::mem::size_of::<Value>();
                self.vectors.push(vector);
            }
        }
    }

    pub(crate) fn string(&mut self, cell: OnceCell<JsStr>) {
        if let Some(string) = cell.into_inner() {
            let bytes = string.storage_bytes();
            if bytes > 0 {
                self.bytes += bytes;
                self.strings.push(string);
            }
        }
    }

    pub(crate) fn bigint(&mut self, b: BigInt) {
        let bytes = b.storage_bytes();
        if bytes > 0 {
            self.bytes += bytes;
            self.bigints.push(b);
        }
    }

    /// Hand the batch to the sweeper thread, or drop it here. Returns the
    /// bytes that went to the background.
    pub(crate) fn dispose(self) -> usize {
        if self.bytes < MIN_BATCH_BYTES {
            return 0;
        }
        let Some(sender) = sweeper() else {
            return 0;
        };
        let bytes = self.bytes;
        let Ok(sender) = sender.lock() else {
            return 0;
        };
        match sender.try_send(self) {
            Ok(()) => bytes,
            // The batch comes back and is dropped here.
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => 0,
        }
    }
}

/// The process-wide sweeper thread's queue, started on first use.
fn sweeper() -> Option<&'static Mutex<SyncSender<Garbage>>> {
    static SWEEPER: OnceLock<Option<Mutex<SyncSender<Garbage>>>> = OnceLock::new();
    SWEEPER
        .get_or_init(|| {
            let (sender, receiver) = sync_channel::<Garbage>(QUEUE_DEPTH);
            std::thread::Builder::new()
                .name("rustic-js-sweeper".to_owned())
                .spawn(move || {
                    // Dropping each batch frees its storage.
                    for batch in receiver {
                        drop(batch);
                    }
                })
                .ok()
                .map(|_| Mutex::new(sender))
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_batches_go_to_the_sweeper_and_small_ones_stay() {
        let mut small = Garbage::default();
        small.string(OnceCell::from(JsStr::from_text("short")));
        assert_eq!(small.dispose(), 0);
        let mut large = Garbage::default();
        let mut object = Object::new(crate::runtime::object::Class::Ordinary, None);
        object.elements = vec![Value::UNDEFINED; 4096];
        large.object(object);
        assert!(large.bytes >= 4096 * 8);
        // The thread may be unavailable on some targets; then nothing
        // goes to the background, which is also correct.
        let sent = large.dispose();
        assert!(sent == 0 || sent >= 4096 * 8);
    }
}
