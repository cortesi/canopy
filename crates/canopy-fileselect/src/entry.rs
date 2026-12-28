//! Filesystem entries, bounded directory reads, and view loading.

use std::{
    cmp,
    collections::{BTreeMap, hash_map::RandomState},
    ffi::OsStr,
    fs::{self, File},
    hash::{BuildHasher as _, Hasher as _},
    io::{self, Read},
    path::{Path, PathBuf},
    str,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use canopy_options::OptionEnum;
use canopy_widgets::table::TableData;

use crate::{
    binary,
    column_metadata::{ChangeLabel, Column},
    gitignore::GitIgnores,
    tables,
};

/// The order a directory listing sorts in. Scripts name it in `snake_case`,
/// such as `"natural"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, OptionEnum)]
pub enum Order {
    /// Directories first, then names case-insensitively. The default.
    #[default]
    Natural,
    /// Names case-insensitively, at every depth, with directories mixed in.
    Alphabetic,
    /// Files ranked by size.
    Size,
    /// Files ranked by modification time.
    Modified,
    /// Files ranked by creation time.
    Created,
    /// Entries in randomized order.
    Random,
}

impl Order {
    /// Return the metadata column this order reads.
    pub(crate) fn column(self) -> Option<Column> {
        match self {
            Self::Natural | Self::Alphabetic | Self::Random => None,
            Self::Size => Some(Column::Size),
            Self::Modified => Some(Column::Modified),
            Self::Created => Some(Column::Created),
        }
    }

    /// Return whether sorting needs entry metadata.
    pub(crate) fn needs_metadata(self) -> bool {
        self.column().is_some()
    }

    /// Return whether flat mode must index the full tree before paging so
    /// every directory participates in the global sort order.
    pub(crate) fn uses_index(self) -> bool {
        self.needs_metadata() || self == Self::Random
    }
}

/// Generate a fresh non-zero seed for [`Order::Random`] using OS entropy
/// mixed with a monotonic counter so consecutive shuffles always differ.
pub(crate) fn next_random_seed() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let mixed = splitmix64(hasher.finish());
    if mixed == 0 { 1 } else { mixed }
}

/// Compute a uniformly distributed 64-bit sort value for `path` under `seed`,
/// giving stable pagination and watches within a shuffle while mixing entries
/// across every directory.
pub(crate) fn random_sort_value(seed: u64, path: &Path) -> i128 {
    let mut hash = seed ^ 0xcbf2_9ce4_8422_2325_u64;
    for &byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3_u64);
    }
    i128::from(splitmix64(hash ^ seed.rotate_left(17)))
}

/// Finalize `x` with `SplitMix64` avalanche mixing.
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Sort direction of the active order. Scripts name it in `snake_case`, such
/// as `"ascending"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, OptionEnum)]
pub enum SortDirection {
    /// Smallest, oldest, or A to Z first.
    #[default]
    Ascending,
    /// Largest, newest, or Z to A first.
    Descending,
}

impl SortDirection {
    /// Return the opposite direction.
    pub(crate) fn flipped(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// One entry's cached sort key, ordered by the active direction.
///
/// Directories lead, and entries without metadata always trail; only the value
/// and the name break ties by direction.
struct SortKey {
    /// 0 for a directory, 1 for anything else.
    directory: u8,
    /// 0 when the order's value is present, 1 when it is missing.
    missing: u8,
    /// Size in bytes or time as signed nanoseconds from the Unix epoch.
    value: i128,
    /// Name without ASCII case.
    lower: String,
    /// Exact name.
    exact: String,
    /// Whether the value and names rank in reverse.
    descending: bool,
}

impl PartialEq for SortKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == cmp::Ordering::Equal
    }
}

impl Eq for SortKey {}

impl PartialOrd for SortKey {
    fn partial_cmp(&self, other: &Self) -> Option<cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> cmp::Ordering {
        let directed = |order: cmp::Ordering| {
            if self.descending {
                order.reverse()
            } else {
                order
            }
        };
        self.directory
            .cmp(&other.directory)
            .then_with(|| self.missing.cmp(&other.missing))
            .then_with(|| directed(self.value.cmp(&other.value)))
            .then_with(|| {
                directed(
                    self.lower
                        .cmp(&other.lower)
                        .then_with(|| self.exact.cmp(&other.exact)),
                )
            })
    }
}

/// Return the sort value that `order` reads from `metadata` (or computes from
/// `(random_seed, path)` for [`Order::Random`]), or nothing when metadata
/// lacks it.
pub(crate) fn order_value_for(
    metadata: Option<EntryMetadata>,
    order: Order,
    random_seed: u64,
    path: &Path,
) -> Option<i128> {
    match order {
        Order::Natural | Order::Alphabetic => Some(0),
        Order::Random => Some(random_sort_value(random_seed, path)),
        Order::Size => metadata.map(|metadata| i128::from(metadata.len)),
        Order::Modified => metadata
            .and_then(|metadata| metadata.modified)
            .map(time_key),
        Order::Created => metadata.and_then(|metadata| metadata.created).map(time_key),
    }
}

/// Return a time as signed nanoseconds from the Unix epoch.
pub(crate) fn time_key(time: SystemTime) -> i128 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(age) => i128::try_from(age.as_nanos()).unwrap_or(i128::MAX),
        Err(error) => -i128::try_from(error.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

/// Maximum bytes read from one file view.
pub(crate) const FILE_VIEW_LIMIT: u64 = 256 * 1024;
/// Maximum real entries retained from one directory read.
pub(crate) const DIRECTORY_ENTRY_LIMIT: usize = 20_000;

/// A loaded directory and whether more entries were omitted.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Listing {
    pub(crate) entries: Vec<Entry>,
    pub(crate) truncated: bool,
}

