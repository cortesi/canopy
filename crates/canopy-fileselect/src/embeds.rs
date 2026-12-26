//! Resolving a Markdown note's local links off the UI thread: loading what it
//! embeds, checking whether its links name anything, and finding where a
//! followed link leads.
//!
//! One worker keeps the indexes that name searches use, one per notes root.
//! The browser watches each indexed root through the host's watch feed, and
//! a change marks its index stale and asks the reader to check the shown
//! note's links and embeds again. Images are decoded again only when their
//! own directory changes, so a build below the root decodes nothing.

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs,
    io::Read,
    mem,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use canopy::{
    Context, NodeId,
    error::Result,
    geom::Size,
    runtime::{NodeWakeHandle, PollLifetime, WakeOnExit, WakeSender, wake_channel},
};
use canopy_markdown::{
    Markdown,
    document::LocalLink,
    host::{FollowRequest, ReaderEvents, Reply, ResourceKind, ResourceRequest},
};

use crate::{
    FileSelect, NotesRoot,
    feed::{WatchTerms, Watching},
    gitignore,
    links::{self, Indexes, Resolution},
};

/// Largest image file an embed decodes.
const EMBED_FILE_LIMIT: u64 = 16 * 1024 * 1024;
/// Largest note an embed reads.
const NOTE_FILE_LIMIT: u64 = 256 * 1024;
/// Largest edge of an embedded image's thumbnail, in pixels. An embed takes
/// at most the prose width, eight pixels to a column.
const EMBED_EDGE: u32 = 768;
/// Finished work waiting for the browser.
const DONE_CAPACITY: usize = 16;
/// Roots whose indexes the browser watches at once, as the worker keeps them.
const WATCHED_ROOTS: usize = 4;
/// Image directories the browser watches for one note.
const IMAGE_DIRECTORIES: usize = 16;
/// Images whose directories the browser follows for one note.
const IMAGES: usize = 256;

/// Where a link was written: the note that holds it, and the note's notes
/// root.
#[derive(Clone)]
struct Origin {
    /// The note.
    from: PathBuf,
    /// Its notes root, when the host found one.
    notes: Option<NotesRoot>,
}

/// One piece of work for the worker.
enum Work {
    /// Load what a resource request asks for.
    Load {
        /// The reader that asked.
        reader: NodeId,
        /// The reader's request id.
        id: u64,
        /// What the request asks for.
        kind: ResourceKind,
        /// Where the link was written.
        origin: Origin,
        /// The link.
        link: LocalLink,
    },
    /// Find where a followed link leads.
    Follow {
        /// The reader that asked.
        reader: NodeId,
        /// The reader's host request id.
        id: u64,
        /// Where the link was written.
        origin: Origin,
        /// The link.
        link: LocalLink,
    },
    /// Read a root's index ahead of its first search.
    Prepare(PathBuf),
    /// A root's files may have changed.
    Stale(PathBuf),
    /// The browser no longer watches a root, so its index goes.
    Forget(PathBuf),
    /// Whether a live watch covers a root, which keeps its index fresh.
    Watch(PathBuf, bool),
    /// Drop every index and every watch, as when the host's watch service
    /// changes.
    Reset,
    /// Wait until the sender of the channel speaks or goes, for tests.
    #[cfg(test)]
    Hold(Receiver<()>),
    /// Stop, as a panic stops the worker, for tests.
    #[cfg(test)]
    Die,
}

/// What the worker finished.
enum Done {
    /// A resource, by reader and request id, with the canonical path it was
    /// read from when the link named a file in scope.
    Resource(NodeId, u64, Reply, Option<PathBuf>),
    /// Where a followed link leads, by reader and host request id.
    Followed(NodeId, u64, Resolution),
}

/// A worker thread that resolves a note's links, reads what it embeds, and
/// decodes images.
///
/// | Request | Tracked in | Terminal answer |
/// | --- | --- | --- |
/// | load | `Links::loads` | the resource, or failed once the worker dies |
/// | follow | `Links::follows` | the resolution, or failed once the worker dies |
///
/// The worker's end wakes the browser, whose poll sees the channel closed,
/// and so does the next send, and the browser answers every outstanding
/// request then.
pub(crate) struct EmbedLoader {
    /// Work to do.
    work: Sender<Work>,
    /// Finished work.
    done: Receiver<Done>,
}

