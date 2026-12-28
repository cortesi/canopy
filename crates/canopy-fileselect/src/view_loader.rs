//! The view loader: a worker that prepares costly views off the key handler.
//!
//! The worker holds one desired request, and a newer request replaces it.
//! Between its stages, the worker checks that its request is still the
//! newest, and abandons one that is not. For subprocess-backed handlers (such
//! as video frame extraction), superseding or cancelling a request triggers
//! its [`PreviewCancel`] immediately so the child process dies without
//! stalling subsequent requests.
//!
//! Both built-in raster/SVG images and pluggable [`crate::PreviewHandler`]
//! document previews (PDF pages, video contact sheets, and future formats)
//! share this worker, its 128 MiB byte-bounded in-memory LRU cache, its 40 ms
//! anti-flicker placeholder delay, and its background prefetching (next page
//! inside a paged document, or next previewable entry in the listing).

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use canopy::{
    Context,
    error::Result,
    geom::Size,
    runtime::{NodeWakeHandle, PollLifetime, WakeOnExit, WakeSender, wake_channel},
};
use canopy_markdown::{DocumentInput, Markdown, ViewType};
use canopy_widgets::{DecodedImage, ImageView, view_search::Keep};

use crate::{
    FileSelect,
    animated_pane::AnimatedImagePane,
    entry::ViewContent,
    paged_pane::PagedImagePane,
    preview::{
        PreviewCancel, PreviewHandler, PreviewKind, PreviewMeta, PreviewOutput, PreviewParams,
        ResolvedPreview,
    },
    strip_pane::FilmstripPane,
    view_pane::{ViewPane, viewable_image},
    view_watch::Stamp,
};

/// Thumbnail dimensions leave room for large terminal views and resizing.
/// Each cell draws an 8×8 matrix of the image, so a view that fills the window
/// uses about 1600 by 1000 source pixels.
const IMAGE_VIEW_BOUNDS: Size =
    Size::new(PreviewParams::IMAGE_MAX_EDGE, PreviewParams::IMAGE_MAX_EDGE);
/// How long an image/paged/strip pane keeps the previous pixels while the next
/// preview loads, before it blanks them: about a frame, so a quick render or
/// cache hit swaps without a flash.
const PLACEHOLDER_DELAY: Duration = Duration::from_millis(40);
/// Decoded pixel bytes retained by the in-memory preview LRU (128 MiB).
const CACHE_BYTES: usize = 128 * 1024 * 1024;
/// Results that wait for the browser (room for progressive frame updates).
const REPLY_CAPACITY: usize = 32;

/// File identity and freshness key, so a modified file is a new preview.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileKey {
    /// The file path.
    path: PathBuf,
    /// Its identity and freshness.
    stamp: Option<Stamp>,
}

impl FileKey {
    /// Return the freshness key of `path` as it is now.
    fn of(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            stamp: Stamp::read(path),
        }
    }
}

/// Unique key identifying one cached or in-flight preview artifact.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CacheKey {
    /// A built-in raster or SVG image decoded by `canopy-widgets`.
    Image(FileKey),
    /// A preview prepared by a registered [`PreviewHandler`].
    Handler {
        handler_id: usize,
        file: FileKey,
        params: PreviewParams,
    },
}

impl CacheKey {
    /// Return the underlying file path.
    #[cfg(test)]
    fn path(&self) -> &Path {
        match self {
            Self::Image(file) | Self::Handler { file, .. } => &file.path,
        }
    }
}

/// What a request asks the worker to prepare.
#[derive(Clone)]
enum Load {
    /// A built-in raster/SVG image, decoded and scaled for the image pane.
    Image(FileKey),
    /// A registered preview handler invocation.
    Handler {
        key: CacheKey,
        meta: PreviewMeta,
        handler: Arc<dyn PreviewHandler>,
        path: PathBuf,
        params: PreviewParams,
    },
}

impl Load {
    fn handler(path: &Path, resolved: &ResolvedPreview, params: PreviewParams) -> Self {
        let key = CacheKey::Handler {
            handler_id: resolved.id,
            file: FileKey::of(path),
            params,
        };
        Self::Handler {
            key,
            meta: resolved.meta,
            handler: Arc::clone(&resolved.handler),
            path: path.to_path_buf(),
            params,
        }
    }

    fn key(&self) -> CacheKey {
        match self {
            Self::Image(file) => CacheKey::Image(file.clone()),
            Self::Handler { key, .. } => key.clone(),
        }
    }

    fn target_pane(&self) -> ViewPane {
        match self {
            Self::Image(_) => ViewPane::Image,
            Self::Handler { meta, .. } => pane_for_kind(meta.kind),
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Image(_) => "image",
            Self::Handler { meta, .. } => meta.label,
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Image(file) => &file.path,
            Self::Handler { path, .. } => path,
        }
    }
}

/// Map a general [`PreviewKind`] to the [`ViewPane`] that displays it.
pub(crate) const fn pane_for_kind(kind: PreviewKind) -> ViewPane {
    match kind {
        PreviewKind::Image => ViewPane::Image,
        PreviewKind::Animated => ViewPane::Animated,
        PreviewKind::Paged => ViewPane::Paged,
        PreviewKind::Strip => ViewPane::Strip,
        PreviewKind::Markdown => ViewPane::Markdown,
    }
}

/// Payload of one worker message: either an intermediate progressive snapshot
/// or the final completion result.
enum ReplyPayload {
    /// Intermediate progressive output (displayed live, not cached yet).
    Partial(PreviewOutput),
    /// Final completion result (cached on `Ok`, clears pending state).
    Final(std::result::Result<PreviewOutput, String>),
}

/// One worker message for request `id`.
struct Reply {
    /// The request id.
    id: u64,
    /// What it asked for.
    load: Load,
    /// Intermediate snapshot or final result.
    payload: ReplyPayload,
}

/// The worker's one desired request, its one prefetch, and whether the
/// browser has gone.
#[derive(Default)]
struct Slot {
    /// The newest request, until the worker takes it.
    request: Option<(u64, Load)>,
    /// The newest prefetch, which runs only while no request waits.
    prefetch: Option<(u64, Load)>,
    /// Whether the browser has dropped the loader.
    closed: bool,
    /// Whether a test holds the worker before its next request.
    held: bool,
}