/// One filesystem entry shown in a pane.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) kind: EntryKind,
    /// Metadata for the listing columns, read only while a column needs it.
    pub(crate) metadata: Option<EntryMetadata>,
}

/// What the listing columns show for one entry.
///
/// The values follow a symlink to its target, so they describe what opening
/// the entry would show. A platform that cannot report a field leaves it
/// `None` and the column renders a dash.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct EntryMetadata {
    /// Size in bytes.
    pub(crate) len: u64,
    /// Last modification time.
    pub(crate) modified: Option<SystemTime>,
    /// Creation time, absent where the platform does not report one.
    pub(crate) created: Option<SystemTime>,
    /// Unix mode bits, absent on other platforms.
    pub(crate) mode: Option<u32>,
    /// Line count of a text file, read only for [`Detail::Lines`].
    pub(crate) lines: Option<LineCount>,
}

/// How much one read learns of each entry for the listing columns.
///
/// The levels rise in cost, so the greater of two levels serves both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Detail {
    /// Names and kinds only, so ordinary browsing stays stat-free.
    #[default]
    Plain,
    /// One stat per entry.
    Stat,
    /// One stat per entry, and a bounded read of each regular file that
    /// counts its lines.
    Lines,
}

/// The lines of a text file, counted as the view counts them, from at most
/// [`FILE_VIEW_LIMIT`] bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineCount {
    /// Lines in the bytes read.
    pub(crate) lines: u64,
    /// Whether the file goes on past the bytes read, so the file has at
    /// least `lines` lines.
    pub(crate) partial: bool,
}

/// Read the metadata the columns show for one entry at `detail`. A plain
/// read learns nothing, so it costs no stat.
pub(crate) fn entry_metadata(path: &Path, detail: Detail) -> Option<EntryMetadata> {
    if detail == Detail::Plain {
        return None;
    }
    let metadata = fs::metadata(path).ok()?;
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt as _;
        Some(metadata.permissions().mode())
    };
    #[cfg(not(unix))]
    let mode = None;
    // Only a regular file is read: a FIFO or a device can block the read or
    // never end.
    let lines = (detail == Detail::Lines && metadata.is_file())
        .then(|| line_count(path, &metadata))
        .flatten();
    Some(EntryMetadata {
        len: metadata.len(),
        modified: metadata.modified().ok(),
        created: metadata.created().ok(),
        mode,
        lines,
    })
}

/// A line count with the size and modification time of the file it was
/// counted from.
struct CachedLines {
    len: u64,
    modified: SystemTime,
    /// The count, or nothing for a file that holds no text.
    lines: Option<LineCount>,
}

/// Line counts read so far, by path.
///
/// A listing with the lines column reads its directory again on each
/// metadata poll and each visit. The cache keeps a file whose size and
/// modification time stay the same from being read again.
static LINE_COUNTS: Mutex<BTreeMap<PathBuf, CachedLines>> = Mutex::new(BTreeMap::new());
/// Paths the line count cache holds before it starts again empty.
///
/// The current directory and the one in the view can both show the column.
/// The cache holds the most entries of both with room to spare, or each poll
/// would read all of their files again.
const LINE_COUNT_CACHE_LIMIT: usize = 4 * DIRECTORY_ENTRY_LIMIT;

/// Return the line count of the regular file at `path`, whose stat is
/// `metadata`, from the cache when the file has not changed since its count.
fn line_count(path: &Path, metadata: &fs::Metadata) -> Option<LineCount> {
    let len = metadata.len();
    let Ok(modified) = metadata.modified() else {
        return count_lines(path).ok().flatten();
    };
    let fresh = |cached: &CachedLines| cached.len == len && cached.modified == modified;
    if let Some(cached) = lock_line_counts().get(path).filter(|cached| fresh(cached)) {
        return cached.lines;
    }
    // The lock is not held over the read, so workers count files at once.
    // A file that cannot be read stays out of the cache, to be tried again.
    let lines = count_lines(path).ok()?;
    let mut cache = lock_line_counts();
    if cache.len() >= LINE_COUNT_CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(
        path.to_path_buf(),
        CachedLines {
            len,
            modified,
            lines,
        },
    );
    lines
}

/// Lock the line count cache. A thread that panicked holding the lock left
/// whole entries, so the cache stays usable.
fn lock_line_counts() -> MutexGuard<'static, BTreeMap<PathBuf, CachedLines>> {
    LINE_COUNTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Count the lines of a file from at most [`FILE_VIEW_LIMIT`] bytes, as
/// [`TextCounts`] does, or return nothing when a NUL byte shows the file
/// holds no text.
fn count_lines(path: &Path) -> io::Result<Option<LineCount>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(FILE_VIEW_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    let partial = bytes.len() as u64 > FILE_VIEW_LIMIT;
    bytes.truncate(usize::try_from(FILE_VIEW_LIMIT).expect("view limit fits usize"));
    if bytes.contains(&0) {
        return Ok(None);
    }
    // A final line without a line break counts, as `str::lines` counts it.
    let breaks = memchr::memchr_iter(b'\n', &bytes).count();
    let open = bytes.last().is_some_and(|byte| *byte != b'\n');
    Ok(Some(LineCount {
        lines: (breaks + usize::from(open)) as u64,
        partial,
    }))
}

/// Display classification for a filesystem entry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Directory,
    File,
    Symlink,
    Other,
}