impl EmbedLoader {
    /// Start the worker, which wakes the browser as each piece finishes,
    /// and through `wake` as its thread ends, by return or by panic, so the
    /// browser's next poll answers what the worker held. Its indexes are
    /// kept fresh by the browser's watches of their roots, and by their age
    /// otherwise.
    fn start(wake: NodeWakeHandle, done: WakeSender<Done>, receiver: Receiver<Done>) -> Self {
        let (work, queue) = mpsc::channel::<Work>();
        let exit = WakeOnExit(wake);
        thread::spawn(move || {
            let _exit = exit;
            let mut indexes = Indexes::default();
            let mut waiting = VecDeque::new();
            while let Some(work) = next(&queue, &mut waiting) {
                let finished = match work {
                    Work::Load {
                        reader,
                        id,
                        kind,
                        origin,
                        link,
                    } => {
                        let (resource, path) = load(kind, &origin, &link, &mut indexes);
                        Done::Resource(reader, id, resource, path)
                    }
                    Work::Follow {
                        reader,
                        id,
                        origin,
                        link,
                    } => Done::Followed(
                        reader,
                        id,
                        links::resolve(&origin.from, &link, origin.notes.as_ref(), &mut indexes),
                    ),
                    Work::Prepare(root) => {
                        indexes.prepare(&root);
                        continue;
                    }
                    Work::Stale(root) => {
                        indexes.stale(&root);
                        continue;
                    }
                    Work::Forget(root) => {
                        indexes.forget(&root);
                        continue;
                    }
                    Work::Watch(root, live) => {
                        indexes.watch(&root, live);
                        continue;
                    }
                    Work::Reset => {
                        indexes = Indexes::default();
                        continue;
                    }
                    #[cfg(test)]
                    Work::Hold(release) => {
                        let _ = release.recv();
                        continue;
                    }
                    #[cfg(test)]
                    Work::Die => break,
                };
                if done.send(finished).is_err() {
                    break;
                }
            }
        });
        Self {
            work,
            done: receiver,
        }
    }
}

/// The next piece of work: whatever came in, taken in order, but with every
/// waiting follow and index message before the next load, so a followed link
/// never waits behind image decodes. Nothing when the browser has gone.
fn next(queue: &Receiver<Work>, waiting: &mut VecDeque<Work>) -> Option<Work> {
    if waiting.is_empty() {
        waiting.push_back(queue.recv().ok()?);
    }
    waiting.extend(queue.try_iter());
    let at = waiting
        .iter()
        .position(|work| !matches!(work, Work::Load { .. }))
        .unwrap_or(0);
    waiting.remove(at)
}

/// Find what a link from `origin` names, as a link from its note finds a
/// file: report whether it names anything, read a note, or decode a bounded
/// thumbnail of an image. What it finds must lie within the note's notes
/// root, or its directory without one. The canonical path read comes back
/// with the resource, once the link names a file in scope.
fn load(
    kind: ResourceKind,
    origin: &Origin,
    link: &LocalLink,
    indexes: &mut Indexes,
) -> (Reply, Option<PathBuf>) {
    let path = match links::resolve(&origin.from, link, origin.notes.as_ref(), indexes) {
        Resolution::Found(path) => path,
        Resolution::Missing => return (Reply::Missing, None),
        Resolution::Indeterminate(reason) => return (Reply::Failed(reason.into()), None),
    };
    let Some(scope) = links::scope(&origin.from, origin.notes.as_ref()) else {
        return (Reply::Missing, None);
    };
    // The canonical path is the one read, so a link swapped in after the
    // check cannot lead outside.
    let path = match links::within(&path, &scope) {
        Ok(path) => path,
        Err(links::Outside::Gone) => return (Reply::Missing, None),
        Err(links::Outside::Outside) => {
            return (Reply::Failed("outside the notes root".into()), None);
        }
    };
    let resource = read_resource(kind, &path);
    (resource, Some(path))
}