/// What the browser and the worker share.
#[derive(Default)]
struct Shared {
    /// The desired request.
    slot: Mutex<Slot>,
    /// Signals a new request, a release, or the close.
    signal: Condvar,
    /// The id of the newest request, which the worker checks between its
    /// stages. A cancel moves it on without a request.
    latest: AtomicU64,
    /// Active cancellation token for the job currently executing on the
    /// worker, if any. Cancelling it immediately kills child processes.
    active_cancel: Mutex<Option<(u64, PreviewCancel)>>,
}

impl Shared {
    /// Lock the slot, through a poisoned lock, as the slot stays valid.
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Return whether `id`, a request or a prefetch, gives way at a stage
    /// boundary: to a newer request or cancel, or, for a prefetch that no
    /// request took over, to any request that waits.
    fn gives_way(&self, id: u64, foreground: bool) -> bool {
        // The owner can close after next() takes the request but before
        // the worker installs its cancellation token.
        let slot = self.slot();
        let latest = self.latest.load(Ordering::Acquire);
        slot.closed || latest > id || (latest != id && (foreground || slot.request.is_some()))
    }

    /// Cancel the running job if its id differs from `keep_id`.
    fn cancel_running(&self, keep_id: Option<u64>) {
        let cancel = {
            let guard = self
                .active_cancel
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match guard.as_ref() {
                Some((running_id, token)) if keep_id != Some(*running_id) => Some(token.clone()),
                _ => None,
            }
        };
        if let Some(token) = cancel {
            token.cancel();
        }
    }

    /// Install the running job's cancellation token.
    fn set_running_cancel(&self, id: u64, token: PreviewCancel) {
        let mut guard = self
            .active_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some((id, token));
    }

    /// Clear the running job's cancellation token once it finishes.
    fn clear_running_cancel(&self, id: u64) {
        let mut guard = self
            .active_cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.as_ref().is_some_and(|(running, _)| *running == id) {
            *guard = None;
        }
    }
}

/// A worker thread that prepares one preview at a time, the newest asked for.
struct ViewLoader {
    /// The state the worker shares.
    shared: Arc<Shared>,
    /// Finished requests.
    replies: Receiver<Reply>,
}