impl From<fs::FileType> for EntryKind {
    /// Classify a file type that does not follow symlinks.
    fn from(file_type: fs::FileType) -> Self {
        if file_type.is_dir() {
            Self::Directory
        } else if file_type.is_file() {
            Self::File
        } else if file_type.is_symlink() {
            Self::Symlink
        } else {
            Self::Other
        }
    }
}

impl Entry {
    /// A host's text row has an empty paging key. Every file row has an
    /// absolute path, so the key cannot collide with a changed file.
    pub(crate) fn leading_text(name: &str) -> Self {
        Self {
            name: name.into(),
            path: PathBuf::new(),
            kind: EntryKind::Other,
            metadata: None,
        }
    }

    /// A lightweight placeholder file entry kept while the flat worker reloads
    /// a hidden change listing, so provided views stay mounted.
    pub(crate) fn placeholder_file(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        Self {
            name,
            path,
            kind: EntryKind::File,
            metadata: None,
        }
    }

    pub(crate) fn is_virtual(&self) -> bool {
        self.path.as_os_str().is_empty()
    }

    /// Return the pane label for this entry.
    pub(crate) fn label(&self) -> String {
        let suffix = match self.kind {
            EntryKind::Directory => "/",
            EntryKind::Symlink => "@",
            EntryKind::File | EntryKind::Other => "",
        };
        format!("{}{suffix}", self.name)
    }

    /// Return whether this entry opens as a directory.
    ///
    /// Only a symlink needs the filesystem to answer, so an ordinary listing
    /// costs nothing beyond the read that built it.
    pub(crate) fn leads_to_directory(&self) -> bool {
        match self.kind {
            EntryKind::Directory => true,
            EntryKind::Symlink => self.path.is_dir(),
            EntryKind::File | EntryKind::Other => false,
        }
    }

    /// Return the style suffix for this entry.
    pub(crate) fn style(&self) -> &'static str {
        if self.is_virtual() {
            return "virtual";
        }
        match self.kind {
            EntryKind::Directory => "directory",
            EntryKind::Symlink => "symlink",
            EntryKind::File | EntryKind::Other => "text",
        }
    }
}

/// How one directory read filters and ranks its entries.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ListingOptions<'a> {
    /// What the read learns of each entry for the columns and orders.
    pub(crate) metadata: Detail,
    /// Sort order.
    pub(crate) order: Order,
    /// Sort direction.
    pub(crate) direction: SortDirection,
    /// Shuffle seed used when `order == Order::Random`.
    pub(crate) random_seed: u64,
    /// Include dot entries.
    pub(crate) dotfiles: bool,
    /// Leave out the entries that Git ignores.
    pub(crate) gitignore: bool,
    /// Keep only entries with a host change mark, when supplied.
    pub(crate) changes: Option<&'a BTreeMap<PathBuf, ChangeLabel>>,
    /// Keep the directory just left visible, even when filters exclude it.
    pub(crate) return_directory: Option<&'a Path>,
}

impl ListingOptions<'_> {
    /// Natural, stat-free options for the parent listing.
    pub(crate) fn plain(dotfiles: bool) -> Self {
        Self {
            metadata: Detail::Plain,
            order: Order::Natural,
            direction: SortDirection::Ascending,
            random_seed: 0,
            dotfiles,
            gitignore: false,
            changes: None,
            return_directory: None,
        }
    }
}

/// Read and sort a bounded directory listing.
///
/// `options.metadata` reads what the listing columns need of each entry, so
/// ordinary browsing stays stat-free. `options.dotfiles` includes dot entries,
/// which stay out of the listing otherwise; a change filter lists every
/// entry it marks, dot entries too. `options.gitignore` leaves out
/// the entries that Git ignores, by rules that each read takes afresh. The
/// scan stays bounded either way, so skipped entries count against the limit.
///
/// `options.return_directory` stays past the limit too, as it stays past the
/// filters. The scan takes the filesystem's order, so a directory of more
/// entries than the limit would otherwise show the directory just left on
/// one read and not on the next.
pub(crate) fn read_listing(path: &Path, options: ListingOptions<'_>) -> io::Result<Listing> {
    read_listing_within(path, options, DIRECTORY_ENTRY_LIMIT)
}

/// Read a listing as [`read_listing`] does, from at most `limit` scanned
/// entries.
fn read_listing_within(
    path: &Path,
    options: ListingOptions<'_>,
    limit: usize,
) -> io::Result<Listing> {
    let ignored = options.gitignore.then(|| GitIgnores::new(path)).flatten();
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut returned = false;
    for (scanned, entry) in fs::read_dir(path)?.enumerate() {
        if scanned == limit {
            truncated = true;
            break;
        }
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let returning = options.return_directory == Some(path.as_path());
        returned |= returning;
        if !returning {
            match options.changes {
                Some(marks) if !marks.contains_key(&path) => continue,
                None if !options.dotfiles && name.starts_with('.') => continue,
                _ => {}
            }
        }
        let kind = EntryKind::from(entry.file_type()?);
        if !returning
            && ignored
                .as_ref()
                .is_some_and(|ignored| ignored.ignores_entry(&path, kind == EntryKind::Directory))
        {
            continue;
        }
        let metadata = entry_metadata(&path, options.metadata);
        entries.push(Entry {
            name,
            path,
            kind,
            metadata,
        });
    }
    if truncated
        && !returned
        && let Some(left) = options.return_directory
        && let Some(entry) = return_entry(path, left, options.metadata)
    {
        entries.push(entry);
    }
    sort_entries(&mut entries, options);
    Ok(Listing { entries, truncated })
}