/// Read what a request of `kind` asks of the file at the canonical `path`.
fn read_resource(kind: ResourceKind, path: &Path) -> Reply {
    if kind == ResourceKind::Link {
        return Reply::Found;
    }
    let limit = if kind == ResourceKind::Note {
        NOTE_FILE_LIMIT
    } else {
        EMBED_FILE_LIMIT
    };
    // A device or a pipe reports no useful length, and can read forever or
    // block the worker.
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => return Reply::Failed("a directory".into()),
        Ok(meta) if !meta.is_file() => return Reply::Failed("not a file".into()),
        Ok(meta) if meta.len() > limit => {
            return Reply::Failed("too large to show".into());
        }
        Ok(_) => {}
        Err(error) => return Reply::Failed(error.to_string()),
    }
    if kind == ResourceKind::Note {
        // The file can grow after its length is read.
        let mut bytes = Vec::new();
        return match fs::File::open(path)
            .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        {
            Ok(_) if bytes.len() as u64 > limit => Reply::Failed("too large to show".into()),
            Ok(_) => Reply::Text(String::from_utf8_lossy(&bytes).into_owned()),
            Err(error) => Reply::Failed(error.to_string()),
        };
    }
    match canopy_widgets::read_preview(path, Size::new(EMBED_EDGE, EMBED_EDGE)) {
        Ok(image) => Reply::Image(Arc::new(image)),
        Err(error) => Reply::Failed(error.to_string()),
    }
}

/// Answer the request `id` of `reader`.
fn reply(context: &mut dyn Context, reader: NodeId, id: u64, reply: Reply) -> Result<()> {
    context.with_widget_mut(reader, |reader: &mut Markdown, context| {
        reader.reply(context, id, reply)
    })
}

/// Return the answer to what a stopped worker held.
fn worker_stopped() -> Reply {
    Reply::Failed("the link worker stopped".into())
}

/// How the reader's document's links resolve: its notes root, the roots
/// the worker indexes, and the followed links waiting for it.
#[derive(Default)]
pub(crate) struct Links {
    /// The document's notes root.
    pub(crate) notes: Option<NotesRoot>,
    /// The roots the worker indexes, each with the host's watch of it, most
    /// recently used last.
    pub(crate) roots: VecDeque<(PathBuf, Option<Watching>)>,
    /// Followed links waiting for the worker.
    pub(crate) follows: Vec<PendingFollow>,
    /// Followed links a stopped worker held, which fail on the next poll.
    pub(crate) orphaned: Vec<PendingFollow>,
    /// Loads the worker has not answered, by reader and request id.
    pub(crate) loads: Vec<(NodeId, u64)>,
    /// Loads a stopped worker held, which fail on the next poll.
    pub(crate) lost: Vec<(NodeId, u64)>,
    /// Whether the document asked the host for anything, so its root needs
    /// watching.
    pub(crate) asked: bool,
    /// Whether the notes root lookup changed while the document showed, so
    /// its links resolve again.
    pub(crate) recheck: bool,
    /// The shown document's images, by the directory each was read from.
    pub(crate) images: Images,
}

/// The shown document's images and the watches of their directories, so a
/// change in one directory decodes only the images read from it.
#[derive(Default)]
pub(crate) struct Images {
    /// The document's epoch.
    epoch: Option<u64>,
    /// Image requests the worker has not answered, by id, with their
    /// destinations.
    asked: HashMap<u64, String>,
    /// Each directory images were read from: its destinations and the
    /// host's watch of it.
    pub(crate) directories: Vec<(PathBuf, BTreeSet<String>, Option<Watching>)>,
    /// The destinations each recheck named, for tests.
    #[cfg(test)]
    pub(crate) rechecks: Vec<Vec<String>>,
}

impl Images {
    /// Follow the document of `epoch`, dropping a replaced document's
    /// images and watches.
    fn follow(&mut self, epoch: Option<u64>) {
        if self.epoch != epoch {
            *self = Self {
                epoch,
                ..Self::default()
            };
        }
    }

    /// The number of images followed or asked for.
    fn count(&self) -> usize {
        self.asked.len()
            + self
                .directories
                .iter()
                .map(|(_, destinations, _)| destinations.len())
                .sum::<usize>()
    }

    /// Note that request `id` asks for the image at `destination`, while
    /// the bound leaves room.
    fn ask(&mut self, id: u64, destination: String) {
        let followed = self
            .directories
            .iter()
            .any(|(_, destinations, _)| destinations.contains(&destination));
        if followed || self.count() < IMAGES {
            self.asked.insert(id, destination);
        }
    }

