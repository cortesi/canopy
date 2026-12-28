//! Demand-driven recursive pages. The worker owns all filesystem and cache IO.

mod cache;

use std::{
    collections::BTreeMap,
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use canopy::runtime::{NodeWakeHandle, Replies, Worker};

use crate::{
    ChangeLabel,
    entry::{Detail, Entry, Order, SortDirection},
};

pub(crate) const PAGE_SIZE: usize = 256;

/// A page request of the flat listing, by path for both keys and cursors.
pub(crate) type Seek = canopy_widgets::paged::Seek<PathBuf, PathBuf>;

pub(crate) struct Options {
    pub(crate) root: PathBuf,
    pub(crate) dotfiles: bool,
    pub(crate) gitignore: bool,
    pub(crate) metadata: Detail,
    pub(crate) order: Order,
    pub(crate) direction: SortDirection,
    pub(crate) random_seed: u64,
    /// The generation of the ignore rules: a new one drops the ignored
    /// marks and the indexes the cache holds.
    pub(crate) rules: u64,
    pub(crate) changes: Option<Arc<BTreeMap<PathBuf, ChangeLabel>>>,
    pub(crate) leading_text: Option<&'static str>,
}

pub(crate) struct Page {
    pub(crate) entries: Vec<Entry>,
    pub(crate) before: bool,
    pub(crate) after: bool,
    pub(crate) skipped: usize,
}

struct Request {
    options: Options,
    seek: Seek,
}

/// A page and the generation of its request.
type Reply = (u64, Result<Page, String>);

/// Pages that wait for the listing's poll.
const REPLIES: usize = 4;

/// What a page says when the thread has gone, as after a panic.
pub(crate) const STOPPED: &str = "the flat listing stopped";

/// One persistent thread, with a single pending request.
///
/// Dropping the worker cancels its page and ends its thread, which it
/// detaches: the UI never waits for a filesystem syscall or SQLite work.
pub(crate) struct FlatWorker {
    /// The thread, its request, and its pages.
    worker: Worker<Request, Reply>,
    /// Set until the thread takes its next request, which then rebuilds the
    /// sort snapshots first.
    invalidate: Arc<AtomicBool>,
    /// Whether the thread has gone, so each request fails at once.
    gone: bool,
}

impl FlatWorker {
    pub(crate) fn new(wake: NodeWakeHandle) -> io::Result<Self> {
        let invalidate = Arc::new(AtomicBool::new(false));
        let worker_invalidate = Arc::clone(&invalidate);
        let worker = Worker::<Request, Reply>::spawn(
            "canopy-fileselect-flat",
            wake,
            REPLIES,
            move |jobs, replies| {
                // Opening SQLite stays off the UI thread too.
                let mut cache = cache::Cache::new();
                while let Some(job) = jobs.recv() {
                    let token = Token(job.cancel.flag());
                    let result = match &mut cache {
                        Ok(cache) => {
                            if worker_invalidate.swap(false, Ordering::SeqCst) {
                                cache.invalidate();
                            }
                            cache.page(&job.request.options, &job.request.seek, &token)
                        }
                        Err(error) => Err(error.clone()),
                    };
                    // `poll` drops a page whose request is no longer
                    // current, so a request that lands now costs no more
                    // than a wake.
                    if !token.cancelled() && replies.send((job.generation, result)).is_err() {
                        break;
                    }
                }
            },
        )?;
        Ok(Self::with_worker(worker, invalidate))
    }

    /// Wrap a worker and its flag of invalid snapshots.
    fn with_worker(worker: Worker<Request, Reply>, invalidate: Arc<AtomicBool>) -> Self {
        Self {
            worker,
            invalidate,
            gone: false,
        }
    }

    /// Return a worker whose thread has already gone.
    #[cfg(test)]
    pub(crate) fn stopped() -> Self {
        let (requests, _) = canopy::runtime::request_slot();
        let (_, results) = std::sync::mpsc::channel();
        Self::with_worker(Worker::from_parts(requests, results), Arc::default())
    }

    /// Return whether a request or a poll found the thread gone. Only a new
    /// worker loads another page then.
    pub(crate) fn gone(&self) -> bool {
        self.gone
    }

    pub(crate) fn request(&mut self, options: Options, seek: Seek) {
        if self.worker.send(Request { options, seek }).is_err() {
            self.gone = true;
        }
    }

    /// Return the page of the current request once it arrives. A thread
    /// that has gone fails the page, so it does not load for good.
    pub(crate) fn poll(&mut self) -> Option<Result<Page, String>> {
        let Replies { replies, gone } = self.worker.poll();
        self.gone |= gone;
        let generation = self.worker.generation();
        let current = replies
            .into_iter()
            .rev()
            .find(|(sent, _)| *sent == generation)
            .map(|(_, result)| result);
        if current.is_none() && self.gone {
            return Some(Err(STOPPED.to_owned()));
        }
        current
    }

    /// Rebuild metadata/diff sort snapshots on the next request. Ordinary page
    /// navigation and idle refreshes retain them; directory stamps still
    /// update.
    pub(crate) fn invalidate(&mut self) {
        self.invalidate.store(true, Ordering::SeqCst);
    }

    /// Cancel pending or active work without submitting another page.
    pub(crate) fn cancel(&mut self) {
        self.worker.cancel();
    }
}

/// Stops a page that a newer request or a cancel replaced. The default
/// token is never cancelled.
#[derive(Clone, Default)]
struct Token(Arc<AtomicBool>);

impl Token {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("cancelled".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests;