/// Return the entry of `left`, the directory just left, when `directory`
/// holds it. This is the one entry a listing reads past its limit, at the
/// cost of one stat and the read `metadata` asks for.
fn return_entry(directory: &Path, left: &Path, metadata: Detail) -> Option<Entry> {
    if left.parent() != Some(directory) {
        return None;
    }
    let kind = EntryKind::from(fs::symlink_metadata(left).ok()?.file_type());
    Some(Entry {
        name: left.file_name()?.to_string_lossy().into_owned(),
        path: left.to_path_buf(),
        kind,
        metadata: entry_metadata(left, metadata),
    })
}

/// Sort by `options`: directories lead every order but alphabetic, then the
/// order key, then names without ASCII case, then exact names.
///
/// Each key is built once. A comparator that resolved a symlink or lowercased a
/// name would repeat that work for every comparison, which a directory with
/// many entries feels as a stall.
fn sort_entries(entries: &mut [Entry], options: ListingOptions<'_>) {
    let ListingOptions {
        order,
        direction,
        random_seed,
        ..
    } = options;
    entries.sort_by_cached_key(|entry| {
        // Directories keep their name ranking; the order value describes file
        // contents, which a directory view does not show. Alphabetic and Random
        // mix them into one order.
        let directory =
            !matches!(order, Order::Alphabetic | Order::Random) && entry.leads_to_directory();
        let (missing, value) = if directory {
            (0, 0)
        } else {
            order_value_for(entry.metadata, order, random_seed, &entry.path)
                .map_or((1, 0), |value| (0, value))
        };
        SortKey {
            directory: u8::from(!directory),
            missing,
            value,
            lower: entry.name.to_ascii_lowercase(),
            exact: entry.name.clone(),
            descending: direction == SortDirection::Descending,
        }
    });
}

/// Materialized view content for one entry.
pub(crate) struct ViewContent {
    /// Lines to show.
    pub(crate) lines: Vec<String>,
    /// Whether the lines are the file's own text, and so worth highlighting.
    pub(crate) is_source: bool,
    /// Counts from the original text, before terminal-safe presentation.
    pub(crate) counts: Option<TextCounts>,
    /// A whole UTF-8 Markdown document, exactly. Notices never become
    /// document bytes.
    pub(crate) markdown: Option<String>,
    /// A delimited file read as a table, whose text the lines hold too.
    pub(crate) table: Option<Arc<TableData>>,
    /// Loading or encoding information outside the document canvas.
    pub(crate) notice: Option<String>,
}

/// Counts from the bounded text read for a view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextCounts {
    pub(crate) lines: usize,
    pub(crate) words: usize,
    pub(crate) partial: bool,
}

impl TextCounts {
    /// Count the lines and words of `text`, which is `partial` when the read
    /// stopped short of the file's end.
    fn of(text: &str, partial: bool) -> Self {
        Self {
            lines: text.lines().count(),
            words: text.split_whitespace().count(),
            partial,
        }
    }
}

impl ViewContent {
    /// Build a view that is not file text, such as a message.
    pub(crate) fn plain(lines: Vec<String>) -> Self {
        Self {
            lines,
            is_source: false,
            counts: None,
            markdown: None,
            table: None,
            notice: None,
        }
    }

    /// Build the message shown for an entry that cannot be read.
    fn unavailable(error: &io::Error) -> Self {
        Self::plain(vec![format!("view unavailable: {error}")])
    }

    /// Return this view as the text of its file: a Markdown document's
    /// source becomes lines, as any other text file's do, and a table shows
    /// the lines it was read from. A table's notice names the rows it left
    /// out, which the lines keep, so the notice goes with the table.
    pub(crate) fn into_raw(mut self) -> Self {
        if let Some(markdown) = self.markdown.take() {
            self.lines = text_lines(&markdown);
        }
        if self.table.take().is_some() {
            self.notice = None;
        }
        self
    }
}

/// What the view shows for an entry.
pub(crate) enum EntryView {
    /// A directory's entries, which may be none.
    Listing(Listing),
    /// File text, or a message in its place.
    Text(ViewContent),
}

/// Load a directory listing or a bounded file view.
///
/// A directory reads with `options`, the current listing's own, so its rows
/// show the metadata, and sort in the order, the listing would once opened.
pub(crate) fn view_entry(entry: &Entry, options: ListingOptions<'_>) -> EntryView {
    if entry.path.is_dir() {
        return match read_listing(&entry.path, options) {
            Ok(listing) => EntryView::Listing(listing),
            Err(error) => EntryView::Text(ViewContent::unavailable(&error)),
        };
    }
    EntryView::Text(
        read_file_view(&entry.path).unwrap_or_else(|error| ViewContent::unavailable(&error)),
    )
}

/// A file's text, read for copying.
pub(crate) enum FileText {
    /// The file's exact text.
    Text(String),
    /// A file larger than the view reads.
    TooLarge,
    /// A file with a NUL byte, which holds no text.
    Binary,
}

/// Read a file's exact text for copying, within the view's bound.
pub(crate) fn read_file_text(path: &Path) -> io::Result<FileText> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(FILE_VIEW_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    Ok(if bytes.len() as u64 > FILE_VIEW_LIMIT {
        FileText::TooLarge
    } else if bytes.contains(&0) {
        FileText::Binary
    } else {
        FileText::Text(String::from_utf8_lossy(&bytes).into_owned())
    })
}