    /// Follow the directory of `path`, which the answer to request `id` was
    /// read from. An answer to a replaced document's request names no
    /// request here, and is ignored.
    fn answered(&mut self, id: u64, path: Option<&Path>) {
        let Some(destination) = self.asked.remove(&id) else {
            return;
        };
        let Some(directory) = path.and_then(Path::parent) else {
            return;
        };
        if let Some((_, destinations, _)) = self
            .directories
            .iter_mut()
            .find(|(watched, _, _)| watched == directory)
        {
            destinations.insert(destination);
        } else if self.directories.len() < IMAGE_DIRECTORIES {
            self.directories
                .push((directory.to_path_buf(), BTreeSet::from([destination]), None));
        }
    }
}

/// A reader that a host mounts and the browser serves: what its documents
/// embed, and its links.
pub(crate) struct HostedReader {
    /// The reader.
    pub(crate) node: NodeId,
    /// The file it shows, which its links resolve from.
    pub(crate) path: PathBuf,
    /// What the reader asks of the browser.
    pub(crate) events: ReaderEvents,
}

/// A followed link waiting for the worker: the document it was followed
/// from, and the link.
pub(crate) struct PendingFollow {
    /// The reader it was followed from.
    pub(crate) reader: NodeId,
    /// The request's id.
    pub(crate) id: u64,
    /// The document's epoch.
    pub(crate) epoch: u64,
    /// The link.
    pub(crate) link: LocalLink,
}

impl FileSelect {
    /// Return whether the browser serves `reader` for a host.
    pub(crate) fn serves(&self, reader: NodeId) -> bool {
        self.hosted_readers
            .iter()
            .any(|hosted| hosted.node == reader)
    }

    /// The worker, started on first use.
    fn loader(&mut self, context: &mut dyn Context) -> Result<&EmbedLoader> {
        if self.embed_loader.is_none() {
            let wake = context.wake_handle(PollLifetime::Node)?;
            let (sender, receiver) = wake_channel(wake.clone(), DONE_CAPACITY);
            let loader = EmbedLoader::start(wake, sender, receiver);
            // A new worker knows no watch. It learns of the roots watched
            // before it started, so their indexes stay fresh.
            for (root, slot) in &self.links.roots {
                if slot.as_ref().is_some_and(Watching::live) {
                    let _ = loader.work.send(Work::Watch(root.clone(), true));
                }
            }
            self.embed_loader = Some(loader);
        }
        Ok(self.embed_loader.as_ref().expect("started above"))
    }

    /// Hand `work` to the worker, starting another once if the worker has
    /// stopped, as a panic stops it. Return whether a worker took it.
    fn send_work(&mut self, context: &mut dyn Context, work: Work) -> Result<bool> {
        let load = match &work {
            Work::Load { reader, id, .. } => Some((*reader, *id)),
            _ => None,
        };
        let sent = match self.loader(context)?.work.send(work) {
            Ok(()) => true,
            Err(mpsc::SendError(work)) => {
                self.lose_loader();
                self.loader(context)?.work.send(work).is_ok()
            }
        };
        if let Some(load) = load {
            // A load no worker took fails on the next poll.
            if sent {
                self.links.loads.push(load);
            } else {
                self.links.lost.push(load);
            }
        }
        Ok(sent)
    }

    /// Drop a worker that stopped. What it held is lost: its follows and
    /// loads fail on the next poll.
    fn lose_loader(&mut self) {
        self.embed_loader = None;
        self.links.orphaned.append(&mut self.links.follows);
        self.links.lost.append(&mut self.links.loads);
    }

    /// Drop the watches of the roots the worker indexes, and their indexes.
    pub(crate) fn forget_link_roots(&mut self) {
        for (root, _) in self.links.roots.drain(..) {
            if let Some(loader) = &self.embed_loader {
                let _ = loader.work.send(Work::Forget(root));
            }
        }
    }

    /// Have the worker drop every index and every watch, as when the host's
    /// watch service arrives or goes.
    pub(crate) fn reset_link_indexes(&mut self) {
        if let Some(loader) = &self.embed_loader {
            let _ = loader.work.send(Work::Reset);
        }
    }