impl ViewLoader {
    /// Start the worker, waking the browser through `sender` as each request
    /// finishes, and through `wake` as its thread ends.
    fn start(
        wake: NodeWakeHandle,
        sender: WakeSender<Reply>,
        replies: Receiver<Reply>,
        held: bool,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        shared.slot().held = held;
        let worker = Arc::clone(&shared);
        let exit = WakeOnExit(wake);
        thread::spawn(move || {
            let _exit = exit;
            while let Some((id, load, foreground)) = next(&worker) {
                let token = PreviewCancel::new();
                worker.set_running_cancel(id, token.clone());
                let prepared = if worker.gives_way(id, foreground) {
                    None
                } else {
                    prepare(&worker, id, &load, foreground, &token, &sender)
                };
                worker.clear_running_cancel(id);
                let Some(loaded) = prepared else {
                    continue;
                };
                if sender
                    .send(Reply {
                        id,
                        load,
                        payload: ReplyPayload::Final(loaded),
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self { shared, replies }
    }

    /// Ask for `load` as request `id`, cancelling any running superseded job.
    fn request(&self, id: u64, load: Load) {
        self.shared.latest.store(id, Ordering::Release);
        {
            let mut slot = self.shared.slot();
            slot.request = Some((id, load));
            slot.prefetch = None;
        }
        self.shared.cancel_running(Some(id));
        self.shared.signal.notify_one();
    }

    /// Prefetch `load` as request `id` once no foreground request waits.
    fn prefetch(&self, id: u64, load: Load) {
        self.shared.slot().prefetch = Some((id, load));
        self.shared.signal.notify_one();
    }

    /// Promote prefetch `id` to the foreground request.
    fn adopt(&self, id: u64) {
        self.shared.latest.store(id, Ordering::Release);
    }

    /// Drop queued requests and cancel any running job.
    fn cancel(&self, id: u64) {
        self.shared.latest.store(id, Ordering::Release);
        {
            let mut slot = self.shared.slot();
            slot.request = None;
            slot.prefetch = None;
        }
        self.shared.cancel_running(None);
    }

    /// Stop the worker, as a panic stops it.
    #[cfg(test)]
    fn kill(&self) {
        self.shared.slot().closed = true;
        self.shared.cancel_running(None);
        self.shared.signal.notify_one();
    }

    /// Hold the worker before its next request, or release it.
    #[cfg(test)]
    fn hold(&self, held: bool) {
        self.shared.slot().held = held;
        self.shared.signal.notify_one();
    }
}

impl Drop for ViewLoader {
    fn drop(&mut self) {
        self.shared.slot().closed = true;
        self.shared.cancel_running(None);
        self.shared.signal.notify_one();
    }
}

/// Wait for the next foreground request, or else the next prefetch.
fn next(shared: &Shared) -> Option<(u64, Load, bool)> {
    let mut slot = shared.slot();
    loop {
        if slot.closed {
            return None;
        }
        if !slot.held {
            if let Some((id, load)) = slot.request.take() {
                return Some((id, load, true));
            }
            if let Some((id, load)) = slot.prefetch.take() {
                return Some((id, load, false));
            }
        }
        slot = shared
            .signal
            .wait(slot)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Prepare `load`, streaming intermediate progressive updates via `sender` for
/// foreground handler requests, and abandoning if superseded or cancelled.
fn prepare(
    shared: &Shared,
    id: u64,
    load: &Load,
    foreground: bool,
    cancel: &PreviewCancel,
    sender: &WakeSender<Reply>,
) -> Option<std::result::Result<PreviewOutput, String>> {
    match load {
        Load::Image(file) => {
            let decoded = match DecodedImage::read(&file.path) {
                Ok(decoded) => decoded,
                Err(error) => return Some(Err(error.to_string())),
            };
            if shared.gives_way(id, foreground) || cancel.is_cancelled() {
                return None;
            }
            Some(
                decoded
                    .fit(IMAGE_VIEW_BOUNDS)
                    .map(PreviewOutput::Image)
                    .map_err(|error| error.to_string()),
            )
        }
        Load::Handler {
            handler,
            path,
            params,
            ..
        } => {
            let result = if foreground {
                let mut emit = |partial: PreviewOutput| {
                    if shared.gives_way(id, true) || cancel.is_cancelled() {
                        return;
                    }
                    let _ = sender.send(Reply {
                        id,
                        load: load.clone(),
                        payload: ReplyPayload::Partial(partial),
                    });
                };
                handler.load_progressive(path, *params, cancel, &mut emit)
            } else {
                handler.load(path, *params, cancel)
            };
            if cancel.is_cancelled() {
                return None;
            }
            if shared.gives_way(id, foreground) && result.is_err() {
                return None;
            }
            Some(result)
        }
    }
}

/// Prepared previews, newest use last, bounded by decoded pixel bytes.
#[derive(Default)]
struct PreviewCache {
    /// Cached previews, least recently used first.
    entries: VecDeque<(CacheKey, PreviewOutput)>,
    /// Total decoded pixel bytes retained.
    bytes: usize,
}

impl PreviewCache {
    /// Return whether the cache holds `key`.
    fn contains(&self, key: &CacheKey) -> bool {
        self.entries.iter().any(|(cached, _)| cached == key)
    }

    /// Return the preview for `key` and mark it most recently used.
    fn get(&mut self, key: &CacheKey) -> Option<PreviewOutput> {
        let at = self.entries.iter().position(|(cached, _)| cached == key)?;
        let entry = self.entries.remove(at)?;
        let output = entry.1.clone();
        self.entries.push_back(entry);
        Some(output)
    }

    /// Insert `output` for `key`, evicting least recently used entries past
    /// [`CACHE_BYTES`].
    fn insert(&mut self, key: CacheKey, output: PreviewOutput) {
        if let Some(at) = self.entries.iter().position(|(cached, _)| *cached == key)
            && let Some((_, old)) = self.entries.remove(at)
        {
            self.bytes = self.bytes.saturating_sub(old.byte_len());
        }
        self.bytes += output.byte_len();
        self.entries.push_back((key, output));
        while self.bytes > CACHE_BYTES
            && self.entries.len() > 1
            && let Some((_, old)) = self.entries.pop_front()
        {
            self.bytes = self.bytes.saturating_sub(old.byte_len());
        }
    }
}

/// A preview request that has not applied yet.
struct PendingPreview {
    /// The request id.
    id: u64,
    /// Cache key of the requested preview.
    key: CacheKey,
    /// Pane that will display the result.
    pane: ViewPane,
    /// When the pane clears the previous pixels if this load is still running.
    placeholder_at: Option<Instant>,
    /// Whether progressive partial updates have already rendered into `pane`.
    received_partial: bool,
    /// Whether this request is a live reload of the same file that should
    /// preserve reader scroll/cursor state when the worker replies.
    preserve_state: bool,
}

/// The browser's side of asynchronous preview loading.
pub(crate) struct Images {
    /// The worker, started on the first cache miss.
    loader: Option<ViewLoader>,
    /// The id the next request takes.
    next_id: u64,
    /// The request that has not applied yet.
    pending: Option<PendingPreview>,
    /// The prefetch under way: its id and key.
    prefetching: Option<(u64, CacheKey)>,
    /// The key prefetched last, so a failed prefetch does not retry in a loop.
    prefetched: Option<CacheKey>,
    /// Direction of the last move through the listing (`1` or `-1`).
    pub(crate) direction: i32,
    /// The preview currently shown in an async pane, if any.
    shown: Option<(CacheKey, PreviewOutput)>,
    /// Prepared previews in memory.
    cache: PreviewCache,
    /// Whether a test holds the worker.
    held: bool,
    /// How long the pane keeps previous pixels while the next loads.
    placeholder_delay: Duration,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            loader: None,
            next_id: 0,
            pending: None,
            prefetching: None,
            prefetched: None,
            direction: 1,
            shown: None,
            cache: PreviewCache::default(),
            held: false,
            placeholder_delay: PLACEHOLDER_DELAY,
        }
    }
}

impl Images {
    /// Return the next request id.
    fn take_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Return whether an async preview request has not applied yet.
    pub(crate) fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// Forget every preview and load, as when the preview handlers change:
    /// the keys name a handler by its place in its registry, so they would
    /// give the old handlers' previews to the new ones.
    pub(crate) fn reset(&mut self) {
        *self = Self {
            direction: self.direction,
            held: self.held,
            placeholder_delay: self.placeholder_delay,
            ..Self::default()
        };
    }

    /// Return the rendered Markdown text currently shown by an async preview
    /// handler, if any.
    pub(crate) fn shown_markdown(&self) -> Option<String> {
        match self.shown.as_ref() {
            Some((_, PreviewOutput::Markdown(text))) => Some(text.clone()),
            _ => None,
        }
    }

    /// Forget a shown Markdown preview when a native Markdown file takes over
    /// the shared Markdown reader.
    pub(crate) fn clear_shown_markdown(&mut self) {
        if matches!(self.shown, Some((_, PreviewOutput::Markdown(_)))) {
            self.shown = None;
        }
    }
}

impl FileSelect {
    /// Show the built-in image at `path` in the image pane.
    pub(crate) fn request_image(&mut self, context: &mut dyn Context, path: &Path) -> Result<()> {
        let file = FileKey::of(path);
        let load = Load::Image(file);
        self.view_preview_label = Some("image");
        self.request_load(context, load)
    }

    /// Show the preview resolved by `resolved` for `path` under `params`.
    pub(crate) fn request_preview(
        &mut self,
        context: &mut dyn Context,
        path: &Path,
        resolved: &ResolvedPreview,
        params: PreviewParams,
    ) -> Result<()> {
        let load = Load::handler(path, resolved, params);
        self.view_preview_label = Some(resolved.meta.label);
        self.request_load(context, load)
    }

    /// Reconcile `load` against what is shown and cached, dispatching to the
    /// background worker on a miss.
    fn request_load(&mut self, context: &mut dyn Context, load: Load) -> Result<()> {
        let key = load.key();
        let target_pane = load.target_pane();
        let label = load.label();
        if self
            .images
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            return Ok(());
        }
        let ready = match &self.images.shown {
            Some((shown, output)) if *shown == key && self.images.pending.is_none() => {
                Some(output.clone())
            }
            _ => self.images.cache.get(&key),
        };
        let preserve_state = self.search.keep(target_pane) == Keep::Place;
        if let Some(output) = ready {
            let path = load.path().to_path_buf();
            self.cancel_image();
            self.display_output(context, label, Some(&path), output.clone(), preserve_state)?;
            self.images.shown = Some((key, output));
            // A cache hit changes the page without a decoder reply to wake
            // the host that displays the page number.
            if self.fixed_file.is_some() {
                self.wake_host();
            }
            context.wake_handle(PollLifetime::Node)?.wake()?;
            return Ok(());
        }
        let retain = self.view_pane == target_pane
            && self
                .images
                .shown
                .as_ref()
                .is_some_and(|(_, output)| pane_for_kind(output.kind()) == target_pane);
        if !retain {
            self.clear_async(context, target_pane, false)?;
        }
        if self.images.loader.is_none() {
            let wake = context.wake_handle(PollLifetime::Node)?;
            let (sender, replies) = wake_channel(wake.clone(), REPLY_CAPACITY);
            self.images.loader = Some(ViewLoader::start(wake, sender, replies, self.images.held));
        }
        let placeholder_at = retain.then(|| {
            self.images
                .pending
                .as_ref()
                .and_then(|pending| pending.placeholder_at)
                .unwrap_or_else(|| Instant::now() + self.images.placeholder_delay)
        });
        let id = match self.images.prefetching.take() {
            Some((id, prefetched)) if prefetched == key => {
                if let Some(loader) = &self.images.loader {
                    loader.adopt(id);
                }
                id
            }
            _ => {
                let id = self.images.take_id();
                if let Some(loader) = &self.images.loader {
                    loader.request(id, load);
                }
                id
            }
        };
        self.images.pending = Some(PendingPreview {
            id,
            key,
            pane: target_pane,
            placeholder_at,
            received_partial: false,
            preserve_state,
        });
        context.wake_handle(PollLifetime::Node)?.wake()?;
        Ok(())
    }

    /// Cancel any pending foreground request and any prefetch.
    pub(crate) fn cancel_image(&mut self) {
        let pending = self.images.pending.take().is_some();
        let prefetching = self.images.prefetching.take().is_some();
        if !pending && !prefetching {
            return;
        }
        let id = self.images.take_id();
        if let Some(loader) = &self.images.loader {
            loader.cancel(id);
        }
    }

    /// Apply finished preview replies and enforce the placeholder delay.
    pub(crate) fn poll_images(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        let mut replies = Vec::new();
        let mut stopped = false;
        if let Some(loader) = &self.images.loader {
            loop {
                match loader.replies.try_recv() {
                    Ok(reply) => replies.push(reply),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        stopped = true;
                        break;
                    }
                }
            }
        }
        for reply in replies {
            self.apply_reply(context, reply)?;
        }
        if stopped {
            self.images.loader = None;
            self.images.prefetching = None;
            if let Some(pending) = self.images.pending.take()
                && self.view_pane == pending.pane
            {
                let label = self.view_preview_label.unwrap_or("preview");
                self.show_preview_failure(
                    context,
                    pending.pane,
                    &format!("{label} unavailable: the preview loader stopped"),
                )?;
            }
        }
        self.prefetch_next(context);
        let Some((at, pane)) = self
            .images
            .pending
            .as_ref()
            .and_then(|pending| pending.placeholder_at.map(|at| (at, pending.pane)))
        else {
            return Ok(None);
        };
        let now = Instant::now();
        if now < at {
            return Ok(Some(at - now));
        }
        self.clear_async(context, pane, true)?;
        if let Some(pending) = &mut self.images.pending {
            pending.placeholder_at = None;
        }
        Ok(None)
    }

    /// Apply one worker message. Progressive partials render live while
    /// keeping the request pending; final results fill the cache and clear
    /// pending state.
    fn apply_reply(&mut self, context: &mut dyn Context, reply: Reply) -> Result<()> {
        let Reply { id, load, payload } = reply;
        let target_pane = load.target_pane();
        let label = load.label();
        let key = load.key();
        let path = load.path().to_path_buf();
        let current = self
            .images
            .pending
            .as_ref()
            .is_some_and(|pending| pending.id == id)
            && self.view_pane == target_pane;
        match payload {
            ReplyPayload::Partial(output) => {
                if current {
                    let preserve = self.images.pending.as_mut().is_some_and(|pending| {
                        pending.placeholder_at = None;
                        let had = std::mem::replace(&mut pending.received_partial, true);
                        had || pending.preserve_state
                    });
                    self.display_output(context, label, Some(&path), output, preserve)?;
                }
            }
            ReplyPayload::Final(loaded) => {
                if self
                    .images
                    .prefetching
                    .as_ref()
                    .is_some_and(|(prefetch, _)| *prefetch == id)
                {
                    self.images.prefetching = None;
                }
                match loaded {
                    Ok(output) => {
                        self.images.cache.insert(key.clone(), output.clone());
                        if current {
                            let preserve = self.images.pending.take().is_some_and(|pending| {
                                pending.received_partial || pending.preserve_state
                            });
                            self.display_output(
                                context,
                                label,
                                Some(&path),
                                output.clone(),
                                preserve,
                            )?;
                            self.images.shown = Some((key, output));
                        }
                    }
                    Err(error) => {
                        if current {
                            self.images.pending = None;
                            self.show_preview_failure(
                                context,
                                target_pane,
                                &format!("{label} unavailable: {error}"),
                            )?;
                        }
                    }
                }
            }
        }
        if current && self.fixed_file.is_some() {
            self.wake_host();
        }
        Ok(())
    }

    /// Prefetch the next page inside a paged document, or else the next
    /// previewable entry in the direction of listing travel.
    fn prefetch_next(&mut self, context: &dyn Context) {
        let images = &self.images;
        let async_pane = matches!(
            self.view_pane,
            ViewPane::Image | ViewPane::Animated | ViewPane::Paged | ViewPane::Strip
        ) || (self.view_pane == ViewPane::Markdown
            && self.view_preview_label.is_some());
        if images.pending.is_some()
            || images.prefetching.is_some()
            || images.loader.is_none()
            || !async_pane
        {
            return;
        }
        // First priority: next page in the currently viewed paged document.
        if let Some(load) = self.next_paged_load(context) {
            self.queue_prefetch(load);
            return;
        }
        // Second priority: next entry in the listing (images or handlers with
        // `prefetch_in_listing`).
        if let Some(load) = self.next_listing_load() {
            self.queue_prefetch(load);
        }
    }

    /// Queue `load` as a prefetch if it is not already cached, shown, or
    /// previously attempted.
    fn queue_prefetch(&mut self, load: Load) {
        let key = load.key();
        let images = &mut self.images;
        if images.cache.contains(&key)
            || images.prefetched.as_ref() == Some(&key)
            || images
                .shown
                .as_ref()
                .is_some_and(|(shown, _)| *shown == key)
        {
            return;
        }
        let id = images.take_id();
        if let Some(loader) = &images.loader {
            loader.prefetch(id, load);
        }
        images.prefetched = Some(key.clone());
        images.prefetching = Some((id, key));
    }

    /// Return the next-page prefetch request while resting on a paged document.
    fn next_paged_load(&self, context: &dyn Context) -> Option<Load> {
        if self.view_pane != ViewPane::Paged {
            return None;
        }
        let nodes = self.nodes.as_ref()?;
        let (page, count, dir) = context
            .with_widget(nodes.paged, |pane: &PagedImagePane| {
                Ok((pane.page(), pane.page_count(), pane.page_direction()))
            })
            .ok()?;
        if count <= 1 {
            return None;
        }
        let next_page = page.checked_add_signed(dir as isize)?;
        if next_page >= count {
            return None;
        }
        let entry = self.selected_entry()?;
        let resolved = self.previews.resolve(&entry.path)?;
        if resolved.meta.kind != PreviewKind::Paged {
            return None;
        }
        let params = PreviewParams::for_kind(PreviewKind::Paged, next_page, self.video_frames);
        Some(Load::handler(&entry.path, &resolved, params))
    }

    /// Return the next previewable listing entry in the direction of travel.
    fn next_listing_load(&self) -> Option<Load> {
        if self.fixed_file.is_some() || (self.flat() && self.find.is_none()) {
            return None;
        }
        let selected = self
            .find
            .as_ref()
            .map_or(self.selected, |find| find.selected)?;
        let index = selected.checked_add_signed(self.images.direction as isize)?;
        let entry = self.active_listing().entries.get(index)?;
        if let Some(resolved) = self.previews.resolve(&entry.path) {
            if !resolved.meta.prefetch_in_listing {
                return None;
            }
            let params = PreviewParams::for_kind(resolved.meta.kind, 0, self.video_frames);
            return Some(Load::handler(&entry.path, &resolved, params));
        }
        if viewable_image(&entry.path) {
            return Some(Load::Image(FileKey::of(&entry.path)));
        }
        None
    }

    /// Display a prepared or progressive [`PreviewOutput`] in its
    /// corresponding pane, optionally preserving scroll/inspect/reader state.
    fn display_output(
        &mut self,
        context: &mut dyn Context,
        label: &'static str,
        path: Option<&Path>,
        output: PreviewOutput,
        preserve_state: bool,
    ) -> Result<()> {
        let nodes = self.nodes()?;
        self.view_preview_label = Some(label);
        match output {
            PreviewOutput::Image(preview) => {
                context.update(nodes.image, |image: &mut ImageView| {
                    image.set_preview(preview);
                })
            }
            PreviewOutput::Animated(anim) => context
                .with_widget_mut(nodes.animated, |pane: &mut AnimatedImagePane, ctx| {
                    pane.set_animation(ctx, anim, preserve_state)
                }),
            PreviewOutput::Paged(frame) => {
                context.with_widget_mut(nodes.paged, |pane: &mut PagedImagePane, ctx| {
                    pane.set_page_image(ctx, frame.page, frame.page_count, frame.image)
                })
            }
            PreviewOutput::Strip(strip) => {
                let media_path = path.map(Path::to_path_buf);
                let media_player = self.previews.media_player();
                context.with_widget_mut(nodes.strip, |pane: &mut FilmstripPane, ctx| {
                    let playing_same = pane.playback_active(ctx)
                        && media_path.is_some()
                        && pane.active_media_path(ctx) == media_path;
                    pane.set_media_source(media_path, media_player);
                    if preserve_state {
                        pane.update_strip(ctx, strip)
                    } else if playing_same {
                        pane.set_strip_frames(ctx, strip)
                    } else {
                        pane.set_strip(ctx, strip)
                    }
                })
            }
            PreviewOutput::Markdown(text) => {
                self.show_preview_markdown(context, text, preserve_state)
            }
        }
    }

    /// Load extracted Markdown from an async preview handler into the shared
    /// Markdown reader as a read-only document.
    fn show_preview_markdown(
        &mut self,
        context: &mut dyn Context,
        text: String,
        keep_state: bool,
    ) -> Result<()> {
        let nodes = self.nodes()?;
        let wrap = self.source_wrap;
        let numbers = self.line_numbers;
        let keep = if keep_state {
            Keep::Place
        } else {
            self.search.keep(ViewPane::Markdown)
        };
        self.view_syntax.clear();
        context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, ctx| {
            let input = DocumentInput::Complete(text);
            reader.replace(ctx, input, keep)?;
            reader.set_source_options(ctx, wrap, numbers)?;
            reader.set_view_type(ctx, ViewType::Rendered)?;
            Ok(())
        })?;
        self.markdown_document = None;
        self.links.notes = None;
        self.links.asked = false;
        self.run_search(context)?;
        self.wake_host();
        Ok(())
    }

    /// Clear `pane`, keeping paged indices intact when `keep_page` is set
    /// (used when the anti-flicker placeholder delay expires mid-turn).
    fn clear_async(
        &mut self,
        context: &mut dyn Context,
        pane: ViewPane,
        keep_page: bool,
    ) -> Result<()> {
        self.images.shown = None;
        let nodes = self.nodes()?;
        match pane {
            ViewPane::Image => context.update(nodes.image, |image: &mut ImageView| image.clear()),
            ViewPane::Animated => context
                .with_widget_mut(nodes.animated, |anim: &mut AnimatedImagePane, ctx| {
                    anim.clear(ctx)
                }),
            ViewPane::Paged => {
                context.with_widget_mut(nodes.paged, |paged: &mut PagedImagePane, ctx| {
                    if keep_page {
                        paged.clear_pixels(ctx)
                    } else {
                        paged.clear(ctx)
                    }
                })
            }
            ViewPane::Strip => {
                context.with_widget_mut(nodes.strip, |strip: &mut FilmstripPane, ctx| {
                    if strip.playback_active(ctx) {
                        strip.clear_frames(ctx)
                    } else {
                        strip.clear(ctx)
                    }
                })
            }
            ViewPane::Markdown => {
                self.markdown_document = None;
                self.links.notes = None;
                context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, ctx| {
                    reader.replace(ctx, DocumentInput::Complete(String::new()), Keep::Nothing)?;
                    Ok(())
                })
            }
            _ => Ok(()),
        }
    }

    /// Show why the selected preview could not load, as text in place of the
    /// preview pane.
    fn show_preview_failure(
        &mut self,
        context: &mut dyn Context,
        pane: ViewPane,
        message: &str,
    ) -> Result<()> {
        self.clear_async(context, pane, false)?;
        let selected = self.selected_entry().cloned();
        let message = self.fixed_file.as_ref().map_or_else(
            || message.to_owned(),
            |file| message.replace(file.path.to_string_lossy().as_ref(), &file.name),
        );
        let view = ViewContent::plain(vec![message]);
        self.view_counts = view.counts;
        self.show_pane(context, ViewPane::Text)?;
        self.finish_selected_view(context, selected.as_ref(), ViewPane::Text, &view)
    }

    /// Stop the view loader's worker, as a panic stops it.
    #[cfg(test)]
    fn kill_view_loader(&self) {
        if let Some(loader) = &self.images.loader {
            loader.kill();
        }
    }

    /// Hold the view loader before its next request, or release it, so a test
    /// can send several requests before any runs.
    #[cfg(test)]
    fn hold_view_loader(&mut self, held: bool) {
        self.images.held = held;
        if let Some(loader) = &self.images.loader {
            loader.hold(held);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::testing::harness::Harness;
    use canopy_widgets::image::RgbaImage;
    use tempfile::{TempDir, tempdir};

    use super::*;
    use crate::{
        PagedFrame, PreviewRegistry, View,
        test_support::{browser, test_tree, wait_for_view},
    };

    /// A browser over three images and a text file, with nothing selected
    /// that loads, and the loader held.
    fn site() -> anyhow::Result<(TempDir, Harness)> {
        let root = tempdir()?;
        fs::write(root.path().join("0-notes.txt"), "notes\n")?;
        for name in ["a.png", "b.png", "c.png"] {
            fs::copy(test_tree().join("swatch.png"), root.path().join(name))?;
        }
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        hold(&mut harness, true);
        Ok((root, harness))
    }

    /// Hold the loader, or release it.
    fn hold(harness: &mut Harness, held: bool) {
        harness.with_root_widget(|browser: &mut FileSelect| browser.hold_view_loader(held));
    }

    /// Select each of `names` in turn, in one call, as one input batch does.
    fn select(harness: &mut Harness, names: &[&str]) -> anyhow::Result<()> {
        Ok(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                for name in names {
                    browser.select_named(context, (*name).into())?;
                }
                Ok(())
            })?,
        )
    }

    /// Select each of `names` in turn with the cache emptied first, in the
    /// same call, so that no prefetch can fill it in between.
    fn select_uncached(harness: &mut Harness, names: &[&str]) -> anyhow::Result<()> {
        Ok(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.images.cache = PreviewCache::default();
                for name in names {
                    browser.select_named(context, (*name).into())?;
                }
                Ok(())
            })?,
        )
    }

    /// Return the id and the file name of the pending request.
    fn pending(harness: &mut Harness) -> Option<(u64, String)> {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.images.pending.as_ref().map(|pending| {
                (
                    pending.id,
                    pending
                        .key
                        .path()
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                )
            })
        })
    }

    /// Return the file name of the image that shows.
    fn shown(harness: &mut Harness) -> Option<String> {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.images.shown.as_ref().map(|(key, _)| {
                key.path()
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
        })
    }

    /// Return the size of the image in the image pane.
    fn pane_image(harness: &mut Harness) -> Size {
        harness
            .with_root_widget_context(|browser: &mut FileSelect, context| {
                context.with_widget(browser.nodes()?.image, |image: &ImageView| {
                    Ok(image.image_size())
                })
            })
            .unwrap()
    }

    #[test]
    fn a_burst_of_moves_loads_only_the_newest_image() -> anyhow::Result<()> {
        let (root, mut harness) = site()?;
        select(&mut harness, &["a.png", "b.png", "c.png"])?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "c.png",
            "the selection reaches the newest entry before any image loads"
        );
        assert!(!harness.with_root_widget(|browser: &mut FileSelect| browser.view_ready()));
        hold(&mut harness, false);
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("c.png"));
        let cached = harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .images
                .cache
                .entries
                .iter()
                .map(|(key, _)| key.path().to_path_buf())
                .collect::<Vec<_>>()
        });
        assert_eq!(cached, [root.path().canonicalize()?.join("c.png")]);
        Ok(())
    }

    #[test]
    fn a_stale_result_fills_the_cache_but_does_not_show() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["a.png"])?;
        let (stale, _) = pending(&mut harness).unwrap();
        select(&mut harness, &["b.png", "a.png"])?;
        let (current, name) = pending(&mut harness).unwrap();
        assert_eq!(name, "a.png");
        assert_ne!(current, stale);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let CacheKey::Image(key) = browser.images.pending.as_ref().unwrap().key.clone() else {
                panic!("expected image key");
            };
            let preview = DecodedImage::read(&key.path)?.scale(IMAGE_VIEW_BOUNDS)?;
            browser.apply_reply(
                context,
                Reply {
                    id: stale,
                    load: Load::Image(key.clone()),
                    payload: ReplyPayload::Final(Err("stale".into())),
                },
            )?;
            browser.apply_reply(
                context,
                Reply {
                    id: stale,
                    load: Load::Image(key),
                    payload: ReplyPayload::Final(Ok(PreviewOutput::Image(preview))),
                },
            )
        })?;
        assert_eq!(pending(&mut harness).map(|(id, _)| id), Some(current));
        assert_eq!(shown(&mut harness), None, "the stale result does not show");
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.view_pane),
            ViewPane::Image,
            "a stale failure changes nothing"
        );
        select(&mut harness, &["b.png", "a.png"])?;
        assert_eq!(pending(&mut harness), None);
        assert_eq!(shown(&mut harness).as_deref(), Some("a.png"));
        Ok(())
    }

    #[test]
    fn repeated_requests_for_the_pending_image_keep_it() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["c.png"])?;
        let first = pending(&mut harness);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, 1)?;
            browser.set_panes(context, 2)?;
            browser.sync_panes(context)
        })?;
        assert_eq!(pending(&mut harness), first);
        Ok(())
    }

    #[test]
    fn another_pane_drops_the_pending_image() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["a.png", "0-notes.txt"])?;
        assert_eq!(pending(&mut harness), None);
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.view_ready()));
        hold(&mut harness, false);
        harness.render()?;
        assert!(harness.tbuf().contains_text("notes"), "the text stays");
        assert_eq!(shown(&mut harness), None);
        Ok(())
    }

    #[test]
    fn a_provided_view_drops_the_pending_image() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["a.png"])?;
        assert!(pending(&mut harness).is_some());
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pane: canopy::NodeId = context
                .create_detached(canopy_widgets::Text::new("the diff"))?
                .into();
            let footer = crate::PaneFooter {
                focused: String::new(),
                unfocused: String::new(),
            };
            browser.provide_view(context, View::Diff, pane, footer, crate::PaneKeys::View)?;
            browser.set_view_applies(View::Diff, true);
            browser.sync_views(context)
        })?;
        assert_eq!(pending(&mut harness), None);
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.view_ready()));
        hold(&mut harness, false);
        harness.render()?;
        assert!(harness.tbuf().contains_text("the diff"));
        Ok(())
    }

    #[test]
    fn a_file_replaced_while_it_loads_loads_again() -> anyhow::Result<()> {
        let (root, mut harness) = site()?;
        select(&mut harness, &["a.png"])?;
        let first = pending(&mut harness);
        fs::write(root.path().join("a.png"), "not an image")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.sync_panes(context)
        })?;
        assert_ne!(
            pending(&mut harness),
            first,
            "a changed file is a new request"
        );
        hold(&mut harness, false);
        wait_for_view(&mut harness)?;
        assert!(harness.tbuf().contains_text("image unavailable"));
        Ok(())
    }

    #[test]
    fn a_flat_listing_and_a_return_through_history_load_images() -> anyhow::Result<()> {
        let (root, mut harness) = site()?;
        fs::create_dir(root.path().join("sub"))?;
        hold(&mut harness, false);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)?;
            browser.select_named(context, "b.png".into())
        })?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(harness
                .with_root_widget(|browser: &mut FileSelect| browser.selected_name() == "b.png"))
        })?;
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("b.png"));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)
        })?;

        select(&mut harness, &["c.png"])?;
        wait_for_view(&mut harness)?;
        let sub = root.path().canonicalize()?.join("sub");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.jump_to(context, &sub, None)?;
            browser.back(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "c.png"
        );
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("c.png"));
        Ok(())
    }

    #[test]
    fn a_find_that_ranks_an_image_first_loads_it() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        hold(&mut harness, false);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_fuzzy(context)?;
            browser.set_find_fuzzy(context, "c.png".into())
        })?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.find_state() == crate::FindProgress::Complete
            }))
        })?;
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("c.png"));
        Ok(())
    }

    #[test]
    fn unmounting_drops_the_loader() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["a.png"])?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            canopy::Widget::on_unmount(browser, context);
            assert!(browser.images.loader.is_none() && !browser.images.loading());
            Ok(())
        })?;
        Ok(())
    }

    /// Return the file names in the cache.
    fn cached(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .images
                .cache
                .entries
                .iter()
                .map(|(key, _)| {
                    key.path()
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        })
    }

    #[test]
    fn a_step_finds_the_next_image_prefetched_in_its_direction() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        hold(&mut harness, false);
        select(&mut harness, &["a.png"])?;
        wait_for_view(&mut harness)?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(cached(harness).contains(&"b.png".to_owned()))
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, 1)
        })?;
        assert_eq!(pending(&mut harness), None, "the step needs no request");
        assert_eq!(shown(&mut harness).as_deref(), Some("b.png"));

        select(&mut harness, &["c.png"])?;
        wait_for_view(&mut harness)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.images.cache = PreviewCache::default();
            browser.images.prefetched = None;
        });
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, -1)
        })?;
        wait_for_view(&mut harness)?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(cached(harness).contains(&"a.png".to_owned()))
        })?;
        Ok(())
    }

    #[test]
    fn a_request_takes_over_the_prefetch_of_its_image() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        hold(&mut harness, false);
        select(&mut harness, &["a.png"])?;
        wait_for_view(&mut harness)?;
        hold(&mut harness, true);
        let prefetch = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.images.cache = PreviewCache::default();
            browser.images.prefetched = None;
            browser.images.prefetching = None;
            browser.prefetch_next(context);
            Ok(browser.images.prefetching.as_ref().map(|(id, _)| *id))
        })?;
        assert!(prefetch.is_some(), "b.png is the next image");
        select(&mut harness, &["b.png"])?;
        assert_eq!(pending(&mut harness).map(|(id, _)| id), prefetch);
        let waiting = harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .images
                .loader
                .as_ref()
                .unwrap()
                .shared
                .slot()
                .request
                .is_some()
        });
        assert!(!waiting, "no second request for the same image");
        hold(&mut harness, false);
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("b.png"));
        Ok(())
    }

    #[test]
    fn the_previous_image_stays_between_images_until_the_delay() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        hold(&mut harness, false);
        select(&mut harness, &["a.png"])?;
        wait_for_view(&mut harness)?;
        hold(&mut harness, true);
        select_uncached(&mut harness, &["b.png"])?;
        assert_eq!(shown(&mut harness).as_deref(), Some("a.png"));
        assert_ne!(pane_image(&mut harness), Size::new(1, 1));
        harness.render()?;
        assert!(
            harness.buf().screen_text().contains("loading"),
            "the footer says so"
        );
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser.images.placeholder_delay = Duration::ZERO;
        });
        select(&mut harness, &["c.png"])?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(shown(harness).is_none())
        })?;
        assert_eq!(pane_image(&mut harness), Size::new(1, 1));
        hold(&mut harness, false);
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("c.png"));
        hold(&mut harness, true);
        select_uncached(&mut harness, &["0-notes.txt", "b.png"])?;
        assert_eq!(pane_image(&mut harness), Size::new(1, 1));
        Ok(())
    }

    #[test]
    fn a_takeover_then_a_cancel_drops_the_prefetch() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        hold(&mut harness, false);
        select(&mut harness, &["a.png"])?;
        wait_for_view(&mut harness)?;
        hold(&mut harness, true);
        let prefetch = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.images.cache = PreviewCache::default();
            browser.images.prefetched = None;
            browser.images.prefetching = None;
            browser.prefetch_next(context);
            Ok(browser.images.prefetching.as_ref().map(|(id, _)| *id))
        })?;
        let prefetch = prefetch.expect("b.png is the next image");
        select(&mut harness, &["b.png"])?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            let shared = &browser.images.loader.as_ref().unwrap().shared;
            assert_eq!(
                shared.latest.load(Ordering::Acquire),
                prefetch,
                "the takeover is the foreground request"
            );
            assert!(!shared.gives_way(prefetch, false));
        });
        select(&mut harness, &["0-notes.txt"])?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            let shared = &browser.images.loader.as_ref().unwrap().shared;
            assert!(shared.slot().prefetch.is_none(), "the queued prefetch goes");
            assert!(shared.gives_way(prefetch, false), "a running one is stale");
            assert!(browser.images.pending.is_none());
            assert!(browser.images.prefetching.is_none());
        });

        select(&mut harness, &["a.png"])?;
        hold(&mut harness, false);
        wait_for_view(&mut harness)?;
        hold(&mut harness, true);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.images.cache = PreviewCache::default();
            browser.images.prefetched = None;
            browser.prefetch_next(context);
            assert!(browser.images.prefetching.is_some());
            browser.cancel_image();
            assert!(
                browser.images.prefetching.is_none(),
                "the bookkeeping clears"
            );
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_selection_by_name_sets_the_prefetch_direction() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["c.png", "b.png"])?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.images.direction),
            -1
        );
        select(&mut harness, &["c.png"])?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.images.direction),
            1
        );
        Ok(())
    }

    /// A previewer that says every book has this many pages.
    struct Books(usize);

    impl PreviewHandler for Books {
        fn meta(&self) -> PreviewMeta {
            PreviewMeta {
                kind: PreviewKind::Paged,
                label: "book",
                has_raw: false,
                prefetch_in_listing: false,
            }
        }

        fn extensions(&self) -> &'static [&'static str] {
            &["book"]
        }

        fn matches(&self, _path: &Path) -> bool {
            true
        }

        fn load(
            &self,
            _path: &Path,
            params: PreviewParams,
            _cancel: &PreviewCancel,
        ) -> std::result::Result<PreviewOutput, String> {
            Ok(PreviewOutput::Paged(PagedFrame {
                page: params.page,
                page_count: self.0,
                image: RgbaImage::new(2, 2),
            }))
        }
    }

    #[test]
    fn new_handlers_load_the_shown_file_again() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("a.book"), "")?;
        let books = |pages| PreviewRegistry::new().with_handler(Books(pages));
        let mut harness = Harness::builder(FileSelect::new(root.path())?.with_previews(books(1)))
            .register::<FileSelect>()
            .size(60, 12)
            .build()?;
        let pages = |harness: &mut Harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.view_page_count(context)
            })
        };
        wait_for_view(&mut harness)?;
        assert_eq!(pages(&mut harness)?, Some(1));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_previews(context, books(2))
        })?;
        wait_for_view(&mut harness)?;
        assert_eq!(pages(&mut harness)?, Some(2));
        Ok(())
    }

    #[test]
    fn a_dead_worker_fails_its_image_and_the_next_starts_another() -> anyhow::Result<()> {
        let (_root, mut harness) = site()?;
        select(&mut harness, &["a.png"])?;
        harness.with_root_widget(|browser: &mut FileSelect| browser.kill_view_loader());
        harness.wait_until(Duration::from_secs(5), |harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_images(context)?;
                Ok(browser.images.loader.is_none())
            })
        })?;
        assert_eq!(pending(&mut harness), None);
        assert!(
            harness
                .with_root_widget(|browser: &mut FileSelect| browser.view_pane == ViewPane::Text),
            "the view says why the image failed"
        );
        hold(&mut harness, false);
        select(&mut harness, &["b.png"])?;
        wait_for_view(&mut harness)?;
        assert_eq!(shown(&mut harness).as_deref(), Some("b.png"));
        Ok(())
    }
}