/// Read bounded, terminal-safe text from a file.
fn read_file_view(path: &Path) -> io::Result<ViewContent> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Ok(ViewContent::plain(vec!["not a regular file".into()]));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(FILE_VIEW_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() as u64 > FILE_VIEW_LIMIT;
    bytes.truncate(usize::try_from(FILE_VIEW_LIMIT).expect("view limit fits usize"));
    if bytes.contains(&0) {
        let extension = path.extension().and_then(OsStr::to_str);
        return Ok(ViewContent::plain(binary::describe(
            &bytes,
            metadata.len(),
            extension,
        )));
    }

    let markdown = canopy_xmark::is_markdown(path);
    // A capped read can end inside an otherwise valid UTF-8 character.
    // Only that incomplete suffix is omitted; interior errors use plain text.
    let utf8 = str::from_utf8(&bytes);
    let valid_end = match utf8 {
        Ok(_) => Some(bytes.len()),
        Err(error) if truncated && error.error_len().is_none() => Some(error.valid_up_to()),
        Err(_) => None,
    };
    if markdown && let Some(end) = valid_end {
        bytes.truncate(end);
        let text = String::from_utf8(bytes).expect("validated UTF-8 prefix");
        let counts = Some(TextCounts::of(&text, truncated));
        // Only a whole document renders, so a prefix shows as its text.
        if truncated {
            return Ok(ViewContent {
                lines: text_lines(&text),
                is_source: true,
                counts,
                markdown: None,
                table: None,
                notice: Some(format!("partial · bytes 0..{}", text.len())),
            });
        }
        return Ok(ViewContent {
            counts,
            lines: Vec::new(),
            is_source: true,
            notice: None,
            markdown: Some(text),
            table: None,
        });
    }
    if let Some(delimiter) = tables::delimiter(path)
        && let Some(end) = valid_end
    {
        bytes.truncate(end);
        let text = String::from_utf8(bytes).expect("validated UTF-8 prefix");
        // A table keeps the records the bound left whole; its text shows
        // as any other file's.
        let (table, notice) = match tables::parse(&text, delimiter, truncated) {
            Ok(table) => (Some(table.data), table.notice),
            Err(reason) => (None, Some(reason)),
        };
        let mut lines = text_lines(&text);
        if truncated {
            lines.push(format!("… view limited to {FILE_VIEW_LIMIT} bytes"));
        }
        return Ok(ViewContent {
            lines,
            is_source: true,
            counts: Some(TextCounts::of(&text, truncated)),
            markdown: None,
            table,
            notice,
        });
    }
    let notice = markdown.then(|| {
        if truncated {
            format!(
                "invalid UTF-8 · plain-text fallback · partial bytes 0..{}",
                bytes.len()
            )
        } else {
            "invalid UTF-8 · plain-text fallback".to_owned()
        }
    });
    // The bound can cut the last character of valid text, which is omitted.
    if let Some(end) = valid_end {
        bytes.truncate(end);
    }
    let text = String::from_utf8_lossy(&bytes);
    let counts = TextCounts::of(&text, truncated);
    let mut lines = text_lines(&text);
    if truncated && !markdown {
        lines.push(format!("… view limited to {FILE_VIEW_LIMIT} bytes"));
    }
    Ok(ViewContent {
        lines,
        is_source: true,
        counts: Some(counts),
        markdown: None,
        table: None,
        notice,
    })
}

/// Return the terminal-safe lines of `text`, with a placeholder for an empty
/// file.
fn text_lines(text: &str) -> Vec<String> {
    let mut lines = text.lines().map(sanitize_line).collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push("(empty file)".into());
    }
    lines
}