    /// Where the displayed document's links were written, when its epoch is
    /// `epoch`.
    fn origin(&self, epoch: u64) -> Option<Origin> {
        let (shown, from) = self.markdown_document.as_ref()?;
        (*shown == epoch).then(|| Origin {
            from: from.clone(),
            notes: self.links.notes.clone(),
        })
    }

    /// Where the links of `reader` were written: the displayed document's,
    /// when its epoch is `epoch`, or the file of a hosted reader.
    fn origin_of(&self, reader: NodeId, epoch: u64) -> Option<Origin> {
        if self.nodes().is_ok_and(|nodes| nodes.markdown == reader) {
            return self.origin(epoch);
        }
        let hosted = self
            .hosted_readers
            .iter()
            .find(|hosted| hosted.node == reader)?;
        Some(Origin {
            from: hosted.path.clone(),
            notes: self
                .notes_roots
                .as_ref()
                .and_then(|roots| roots(&hosted.path)),
        })
    }

    /// Ask the worker where a link followed in `reader` leads. The answer
    /// arrives in [`Self::poll_markdown_embeds`].
    pub(crate) fn follow_through_worker(
        &mut self,
        context: &mut dyn Context,
        reader: NodeId,
        request: FollowRequest,
    ) -> Result<()> {
        let FollowRequest { id, epoch, link } = request;
        let Some(origin) = self.origin_of(reader, epoch) else {
            let refused = Reply::Refused("no document to follow from".into());
            return reply(context, reader, id, refused);
        };
        let work = Work::Follow {
            reader,
            id,
            origin,
            link: link.clone(),
        };
        if !self.send_work(context, work)? {
            return reply(context, reader, id, worker_stopped());
        }
        self.links.follows.push(PendingFollow {
            reader,
            id,
            epoch,
            link,
        });
        Ok(())
    }

    /// Send the resource request of `reader` to the worker. The links of a
    /// hosted reader resolve from its own file.
    pub(crate) fn load_through_worker(
        &mut self,
        context: &mut dyn Context,
        reader: NodeId,
        request: ResourceRequest,
    ) -> Result<()> {
        let shown = reader == self.nodes()?.markdown;
        let Some(origin) = self.origin_of(reader, request.epoch) else {
            // The reader drops what it asked for a replaced document.
            if shown && self.markdown_document.is_none() {
                return reply(context, reader, request.id, Reply::Missing);
            }
            return Ok(());
        };
        if shown {
            // The document's root needs keeping fresh from now on.
            self.links.asked = true;
            if request.kind == ResourceKind::Image {
                self.links.images.ask(request.id, request.destination);
            }
        }
        let work = Work::Load {
            reader,
            id: request.id,
            kind: request.kind,
            origin,
            link: request.target,
        };
        // A load that no worker takes fails on this poll.
        self.send_work(context, work).map(|_| ())
    }

    /// Bring what the shown document's links resolve against up to date,
    /// before its requests go to the worker.
    pub(crate) fn follow_markdown_links(&mut self, context: &mut dyn Context) -> Result<()> {
        // The images follow the shown document before it asks for any, so
        // the first images of a new note keep their watches.
        let epoch = self.markdown_document.as_ref().map(|(epoch, _)| *epoch);
        self.links.images.follow(epoch);
        // A notes root lookup that arrived while a note showed changes what
        // its links resolve against.
        if mem::take(&mut self.links.recheck) {
            self.recheck_resources(context, |_, _| true)?;
        }
        self.watch_link_roots(context)
    }

    /// Have the view's reader ask again for the resources that `stale` picks,
    /// by kind and by destination.
    fn recheck_resources(
        &self,
        context: &mut dyn Context,
        stale: impl Fn(ResourceKind, &str) -> bool,
    ) -> Result<()> {
        let node = self.nodes()?.markdown;
        context.with_widget_mut(node, |reader: &mut Markdown, _| {
            reader.recheck_resources(stale)
        })
    }

    /// Hand back what the worker finished, and keep the directories of the
    /// images it read watched. An answer for a replaced document is ignored.
    pub(crate) fn poll_markdown_embeds(&mut self, context: &mut dyn Context) -> Result<()> {
        let node = self.nodes()?.markdown;
        self.deliver_finished(context, node)?;
        // The loads a stopped worker held fail, rather than wait forever.
        for (reader, id) in mem::take(&mut self.links.lost) {
            if reader == node {
                self.links.images.answered(id, None);
            } else if !self.serves(reader) {
                continue;
            }
            reply(context, reader, id, worker_stopped())?;
        }
        // The follows a stopped worker held fail, rather than wait forever.
        for pending in mem::take(&mut self.links.orphaned) {
            reply(context, pending.reader, pending.id, worker_stopped())?;
        }
        // The directories of the images just read are watched at once.
        self.watch_image_directories(context)
    }

    /// Hand back what the worker finished: resources to the readers that
    /// asked, and followed links to their replies. `node` is the view's
    /// reader. A reply for a reader the browser no longer serves is dropped.
    fn deliver_finished(&mut self, context: &mut dyn Context, node: NodeId) -> Result<()> {
        let mut finished = Vec::new();
        let mut stopped = false;
        if let Some(loader) = &self.embed_loader {
            loop {
                match loader.done.try_recv() {
                    Ok(done) => finished.push(done),
                    Err(mpsc::TryRecvError::Empty) => break,
                    // The worker went, as a panic ends it.
                    Err(mpsc::TryRecvError::Disconnected) => {
                        stopped = true;
                        break;
                    }
                }
            }
        }
        for done in &finished {
            if let Done::Resource(reader, id, ..) = done {
                self.links.loads.retain(|load| *load != (*reader, *id));
            }
        }
        if stopped {
            self.lose_loader();
        }
        for done in finished {
            match done {
                Done::Resource(reader, id, resource, path) => {
                    if reader == node {
                        self.links.images.answered(id, path.as_deref());
                    } else if !self.serves(reader) {
                        continue;
                    }
                    reply(context, reader, id, resource)?;
                }
                Done::Followed(reader, id, resolution) => {
                    let Some(at) = self
                        .links
                        .follows
                        .iter()
                        .position(|pending| pending.reader == reader && pending.id == id)
                    else {
                        continue;
                    };
                    let pending = self.links.follows.remove(at);
                    let answer = self.finish_follow(context, &pending, resolution);
                    if reader == node || self.serves(reader) {
                        reply(context, reader, id, answer)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Read the index of the notes root at `root` now, rather than on its
    /// first name search, and keep it watched, so it stays fresh.
    pub fn prepare_notes_root(&mut self, context: &mut dyn Context, root: &Path) -> Result<()> {
        self.watch_link_root(context, root)?;
        self.send_work(context, Work::Prepare(root.to_path_buf()))
            .map(|_| ())
    }

    /// Keep the index of `root` watched, as the most recently used root.
    fn watch_link_root(&mut self, context: &mut dyn Context, root: &Path) -> Result<()> {
        let Some(feed) = self.watch_feed.as_deref() else {
            return Ok(());
        };
        let position = self
            .links
            .roots
            .iter()
            .position(|(watched, _)| watched == root);
        let mut entry = if let Some(at) = position {
            self.links.roots.remove(at).expect("a watched root")
        } else {
            if self.links.roots.len() == WATCHED_ROOTS
                && let Some((gone, _)) = self.links.roots.pop_front()
                && let Some(loader) = &self.embed_loader
            {
                let _ = loader.work.send(Work::Forget(gone));
            }
            (root.to_path_buf(), None)
        };
        // A renewed watch starts again, and keeps the root's index fresh.
        if entry.1.is_none()
            && Watching::follow(
                &mut entry.1,
                feed,
                context,
                Some(root),
                WatchTerms {
                    tree: true,
                    skip_hidden: true,
                    filter: true,
                },
                || gitignore::watch_filter(root, &self.ignore_rules),
            )?
            && let Some(loader) = &self.embed_loader
        {
            let _ = loader.work.send(Work::Watch(root.to_path_buf(), true));
        }
        self.links.roots.push_back(entry);
        Ok(())
    }

    /// Keep the roots the worker indexes watched, the displayed document's
    /// most recently, and tell the worker of their changes. A change below
    /// the displayed document's root also asks the reader to check its links
    /// and embeds again. A document without a notes root has no index, so
    /// nothing is watched for it.
    fn watch_link_roots(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.watch_feed.is_none() {
            return Ok(());
        }
        // A document that asks the host for nothing needs no root watched.
        let current = self
            .markdown_document
            .as_ref()
            .filter(|_| self.links.asked)
            .and_then(|_| self.links.notes.as_ref().map(|notes| notes.path.clone()));
        if let Some(root) = &current {
            self.watch_link_root(context, root)?;
        }
        let mut recheck = false;
        let mut stale = Vec::new();
        let mut lost = Vec::new();
        for (root, slot) in &mut self.links.roots {
            if Watching::changed(slot) {
                recheck |= current.as_ref() == Some(root);
                stale.push(root.clone());
                // A watch the host lost leaves its index to age.
                if !slot.as_ref().is_some_and(Watching::live) {
                    lost.push(root.clone());
                }
            }
        }
        if let Some(loader) = &self.embed_loader {
            for root in stale {
                let _ = loader.work.send(Work::Stale(root));
            }
            for root in lost {
                let _ = loader.work.send(Work::Watch(root, false));
            }
        }
        // A changed root rechecks links and notes. Images are read again
        // only when their own directory changes, so a build below the root
        // does not decode them over and over.
        if recheck {
            self.recheck_resources(context, |kind, _| kind != ResourceKind::Image)?;
        }
        Ok(())
    }
}

impl FileSelect {
    /// Keep the shown document's image directories watched, and decode
    /// again only the images of the directories that changed. Changes that
    /// arrive together recheck once. A directory that goes, or an image that
    /// goes from it, rechecks too, so the image shows as missing.
    fn watch_image_directories(&mut self, context: &mut dyn Context) -> Result<()> {
        let epoch = self.markdown_document.as_ref().map(|(epoch, _)| *epoch);
        self.links.images.follow(epoch);
        let Some(feed) = self.watch_feed.as_deref() else {
            return Ok(());
        };
        let mut changed = BTreeSet::new();
        let terms = WatchTerms::default();
        for (directory, destinations, slot) in &mut self.links.images.directories {
            Watching::follow(slot, feed, context, Some(directory), terms, || None)?;
            if Watching::changed(slot) {
                changed.extend(destinations.iter().cloned());
            }
        }
        if !changed.is_empty() {
            #[cfg(test)]
            self.links
                .images
                .rechecks
                .push(changed.iter().cloned().collect());
            self.recheck_resources(context, |kind, destination| {
                kind == ResourceKind::Image && changed.contains(destination)
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
impl FileSelect {
    /// Hold the worker until the returned sender speaks or goes.
    pub(crate) fn hold_loader(&mut self, context: &mut dyn Context) -> Result<Sender<()>> {
        let (release, held) = mpsc::channel();
        self.loader(context)?
            .work
            .send(Work::Hold(held))
            .expect("a live worker");
        Ok(release)
    }

    /// Stop the worker once it reaches this message, ahead of any loads.
    pub(crate) fn kill_loader(&self) {
        if let Some(loader) = &self.embed_loader {
            let _ = loader.work.send(Work::Die);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{IMAGE_DIRECTORIES, IMAGES, Images};

    #[test]
    fn images_follow_their_directories_within_bounds() {
        let mut images = Images::default();
        images.follow(Some(1));
        images.ask(1, "a/one.png".into());
        images.ask(2, "b/two.png".into());
        images.answered(1, Some(Path::new("/n/a/one.png")));
        images.answered(2, None);
        images.answered(9, Some(Path::new("/n/c/stale.png")));
        assert_eq!(
            images.directories.len(),
            1,
            "a missing or stale reply adds none"
        );
        assert_eq!(images.directories[0].0, Path::new("/n/a"));

        // A replaced document drops what the last one followed.
        images.follow(Some(2));
        assert!(images.directories.is_empty());
        images.answered(1, Some(Path::new("/n/a/one.png")));
        assert!(
            images.directories.is_empty(),
            "an old request is not followed"
        );

        for id in 0..(IMAGES as u64 + 10) {
            images.ask(id, format!("d{}/{id}.png", id % 40));
        }
        assert_eq!(images.count(), IMAGES);
        for id in 0..IMAGES as u64 {
            let path = format!("/n/d{}/{id}.png", id % 40);
            images.answered(id, Some(Path::new(&path)));
        }
        assert_eq!(images.directories.len(), IMAGE_DIRECTORIES);
    }
}