/// Remove terminal control characters while retaining tabs as spaces.
pub(crate) fn sanitize_line(line: &str) -> String {
    let mut output = String::with_capacity(line.len());
    for character in line.chars() {
        match character {
            '\t' => output.push_str("    "),
            character if character.is_control() => output.push('�'),
            character => output.push(character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tempfile::tempdir;

    use super::*;
    use crate::test_support::test_tree;

    #[test]
    fn markdown_keeps_exact_source_bytes_and_no_display_labels() -> io::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("document.md");
        for text in [
            "",
            "# Title\r\n\tfirst\r\n",
            "no final newline",
            "final newline\n",
        ] {
            fs::write(&path, text)?;
            let view = read_file_view(&path)?;
            assert_eq!(view.lines, [] as [String; 0]);
            assert!(view.notice.is_none());
            let source = view.markdown.expect("UTF-8 Markdown");
            assert_eq!(source.as_bytes(), text.as_bytes());
        }
        Ok(())
    }

    #[test]
    fn a_partial_table_names_its_rows_and_its_text_shows_without_the_note() -> io::Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("long.csv");
        let row = "cell,cell,cell\n";
        let rows =
            usize::try_from(FILE_VIEW_LIMIT).expect("view limit fits usize") / row.len() + 10;
        fs::write(&path, format!("a,b,c\n{}", row.repeat(rows)))?;
        let view = read_file_view(&path)?;
        let table = view.table.as_ref().expect("a partial table");
        assert!(table.rows().len() < rows);
        assert!(
            view.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("first"))
        );
        let raw = view.into_raw();
        assert!(raw.table.is_none());
        assert!(
            raw.notice.is_none(),
            "the lines show the rows the table left out"
        );
        assert!(
            raw.lines
                .last()
                .is_some_and(|line| line.contains("view limited"))
        );
        Ok(())
    }

    #[test]
    fn a_partial_markdown_file_shows_its_prefix_as_text() -> io::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("document.md");
        let limit = usize::try_from(FILE_VIEW_LIMIT).expect("limit fits");
        for length in [limit - 1, limit, limit + 1] {
            fs::write(&path, vec![b'a'; length])?;
            let view = read_file_view(&path)?;
            // Only a whole document renders.
            assert_eq!(view.markdown.is_some(), length <= limit);
            assert_eq!(view.notice.is_some(), length > limit);
            if length > limit {
                assert_eq!(view.lines, ["a".repeat(limit)]);
                assert!(
                    view.notice
                        .expect("partial label")
                        .contains("bytes 0..262144")
                );
            }
        }
        let mut text = "a".repeat(limit - 1);
        text.push('界');
        fs::write(&path, &text)?;
        let view = read_file_view(&path)?;
        assert!(view.markdown.is_none(), "a cut document shows as text");
        assert_eq!(view.lines, ["a".repeat(limit - 1)]);
        assert!(
            view.notice
                .expect("retained range")
                .contains("bytes 0..262143")
        );
        // Plain text omits the cut character too.
        let path = root.path().join("notes.txt");
        fs::write(&path, &text)?;
        let view = read_file_view(&path)?;
        assert_eq!(view.lines[0], "a".repeat(limit - 1));
        Ok(())
    }

    #[test]
    fn markdown_invalid_encoding_binary_and_missing_files_use_fallbacks() -> io::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("document.md");
        fs::write(&path, b"hello\xff\n")?;
        let view = read_file_view(&path)?;
        assert!(view.markdown.is_none());
        assert_eq!(view.lines, ["hello�"]);
        assert_eq!(
            view.notice.as_deref(),
            Some("invalid UTF-8 · plain-text fallback")
        );
        fs::write(&path, b"hello\0world")?;
        let view = read_file_view(&path)?;
        assert!(view.markdown.is_none());
        assert!(!view.is_source);
        assert_eq!(view.lines[0], "unidentified binary data");
        fs::remove_file(&path)?;
        assert_eq!(
            read_file_view(&path).err().expect("missing file").kind(),
            io::ErrorKind::NotFound
        );
        let entry = Entry {
            name: "document.md".into(),
            path,
            kind: EntryKind::File,
            metadata: None,
        };
        let EntryView::Text(view) = view_entry(&entry, ListingOptions::plain(false)) else {
            panic!("missing file becomes a view error");
        };
        assert!(view.lines[0].starts_with("view unavailable:"));
        assert!(view.markdown.is_none());
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn unreadable_markdown_reports_the_filesystem_error() -> io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = tempdir()?;
        // Root can bypass mode bits. Its inability to model a denied read is
        // a property of the test account, not the loader.
        if fs::metadata(root.path())?.uid() == 0 {
            return Ok(());
        }
        let path = root.path().join("private.md");
        fs::write(&path, "# private\n")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o0))?;
        let result = read_file_view(&path);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        assert_eq!(
            result.err().expect("denied read").kind(),
            io::ErrorKind::PermissionDenied
        );
        Ok(())
    }

    /// Return the names of entries, in order.
    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    /// Build an entry of `kind` with no filesystem behind it.
    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.to_string(),
            path: PathBuf::from(name),
            kind,
            metadata: None,
        }
    }

    #[test]
    fn listing_sorts_directories_before_files() -> anyhow::Result<()> {
        let listing = read_listing(&test_tree(), ListingOptions::plain(false))?;
        assert_eq!(
            names(&listing.entries),
            [
                "alpha",
                "beta",
                "config.luau",
                "long.txt",
                "notes.txt",
                "sample.rs",
                "swatch.png"
            ]
        );
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_sorts_by_what_it_points_at() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("beta"))?;
        fs::write(root.path().join("alpha.txt"), "")?;
        // A link to a directory opens as one, so it sorts with the directories.
        std::os::unix::fs::symlink("beta", root.path().join("delta"))?;
        std::os::unix::fs::symlink("alpha.txt", root.path().join("charlie"))?;

        assert_eq!(
            names(&read_listing(root.path(), ListingOptions::plain(false))?.entries),
            ["beta", "delta", "alpha.txt", "charlie"]
        );
        Ok(())
    }

    #[test]
    fn orders_rank_directories_first_then_their_key() -> anyhow::Result<()> {
        use std::time::Duration;

        let root = tempdir()?;
        fs::create_dir(root.path().join("another"))?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(root.path().join("aaa.txt"), "x")?;
        fs::write(root.path().join("zzz.txt"), "x".repeat(64))?;
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let new = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000);
        File::options()
            .write(true)
            .open(root.path().join("aaa.txt"))?
            .set_modified(new)?;
        File::options()
            .write(true)
            .open(root.path().join("zzz.txt"))?
            .set_modified(old)?;

        let listed = |order, direction| -> anyhow::Result<Vec<String>> {
            let options = ListingOptions {
                metadata: if order == Order::Natural {
                    Detail::Plain
                } else {
                    Detail::Stat
                },
                order,
                direction,
                ..ListingOptions::plain(false)
            };
            Ok(read_listing(root.path(), options)?
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect())
        };

        assert_eq!(
            listed(Order::Natural, SortDirection::Ascending)?,
            ["another", "folder", "aaa.txt", "zzz.txt"],
            "natural ranks names ascending"
        );
        assert_eq!(
            listed(Order::Alphabetic, SortDirection::Ascending)?,
            ["aaa.txt", "another", "folder", "zzz.txt"],
            "alphabetic mixes directories into one name order"
        );
        assert_eq!(
            listed(Order::Alphabetic, SortDirection::Descending)?,
            ["zzz.txt", "folder", "another", "aaa.txt"],
            "descending alphabetic reverses names"
        );
        assert_eq!(
            listed(Order::Natural, SortDirection::Descending)?,
            ["folder", "another", "zzz.txt", "aaa.txt"],
            "descending natural reverses names, directories still first"
        );
        assert_eq!(
            listed(Order::Size, SortDirection::Ascending)?,
            ["another", "folder", "aaa.txt", "zzz.txt"],
            "size ranks the smallest first"
        );
        assert_eq!(
            listed(Order::Size, SortDirection::Descending)?,
            ["folder", "another", "zzz.txt", "aaa.txt"],
            "descending size ranks the largest first"
        );
        assert_eq!(
            listed(Order::Modified, SortDirection::Ascending)?,
            ["another", "folder", "zzz.txt", "aaa.txt"],
            "modified ranks the oldest first"
        );
        assert_eq!(
            listed(Order::Modified, SortDirection::Descending)?,
            ["folder", "another", "aaa.txt", "zzz.txt"],
            "descending modified ranks the newest first"
        );

        // Random mixes files and directories deterministically per seed and
        // reshuffles on a new seed.
        let random_with = |seed| -> anyhow::Result<Vec<String>> {
            let options = ListingOptions {
                order: Order::Random,
                random_seed: seed,
                ..ListingOptions::plain(false)
            };
            Ok(read_listing(root.path(), options)?
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect())
        };
        let first = random_with(11)?;
        assert_eq!(first, random_with(11)?, "same seed is stable across reads");
        let mut sorted = first.clone();
        sorted.sort();
        assert_eq!(sorted, ["aaa.txt", "another", "folder", "zzz.txt"]);
        let diff_exists = (12..40).any(|seed| random_with(seed).ok().as_ref() != Some(&first));
        assert!(diff_exists, "different seeds produce distinct orders");
        Ok(())
    }

    #[test]
    fn listings_leave_out_what_git_ignores_if_asked() -> anyhow::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir_all(root.join(".git"))?;
        fs::write(root.join(".gitignore"), "*.log\ntarget/\n")?;
        for file in [
            "a.log",
            "b.txt",
            "target/x.o",
            "sub/local.txt",
            "sub/kept.txt",
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "x")?;
        }
        fs::write(root.join("sub/.gitignore"), "local.txt\n")?;
        let ignoring = ListingOptions {
            gitignore: true,
            ..ListingOptions::plain(false)
        };
        assert_eq!(
            names(&read_listing(&root, ListingOptions::plain(false))?.entries),
            ["sub", "target", "a.log", "b.txt"]
        );
        assert_eq!(
            names(&read_listing(&root, ignoring)?.entries),
            ["sub", "b.txt"]
        );
        assert_eq!(
            names(&read_listing(&root.join("sub"), ignoring)?.entries),
            ["kept.txt"],
            "a nested .gitignore applies"
        );
        assert_eq!(
            names(&read_listing(&root.join("target"), ignoring)?.entries),
            ["x.o"],
            "an ignored directory's listing shows its own entries"
        );
        let target = root.join("target");
        let returning = ListingOptions {
            return_directory: Some(&target),
            ..ignoring
        };
        assert_eq!(
            names(&read_listing(&root, returning)?.entries),
            ["sub", "target", "b.txt"],
            "the directory just left stays"
        );
        Ok(())
    }

    #[test]
    fn a_listing_cut_at_its_limit_keeps_the_directory_just_left() -> anyhow::Result<()> {
        let root = tempdir()?;
        let directories = ["a", "b", "c"];
        for name in directories {
            fs::create_dir(root.path().join(name))?;
        }
        // The scan takes the filesystem's order, so each directory has a turn
        // as the one just left: a limit of one cuts off at least two of them.
        for name in directories {
            let left = root.path().join(name);
            let options = ListingOptions {
                return_directory: Some(&left),
                ..ListingOptions::plain(false)
            };
            let listing = read_listing_within(root.path(), options, 1)?;
            assert!(listing.truncated);
            let kept: Vec<_> = listing
                .entries
                .iter()
                .filter(|entry| entry.path == left)
                .collect();
            assert_eq!(kept.len(), 1, "{name} stays, once");
            assert_eq!(kept[0].name, name);
            assert!(kept[0].kind == EntryKind::Directory);
        }
        // A directory that is gone has no entry to keep, and neither has one
        // that another directory holds.
        fs::create_dir(root.path().join("a/nested"))?;
        for left in [root.path().join("gone"), root.path().join("a/nested")] {
            let options = ListingOptions {
                return_directory: Some(&left),
                ..ListingOptions::plain(false)
            };
            let listing = read_listing_within(root.path(), options, 1)?;
            assert_eq!(listing.entries.len(), 1, "only the scanned entry shows");
            assert!(listing.entries.iter().all(|entry| entry.path != left));
        }
        Ok(())
    }

    #[test]
    fn listings_hide_dot_entries_unless_asked() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join(".secret"), "x")?;
        fs::write(root.path().join("shown.txt"), "x")?;
        assert_eq!(
            names(&read_listing(root.path(), ListingOptions::plain(false))?.entries),
            ["shown.txt"],
            "dot entries stay out by default"
        );
        assert_eq!(
            names(&read_listing(root.path(), ListingOptions::plain(true))?.entries),
            [".secret", "shown.txt"],
            "the toggle includes them"
        );
        let marks = BTreeMap::from([(root.path().join(".secret"), ChangeLabel::default())]);
        let options = ListingOptions {
            changes: Some(&marks),
            ..ListingOptions::plain(false)
        };
        assert_eq!(
            names(&read_listing(root.path(), options)?.entries),
            [".secret"],
            "a change filter lists the dot entries it marks"
        );
        Ok(())
    }

    #[test]
    fn listings_read_metadata_only_when_asked() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("alpha.txt");
        fs::write(&path, "x")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        }

        let plain = read_listing(root.path(), ListingOptions::plain(false))?;
        assert!(
            plain.entries.iter().all(|entry| entry.metadata.is_none()),
            "ordinary listings stay stat-free"
        );
        let detailed = read_listing(
            root.path(),
            ListingOptions {
                metadata: Detail::Stat,
                ..ListingOptions::plain(false)
            },
        )?;
        let metadata = detailed.entries[0].metadata.expect("metadata");
        assert_eq!(metadata.len, 1);
        assert!(metadata.modified.is_some());
        assert_eq!(metadata.lines, None, "a stat reads no file");
        #[cfg(unix)]
        assert_eq!(
            metadata.mode.map(|mode| mode & 0o777),
            Some(0o640),
            "the mode reaches the permissions column"
        );
        Ok(())
    }

    #[test]
    fn the_lines_detail_counts_text_files_as_the_view_does() -> anyhow::Result<()> {
        let root = tempdir()?;
        let write = |name: &str, bytes: &[u8]| -> io::Result<PathBuf> {
            let path = root.path().join(name);
            fs::write(&path, bytes)?;
            Ok(path)
        };
        let count = |path: &Path| entry_metadata(path, Detail::Lines).and_then(|meta| meta.lines);
        let whole = |lines| {
            Some(LineCount {
                lines,
                partial: false,
            })
        };
        assert_eq!(count(&write("closed.txt", b"a\nb\n")?), whole(2));
        assert_eq!(count(&write("open.txt", b"a\r\nb")?), whole(2));
        assert_eq!(count(&write("empty.txt", b"")?), whole(0));
        assert_eq!(count(&write("latin1.txt", b"caf\xe9\n")?), whole(1));
        assert_eq!(count(&write("image.png", b"\x89PNG\0\n")?), None);
        assert_eq!(count(root.path()), None, "a directory has no lines");

        let limit = usize::try_from(FILE_VIEW_LIMIT)?;
        let long = write("long.log", &b"line\n".repeat(limit / 5 + 10))?;
        let text = fs::read_to_string(&long)?;
        let view = TextCounts::of(&text[..limit], true);
        assert_eq!(
            count(&long),
            Some(LineCount {
                lines: u64::try_from(view.lines)?,
                partial: true,
            }),
            "a long file counts the bytes the view reads, as the view does"
        );
        Ok(())
    }

    #[test]
    fn a_listing_at_its_limit_keeps_its_line_counts() -> anyhow::Result<()> {
        let root = tempdir()?;
        for entry in 0..DIRECTORY_ENTRY_LIMIT {
            fs::write(root.path().join(entry.to_string()), "")?;
        }
        let options = ListingOptions {
            metadata: Detail::Lines,
            ..ListingOptions::plain(false)
        };
        let listing = read_listing(root.path(), options)?;
        assert_eq!(listing.entries.len(), DIRECTORY_ENTRY_LIMIT);
        // A poll reads each file again whose count is gone.
        let kept = lock_line_counts();
        let gone = |entry: &&Entry| !kept.contains_key(&entry.path);
        assert_eq!(listing.entries.iter().filter(gone).count(), 0);
        Ok(())
    }

    #[test]
    fn a_line_count_is_read_again_only_when_the_file_changes() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("notes.txt");
        fs::write(&path, "a\nb\n")?;
        let count = || entry_metadata(&path, Detail::Lines).and_then(|meta| meta.lines);
        assert_eq!(count().map(|count| count.lines), Some(2));

        // The same size and modification time keep the cached count.
        let stamp = fs::metadata(&path)?.modified()?;
        fs::write(&path, "abc\n")?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(stamp)?;
        assert_eq!(count().map(|count| count.lines), Some(2));

        let later = stamp + Duration::from_secs(1);
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(later)?;
        assert_eq!(count().map(|count| count.lines), Some(1));
        Ok(())
    }

    #[test]
    fn entries_sort_by_case_folded_name_then_the_exact_one() {
        // A case-insensitive filesystem cannot hold these side by side, so the
        // ordering is exercised without one.
        let mut entries = vec![
            entry("beta.txt", EntryKind::File),
            entry("zeta", EntryKind::Directory),
            entry("Alpha.txt", EntryKind::File),
            entry("Beta.txt", EntryKind::File),
            entry("alpha.txt", EntryKind::File),
        ];
        sort_entries(&mut entries, ListingOptions::plain(false));
        assert_eq!(
            names(&entries),
            ["zeta", "Alpha.txt", "alpha.txt", "Beta.txt", "beta.txt"]
        );
    }

    #[test]
    fn changed_entries_keep_the_active_order_and_direction() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["alpha", "beta"] {
            fs::create_dir(root.path().join(name))?;
        }
        for name in ["a.txt", "b.txt", "c.txt"] {
            fs::write(root.path().join(name), "")?;
        }
        let marks = BTreeMap::from([
            (root.path().join("beta"), ChangeLabel::files(1)),
            (root.path().join("c.txt"), ChangeLabel::default()),
            (root.path().join("a.txt"), ChangeLabel::default()),
        ]);
        let options = ListingOptions {
            changes: Some(&marks),
            ..ListingOptions::plain(false)
        };
        assert_eq!(
            names(&read_listing(root.path(), options)?.entries),
            ["beta", "a.txt", "c.txt"]
        );
        assert_eq!(
            names(
                &read_listing(
                    root.path(),
                    ListingOptions {
                        direction: SortDirection::Descending,
                        ..options
                    }
                )?
                .entries
            ),
            ["beta", "c.txt", "a.txt"]
        );
        assert_eq!(
            names(
                &read_listing(
                    root.path(),
                    ListingOptions {
                        order: Order::Alphabetic,
                        ..options
                    }
                )?
                .entries
            ),
            ["a.txt", "beta", "c.txt"]
        );
        Ok(())
    }
}
