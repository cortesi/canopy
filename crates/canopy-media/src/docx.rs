//! Pure-Rust DOCX (Office Open XML `WordprocessingML`) preview extractor.
//!
//! Reads `docProps/core.xml`, `word/_rels/document.xml.rels`,
//! `word/numbering.xml`, `word/document.xml`, and `word/styles.xml` within
//! strict ZIP bounds and converts headings, formatted runs, lists, blockquotes,
//! hyperlinks, and Word tables into clean Markdown for `canopy-markdown`.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs::File,
    iter, mem,
    path::Path,
    str::FromStr,
};

use roxmltree::{Children, Document, Node};
use zip::ZipArchive;

use crate::{
    CancelToken, PreviewError,
    archive::{
        DOCUMENT_ARCHIVE_LIMIT, MARKDOWN_OUTPUT_LIMIT, NESTED_MARK_LIMIT, TOTAL_READ_LIMIT,
        TRUNCATION_NOTICE, WALK_OUTPUT_LIMIT, collapse_whitespace, escape_table_cell,
        format_markdown_table, open_zip, push_bounded, read_entry_text,
    },
};

/// File extensions treated as Word documents.
pub const DOCX_EXTENSIONS: &[&str] = &["docx"];

/// Deepest list level that a preview indents; deeper items show at it.
const LIST_LEVEL_LIMIT: usize = 6;

/// Most nodes of Markdown that the reader shows: it gives up above its
/// `ParseLimits::max_nodes`, and shows the source. A nested list has more of
/// them than a flat one, so a document with lists that can have more than this
/// gets [plain marks](Lists::plain_mark), with which it always had less. This
/// bounds the indent of the lines in deep items, too.
const NODE_LIMIT: usize = 100_000;

/// The bytes that can make more nodes than the text around them.
const MARKS: [bool; 256] = {
    let marks = b"\n>-+*.):@|#^_`~=$%[]<&\\!";
    let mut table = [false; 256];
    let mut at = 0;
    while at < marks.len() {
        table[marks[at] as usize] = true;
        at += 1;
    }
    table
};

/// Extracted DOCX preview as clean Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocxDocument {
    /// Document title from core properties, if present.
    pub title: Option<String>,
    /// Document author/creator from core properties, if present.
    pub author: Option<String>,
    /// Extracted Markdown content ready for rendering.
    pub markdown: String,
}

/// Return whether `path` has a `.docx` extension (case-insensitive).
#[must_use]
pub fn has_docx_extension(path: &Path) -> bool {
    crate::has_extension(path, DOCX_EXTENSIONS)
}

/// Return whether `path` is a previewable DOCX file (matching extension,
/// regular file, within [`DOCUMENT_ARCHIVE_LIMIT`]).
#[must_use]
pub fn is_previewable_docx(path: &Path) -> bool {
    has_docx_extension(path) && crate::is_regular_within(path, Some(DOCUMENT_ARCHIVE_LIMIT))
}

/// Extract a DOCX file at `path` into Markdown.
pub fn extract_docx(path: &Path, cancel: &CancelToken) -> Result<DocxDocument, PreviewError> {
    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let mut archive = open_zip(path)?;
    let mut budget = TOTAL_READ_LIMIT;

    let (title, author, subject) = read_optional(&mut archive, "docProps/core.xml", &mut budget)
        .map_or((None, None, None), |xml| parse_core_props(&xml));

    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }

    let rels = read_optional(&mut archive, "word/_rels/document.xml.rels", &mut budget);
    // The styles can be in a part of another name.
    let has_styles = names_styles(rels.as_deref());
    let rels = rels.map_or_else(HashMap::new, |xml| parse_hyperlinks(&xml));

    let mut numbering = read_optional(&mut archive, "word/numbering.xml", &mut budget)
        .map_or_else(Numbering::default, |xml| parse_numbering(&xml));

    let Some(doc_xml) = read_entry_text(&mut archive, "word/document.xml", &mut budget)? else {
        return Err(PreviewError::Decode(
            "DOCX archive is missing word/document.xml".into(),
        ));
    };

    // The styles come last, so that they take nothing from the text.
    if !numbering.lists.is_empty() {
        let name = "word/styles.xml";
        numbering.styles = match read_optional(&mut archive, name, &mut budget) {
            Some(xml) => parse_styles(&xml, &numbering),
            // A file without styles has none to read.
            None => (!has_styles && archive.index_for_name(name).is_none()).then(Styles::default),
        };
    }

    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }

    let doc = Document::parse(&doc_xml)
        .map_err(|error| PreviewError::Decode(format!("invalid DOCX XML: {error}")))?;
    let Some(body) = doc
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == "body")
    else {
        return Err(PreviewError::Decode("DOCX has no document body".into()));
    };

    let ctx = RenderCtx {
        rels: &rels,
        numbering: &numbering,
        cancel,
    };
    let mut meta_parts = Vec::new();
    if let Some(a) = author.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(a.to_owned());
    }
    if let Some(s) = subject.as_deref().filter(|s| !s.is_empty()) {
        meta_parts.push(s.to_owned());
    }
    let heading = title.as_deref().filter(|t| !t.is_empty());
    // A heading above this block would repeat it.
    let block = heading.and_then(|t| Some((title_block(body, t, &ctx)?, t)));
    let render = |heading: Option<&str>, plain: bool| -> Result<_, PreviewError> {
        let mut out = String::new();
        let mut truncated = false;
        if let Some(t) = heading {
            truncated |= !push_bounded(&mut out, &format!("# {t}\n\n"));
        }
        if !meta_parts.is_empty() && !truncated {
            truncated |= !push_bounded(
                &mut out,
                &format!("*{}*\n\n---\n\n", meta_parts.join(" · ")),
            );
        }
        let shown = render_block_children(body, &ctx, block, plain, &mut out, &mut truncated)?;
        Ok(shown.map(|shown| (out, truncated, shown)))
    };
    let draw = |heading: Option<&str>| -> Result<_, PreviewError> {
        match render(heading, false)? {
            Some(drawn) => Ok(drawn),
            None => Ok(render(heading, true)?.unwrap_or_default()),
        }
    };
    let (mut out, mut truncated, shown) = draw(heading.filter(|_| block.is_none()))?;
    if block.is_some() && !shown {
        // The preview ends before the title in the block.
        (out, truncated, _) = draw(heading)?;
    }

    if truncated {
        out.push_str(TRUNCATION_NOTICE);
    }

    let markdown = out.trim().to_owned();
    let markdown = if markdown.is_empty() {
        "*(empty document)*".to_owned()
    } else {
        markdown
    };

    Ok(DocxDocument {
        title,
        author,
        markdown,
    })
}

/// Read a part that the preview can do without. One that is damaged, encrypted,
/// or packed in an unknown way counts as missing, so that the text still shows.
fn read_optional(archive: &mut ZipArchive<File>, name: &str, budget: &mut usize) -> Option<String> {
    read_entry_text(archive, name, budget).ok().flatten()
}

/// Return whether the part `rels` names one with styles. Without `rels`, there
/// can be styles that nothing names.
fn names_styles(rels: Option<&str>) -> bool {
    rels.is_none_or(|xml| {
        let mut after = xml.split("/relationships/styles").skip(1);
        after.any(|rest| rest.starts_with(['"', '\'']))
    })
}

/// The target of an external link, as Markdown shows it after the text.
struct Target {
    whole: String,
    /// What a table cell shows of it, with each run of blanks as one space.
    in_cell: String,
}

impl Target {
    fn new(url: &str) -> Self {
        let whole = format!("({url})");
        Self {
            in_cell: collapse_whitespace(&whole),
            whole,
        }
    }
}

struct RenderCtx<'a> {
    rels: &'a HashMap<String, Target>,
    numbering: &'a Numbering,
    cancel: &'a CancelToken,
}

/// The lists that a document defines.
#[derive(Default)]
struct Numbering {
    /// The levels of each definition.
    definitions: Vec<Levels>,
    lists: Vec<List>,
    /// The place of each list, by its number as [`list_id`] writes it.
    ids: HashMap<String, usize>,
    /// The definition of each list, by its number as the file writes it. Plain
    /// marks go by this alone.
    plain: HashMap<String, usize>,
    /// The level of a definition whose items have a style, by the place of the
    /// definition and the style.
    links: HashMap<(usize, String), usize>,
    /// The styles, unless they cannot be read.
    styles: Option<Styles>,
}

/// The lists that the styles of a document give its paragraphs.
#[derive(Default)]
struct Styles {
    /// That of each style, by its name.
    named: HashMap<String, StyleList>,
    /// That of the paragraphs that name none of these styles.
    default: StyleList,
}

/// What a style, or the ones that it is based on, says about the list of its
/// paragraphs.
#[derive(Clone, Copy, Default)]
struct StyleList {
    list: Option<ListRef>,
    /// The level that a `w:ilvl` names.
    level: Option<usize>,
    /// The level of the list whose items have the style, and not one that is
    /// based on it. The standard lets it
    /// win over `level` (17.9.23), but Word writes the two alike, and where
    /// they differ `LibreOffice` goes by `level`, as this preview does.
    link: Option<usize>,
}

/// What a `w:numId` names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListRef {
    /// No list, by the number 0.
    Off,
    /// A list that the file does not define.
    Missing,
    /// The list at a place of [`Numbering::lists`].
    At(usize),
    /// One that only the styles tell, where they cannot be read.
    Unknown,
}

impl StyleList {
    const UNKNOWN: Self = Self {
        list: Some(ListRef::Unknown),
        level: None,
        link: None,
    };
}

impl Numbering {
    /// Return the list that the `w:numPr` `node` names.
    fn list_in(&self, node: Node<'_, '_>) -> Option<ListRef> {
        let id = list_id(value(node, "numId")?);
        Some(match self.ids.get(id) {
            _ if id == "0" => ListRef::Off,
            Some(&place) => ListRef::At(place),
            None => ListRef::Missing,
        })
    }

    /// Return the level of `list` whose items have the style `id`.
    fn link(&self, list: Option<ListRef>, id: &str) -> Option<usize> {
        let ListRef::At(place) = list? else {
            return None;
        };
        let link = (self.lists[place].definition, id.to_owned());
        self.links.get(&link).copied()
    }
}

struct List {
    /// The place of its definition. Lists of one definition count together.
    definition: usize,
    /// The levels, where the list changes one of its definition.
    own: Option<Box<Levels>>,
}

type Levels = [Level; LIST_LEVEL_LIMIT + 1];

/// How a list marks and counts its items at one level. A file can define a
/// hundred thousand of them, so this is small.
#[derive(Clone, Copy)]
struct Level {
    /// Whether the items have numbers, instead of bullets.
    ordered: bool,
    /// The same for plain marks, where a level without a format has bullets.
    plain: bool,
    /// The number that the first item of the list gets here, so that it does
    /// not count on from the lists before it.
    own_start: Option<u16>,
    /// The first number otherwise, and the one after a restart.
    start: u16,
    /// The numbers start again after an item whose level is less than this. The
    /// numbers of a level with a 0 here never do.
    restart: u8,
}

impl Default for Level {
    fn default() -> Self {
        Self {
            ordered: false,
            plain: false,
            own_start: None,
            // Word leaves out this one, and writes a 1.
            start: 0,
            restart: u8::MAX,
        }
    }
}

/// The list items that the next one follows, which give its number and its
/// indent.
#[derive(Default)]
struct Lists {
    /// The number of the last item of each definition at each level, or none
    /// where the next item is the first. Only an item changes a number: as in
    /// Word, a list goes on counting after a paragraph, a heading or a table.
    counters: HashMap<usize, [Option<usize>; LIST_LEVEL_LIMIT + 1]>,
    /// The lists that took a start of their own. Each takes one, although it
    /// can have one at every level: the later levels start as the definition
    /// says.
    started: HashSet<usize>,
    /// The items that the next one may nest in, the outer one first.
    open: Vec<OpenItem>,
    /// How many items with plain marks each list, by its number as the file
    /// writes it, has had at each level since the last block that is no item.
    run: HashMap<(String, usize), usize>,
    /// Whether the items get [plain marks](Self::plain_mark).
    plain: bool,
    /// The most nodes that the text so far can have. An item has two less than
    /// this counts if its list is tight, which is to say has no blank line.
    nodes: usize,
    /// How many items the open lists have, unless there is a blank line.
    tight: Option<usize>,
    /// Whether the text so far has a mark that would be another with plain
    /// marks.
    is_marked: bool,
    /// The Markdown list that the text right before the next item leaves open,
    /// by a line such as `1. a`: its last number and the character after that.
    typed: Option<(usize, char)>,
    /// Whether the text so far has a mark that can leave a comment or a block
    /// of HTML open.
    in_html: bool,
    /// The code block that the text so far leaves open, by the character and
    /// the length of its fence. In it a mark shows as it is.
    fence: Option<(char, usize)>,
}

struct OpenItem {
    level: usize,
    /// The column where the text of the item starts.
    column: usize,
    /// The number of the item and the character after it, in an ordered list.
    number: Option<(usize, char)>,
}

impl Lists {
    /// Count an item of the list `named` at `level`, and return its number, or
    /// none for a bullet.
    fn count(
        &mut self,
        named: Option<ListRef>,
        level: usize,
        numbering: &Numbering,
    ) -> Option<usize> {
        let ListRef::At(place) = named? else {
            return None;
        };
        let List { definition, own } = &numbering.lists[place];
        let shared = &numbering.definitions[*definition];
        let levels = own.as_deref().unwrap_or(shared);
        let format = levels[level];
        let counters = self.counters.entry(*definition).or_default();
        let own_start = format.own_start.filter(|_| self.started.insert(place));
        // The levels that an item skips count as if they had one.
        for (counter, outer) in counters.iter_mut().zip(levels).take(level) {
            counter.get_or_insert(usize::from(outer.start));
        }
        let next = counters[level].map_or(usize::from(format.start), |last| last + 1);
        let number = own_start.map_or(next, usize::from);
        counters[level] = Some(number);
        for (counter, deeper) in counters.iter_mut().zip(levels).skip(level + 1) {
            if level < usize::from(deeper.restart) {
                *counter = None;
            }
        }
        format.ordered.then_some(number)
    }

    /// Count the paragraph `p`, which the preview does not draw, unless a
    /// tracked change takes it away or it only ends a section. Return whether
    /// its list is known.
    fn count_undrawn(&mut self, p: Node<'_, '_>, numbering: &Numbering) -> bool {
        let ppr = child(p, "pPr");
        let removed = ppr
            .and_then(|ppr| child(ppr, "rPr"))
            .is_some_and(|rpr| child(rpr, "del").or(child(rpr, "moveFrom")).is_some());
        let ends_section = ppr.is_some_and(|ppr| child(ppr, "sectPr").is_some())
            && !p.descendants().any(|n| n.tag_name().name() == "r");
        if removed || ends_section {
            return true;
        }
        let (list, level) = list_of(ppr, numbering);
        self.count(list, level, numbering);
        list != Some(ListRef::Unknown)
    }

    /// Count the items in `block`, a table or another block in which they show
    /// no number. Return whether the lists of all its paragraphs are known.
    fn count_inside(&mut self, block: Node<'_, '_>, numbering: &Numbering) -> bool {
        let mut known = true;
        let mut nodes = vec![block];
        while let Some(node) = nodes.pop() {
            match node.tag_name().name() {
                "p" => known &= self.count_undrawn(node, numbering),
                // Only one of the versions is in the document.
                "AlternateContent" => {
                    nodes.extend(child(node, "Choice").or(child(node, "Fallback")));
                }
                _ => nodes.extend(node.children().rev()),
            }
        }
        known
    }

    /// Start every list again after a block whose place in the lists is not
    /// known. It can be a heading that the numbers of a section start after.
    fn restart(&mut self) {
        self.counters.clear();
    }

    /// Return the indent and the marker of the next item, at `level` and with
    /// `number` if it has one.
    fn next_item(&mut self, level: usize, number: Option<usize>) -> String {
        let mut sibling = None;
        while self.open.last().is_some_and(|open| open.level >= level) {
            sibling = self.open.pop();
        }
        let indent = " ".repeat(self.column());
        let (mut gap, mut marker, mut shown) = ("", "-".to_owned(), None);
        // Whether the item goes on with the list of the one before it.
        let mut joins = sibling.as_ref().is_some_and(|item| item.number.is_none());
        if let Some(number) = number.filter(|_| self.fence.is_some()) {
            marker = format!("{number}.");
        } else if let Some(number) = number {
            // A reader counts from the first item of a Markdown list on, so an
            // item with another number than that starts a list of its own, by
            // the other character after its number.
            let before = sibling.as_ref().map_or(self.typed, |item| item.number);
            let (follows, delimiter) = match before {
                Some((last, delimiter)) if last + 1 == number => (true, delimiter),
                Some((_, '.')) => (false, ')'),
                _ => (false, '.'),
            };
            joins = follows && sibling.is_some();
            // Right below a line of text, Markdown starts a list only at 1.
            if !follows && number != 1 && (sibling.is_some() || !self.open.is_empty()) {
                gap = "\n";
                self.tight = None;
            }
            marker = format!("{number}{delimiter}");
            shown = Some((number, delimiter));
        }
        self.typed = None;
        self.nodes += if joins { 0 } else { 2 };
        self.tight = self.tight.map(|items| items + 1);
        self.is_marked = true;
        let column = indent.len() + marker.len() + 1;
        self.open.push(OpenItem {
            level,
            column,
            number: shown,
        });
        format!("{gap}{indent}{marker} ")
    }

    /// Return the column of the text in the last item, or 0 outside a list.
    fn column(&self) -> usize {
        self.open.last().map_or(0, |open| open.column)
    }

    /// Return the marks of an item without a place in the lists around it: two
    /// blanks for each level, and a bullet, or a number that counts from 1
    /// after every other block. They go by `own`, the `w:numPr` of the item,
    /// and by the definition of its list, but not by styles or by what a list
    /// changes.
    fn plain_mark(&mut self, own: Option<Node<'_, '_>>, numbering: &Numbering) -> String {
        let level = own
            .and_then(|own| value(own, "ilvl")?.parse::<usize>().ok())
            .unwrap_or(0)
            .min(LIST_LEVEL_LIMIT);
        let id = own.and_then(|own| value(own, "numId")).unwrap_or("0");
        let indent = "  ".repeat(level);
        match numbering.plain.get(id) {
            Some(&definition) if numbering.definitions[definition][level].plain => {
                let count = self.run.entry((id.to_owned(), level)).or_default();
                *count += 1;
                format!("{indent}{count}. ")
            }
            _ => format!("{indent}- "),
        }
    }

    /// Count the nodes that a block with `text` can have: those of a paragraph
    /// in an item, and at each mark the most that one can make.
    fn count_nodes(&mut self, text: &str) {
        self.nodes += 5;
        self.count_marks(text, 4);
        // The reader has read the first row of a table as text when it finds
        // the line below, and it counts what it made of that too.
        for (at, _) in text.match_indices('\n') {
            let below = text[at + 1..].lines().next().unwrap_or_default();
            let row = &text[..at];
            let row = &row[row.rfind('\n').map_or(0, |start| start + 1)..];
            let is_rule =
                below.contains('-') && below.trim_matches(['|', '-', ':', ' ', '\t']).is_empty();
            if is_rule && row.contains('|') {
                self.count_marks(row, 4);
            }
        }
    }

    /// Count the nodes that the drawn `table` can have. A cell has two and one
    /// for its text, and a row has two, for which its last `|` counts. The
    /// reader makes none of the line below the first row, but it has read that
    /// row as text before, in which a `|` makes none.
    fn count_table(&mut self, table: &str) {
        self.nodes += 5;
        for (index, row) in table.lines().enumerate() {
            if index == 0 {
                self.count_marks(row, 0);
            }
            if index != 1 {
                self.count_marks(row, 3);
            }
        }
    }

    /// Count the most nodes that the marks in `text` can make, where each `|`
    /// makes `pipe`.
    fn count_marks(&mut self, text: &str, pipe: usize) {
        let bytes = text.as_bytes();
        let marks = bytes.iter().enumerate();
        let marks = marks.filter(|&(_, &byte)| MARKS[usize::from(byte)]);
        // Where the text after the last mark starts, and whether only marks of
        // lists and quotes are before that in the line.
        let (mut after, mut starts) = (0, true);
        for (at, &byte) in marks {
            let is_blank = |byte: &u8| matches!(byte, b' ' | b'\t' | b'0'..=b'9');
            starts = starts && bytes[after..at].iter().all(is_blank);
            after = at + 1;
            let ends = || bytes.get(after).is_none_or(u8::is_ascii_whitespace);
            self.nodes += match byte {
                b'\n' => {
                    starts = true;
                    4
                }
                b'>' if starts => 6,
                b'-' | b'+' | b'*' | b'.' | b')' if starts && ends() => 6,
                // The address of a bare link.
                b':' if bytes[at..].starts_with(b"://") => 4,
                b'.' if at >= 3 && bytes[at - 3..at].eq_ignore_ascii_case(b"www") => 4,
                b'>' | b'-' | b'+' | b')' | b':' | b'.' => 0,
                b'|' => pipe,
                // An address in angle brackets is a link with its text, and
                // text can follow it.
                b'@' | b'#' | b'^' | b'<' => 4,
                // Two of them together, as around bold text, make one mark.
                _ if at > 0 && bytes[at - 1] == byte => 1,
                _ => 2,
            };
            starts &= matches!(byte, b'\n' | b'>' | b'-' | b'+' | b'*' | b'.' | b')');
        }
    }

    /// Return whether the text needs plain marks: it can have too many nodes
    /// for the reader, or it is `truncated`, and the indent of the items or
    /// their numbers can take the place of text.
    fn needs_plain(&self, truncated: bool) -> bool {
        let nodes = self.nodes - 2 * self.tight.unwrap_or(0);
        self.is_marked && (truncated || nodes > NODE_LIMIT)
    }

    /// Return `out`, the marks before a paragraph in the last item, and the
    /// lines of the paragraph, `text`, so that they show as they are and stay
    /// in it.
    fn lines(&mut self, mut out: String, text: &str) -> String {
        if self.plain || self.fence.is_some() {
            out.push_str(text);
            self.fence = text.lines().skip(1).fold(self.fence, fence_after);
            if self.fence.is_none() {
                self.open.clear();
            }
            return out;
        }
        let mut blank = false;
        for (index, line) in text.lines().enumerate() {
            // The preview ends here.
            if out.len() > MARKDOWN_OUTPUT_LIMIT {
                break;
            }
            if index > 0 {
                out.push('\n');
            }
            // Below a blank line, the blanks of a tab would make a code block.
            let line = line.trim_start_matches([' ', '\t']);
            if line.is_empty() {
                blank = true;
                self.tight = None;
                continue;
            }
            // Only there does a line need an indent to stay in the item.
            if blank {
                out.push_str(&" ".repeat(self.column()));
                blank = false;
            }
            // The reader ends an item at the text below a task mark alone, and
            // takes a `^` as the name of a block, which it does not show.
            let task_mark = index == 0 && text.len() > line.len() && {
                let mark = line.trim_end();
                mark.chars().count() == 3 && mark.starts_with('[') && mark.ends_with(']')
            };
            let other = (task_mark || line.starts_with('^')).then_some(0);
            match block_marker(line).or(other) {
                Some(marker) => {
                    out.push_str(&line[..marker]);
                    out.push('\\');
                    out.push_str(&line[marker..]);
                }
                None => out.push_str(line),
            }
        }
        out
    }

    /// End every Markdown list at a block that is in `list`, so that the next
    /// item starts one.
    fn end(&mut self, list: Option<ListRef>) {
        if list == Some(ListRef::Unknown) {
            self.restart();
        }
        self.open.clear();
        self.run.clear();
        self.typed = None;
        self.nodes -= 2 * self.tight.unwrap_or(0);
        self.tight = Some(0);
    }

    /// Return `text`, the lines of a paragraph, and keep the ordered list that
    /// the reader still has open after it in `typed`, where the one before it
    /// is. The reader counts on from the first item of a list, so with `keep`,
    /// a line that would show with another number than its own gets a
    /// backslash, which makes it text. In code it would show, so there no line
    /// gets one.
    fn typed_lines(&mut self, text: &str, keep: bool) -> String {
        // Most paragraphs are a line of plain text, which has nothing to
        // change.
        let is_plain = text.starts_with(char::is_alphabetic) && !text.contains('\n');
        if is_plain && self.fence.is_none() && !text.contains('%') {
            self.typed = None;
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut list = self.typed;
        // Whether a line above can hold code that goes on in the next one.
        let mut in_code = false;
        // Whether the line before is in an item or a quote, which any item
        // ends, and the column from which a line is in that item too.
        let (mut nested, mut column) = (false, 4);
        // Whether a line can go on with the text of the one before it. In such
        // text outside an item, only text after a 1 makes a list. And whether a
        // line above got a backslash.
        let (mut in_text, mut changed) = (false, false);
        // The column from which a line is code, right below a rule or a
        // heading.
        let mut code = usize::MAX;
        for (index, line) in text.split('\n').enumerate() {
            out.extend((index > 0).then_some('\n'));
            let fenced = self.fence.is_some();
            if fenced || !nested || column_after(line, 0) < column {
                self.fence = fence_after(self.fence, line);
            }
            if fenced || self.fence.is_some() {
                out.push_str(line);
                (list, nested, column, in_text) = (None, false, 4, false);
                continue;
            }
            let rest = line.trim_start_matches([' ', '\t']);
            self.in_html |= starts_html(rest);
            let indent = column_after(line, 0);
            out.push_str(&line[..line.len() - rest.len()]);
            // The columns between a marker of `len` bytes and its text.
            let gap = |len: usize| column_after(&rest[len..], indent + len) - indent - len;
            // The column of that text.
            let text_after = |len: usize| {
                // More blanks are a part of the text.
                let near = rest.trim_end().len() > len && (1..=4).contains(&gap(len));
                indent + len + if near { gap(len) } else { 1 }
            };
            let first = rest.chars().next();
            let is_item = rest.chars().nth(1).is_none_or(|c| matches!(c, ' ' | '\t'));
            let typed = typed_number(rest).filter(|&(number, delimiter)| {
                nested || !in_text || (number == 1 && !rest.trim_end().ends_with(delimiter))
            });
            if !rest.is_empty() && indent < code {
                let item = (nested && indent >= column).then_some(column);
                code = code_below(rest, item, in_text && !nested);
            }
            // Below a line that the backslash made text, a number so far from
            // the margin or from its own text can be in that line's item, or
            // have code. It is text too, unless it is in a block of code.
            let can_join = in_text || (nested && (column..column + 4).contains(&indent));
            let can_change = changed && can_join && indent < code && !in_code && !self.in_html;
            if let Some(digits) = far_number(rest, indent).filter(|_| can_change) {
                push_as_text(&mut out, rest, digits);
                in_text = true;
                in_code |= rest.contains(['`', '$', '<', '%']);
                continue;
            }
            match (first, typed) {
                (None, _) => in_text = false,
                _ if indent >= column => in_text |= nested,
                // A code block, or more of the text.
                _ if indent >= 4 => {
                    if !in_text {
                        (list, nested, column) = (None, false, 4);
                    }
                }
                (_, Some((number, delimiter))) => {
                    let joined = list.filter(|(_, open)| *open == delimiter);
                    let shown = joined.map_or(number, |(last, _)| last + 1);
                    let digits = rest.find(delimiter).unwrap_or_default();
                    if keep && !in_code && !self.in_html && shown != number {
                        push_as_text(&mut out, rest, digits);
                        changed = true;
                        self.is_marked = true;
                        if !in_text {
                            (list, nested, column) = (None, false, 4);
                        }
                        in_text = true;
                        in_code |= rest.contains(['`', '$', '<', '%']);
                        continue;
                    }
                    list = Some((shown, delimiter));
                    // Far from the marker, code starts and not text.
                    in_text = gap(digits + 1) <= 4;
                    (nested, column) = (true, text_after(digits + 1));
                }
                (Some('-' | '*' | '+'), _) if is_item => {
                    (list, nested, column, in_text) = (None, true, text_after(1), true);
                }
                (Some('>'), _) => (list, nested, column, in_text) = (None, true, 4, true),
                // The line under a heading.
                (Some('='), _) if in_text && !nested && block_marker(rest).is_some() => {
                    in_text = false;
                }
                (Some('-' | '*' | '#' | '`' | '~' | '<' | '_'), _)
                    if block_marker(rest).is_some() =>
                {
                    (list, nested, column, in_text) = (None, false, 4, false);
                }
                _ => {
                    if !in_text {
                        (list, nested, column) = (None, false, 4);
                    }
                    in_text = true;
                }
            }
            out.push_str(rest);
            in_code |= rest.contains(['`', '$', '<', '%']);
        }
        self.typed = list;
        // An item can go on with a list in the text, below a blank line.
        self.tight = self.tight.filter(|_| !nested);
        out
    }
}

/// Walk block-level children of `container`, the `w:body`, and those of each
/// `w:sdtContent` in it. The walk keeps the open containers in a list, as a
/// document can nest them deeper than the stack reaches. Return whether `out`
/// shows the title that `block`, a paragraph or a table cell, holds, or none if
/// the lists need `plain` marks.
fn render_block_children(
    container: Node<'_, '_>,
    ctx: &RenderCtx<'_>,
    block: Option<(Node<'_, '_>, &str)>,
    plain: bool,
    out: &mut String,
    truncated: &mut bool,
) -> Result<Option<bool>, PreviewError> {
    let mut lists = Lists {
        plain,
        tight: Some(0),
        ..Lists::default()
    };
    lists.count_nodes(out);
    let mut shown = false;
    // Each open container, and whether its last block was a list item.
    let mut open = vec![(container.children(), false)];
    while let Some((children, in_list)) = open.last_mut() {
        let Some(child) = children.find(Node::is_element) else {
            open.pop();
            continue;
        };
        if ctx.cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        if *truncated || lists.needs_plain(false) {
            break;
        }
        match child.tag_name().name() {
            "p" => {
                let Some(paragraph) = render_paragraph(child, ctx, &mut lists) else {
                    continue;
                };
                let list_item = paragraph.is_list;
                if *in_list && !list_item {
                    *truncated |= !push_bounded(out, "\n");
                }
                if !list_item && !out.is_empty() && !out.ends_with("\n\n") {
                    *truncated |= !push_bounded(out, "\n");
                }
                let start = out.len();
                *truncated |= !push_bounded(out, &paragraph.text);
                shown |= block.is_some_and(|(p, title)| {
                    p == child && title_end(&paragraph.text, title) <= out.len() - start
                });
                if list_item {
                    *truncated |= !push_bounded(out, "\n");
                } else {
                    *truncated |= !push_bounded(out, "\n\n");
                }
                *in_list = list_item;
            }
            "tbl" => {
                if *in_list {
                    *truncated |= !push_bounded(out, "\n");
                    *in_list = false;
                }
                if !lists.count_inside(child, ctx.numbering) {
                    lists.restart();
                }
                lists.run.clear();
                let table = render_table(child, ctx);
                if !table.is_empty() {
                    lists.end(None);
                    lists.count_table(&table);
                    if !out.is_empty() && !out.ends_with("\n\n") {
                        *truncated |= !push_bounded(out, "\n");
                    }
                    let start = out.len();
                    *truncated |= !push_bounded(out, &table);
                    let cell = block.filter(|(tc, _)| tc.ancestors().nth(2) == Some(child));
                    shown |= cell.is_some_and(|(tc, title)| {
                        let cell = render_cell(tc, ctx, &mut 0);
                        let cell = &cell[..title_end(&cell, title)];
                        out[start..].contains(&format!("| {cell}"))
                    });
                    *truncated |= !push_bounded(out, "\n");
                }
            }
            "sdt" => {
                if let Some(content) = sdt_content(child) {
                    open.push((content.children(), false));
                }
            }
            // The preview does not draw this block, but its items count.
            "customXml" | "AlternateContent" => {
                lists.count_inside(child, ctx.numbering);
            }
            _ => {}
        }
    }
    Ok((!lists.needs_plain(*truncated)).then_some(shown))
}

/// The content of a `w:sdt`.
fn sdt_content<'a, 'input>(sdt: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    sdt.children()
        .find(|n| n.is_element() && n.tag_name().name() == "sdtContent")
}

struct RenderedParagraph {
    text: String,
    is_list: bool,
}

fn render_paragraph(
    p: Node<'_, '_>,
    ctx: &RenderCtx<'_>,
    lists: &mut Lists,
) -> Option<RenderedParagraph> {
    let ppr = child(p, "pPr");
    let style = ppr
        .and_then(|ppr| value(ppr, "pStyle"))
        .map(str::to_ascii_lowercase);

    // Only a paragraph with numbering of its own shows as an item.
    let own_list = ppr.and_then(|ppr| child(ppr, "numPr"));
    let (list, level) = list_of(ppr, ctx.numbering);
    // The number 0 takes a paragraph out of the list that its style names.
    let unlisted = own_list.is_some() && list == Some(ListRef::Off);

    let inline = render_inline_children(p, ctx, false);
    let trimmed = inline.text.trim();
    if trimmed.is_empty() {
        lists.count_undrawn(p, ctx.numbering);
        return None;
    }
    // A heading, a quote, or a paragraph that only its style puts in a list
    // counts too, although it shows as no item.
    let number = lists.count(list, level, ctx.numbering);
    lists.count_nodes(trimmed);
    if lists.needs_plain(false) {
        return None;
    }

    // Check heading / quote styles first.
    if let Some(style_name) = style.as_deref() {
        let text = if let Some(level) = heading_level(style_name) {
            Some(format!("{} {trimmed}", "#".repeat(level)))
        } else if style_name.contains("quote") {
            let quoted: Vec<String> = trimmed.lines().map(|line| format!("> {line}")).collect();
            Some(quoted.join("\n"))
        } else if style_name == "subtitle" {
            Some(format!("*{trimmed}*"))
        } else {
            None
        };
        if let Some(text) = text {
            lists.end(list);
            lists.typed_lines(&text, false);
            return Some(RenderedParagraph {
                text,
                is_list: false,
            });
        }
    }

    let is_bullet =
        own_list.is_none() && style.as_deref().is_some_and(|s| s.contains("listbullet"));
    let marks = if lists.plain && (own_list.is_some() || is_bullet) {
        // These tell a paragraph taken out of a list by a bullet.
        Some(lists.plain_mark(own_list, ctx.numbering))
    } else if own_list.is_some() && !unlisted {
        Some(lists.next_item(level, number))
    } else {
        is_bullet.then(|| lists.next_item(0, None))
    };
    if let Some(marks) = marks {
        return Some(RenderedParagraph {
            text: lists.lines(marks, trimmed),
            is_list: true,
        });
    }

    // A paragraph taken out of a list goes on with the text of the item before
    // it, if there is one, and so leaves the nesting of the later items alone.
    if unlisted {
        lists.typed = None;
        lists.tight = None;
        lists.is_marked = true;
        let indent = " ".repeat(lists.column());
        return Some(RenderedParagraph {
            text: lists.lines(indent, trimmed),
            is_list: false,
        });
    }

    // The numbers beside a list of the file show as the text spells them out.
    let before = lists.open.first().map_or(lists.typed, |item| item.number);
    let keep = !lists.plain && !lists.counters.is_empty();
    lists.end(list);
    lists.typed = before;
    Some(RenderedParagraph {
        text: lists.typed_lines(trimmed, keep),
        is_list: false,
    })
}

/// Return the number that `line` starts with and the character after it, if the
/// reader takes the line for an item of an ordered list.
fn typed_number(line: &str) -> Option<(usize, char)> {
    let digits = block_marker(line).filter(|digits| (1..=9).contains(digits))?;
    let mut rest = line[digits..].chars();
    let delimiter = rest.next()?;
    let ends = rest.next().is_none_or(|c| matches!(c, ' ' | '\t' | '\n'));
    ends.then_some((line[..digits].parse().ok()?, delimiter))
}

/// Return whether `line` starts a comment or a block of HTML that can go on
/// past blank lines.
fn starts_html(line: &str) -> bool {
    let html = ["<!", "<?", "<pre", "<script", "<style", "<textarea"];
    line.contains("%%") || html.iter().any(|tag| line.starts_with(tag))
}

/// Return the column from which the line below `line` is code, if `line` has no
/// text that goes on there. `item` is the column of the item that `line` is in,
/// and `in_text` tells whether it is below text outside an item.
fn code_below(line: &str, item: Option<usize>, in_text: bool) -> usize {
    // Below text, one dash makes a heading of it.
    if ends_text(line) || (in_text && line.trim_end() == "-") {
        item.unwrap_or(0) + 4
    } else {
        usize::MAX
    }
}

/// Return whether the reader takes `line` for a rule or a heading, so that the
/// next line does not go on with its text.
fn ends_text(line: &str) -> bool {
    let is_rule = |mark: char| {
        let is_mark = |c| c == mark || c == ' ' || c == '\t';
        line.starts_with(mark) && line.chars().all(is_mark) && line.matches(mark).count() >= 3
    };
    is_rule('-')
        || is_rule('*')
        || is_rule('_')
        || (line.starts_with('#') && block_marker(line).is_some())
}

/// Return the place of the character after the number that `line` starts with,
/// if the number is so far from the margin or from its text that code can
/// start. The line has `indent` columns of blanks before it.
fn far_number(line: &str, indent: usize) -> Option<usize> {
    let (_, delimiter) = typed_number(line)?;
    let digits = line.find(delimiter)?;
    let after = indent + digits + 1;
    let gap = column_after(&line[digits + 1..], after) - after;
    (indent >= 4 || gap > 4).then_some(digits)
}

/// Append `line`, with a backslash at `marker`, so that it starts no item.
fn push_as_text(out: &mut String, line: &str, marker: usize) {
    out.push_str(&line[..marker]);
    out.push('\\');
    out.push_str(&line[marker..]);
}

/// Return the column after the blanks that `text`, at `column`, starts with.
fn column_after(text: &str, column: usize) -> usize {
    let blanks = text.chars().take_while(|c| matches!(c, ' ' | '\t'));
    blanks.fold(column, |column, c| match c {
        '\t' => (column / 4 + 1) * 4,
        _ => column + 1,
    })
}

/// Return the code block that is open after `line`, by the character and the
/// length of its fence, if `open` is the one before it.
fn fence_after(open: Option<(char, usize)>, line: &str) -> Option<(char, usize)> {
    let rest = line.trim_start_matches([' ', '\t']);
    let Some(mark @ ('`' | '~')) = rest.chars().next().filter(|_| column_after(line, 0) < 4) else {
        return open;
    };
    let length = rest.chars().take_while(|&c| c == mark).count();
    let Some((opened, least)) = open else {
        return block_marker(rest).map(|_| (mark, length));
    };
    let closes = mark == opened && length >= least && rest[length..].trim().is_empty();
    open.filter(|_| !closes)
}

/// Return the place in `line`, a line of text in a list item, of a character
/// that makes Markdown start a block there and not go on with the text. After a
/// backslash the character is text.
fn block_marker(line: &str) -> Option<usize> {
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &line[digits..];
    let first = rest.chars().next()?;
    // Whether the text after the first `len` characters is no part of a word.
    let ends = |len: usize| rest[len..].chars().next().is_none_or(char::is_whitespace);
    let only = |marks: &str| {
        rest.chars()
            .all(|c| marks.contains(c) || c == ' ' || c == '\t')
    };
    let marks = match first {
        // An item of an ordered list.
        '.' | ')' if digits > 0 => ends(1),
        _ if digits > 0 => false,
        // An item, a rule, or the line under the head of a table.
        '-' => ends(1) || only("-:|"),
        ':' | '|' => only("-:|"),
        '+' => ends(1),
        '*' => ends(1) || only("*"),
        '_' => only("_"),
        // The line under a heading.
        '=' => only("="),
        '#' => ends(rest.bytes().take_while(|&c| c == b'#').count()),
        '>' => true,
        // Another one later in the line makes it text.
        '`' => rest.starts_with("```") && !rest.trim_start_matches('`').contains('`'),
        '~' => rest.starts_with("~~~"),
        // A block of HTML.
        '<' => rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)),
        // The target of a link, or a footnote.
        '[' => rest
            .split_once(']')
            .is_some_and(|(_, target)| target.starts_with(':')),
        _ => false,
    };
    marks.then_some(digits)
}

/// Return the list of a paragraph with the properties `ppr`, and its level in
/// it: those that it names, or else those of its style.
fn list_of(ppr: Option<Node<'_, '_>>, numbering: &Numbering) -> (Option<ListRef>, usize) {
    let own = ppr.and_then(|ppr| child(ppr, "numPr"));
    let name = ppr.and_then(|ppr| value(ppr, "pStyle"));
    let style = numbering
        .styles
        .as_ref()
        .map_or(StyleList::UNKNOWN, |styles| {
            let named = name.and_then(|name| styles.named.get(name));
            *named.unwrap_or(&styles.default)
        });
    let own_list = own.and_then(|own| numbering.list_in(own));
    let level = own.and_then(item_level).or(style.level);
    // The style is for a level of its own list only.
    let link = style.link.filter(|_| own_list.is_none());
    let list = own_list.or(style.list);
    match level.or(link).unwrap_or(0) {
        level @ 0..=8 => (list, level.min(LIST_LEVEL_LIMIT)),
        // Word has nine levels, and an item of any other counts nowhere.
        _ if matches!(list, Some(ListRef::At(_))) => (Some(ListRef::Missing), 0),
        _ => (list, 0),
    }
}

/// Return the level that the `w:numPr` `node` names, in any number.
fn item_level(node: Node<'_, '_>) -> Option<usize> {
    number(node, "ilvl")
}

fn heading_level(style_lower: &str) -> Option<usize> {
    if style_lower == "title" {
        return Some(1);
    }
    if let Some(rest) = style_lower.strip_prefix("heading") {
        let digits = rest.trim_start_matches(|c: char| !c.is_ascii_digit());
        if let Ok(n) = digits.parse::<usize>()
            && (1..=6).contains(&n)
        {
            return Some(n);
        }
    }
    None
}

/// The text of a paragraph or of a link.
#[derive(Default)]
struct InlineText {
    text: String,
    /// How many blanks of link targets `text` leaves out.
    dropped: usize,
    /// How long the texts around this one are.
    before: usize,
}

impl InlineText {
    /// The length with the blanks that `text` leaves out.
    fn full_len(&self) -> usize {
        self.text.len() + self.dropped
    }
}

/// A `w:hyperlink` that waits for the text in it.
struct OpenLink<'a, 'input> {
    node: Node<'a, 'input>,
    /// How many elements are open around it.
    depth: usize,
    text: InlineText,
}

/// Render the runs in `parent`, and in the elements that can hold runs. The
/// walk keeps the open elements in a list, as a document can nest them deeper
/// than the stack reaches.
///
/// A table cell drops blanks, and many links can repeat the blanks of one long
/// target. The text of a cell leaves them out, but they count for the limit.
fn render_inline_children(parent: Node<'_, '_>, ctx: &RenderCtx<'_>, in_cell: bool) -> InlineText {
    let mut out = InlineText::default();
    let mut links: Vec<OpenLink<'_, '_>> = Vec::new();
    // What is left of the innermost element, and where its text starts.
    let mut children = parent.children();
    let mut start = 0;
    // The same for the elements around it.
    let mut open: Vec<(Children<'_, '_>, usize)> = Vec::new();
    loop {
        let text = links.last_mut().map_or(&mut out, |link| &mut link.text);
        // Each element stops at the limit by itself, as text after it can still
        // show in a cell. Nothing shows after the limit without the blanks.
        let full = text.full_len() - start > WALK_OUTPUT_LIMIT
            || text.before + text.text.len() > WALK_OUTPUT_LIMIT;
        let child = if full {
            None
        } else {
            children.find(Node::is_element)
        };
        let Some(child) = child else {
            let Some(around) = open.pop() else {
                return out;
            };
            (children, start) = around;
            if let Some(link) = links.pop_if(|link| link.depth == open.len()) {
                let text = links.last_mut().map_or(&mut out, |link| &mut link.text);
                push_link(&link, ctx, in_cell, text);
            }
            continue;
        };
        let name = child.tag_name().name();
        let entered = match name {
            "r" => {
                text.text.push_str(&render_run(child));
                None
            }
            "hyperlink" | "ins" | "smartTag" => Some(child),
            "sdt" => sdt_content(child),
            // Skip deleted tracked changes and properties.
            _ => None,
        };
        let Some(entered) = entered else {
            continue;
        };
        let mut entered_start = text.full_len();
        if name == "hyperlink" {
            let before = text.before + text.text.len();
            if links.len() < NESTED_MARK_LIMIT {
                entered_start = 0;
                links.push(OpenLink {
                    node: child,
                    depth: open.len(),
                    text: InlineText {
                        before,
                        ..InlineText::default()
                    },
                });
            }
        }
        open.push((
            mem::replace(&mut children, entered.children()),
            mem::replace(&mut start, entered_start),
        ));
    }
}

fn push_link(link: &OpenLink<'_, '_>, ctx: &RenderCtx<'_>, in_cell: bool, out: &mut InlineText) {
    let trimmed = link.text.text.trim();
    if trimmed.is_empty() {
        return;
    }
    out.dropped += link.text.dropped;
    let Some(target) = attr(link.node, "id").and_then(|id| ctx.rels.get(id)) else {
        out.text.push_str(&link.text.text);
        return;
    };
    out.text.push('[');
    out.text.push_str(trimmed);
    out.text.push(']');
    // Nested links can name one long target many times.
    if trimmed.len() + link.text.dropped > WALK_OUTPUT_LIMIT {
        out.text.push_str("()");
    } else if in_cell {
        out.text.push_str(&target.in_cell);
        out.dropped += target.whole.len() - target.in_cell.len();
    } else {
        out.text.push_str(&target.whole);
    }
}

fn render_run(run: Node<'_, '_>) -> String {
    let rpr = run
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "rPr");
    let bold = rpr.is_some_and(|pr| has_toggle(pr, "b"));
    let italic = rpr.is_some_and(|pr| has_toggle(pr, "i"));
    let strike = rpr.is_some_and(|pr| has_toggle(pr, "strike"));
    let code = rpr.is_some_and(is_code_run);

    let mut raw = String::new();
    for child in run.children().filter(Node::is_element) {
        match child.tag_name().name() {
            "t" => {
                if let Some(text) = child.text() {
                    raw.push_str(text);
                }
            }
            "tab" => raw.push_str("    "),
            "br" | "cr" => raw.push('\n'),
            "drawing" | "pict" => {
                if let Some(alt) = drawing_alt(child) {
                    let _ = write!(raw, "*[image: {alt}]*");
                }
            }
            _ => {}
        }
    }
    if raw.is_empty() {
        return raw;
    }
    if raw.trim().is_empty() {
        return raw;
    }

    // Keep leading/trailing whitespace outside emphasis markers so Markdown
    // parses cleanly across adjacent runs.
    let leading_len = raw.len() - raw.trim_start().len();
    let trailing_len = raw.len() - raw.trim_end().len();
    let lead = &raw[..leading_len];
    let body = &raw[leading_len..raw.len() - trailing_len];
    let trail = &raw[raw.len() - trailing_len..];

    let mut styled = body.to_owned();
    if code && !styled.contains('`') {
        // A line that starts a block would cut the code, so give each its own.
        let starts_block = |line: &str| block_marker(line.trim_start()).is_some();
        styled = if body.lines().skip(1).any(starts_block) {
            let lines = body.lines().map(|line| match line.trim() {
                "" => String::new(),
                _ => format!("`{line}`"),
            });
            lines.collect::<Vec<_>>().join("\n")
        } else {
            format!("`{styled}`")
        };
    } else {
        if strike {
            styled = format!("~~{styled}~~");
        }
        if bold && italic {
            styled = format!("***{styled}***");
        } else if bold {
            styled = format!("**{styled}**");
        } else if italic {
            styled = format!("*{styled}*");
        }
    }
    format!("{lead}{styled}{trail}")
}

fn has_toggle(rpr: Node<'_, '_>, tag: &str) -> bool {
    rpr.children()
        .find(|n| n.is_element() && n.tag_name().name() == tag)
        .is_some_and(|node| {
            !matches!(
                attr(node, "val").map(str::to_ascii_lowercase).as_deref(),
                Some("0" | "false" | "none")
            )
        })
}

fn is_code_run(rpr: Node<'_, '_>) -> bool {
    if rpr
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "rStyle")
        .and_then(|s| attr(s, "val"))
        .is_some_and(|v| v.to_ascii_lowercase().contains("code"))
    {
        return true;
    }
    rpr.children()
        .find(|n| n.is_element() && n.tag_name().name() == "rFonts")
        .and_then(|f| attr(f, "ascii").or_else(|| attr(f, "cs")))
        .is_some_and(|font| {
            let lower = font.to_ascii_lowercase();
            lower.contains("mono")
                || lower.contains("courier")
                || lower.contains("consolas")
                || lower.contains("menlo")
                || lower.contains("fira code")
        })
}

fn drawing_alt(node: Node<'_, '_>) -> Option<String> {
    node.descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "docPr")
        .and_then(|pr| attr(pr, "descr").or_else(|| attr(pr, "title")))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn render_table(tbl: Node<'_, '_>, ctx: &RenderCtx<'_>) -> String {
    let mut rows = Vec::new();
    let mut bytes = 0;
    for tr in tbl
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "tr")
    {
        let mut cells = Vec::new();
        for tc in tr
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "tc")
        {
            cells.push(render_cell(tc, ctx, &mut bytes));
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    format_markdown_table(&rows)
}

/// Render the table cell `tc`. The walk of a table stops after so many `bytes`.
fn render_cell(tc: Node<'_, '_>, ctx: &RenderCtx<'_>, bytes: &mut usize) -> String {
    let mut parts = Vec::new();
    for p in paragraphs(tc) {
        if *bytes > WALK_OUTPUT_LIMIT {
            break;
        }
        let text = render_inline_children(p, ctx, true);
        let trimmed = text.text.trim();
        if !trimmed.is_empty() {
            *bytes += trimmed.len() + text.dropped;
            parts.push(trimmed.to_owned());
        }
    }
    escape_table_cell(&parts.join(" "))
}

/// Return the paragraph or the table cell of `body` that shows `title` so that
/// a heading above it would repeat it.
fn title_block<'a, 'input>(
    body: Node<'a, 'input>,
    title: &str,
    ctx: &RenderCtx<'_>,
) -> Option<Node<'a, 'input>> {
    let is_title = |text: &str| text.eq_ignore_ascii_case(title);
    // The first text is the title, drawn whole and, in a paragraph, in one
    // line.
    let active = |_: &Node<'_, '_>| !ctx.cancel.is_cancelled();
    let mut blocks = drawn_blocks(body)
        .take_while(active)
        .map(|block| (block, drawn_text(block)));
    if let Some((block, text)) = blocks.find(|(_, text)| !text.is_empty())
        && is_title(&text)
    {
        let in_cell = block.tag_name().name() == "tc";
        // One paragraph at a time, as each can end in the same long target of a
        // link. The first link with a target ends the comparison.
        if paragraphs(block).all(|p| {
            if !active(&p) {
                return false;
            }
            let drawn = render_inline_children(p, ctx, in_cell).text;
            let one_line = in_cell || !drawn.trim().contains('\n');
            one_line && is_whole(&drawn, &drawn_text(p))
        }) {
            return Some(block);
        }
    }
    // The first paragraph is the title, wherever it is, and the preview shows
    // it there or further down. It can be in a text box, which the preview
    // skips.
    let is_t = |n: &Node<'_, '_>| n.is_element() && n.tag_name().name() == "t";
    let text: String = child(body, "p")?
        .descendants()
        .filter(is_t)
        .filter_map(|t| t.text())
        .collect();
    let words = |text: &str| {
        text.to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    if !is_title(text.trim()) {
        return None;
    }
    let title = words(title);
    drawn_blocks(body)
        .take_while(active)
        .find(|block| paragraphs(*block).any(|p| words(&drawn_text(p)) == title))
}

/// Return where `title` ends in `text`, the Markdown of a block that holds it.
/// Marks can be in between, and a long link target can follow.
fn title_end(text: &str, title: &str) -> usize {
    let mut letters = title.chars().filter(|c| !c.is_whitespace()).peekable();
    let mut end = 0;
    for (place, c) in text.char_indices() {
        if letters.next_if(|t| t.eq_ignore_ascii_case(&c)).is_some() {
            end = place + c.len_utf8();
        }
    }
    end
}

/// Return the paragraphs and the table cells of `body` that the preview draws,
/// in the order in which it does.
fn drawn_blocks<'a, 'input>(body: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    let mut open = vec![body.children()];
    iter::from_fn(move || {
        while let Some(children) = open.last_mut() {
            let Some(node) = children.next() else {
                open.pop();
                continue;
            };
            let parent = node.parent().map_or("", |parent| parent.tag_name().name());
            match (parent, node.tag_name().name()) {
                ("tr", "tc") => return Some(node),
                ("tbl", "tr") => open.push(node.children()),
                ("tbl" | "tr", _) => {}
                (_, "p") => return Some(node),
                (_, "tbl") => open.push(node.children()),
                (_, "sdt") => open.extend(sdt_content(node).map(|content| content.children())),
                _ => {}
            }
        }
        None
    })
}

/// Return the paragraphs that the preview draws of `block`, a paragraph or a
/// table cell.
fn paragraphs<'a, 'input>(block: Node<'a, 'input>) -> impl Iterator<Item = Node<'a, 'input>> {
    let is_p = |n: &Node<'_, '_>| n.is_element() && n.tag_name().name() == "p";
    let own = Some(block).filter(is_p);
    let inner = block.children().filter(move |n| own.is_none() && is_p(n));
    own.into_iter().chain(inner)
}

/// Return the text that the preview draws of `block`, a paragraph or a table
/// cell. It draws none of a text box or a field, and none that moved here.
fn drawn_text(block: Node<'_, '_>) -> String {
    let texts = paragraphs(block).map(|p| {
        let mut text = String::new();
        let mut nodes: Vec<_> = p.children().rev().collect();
        while let Some(node) = nodes.pop() {
            match node.tag_name().name() {
                "t" => text.push_str(node.text().unwrap_or_default()),
                // What `render_inline_children` finds text in.
                "r" | "hyperlink" | "ins" | "smartTag" => nodes.extend(node.children().rev()),
                "sdt" => nodes.extend(
                    sdt_content(node)
                        .into_iter()
                        .flat_map(|n| n.children().rev()),
                ),
                _ => {}
            }
        }
        text.trim().to_owned()
    });
    let texts: Vec<_> = texts.filter(|text| !text.is_empty()).collect();
    texts.join(" ")
}

/// Whether `drawn` shows the words of `text` with no marks inside them, as
/// there are where two styled runs meet in one.
fn is_whole(drawn: &str, text: &str) -> bool {
    drawn
        .split_whitespace()
        .map(|word| word.trim_matches(['*', '~', '`']))
        .eq(text.split_whitespace())
}

/// Return the first child element of `node` with the name `name`.
fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == name)
}

/// Return the value of the child element of `node` with the name `name`.
fn value<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    attr(child(node, name)?, "val")
}

fn attr<'a>(node: Node<'a, '_>, local_name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == local_name)
        .map(|a| a.value())
}

fn parse_core_props(xml: &str) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(doc) = Document::parse(xml) else {
        return (None, None, None);
    };
    let find = |tag: &str| {
        doc.descendants()
            .find(|n| n.is_element() && n.tag_name().name() == tag)
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    (find("title"), find("creator"), find("subject"))
}

fn parse_hyperlinks(xml: &str) -> HashMap<String, Target> {
    let mut map = HashMap::new();
    let Ok(doc) = Document::parse(xml) else {
        return map;
    };
    for rel in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
    {
        let is_hyperlink = rel
            .attribute("Type")
            .is_some_and(|t| t.ends_with("/hyperlink"));
        let is_external = rel
            .attribute("TargetMode")
            .is_some_and(|m| m.eq_ignore_ascii_case("External"));
        if is_hyperlink
            && is_external
            && let (Some(id), Some(target)) = (rel.attribute("Id"), rel.attribute("Target"))
        {
            if target.is_empty() {
                map.remove(id);
            } else {
                map.insert(id.to_owned(), Target::new(target));
            }
        }
    }
    map
}

fn parse_numbering(xml: &str) -> Numbering {
    let mut result = Numbering::default();
    let Ok(doc) = Document::parse(xml) else {
        return result;
    };
    let mut definitions = HashMap::new();
    for abs in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "abstractNum")
    {
        let Some(abs_id) = attr(abs, "abstractNumId") else {
            continue;
        };
        let definition = result.definitions.len();
        let mut levels = Levels::default();
        for lvl in abs
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "lvl")
        {
            let Some(ilvl) = level_index(lvl) else {
                continue;
            };
            levels[ilvl] = parse_level(lvl, true, Level::default().start);
            if let Some(style) = value(lvl, "pStyle") {
                result.links.insert((definition, style.to_owned()), ilvl);
            }
        }
        definitions.insert(abs_id, definition);
        result.definitions.push(levels);
    }

    for num in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "num")
    {
        let abs_id = value(num, "abstractNumId");
        let Some(num_id) = attr(num, "numId") else {
            continue;
        };
        let Some(&definition) = abs_id.and_then(|id| definitions.get(id)) else {
            continue;
        };
        let mut own = None;
        for change in num
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "lvlOverride")
        {
            let Some(ilvl) = level_index(change) else {
                continue;
            };
            let levels = own.get_or_insert_with(|| Box::new(result.definitions[definition]));
            if let Some(lvl) = child(change, "lvl") {
                let Level { ordered, start, .. } = levels[ilvl];
                levels[ilvl] = parse_level(lvl, ordered, start);
            }
            if let Some(start) = number(change, "startOverride") {
                levels[ilvl].own_start = Some(start);
            }
        }
        let place = result.lists.len();
        result.ids.insert(list_id(num_id).to_owned(), place);
        result.plain.insert(num_id.to_owned(), definition);
        result.lists.push(List { definition, own });
    }
    result
}

/// Return the lists that the styles of `xml` give their paragraphs.
fn parse_styles(xml: &str, numbering: &Numbering) -> Option<Styles> {
    let doc = Document::parse(xml).ok()?;
    if doc.root_element().tag_name().name() != "styles" {
        return None;
    }
    // What the properties of `node` name themselves.
    let own_list = |node: Node<'_, '_>| {
        let list = child(node, "pPr").and_then(|ppr| child(ppr, "numPr"));
        StyleList {
            list: list.and_then(|list| numbering.list_in(list)),
            level: list.and_then(item_level),
            link: None,
        }
    };
    let elements = |name: &'static str| {
        doc.descendants()
            .filter(move |n| n.is_element() && n.tag_name().name() == name)
    };
    // Every style is based on this in the end.
    let root = elements("pPrDefault").next().map_or_default(own_list);
    // Each style with the name of the one that it is based on.
    let mut styles: Vec<(&str, StyleList, Option<&str>)> = Vec::new();
    let mut places = HashMap::new();
    let mut default = None;
    for style in
        elements("style").filter(|n| attr(*n, "type").is_none_or(|kind| kind == "paragraph"))
    {
        let id = attr(style, "styleId").unwrap_or_default();
        let own = own_list(style);
        let base = value(style, "basedOn");
        let place = *places.entry(id).or_insert(styles.len());
        // Two styles of one name are one, and the later wins.
        if let Some((_, first, first_base)) = styles.get_mut(place) {
            first.list = own.list.or(first.list);
            first.level = own.level.or(first.level);
            *first_base = base.or(*first_base);
        } else {
            styles.push((id, own, base));
        }
        if attr(style, "default").is_some_and(|on| on == "1" || on == "true") {
            default = Some(place);
        }
    }
    // Many styles can share one long name, so look each up once.
    let bases: Vec<Option<usize>> = styles
        .iter()
        .enumerate()
        .map(|(place, (_, _, base))| {
            let base = places.get((*base)?).copied();
            base.filter(|base| *base != place)
        })
        .collect();
    let mut lists: Vec<Option<StyleList>> = vec![None; styles.len()];
    for start in 0..styles.len() {
        // The styles from this one on, up to one whose list is known.
        let mut chain = Vec::new();
        let mut next = Some(start);
        let mut list = root;
        while let Some(place) = next {
            if let Some(known) = lists[place] {
                list = known;
                break;
            }
            // Styles can name one another in a circle, which ends here.
            lists[place] = Some(StyleList::UNKNOWN);
            chain.push(place);
            next = bases[place];
        }
        for place in chain.into_iter().rev() {
            let (id, own, _) = styles[place];
            list.list = own.list.or(list.list);
            list.level = own.level.or(list.level);
            list.link = numbering.link(list.list, id);
            lists[place] = Some(list);
        }
    }
    let list_at = |place: usize| lists[place].unwrap_or_default();
    Some(Styles {
        named: places
            .iter()
            .map(|(id, place)| ((*id).to_owned(), list_at(*place)))
            .collect(),
        default: default.map_or(root, list_at),
    })
}

/// Return the number of a list, `id`, in one form for `1`, ` 1 `, `+1` and
/// `01`. What is no number still names a list, as long as both sides agree.
fn list_id(id: &str) -> &str {
    let id = id.trim();
    let id = id.strip_prefix('+').unwrap_or(id);
    match id.trim_start_matches('0') {
        "" if !id.is_empty() => "0",
        digits => digits,
    }
}

/// Return the level that `node` describes, if an item can name it.
fn level_index(node: Node<'_, '_>) -> Option<usize> {
    let ilvl = attr_number(node, "ilvl")?;
    (ilvl <= LIST_LEVEL_LIMIT).then_some(ilvl)
}

/// Return the level that the `w:lvl` `node` describes. One that names no format
/// has numbers if `ordered`, and one that names no start has `start`.
fn parse_level(node: Node<'_, '_>, ordered: bool, start: u16) -> Level {
    let named = value(node, "numFmt")
        .map(|format| !format.eq_ignore_ascii_case("bullet") && format != "none");
    Level {
        ordered: named.unwrap_or(ordered),
        plain: named.unwrap_or(false),
        start: number(node, "start").unwrap_or(start),
        restart: number(node, "lvlRestart").unwrap_or(Level::default().restart),
        ..Level::default()
    }
}

/// Return the value of the child `name` of `node`, if it is a number.
fn number<T: FromStr>(node: Node<'_, '_>, name: &str) -> Option<T> {
    attr_number(child(node, name)?, "val")
}

fn attr_number<T: FromStr>(node: Node<'_, '_>, name: &str) -> Option<T> {
    attr(node, name)?.trim().parse().ok()
}

/// Build a valid minimal DOCX file in memory for tests.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn synthetic_test_docx(title: &str, author: &str, body_xml: &str) -> Vec<u8> {
    let numbering = r#"
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="2">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="3">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlRestart w:val="0"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="4">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="5">
    <w:lvl w:ilvl="0"><w:start w:val="5"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="0"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="2"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlRestart w:val="1"/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="6">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:pStyle w:val="Heading2"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
  <w:num w:numId="2"><w:abstractNumId w:val="2"/></w:num>
  <w:num w:numId="3"><w:abstractNumId w:val="3"/></w:num>
  <w:num w:numId="4"><w:abstractNumId w:val="4"/></w:num>
  <w:num w:numId="5"><w:abstractNumId w:val="2"/></w:num>
  <w:num w:numId="6"><w:abstractNumId w:val="2"/>
    <w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride>
    <w:lvlOverride w:ilvl="1"><w:startOverride w:val="4"/></w:lvlOverride>
  </w:num>
  <w:num w:numId="7"><w:abstractNumId w:val="5"/></w:num>
  <w:num w:numId="8"><w:abstractNumId w:val="6"/></w:num>
"#;
    let styles = r#"
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/>
    <w:pPr><w:numPr><w:numId w:val="8"/></w:numPr></w:pPr>
  </w:style>
"#;
    test_docx([title, author], body_xml, numbering, styles)
}

/// Build a DOCX file with the title and author of `props`, and with the lists
/// and styles that `numbering` and `styles` define.
#[cfg(any(test, feature = "testing"))]
fn test_docx(props: [&str; 2], body_xml: &str, numbering: &str, styles: &str) -> Vec<u8> {
    use std::io::{Cursor, Write as _};

    use zip::{ZipWriter, write::SimpleFileOptions};

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        let [title, author] = props;

        let core = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>{title}</dc:title>
  <dc:creator>{author}</dc:creator>
</cp:coreProperties>"#
        );
        let _ = zip.start_file("docProps/core.xml", opts);
        let _ = zip.write_all(core.as_bytes());

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
  xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>{body_xml}</w:body>
</w:document>"#
        );
        let _ = zip.start_file("word/document.xml", opts);
        let _ = zip.write_all(doc.as_bytes());

        let rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdLink" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com" TargetMode="External"/>
  <Relationship Id="rIdStyles" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
        let _ = zip.start_file("word/_rels/document.xml.rels", opts);
        let _ = zip.write_all(rels.as_bytes());

        let numbering = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{numbering}</w:numbering>"#
        );
        let _ = zip.start_file("word/numbering.xml", opts);
        let _ = zip.write_all(numbering.as_bytes());

        let styles = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{styles}</w:styles>"#
        );
        let _ = zip.start_file("word/styles.xml", opts);
        let _ = zip.write_all(styles.as_bytes());

        let _ = zip.finish();
    }
    cursor.into_inner()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    /// More levels than a walk that recurses finds stack for.
    const DEEP: usize = 20_000;

    /// The preview of a document whose body is `body`.
    fn preview(body: &str) -> anyhow::Result<String> {
        let dir = tempdir()?;
        let path = dir.path().join("deep.docx");
        fs::write(&path, synthetic_test_docx("", "", body))?;
        Ok(extract_docx(&path, &CancelToken::new())?.markdown)
    }

    #[test]
    fn deep_block_content_keeps_its_place() -> anyhow::Result<()> {
        let paragraph = |text: &str| format!("<w:p><w:r><w:t>{text}</w:t></w:r></w:p>");
        let body = [
            paragraph("before"),
            "<w:sdt><w:sdtContent>".repeat(DEEP),
            paragraph("deep"),
            "</w:sdtContent></w:sdt>".repeat(DEEP),
            paragraph("after"),
        ];
        assert_eq!(preview(&body.concat())?, "before\n\ndeep\n\nafter");
        Ok(())
    }

    #[test]
    fn deep_inline_content_keeps_its_place_and_marks() -> anyhow::Result<()> {
        let deep = |open: &str, close: &str| {
            preview(&format!(
                "<w:p><w:r><w:t>a</w:t></w:r>{}<w:r><w:rPr><w:b/></w:rPr><w:t>b</w:t></w:r>{}\
                 <w:r><w:t>c</w:t></w:r></w:p>",
                open.repeat(DEEP),
                close.repeat(DEEP)
            ))
        };
        for (open, close) in [
            ("<w:ins>", "</w:ins>"),
            ("<w:smartTag>", "</w:smartTag>"),
            ("<w:sdt><w:sdtContent>", "</w:sdtContent></w:sdt>"),
        ] {
            assert_eq!(deep(open, close)?, "a**b**c", "{open}");
        }
        assert_eq!(
            deep(r#"<w:hyperlink r:id="rIdLink">"#, "</w:hyperlink>")?,
            format!(
                "a{}**b**{}c",
                "[".repeat(NESTED_MARK_LIMIT),
                "](https://example.com)".repeat(NESTED_MARK_LIMIT)
            )
        );
        Ok(())
    }

    #[test]
    fn extracts_headings_formatting_lists_links_and_tables() -> anyhow::Result<()> {
        let body = r#"
<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Project Plan</w:t></w:r></w:p>
<w:p>
  <w:r><w:t xml:space="preserve">Hello </w:t></w:r>
  <w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>
  <w:r><w:t xml:space="preserve"> and </w:t></w:r>
  <w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r>
  <w:r><w:t xml:space="preserve"> see </w:t></w:r>
  <w:hyperlink r:id="rIdLink"><w:r><w:t>docs</w:t></w:r></w:hyperlink>
</w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>First bullet</w:t></w:r></w:p>
<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>Step one</w:t></w:r></w:p>
<w:tbl>
  <w:tr><w:tc><w:p><w:r><w:t>Key</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Value</w:t></w:r></w:p></w:tc></w:tr>
  <w:tr><w:tc><w:p><w:r><w:t>Mode</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Fast</w:t></w:r></w:p></w:tc></w:tr>
</w:tbl>
"#;
        let bytes = synthetic_test_docx("Project Plan", "Ada Lovelace", body);
        let dir = tempdir()?;
        let path = dir.path().join("plan.docx");
        fs::write(&path, bytes)?;

        let doc = extract_docx(&path, &CancelToken::new())?;
        assert_eq!(doc.title.as_deref(), Some("Project Plan"));
        assert_eq!(doc.author.as_deref(), Some("Ada Lovelace"));
        assert!(doc.markdown.contains("# Project Plan"), "{}", doc.markdown);
        assert!(doc.markdown.contains("*Ada Lovelace*"), "{}", doc.markdown);
        assert!(
            doc.markdown
                .contains("Hello **bold** and *italic* see [docs](https://example.com)"),
            "{}",
            doc.markdown
        );
        assert!(doc.markdown.contains("- First bullet"), "{}", doc.markdown);
        assert!(doc.markdown.contains("1. Step one"), "{}", doc.markdown);
        assert!(
            doc.markdown
                .contains("| Key | Value |\n| --- | --- |\n| Mode | Fast |"),
            "{}",
            doc.markdown
        );
        Ok(())
    }

    #[test]
    fn a_title_that_a_deep_first_cell_repeats_shows_once() -> anyhow::Result<()> {
        let nest = |open: &str, inner: &str, close: &str| {
            format!("{}{inner}{}", open.repeat(DEEP), close.repeat(DEEP))
        };
        let sdt = |inner: &str| nest("<w:sdt><w:sdtContent>", inner, "</w:sdtContent></w:sdt>");
        let run = "<w:r><w:t>Report</w:t></w:r>";
        let table = table_of(&format!("<w:p>{}</w:p>", sdt(run)));
        assert_eq!(report_of(&table)?, "| Report |\n| --- |");
        // The block before the table has text, or none.
        let table = table_of(&styled("Normal", "Report"));
        assert_eq!(report_of(&(sdt("<w:p/>") + &table))?, "| Report |\n| --- |");
        assert_eq!(
            report_of(&(sdt(&styled("Normal", "x")) + &table))?,
            "# Report\n\nx\n\n| Report |\n| --- |"
        );
        // The preview does not draw a table in a cell.
        let inner = styled("Normal", "Report");
        let tables = nest("<w:tbl><w:tr><w:tc>", &inner, "</w:tc></w:tr></w:tbl>");
        assert_eq!(report_of(&tables)?, "# Report\n\n|  |\n| --- |");
        Ok(())
    }

    /// Return a paragraph that is an item of the list `num_id` at `level`.
    fn item(num_id: usize, level: usize, text: &str) -> String {
        format!(
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="{num_id}"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
        )
    }

    #[test]
    fn nested_items_indent_past_their_parent_and_number_from_one() -> anyhow::Result<()> {
        let items = [
            item(2, 0, "One"),
            item(2, 1, "First"),
            item(2, 1, "Second"),
            item(2, 0, "Two"),
            item(2, 1, "First again"),
            item(1, 0, "Bullet"),
            item(1, 1, "Inner"),
        ];
        assert_eq!(
            preview(&items.concat())?,
            "1. One\n   1. First\n   2. Second\n2. Two\n   1. First again\n- Bullet\n  - Inner"
        );
        Ok(())
    }

    #[test]
    fn numbering_keeps_the_levels_that_an_item_can_name_once() {
        let levels = (0..100)
            .map(|level| format!(r#"<lvl ilvl="{level}"><numFmt val="decimal"/></lvl>"#))
            .collect::<Vec<_>>()
            .concat();
        let lists = (0..100)
            .map(|list| format!(r#"<num numId="{list}"><abstractNumId val="1"/></num>"#))
            .collect::<Vec<_>>()
            .concat();
        let numbering = parse_numbering(&format!(
            r#"<numbering><abstractNum abstractNumId="1">{levels}</abstractNum>{lists}</numbering>"#
        ));
        assert_eq!(numbering.ids.len(), 100);
        // The lists share the levels, as a file can hold a hundred thousand.
        assert_eq!(numbering.definitions.len(), 1);
        assert!(numbering.definitions[0].iter().all(|level| level.ordered));
        assert!(numbering.lists.iter().all(|list| list.own.is_none()));
    }

    #[test]
    fn blanks_that_the_preview_drops_do_not_cut_later_text() -> anyhow::Result<()> {
        let ctx = RenderCtx {
            rels: &HashMap::new(),
            numbering: &Numbering::default(),
            cancel: &CancelToken::new(),
        };
        let blanks = format!("<r><t>{}</t></r>", " ".repeat(MARKDOWN_OUTPUT_LIMIT + 1));
        let xml = format!("<p>{blanks}<r><t>x</t></r></p>");
        let text = render_inline_children(Document::parse(&xml)?.root_element(), &ctx, false);
        assert_eq!(text.text.trim(), "x");

        let first = format!("<tc><p><r><t>a</t></r>{blanks}<r><t>b</t></r></p></tc>");
        let xml = format!("<tbl><tr>{first}<tc><p><r><t>c</t></r></p></tc></tr></tbl>");
        let table = render_table(Document::parse(&xml)?.root_element(), &ctx);
        assert_eq!(table, "| a b | c |\n| --- | --- |\n");
        Ok(())
    }

    #[test]
    fn links_to_one_long_target_stop_at_the_walk_limit() -> anyhow::Result<()> {
        let url = "u".repeat(64 * 1024);
        let rels = HashMap::from([("a".to_owned(), Target::new(&url))]);
        let ctx = RenderCtx {
            rels: &rels,
            numbering: &Numbering::default(),
            cancel: &CancelToken::new(),
        };
        let link = r#"<hyperlink id="a"><r><t>x</t></r></hyperlink>"#;
        let paragraph = format!("<p>{}</p>", link.repeat(100));
        let cells = format!("<tc><p>{link}</p></tc>").repeat(100);
        let table = format!("<tbl><tr>{cells}</tr></tbl>");
        for text in [
            render_inline_children(Document::parse(&paragraph)?.root_element(), &ctx, false).text,
            render_table(Document::parse(&table)?.root_element(), &ctx),
        ] {
            assert!(text.len() > WALK_OUTPUT_LIMIT, "{}", text.len());
            let bound = WALK_OUTPUT_LIMIT + 2 * url.len();
            assert!(text.len() <= bound, "{}", text.len());
        }
        Ok(())
    }

    #[test]
    fn a_paragraph_whose_numbering_is_taken_away_is_no_list_item() -> anyhow::Result<()> {
        assert_eq!(preview(&item(0, 0, "Plain"))?, "Plain");
        Ok(())
    }

    /// Return the Markdown of a document with the title `Report` whose body
    /// is `body`.
    fn report_of(body: &str) -> anyhow::Result<String> {
        titled("Report", body)
    }

    /// Return the Markdown of a document with the title `title` whose body is
    /// `body`.
    fn titled(title: &str, body: &str) -> anyhow::Result<String> {
        let dir = tempdir()?;
        let path = dir.path().join("report.docx");
        fs::write(&path, synthetic_test_docx(title, "", body))?;
        Ok(extract_docx(&path, &CancelToken::new())?.markdown)
    }

    #[test]
    fn a_title_that_the_first_text_repeats_shows_once() -> anyhow::Result<()> {
        for (first, shown) in [
            (styled("Title", "Report"), "# Report"),
            (styled("Normal", "Report"), "Report"),
            (styled("Normal", "REPORT"), "REPORT"),
            (item(1, 0, "Report"), "- Report"),
            (item(2, 1, "Report"), "1. Report"),
        ] {
            assert_eq!(report_of(&first)?, shown);
            assert_eq!(report_of(&format!("<w:p/>{first}"))?, shown);
        }
        assert_eq!(
            report_of(&styled("Normal", "Reports"))?,
            "# Report\n\nReports"
        );
        Ok(())
    }

    #[test]
    fn a_title_that_the_first_table_cell_repeats_shows_once() -> anyhow::Result<()> {
        let cell = |text: &str| format!("<w:tc>{}</w:tc>", styled("Normal", text));
        let table = |cells: &[&str]| {
            let cells = cells.iter().map(|text| cell(text)).collect::<String>();
            format!("<w:tbl><w:tr>{cells}</w:tr></w:tbl>")
        };
        let body = styled("Normal", "Body");
        for empty in ["", "<w:p/>"] {
            let report = |first: String| report_of(&format!("{empty}{first}{body}"));
            assert_eq!(
                report(table(&["Report", "x"]))?,
                "| Report | x |\n| --- | --- |\n\nBody"
            );
            // A cell without text does not count, and no later one does.
            assert_eq!(
                report(table(&["", "Report"]))?,
                "|  | Report |\n| --- | --- |\n\nBody"
            );
            assert_eq!(
                report(table(&["x", "Report"]))?,
                "# Report\n\n| x | Report |\n| --- | --- |\n\nBody"
            );
        }
        // The title is not at the top here, but it shows, and not twice.
        assert_eq!(
            report_of(&(table(&["Other"]) + &styled("Normal", "Report")))?,
            "| Other |\n| --- |\n\nReport"
        );
        Ok(())
    }

    #[test]
    fn a_title_that_is_not_the_first_text_shows_above_it() -> anyhow::Result<()> {
        let title = styled("Normal", "Report");
        let sdt = |inner: &str| format!("<w:sdt><w:sdtContent>{inner}</w:sdtContent></w:sdt>");
        let other = styled("Normal", "Other");
        // The first paragraph is empty, so another text is the first one.
        for (first, shown) in [
            (table_of(&other), "| Other |\n| --- |"),
            (sdt(&other), "Other"),
        ] {
            assert_eq!(
                report_of(&format!("<w:p/>{first}{title}"))?,
                format!("# Report\n\n{shown}\n\nReport")
            );
        }
        // The first text can be in a control.
        assert_eq!(report_of(&(sdt(&title) + &other))?, "Report\n\nOther");
        // The preview ends before the title.
        let long = styled("Normal", &"x".repeat(MARKDOWN_OUTPUT_LIMIT));
        let deep = format!(
            "<w:p>{}<w:r><w:t>Report</w:t></w:r>{}</w:p>",
            "<w:ins>".repeat(DEEP),
            "</w:ins>".repeat(DEEP)
        );
        for (empty, title) in [("", &title), ("<w:p/>", &title), ("<w:p/>", &deep)] {
            let text = report_of(&format!("{empty}{}{title}", table_of(&long)))?;
            assert!(text.starts_with("# Report\n\n| xx"), "{}", &text[..20]);
        }
        Ok(())
    }

    #[test]
    fn a_title_that_the_preview_does_not_reach_shows_above_it() -> anyhow::Result<()> {
        let title = styled("Normal", "Report");
        let image = |alt: &str| {
            format!(r#"<w:p><w:r><w:drawing><w:docPr descr="{alt}"/></w:drawing></w:r></w:p>"#)
        };
        // Neither the text of an image nor an empty cell is the first text.
        let images = |count: usize| "<w:p/>".to_owned() + &image(&"i".repeat(540)).repeat(count);
        let rows = |count: usize, last: &str| {
            let empty = format!("<w:tr>{}</w:tr>", "<w:tc><w:p/></w:tc>".repeat(100));
            let rows = empty.repeat(count);
            format!("<w:p/><w:tbl>{rows}<w:tr><w:tc>{last}</w:tc></w:tr></w:tbl>")
        };
        for (body, heading) in [
            (images(2) + &title, false),
            (images(1_100) + &title, true),
            (rows(2, "<w:p/>") + &title, false),
            (rows(2_000, "<w:p/>") + &title, true),
            (rows(2, &title), false),
            (rows(2_000, &title), true),
            // The preview ends after the title.
            (title.clone() + &images(1_100), false),
            (
                format!("<w:p/>{}", table_of(&title)) + &images(1_100),
                false,
            ),
        ] {
            let text = report_of(&body)?;
            assert_eq!(text.starts_with("# Report\n\n"), heading, "{}", &text[..40]);
            assert_eq!(text.matches("Report").count(), 1);
        }
        Ok(())
    }

    #[test]
    fn a_title_whose_link_target_the_preview_cuts_shows_once() -> anyhow::Result<()> {
        let url = "u".repeat(MARKDOWN_OUTPUT_LIMIT);
        let ctx = RenderCtx {
            rels: &HashMap::from([("a".to_owned(), Target::new(&url))]),
            numbering: &Numbering::default(),
            cancel: &CancelToken::new(),
        };
        let run = |text: &str| format!("<r><t>{text}</t></r>");
        let title = format!(r#"<p><hyperlink id="a">{}</hyperlink></p>"#, run("Report"));
        let long = format!("<p>{}</p>", run(&"x".repeat(MARKDOWN_OUTPUT_LIMIT)));
        // A text box in the first paragraph holds the title too.
        let skipped = format!("<p><r><pict>{}</pict></r></p>", run("Report"));
        let table = format!("<tbl><tr><tc>{title}</tc></tr></tbl>");
        for (body, reached) in [
            (title.clone(), true),
            (format!("{skipped}{table}"), true),
            (format!("{skipped}{long}{title}"), false),
            (format!("{skipped}{long}{table}"), false),
        ] {
            let xml = format!("<body>{body}</body>");
            let doc = Document::parse(&xml)?;
            let body = doc.root_element();
            let block = title_block(body, "Report", &ctx).map(|block| (block, "Report"));
            assert!(block.is_some());
            let (mut out, mut truncated) = (String::new(), false);
            let shown = render_block_children(body, &ctx, block, false, &mut out, &mut truncated)?;
            assert_eq!((shown, truncated), (Some(reached), true));
        }
        Ok(())
    }

    #[test]
    fn a_title_in_many_paragraphs_of_a_cell_shows_once() -> anyhow::Result<()> {
        let title = ["a"; 100].join(" ");
        let run = "<w:r><w:t>a</w:t></w:r>";
        let plain = format!("<w:p>{run}</w:p><w:p/>").repeat(100);
        let shown = format!("| {title} |\n| --- |");
        assert_eq!(titled(&title, &table_of(&plain))?, shown);
        // The marks of a link are no part of the title.
        let link = format!(r#"<w:hyperlink r:id="rIdLink">{run}</w:hyperlink>"#);
        let linked = titled(&title, &table_of(&plain.replacen(run, &link, 1)))?;
        assert!(
            linked.starts_with(&format!("# {title}\n\n| [a](")),
            "{linked}"
        );

        // The check ends when the preview is cancelled.
        let doc = Document::parse("<body><p><r><t>a</t></r></p></body>")?;
        let cancel = CancelToken::new();
        let ctx = RenderCtx {
            rels: &HashMap::new(),
            numbering: &Numbering::default(),
            cancel: &cancel,
        };
        assert!(title_block(doc.root_element(), "a", &ctx).is_some());
        cancel.cancel();
        assert!(title_block(doc.root_element(), "a", &ctx).is_none());
        Ok(())
    }

    #[test]
    fn a_title_in_a_skipped_first_paragraph_shows_once() -> anyhow::Result<()> {
        let title = styled("Normal", "Report");
        let run = "<w:r><w:t>Report</w:t></w:r>";
        let other = styled("Normal", "Other");
        for skipped in [
            format!(
                "<w:p><w:r><w:pict><w:txbxContent>{title}</w:txbxContent></w:pict></w:r></w:p>"
            ),
            format!("<w:p><w:moveTo>{run}</w:moveTo></w:p>"),
        ] {
            let body = format!("{skipped}{other}{title}");
            assert_eq!(report_of(&body)?, "Other\n\nReport");
            // Nothing else shows it here.
            assert_eq!(report_of(&(skipped.clone() + &other))?, "# Report\n\nOther");
            // With other blanks, and with more text in its cell.
            let skipped = skipped.replace("Report", "Annual Report");
            let cell = table_of(&(styled("Normal", "Annual\u{a0} Report") + &other));
            assert_eq!(
                titled("Annual Report", &format!("{skipped}{other}{cell}"))?,
                "Other\n\n| Annual Report Other |\n| --- |"
            );
        }
        Ok(())
    }

    #[test]
    fn a_paragraph_taken_out_of_a_list_leaves_its_numbers() -> anyhow::Result<()> {
        let items = [item(2, 0, "a"), item(0, 0, "cont"), item(2, 0, "b")];
        assert_eq!(preview(&items.concat())?, "1. a\n\n   cont\n\n2. b");
        Ok(())
    }

    #[test]
    fn a_nested_list_that_goes_on_counting_stays_a_list() -> anyhow::Result<()> {
        // Markdown reads a number other than 1 right below a line of text as
        // part of that text.
        let items = [
            item(2, 0, "A"),
            item(4, 1, "x"),
            item(2, 0, "B"),
            item(4, 1, "y"),
            item(4, 1, "z"),
        ];
        assert_eq!(
            preview(&items.concat())?,
            "1. A\n   1. x\n2. B\n\n   2. y\n   3. z"
        );
        Ok(())
    }

    #[test]
    fn a_level_that_never_restarts_goes_on_counting() -> anyhow::Result<()> {
        let items = [
            item(3, 0, "A"),
            item(3, 1, "x"),
            item(3, 1, "y"),
            item(3, 0, "B"),
            item(3, 1, "z"),
        ];
        assert_eq!(
            preview(&items.concat())?,
            "1. A\n   1. x\n   2. y\n2. B\n\n   3. z"
        );
        Ok(())
    }

    #[test]
    fn a_title_in_a_text_box_does_not_hide_the_title_property() -> anyhow::Result<()> {
        // The preview does not show the text of a text box.
        let body = "<w:p/><w:p><w:r><w:pict><w:txbxContent><w:p><w:r><w:t>Report</w:t></w:r></w:p>\
                    </w:txbxContent></w:pict></w:r></w:p><w:p><w:r><w:t>Body</w:t></w:r></w:p>";
        let dir = tempdir()?;
        let path = dir.path().join("report.docx");
        fs::write(&path, synthetic_test_docx("Report", "", body))?;
        let doc = extract_docx(&path, &CancelToken::new())?;
        assert_eq!(doc.markdown, "# Report\n\nBody");
        Ok(())
    }

    #[test]
    fn an_item_of_another_list_does_not_count_on_from_the_one_before() -> anyhow::Result<()> {
        // A reader counts from the first item of a Markdown list on, and the
        // other delimiter starts a list.
        let items = [
            item(2, 0, "a"),
            item(1, 1, "b"),
            item(4, 0, "c"),
            item(4, 0, "d"),
        ];
        assert_eq!(preview(&items.concat())?, "1. a\n   - b\n1) c\n2) d");
        let items = [item(2, 0, "a"), item(4, 0, "b"), item(2, 0, "c")];
        assert_eq!(preview(&items.concat())?, "1. a\n1) b\n2) c");
        let items = [
            item(2, 0, "a"),
            item(2, 0, "b"),
            item(4, 0, "c"),
            item(2, 0, "d"),
        ];
        assert_eq!(preview(&items.concat())?, "1. a\n2. b\n1) c\n\n3. d");
        Ok(())
    }

    /// Return a paragraph of `style` that is no list item.
    fn styled(style: &str, text: &str) -> String {
        format!(
            r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
        )
    }

    /// Return a table of one cell that holds `content`.
    fn table_of(content: &str) -> String {
        format!("<w:tbl><w:tr><w:tc>{content}</w:tc></w:tr></w:tbl>")
    }

    #[test]
    fn a_list_goes_on_counting_after_anything_that_is_no_item() -> anyhow::Result<()> {
        for (between, shown) in [
            (styled("Normal", "p"), "p"),
            (styled("Heading1", "p"), "# p"),
            (styled("Subtitle", "p"), "*p*"),
            (styled("Quote", "p"), "> p"),
            (table_of(&styled("Normal", "p")), "| p |\n| --- |"),
        ] {
            let body = [
                item(2, 0, "a"),
                item(2, 0, "b"),
                item(2, 1, "x"),
                between,
                item(2, 1, "y"),
                item(2, 0, "c"),
                item(2, 1, "z"),
            ];
            assert_eq!(
                preview(&body.concat())?,
                format!("1. a\n2. b\n   1. x\n\n{shown}\n\n2. y\n3. c\n   1. z")
            );
        }
        Ok(())
    }

    #[test]
    fn lists_of_one_definition_count_together() -> anyhow::Result<()> {
        let body = [
            item(2, 0, "a"),
            item(5, 0, "b"),
            item(5, 1, "x"),
            styled("Normal", "p"),
            item(2, 1, "y"),
            item(2, 0, "c"),
            item(5, 1, "z"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "1. a\n2. b\n   1. x\n\np\n\n2. y\n3. c\n   1. z"
        );
        Ok(())
    }

    #[test]
    fn a_list_with_a_start_of_its_own_restarts_once() -> anyhow::Result<()> {
        let body = [
            item(2, 0, "a"),
            item(2, 0, "b"),
            styled("Normal", "p"),
            item(6, 0, "c"),
            item(6, 1, "x"),
            styled("Normal", "q"),
            item(6, 0, "d"),
            item(6, 1, "y"),
            styled("Normal", "r"),
            item(2, 0, "e"),
            item(6, 0, "f"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "1. a\n2. b\n\np\n\n1. c\n   1. x\n\nq\n\n2. d\n   1. y\n\nr\n\n3. e\n4. f"
        );
        // The first item took the start, so the outer level goes on.
        let body = [item(6, 1, "a"), item(6, 0, "b"), item(6, 1, "c")];
        assert_eq!(preview(&body.concat())?, "4. a\n\n2) b\n   1. c");
        Ok(())
    }

    #[test]
    fn a_level_starts_and_restarts_where_its_definition_says() -> anyhow::Result<()> {
        let body = [
            item(7, 0, "a"),
            item(7, 1, "b"),
            item(7, 2, "c"),
            item(7, 1, "d"),
            item(7, 2, "e"),
            item(7, 0, "f"),
            item(7, 1, "g"),
            item(7, 2, "h"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "5. a\n\n   0. b\n      1. c\n   1. d\n\n      2. e\n6. f\n\n   0. g\n      1. h"
        );
        Ok(())
    }

    #[test]
    fn a_level_without_a_start_starts_at_0() -> anyhow::Result<()> {
        let numbering = numbered(1, "").replace(r#"<w:start w:val="1"/>"#, "");
        let body = [
            item(1, 0, "a"),
            styled("Normal", "p"),
            item(1, 0, "b"),
            item(1, 1, "x"),
        ];
        assert_eq!(
            preview_with(&body.concat(), &numbering, "")?,
            "0. a\n\np\n\n1. b\n\n   0. x"
        );
        Ok(())
    }

    #[test]
    fn an_item_counts_the_levels_that_it_skips() -> anyhow::Result<()> {
        // As LibreOffice counts, and as Word most likely does.
        let body = [item(2, 1, "a"), item(2, 0, "b"), item(2, 0, "c")];
        assert_eq!(preview(&body.concat())?, "1. a\n2. b\n3. c");
        let body = [
            item(2, 0, "a"),
            item(2, 2, "b"),
            item(2, 1, "c"),
            item(2, 0, "d"),
            item(2, 1, "e"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "1. a\n   - b\n\n   2. c\n2. d\n   1. e"
        );
        // There is no level 9, so that item skips none and does not count.
        let body = [item(2, 0, "a"), item(2, 9, "b"), item(2, 0, "c")];
        assert_eq!(preview(&body.concat())?, "1. a\n- b\n\n2. c");
        // The first level of list 7 starts at 5.
        let body = [item(7, 2, "a"), item(7, 0, "b")];
        assert_eq!(preview(&body.concat())?, "1. a\n\n6) b");
        Ok(())
    }

    #[test]
    fn an_item_that_the_preview_does_not_draw_as_one_counts() -> anyhow::Result<()> {
        // A heading of the list starts the level below it again, too.
        let heading = |text: &str| {
            item(2, 0, text).replace("<w:pPr>", r#"<w:pPr><w:pStyle w:val="Heading1"/>"#)
        };
        let body = [heading("a"), item(2, 1, "x"), heading("b"), item(2, 1, "y")];
        assert_eq!(preview(&body.concat())?, "# a\n\n1. x\n\n# b\n\n1. y");
        let body = [
            item(2, 0, "a"),
            item(2, 0, ""),
            styled("Normal", "p"),
            table_of(&item(2, 0, "cell")),
            item(2, 0, "b"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "1. a\n\np\n\n| cell |\n| --- |\n\n4. b"
        );
        // The old list in a tracked change does not count, and neither does an
        // item in a text box.
        let old = "<w:pPrChange>".to_owned() + &item(2, 0, "") + "</w:pPrChange>";
        let old = old
            .replace("<w:p>", "")
            .replace("<w:r><w:t></w:t></w:r></w:p>", "");
        let cell = item(2, 0, "cell").replace("</w:pPr>", &format!("{old}</w:pPr>"));
        let boxed = format!(
            "<w:p><w:r><w:pict><w:txbxContent>{}</w:txbxContent></w:pict></w:r></w:p>",
            item(2, 0, "boxed")
        );
        let body = [item(2, 0, "a"), table_of(&(cell + &boxed)), item(2, 0, "b")];
        assert_eq!(
            preview(&body.concat())?,
            "1. a\n\n| cell |\n| --- |\n\n3. b"
        );
        // An item that a tracked change takes away is no item any more.
        let gone = r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr>
            <w:rPr><w:del/></w:rPr></w:pPr><w:del><w:r><w:delText>x</w:delText></w:r></w:del></w:p>"#;
        let body = [item(2, 0, "a"), gone.to_owned(), item(2, 0, "b")];
        assert_eq!(preview(&body.concat())?, "1. a\n2. b");
        Ok(())
    }

    /// Return a definition with two numbered levels, the first with what `more`
    /// says too, and the list `id` of it.
    fn numbered(id: usize, more: &str) -> String {
        let level = r#"<w:start w:val="1"/><w:numFmt w:val="decimal"/>"#;
        format!(
            r#"<w:abstractNum w:abstractNumId="{id}"><w:lvl w:ilvl="0">{more}{level}</w:lvl>
            <w:lvl w:ilvl="1">{level}</w:lvl></w:abstractNum>
            <w:num w:numId="{id}"><w:abstractNumId w:val="{id}"/></w:num>"#
        )
    }

    /// Return a style that is based on `base` and names a list as `list` says.
    fn style(id: &str, base: &str, list: &str) -> String {
        format!(
            r#"<w:style w:styleId="{id}"><w:basedOn w:val="{base}"/><w:pPr><w:numPr>{list}</w:numPr></w:pPr></w:style>"#
        )
    }

    /// The preview of `body` with the lists of `numbering` and with `styles`.
    fn preview_with(body: &str, numbering: &str, styles: &str) -> anyhow::Result<String> {
        let dir = tempdir()?;
        let path = dir.path().join("lists.docx");
        fs::write(&path, test_docx(["", ""], body, numbering, styles))?;
        Ok(extract_docx(&path, &CancelToken::new())?.markdown)
    }

    #[test]
    fn a_paragraph_without_a_list_of_its_own_counts_in_that_of_its_style() -> anyhow::Result<()> {
        let list = r#"<w:numId w:val="1"/>"#;
        let numbers = numbered(1, "");
        let heading = style("Heading1", "", list);
        // Each `B` counts at the first level, so `y` is the first below it.
        let level_only = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:numPr><w:ilvl w:val="0"/>
            </w:numPr></w:pPr><w:r><w:t>B</w:t></w:r></w:p>"#;
        let link = r#"<w:pStyle w:val="Heading1"/>"#;
        for (name, second, numbering, styles) in [
            ("no link", styled("Heading1", "B"), &numbers, String::new()),
            (
                "two links",
                styled("Heading1", "B"),
                &(numbered(1, link) + &numbered(2, link)),
                String::new(),
            ),
            ("level", level_only.to_owned(), &numbers, String::new()),
            (
                "base",
                styled("Annex", "B"),
                &numbers,
                style("Annex", "Clause", "") + &style("Clause", "Heading1", ""),
            ),
            (
                "default",
                "<w:p><w:r><w:t>B</w:t></w:r></w:p>".to_owned(),
                &numbers,
                r#"<w:style w:default="1" w:styleId="N"><w:basedOn w:val="Heading1"/></w:style>"#
                    .to_owned(),
            ),
        ] {
            let body = [
                styled("Heading1", "A"),
                item(1, 1, "x"),
                second,
                item(1, 1, "y"),
            ];
            let text = preview_with(&body.concat(), numbering, &(heading.clone() + &styles))?;
            let (first, second) = text.split_once('B').unwrap_or_default();
            assert!(first.starts_with("# A\n\n1. x\n\n"), "{name}: {text}");
            assert_eq!(second, "\n\n1. y", "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_list_goes_by_its_number_and_not_by_its_spelling() -> anyhow::Result<()> {
        let body = item(1, 0, "a") + &item(1, 0, "b").replace(r#""1""#, r#"" 01 ""#);
        assert_eq!(preview_with(&body, &numbered(1, ""), "")?, "1. a\n2. b");
        Ok(())
    }

    #[test]
    fn styles_that_share_a_long_name_take_linear_time() -> anyhow::Result<()> {
        let long = "x".repeat(1024 * 1024);
        let mut styles = style(&long, "", r#"<w:numId w:val="1"/>"#) + &style("Base", &long, "");
        for index in 0..20_000 {
            write!(
                styles,
                r#"<w:style w:styleId="s{index}"><w:basedOn w:val="Base"/></w:style>"#
            )?;
        }
        let body = styled("s19999", "a") + &item(1, 0, "b");
        assert_eq!(preview_with(&body, &numbered(1, ""), &styles)?, "a\n\n2. b");
        Ok(())
    }

    #[test]
    fn a_style_outside_a_list_does_not_count() -> anyhow::Result<()> {
        let link = r#"<w:pStyle w:val="Heading1"/>"#;
        let body = styled("Heading1", "A") + &item(1, 0, "x");
        for styles in [
            String::new(),
            style("Heading1", "", ""),
            // The number 0 leaves the list of the style below.
            style("Heading1", "Base", r#"<w:numId w:val="0"/>"#)
                + &style("Base", "", r#"<w:numId w:val="1"/>"#),
            // Styles in a circle.
            style("Heading1", "Base", "") + &style("Base", "Heading1", ""),
        ] {
            let text = preview_with(&body, &numbered(1, link), &styles)?;
            assert_eq!(text, "# A\n\n1. x", "{styles}");
        }
        Ok(())
    }

    #[test]
    fn a_style_gives_the_level_of_its_paragraphs() -> anyhow::Result<()> {
        let list = r#"<w:numId w:val="1"/>"#;
        let numbering = numbered(1, "").replacen(
            r#"<w:lvl w:ilvl="1">"#,
            r#"<w:lvl w:ilvl="1"><w:pStyle w:val="Linked"/>"#,
            1,
        );
        let styles = style("Named", "", r#"<w:ilvl w:val="1"/><w:numId w:val="1"/>"#)
            + &style("Linked", "", list)
            + &style("Based", "Linked", "");
        for (name, items, last) in [
            ("Named", "1. a\n   1. x\n2. b", 2),
            // A link gives no level to an item that names its list itself.
            ("Linked", "1. a\n2. x\n3. b", 2),
            // Nor to a style that is based on the linked one.
            ("Based", "1. a\n2. x\n3. b", 1),
        ] {
            // An item that names its list, but not its level.
            let sub = format!(
                r#"<w:p><w:pPr><w:pStyle w:val="{name}"/><w:numPr>{list}</w:numPr></w:pPr>
                <w:r><w:t>x</w:t></w:r></w:p>"#
            );
            let body = [
                item(1, 0, "a"),
                sub,
                item(1, 0, "b"),
                styled(name, "c"),
                item(1, 1, "y"),
            ];
            assert_eq!(
                preview_with(&body.concat(), &numbering, &styles)?,
                format!("{items}\n\nc\n\n{last}. y"),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_section_break_in_a_list_does_not_count() -> anyhow::Result<()> {
        let ends = |runs: &str| {
            format!(
                r#"<w:p><w:pPr><w:numPr><w:numId w:val="2"/></w:numPr><w:sectPr/></w:pPr>{runs}</w:p>"#
            )
        };
        assert_eq!(preview(&(ends("") + &item(2, 0, "x")))?, "1. x");
        // An item with a picture counts, although the preview shows no text.
        let picture = "<w:r><w:drawing/></w:r>";
        assert_eq!(preview(&(ends(picture) + &item(2, 0, "x")))?, "2. x");
        Ok(())
    }

    #[test]
    fn a_list_can_replace_a_level_of_its_definition() -> anyhow::Result<()> {
        let numbering = numbered(1, "").replace(
            r#"<w:lvl w:ilvl="1">"#,
            r#"<w:lvl w:ilvl="1"><w:lvlRestart w:val="0"/>"#,
        );
        let list = |id: usize, change: &str| {
            format!(
                r#"<w:num w:numId="{id}"><w:abstractNumId w:val="1"/>
                <w:lvlOverride w:ilvl="1">{change}</w:lvlOverride></w:num>"#
            )
        };
        let decimal = r#"<w:numFmt w:val="decimal"/>"#;
        let numbering = [
            numbering,
            list(
                2,
                &format!(r#"<w:lvl w:ilvl="1"><w:start w:val="1"/>{decimal}</w:lvl>"#),
            ),
            list(
                3,
                &format!(r#"<w:lvl w:ilvl="1"><w:start w:val="5"/>{decimal}</w:lvl>"#),
            ),
            list(4, r#"<w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl>"#),
            // This one keeps the start of the definition.
            list(5, &format!(r#"<w:lvl w:ilvl="1">{decimal}</w:lvl>"#)),
        ]
        .concat();
        let lists = |id: usize| {
            let items = [(0, "a"), (1, "x"), (0, "b"), (1, "y")];
            let body = items.map(|(level, text)| item(id, level, text));
            preview_with(&body.concat(), &numbering, "")
        };
        // The level of the definition never starts again.
        assert_eq!(lists(1)?, "1. a\n   1. x\n2. b\n\n   2. y");
        assert_eq!(lists(2)?, "1. a\n   1. x\n2. b\n   1. y");
        assert_eq!(lists(3)?, "1. a\n\n   5. x\n2. b\n\n   5. y");
        assert_eq!(lists(4)?, "1. a\n   - x\n2. b\n   - y");
        assert_eq!(lists(5)?, "1. a\n   1. x\n2. b\n   1. y");
        Ok(())
    }

    #[test]
    fn a_list_can_have_a_number_that_is_none() -> anyhow::Result<()> {
        let list =
            |id: &str| numbered(1, "").replace(r#"w:numId="1""#, &format!(r#"w:numId="{id}""#));
        let two = |id: &str| {
            item(1, 0, "a")
                .replace(r#"numId w:val="1""#, &format!(r#"numId w:val="{id}""#))
                .repeat(2)
        };
        for (defined, named) in [
            ("abc", "abc"),
            ("99999999999999999999", "99999999999999999999"),
            ("1", " +01 "),
        ] {
            assert_eq!(
                preview_with(&two(named), &list(defined), "")?,
                "1. a\n2. a",
                "{named}"
            );
        }
        assert_eq!(preview_with(&two("x"), &list("abc"), "")?, "- a\n- a");
        Ok(())
    }

    #[test]
    fn a_style_gives_the_level_that_word_finds() -> anyhow::Result<()> {
        // The level `link` is for the style `S`, and the level 1 for
        // `Heading1`.
        let links = |link: usize| {
            let level = |level: usize, style: &str| {
                format!(
                    r#"<w:lvl w:ilvl="{level}"><w:start w:val="1"/><w:pStyle w:val="{style}"/></w:lvl>"#
                )
            };
            format!(
                r#"<w:abstractNum w:abstractNumId="1">{}{}</w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>"#,
                level(link, "S"),
                level(1, "Heading1"),
            )
        };
        let list = r#"<w:numId w:val="1"/>"#;
        let heading = style("Heading1", "", list);
        let based = |id: &str, base: &str| style(id, base, "");
        let chain: String = (0..100)
            .map(|n| based(&format!("C{n}"), &format!("C{}", n + 1)))
            .collect();
        let default = format!(
            r#"<w:style w:default="1" w:styleId="N"><w:pPr><w:numPr>{list}</w:numPr></w:pPr></w:style>"#
        );
        let all = format!(
            "<w:docDefaults><w:pPrDefault><w:pPr><w:numPr>{list}</w:numPr></w:pPr></w:pPrDefault></w:docDefaults>"
        );
        // Each paragraph of the style counts at the first level, so the item
        // after it is the first below it.
        for (name, id, link, styles) in [
            (
                "a link of its own",
                "S",
                0,
                heading.clone() + &based("S", "Heading1"),
            ),
            ("a long chain", "C0", 2, chain + &style("C100", "", list)),
            (
                "the first of two",
                "T",
                2,
                style("T", "", list) + &based("T", ""),
            ),
            (
                "the last of two",
                "T",
                2,
                based("T", "") + &style("T", "", list),
            ),
            ("the default style", "Unknown", 2, default),
            ("all paragraphs", "Unknown", 2, all),
        ] {
            let body = styled(id, "A") + &item(1, 1, "x") + &styled(id, "B") + &item(1, 1, "y");
            assert_eq!(
                preview_with(&body, &links(link), &styles)?,
                "A\n\n1. x\n\nB\n\n1. y",
                "{name}"
            );
        }
        // The style is for the second level of its own list, not of another.
        let other = numbered(2, "").replace(
            "decimal\"/></w:lvl></w:abstractNum>",
            "bullet\"/></w:lvl></w:abstractNum>",
        );
        let own = r#"<w:p><w:pPr><w:pStyle w:val="Normal2"/><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr><w:r><w:t>a</w:t></w:r></w:p>"#;
        let linked = links(2).replace("Heading1", "Normal2") + &other;
        assert_eq!(
            preview_with(&own.repeat(2), &linked, &style("Normal2", "", list))?,
            "1. a\n2. a"
        );
        Ok(())
    }

    #[test]
    fn a_level_without_a_format_has_numbers() -> anyhow::Result<()> {
        let list = |format: &str, change: &str| {
            format!(
                r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/>{format}</w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="1"/><w:lvlOverride w:ilvl="0">{change}</w:lvlOverride></w:num>"#
            )
        };
        let level = r#"<w:lvl w:ilvl="0"><w:start w:val="1"/><w:lvlText w:val="%1/"/></w:lvl>"#;
        let format = |name: &str| format!(r#"<w:numFmt w:val="{name}"/>"#);
        let items = item(1, 0, "a") + &item(1, 0, "b");
        for (format, change, shown) in [
            (String::new(), "", "1. a\n2. b"),
            (format("decimal"), level, "1. a\n2. b"),
            // The list still has the bullets of its definition.
            (format("bullet"), level, "- a\n- b"),
        ] {
            assert_eq!(preview_with(&items, &list(&format, change), "")?, shown);
        }
        Ok(())
    }

    #[test]
    fn an_item_in_a_block_that_the_preview_skips_counts() -> anyhow::Result<()> {
        let b = item(2, 0, "b");
        // The two versions are of one paragraph.
        let choice = format!(
            r#"<mc:AlternateContent xmlns:mc="mc"><mc:Choice>{b}</mc:Choice><mc:Fallback>{b}</mc:Fallback></mc:AlternateContent>"#
        );
        let fallback = choice.replace(&format!("<mc:Choice>{b}</mc:Choice>"), "");
        for skipped in [
            format!("<w:customXml>{b}</w:customXml>"),
            choice.clone(),
            fallback,
        ] {
            let body = [item(2, 0, "a"), item(2, 1, "x"), skipped, item(2, 1, "y")];
            let body = body.concat() + &styled("Normal", "p") + &item(2, 0, "c");
            assert_eq!(preview(&body)?, "1. a\n   1. x\n   1) y\n\np\n\n3. c");
        }
        let body = item(2, 0, "a") + &table_of(&choice) + &item(2, 0, "c");
        assert_eq!(preview(&body)?.lines().last(), Some("3. c"));
        Ok(())
    }

    #[test]
    fn a_table_that_the_preview_does_not_draw_ends_no_list() -> anyhow::Result<()> {
        let row = "<w:tr><w:tc><w:p><w:r><w:t>c</w:t></w:r></w:p></w:tc></w:tr>";
        let table = format!("<w:tbl><w:sdt><w:sdtContent>{row}</w:sdtContent></w:sdt></w:tbl>");
        let body = [item(1, 0, "a"), table, item(1, 1, "b")];
        assert_eq!(preview(&body.concat())?, "- a\n\n  - b");
        Ok(())
    }

    #[test]
    fn a_line_of_an_item_starts_no_block() -> anyhow::Result<()> {
        let two = |first: &str, breaks: &str, second: &str| {
            item(2, 0, &format!("{first}</w:t>{breaks}<w:t>{second}"))
        };
        for (line, shown) in [
            ("-----", r"\-----"),
            ("- b", r"\- b"),
            ("-", r"\-"),
            ("+ b", r"\+ b"),
            ("* b", r"\* b"),
            ("* * *", r"\* * *"),
            ("***", r"\***"),
            ("___", r"\___"),
            ("1. b", r"1\. b"),
            ("12) b", r"12\) b"),
            ("## b", r"\## b"),
            ("&gt; b", r"\> b"),
            ("```", r"\```"),
            ("~~~", r"\~~~"),
            ("| --- |", r"\| --- |"),
            (":-- | --:", r"\:-- | --:"),
            ("&lt;div>", r"\<div>"),
            ("&lt;!-- b", r"\<!-- b"),
            ("=====", r"\====="),
            ("[b]: c", r"\[b]: c"),
            ("[^b]: c", r"\[^b]: c"),
            // These start no block.
            ("-b", "-b"),
            ("*b*", "*b*"),
            ("1.5", "1.5"),
            ("#b", "#b"),
            ("[b] c", "[b] c"),
            ("&lt; b", "< b"),
            ("| b", "| b"),
        ] {
            assert_eq!(
                preview(&two("a", "<w:br/>", line))?,
                format!("1. a\n{shown}")
            );
            assert_eq!(
                preview(&two("a", "<w:br/><w:br/>", line))?,
                format!("1. a\n\n   {shown}")
            );
            assert_eq!(
                preview(&two(line, "<w:br/>", "a"))?,
                format!("1. {shown}\na")
            );
        }
        // A tab after a blank line makes no code, and ends the item nowhere.
        assert_eq!(
            preview(&(two("a", "<w:br/><w:br/><w:tab/>", "b") + &item(2, 1, "c")))?,
            "1. a\n\n   b\n   1. c"
        );
        Ok(())
    }

    #[test]
    fn a_line_of_code_in_an_item_starts_no_block() -> anyhow::Result<()> {
        let code = |second: &str| {
            format!(
                r#"<w:p><w:pPr><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr><w:r>
                <w:rPr><w:rFonts w:ascii="Courier New"/></w:rPr>
                <w:t>a:</w:t><w:br/><w:t xml:space="preserve">{second}</w:t></w:r></w:p>"#
            )
        };
        assert_eq!(preview(&code("b"))?, "1. `a:\nb`");
        assert_eq!(preview(&code("  - b"))?, "1. `a:`\n`  - b`");
        Ok(())
    }

    #[test]
    fn a_task_mark_and_a_caret_in_an_item_show_as_text() -> anyhow::Result<()> {
        let body =
            item(1, 0, "[x]</w:t><w:br/><w:t>- a") + &item(0, 0, "^abc") + &item(1, 0, "[x]");
        assert_eq!(preview(&body)?, "- \\[x]\n\\- a\n\n  \\^abc\n\n- [x]");
        // Without the first of its three marks, the line would show code.
        let ticks = item(1, 0, "x</w:t><w:br/><w:t>``` (a) ``</w:t><w:br/><w:t>```");
        assert_eq!(preview(&ticks)?, "- x\n``` (a) ``\n\\```");
        Ok(())
    }

    #[test]
    fn the_lines_of_a_deep_item_take_no_indent() -> anyhow::Result<()> {
        let line = "x".repeat(17);
        let text = vec![line.as_str(); 50].join("</w:t><w:br/><w:t>");
        let items = [
            item(2, 0, "a"),
            item(2, 1, "b"),
            item(2, 2, &text).repeat(520),
        ];
        let text = preview(&items.concat())?;
        assert_eq!(text.matches(&line).count(), 520 * 50);
        assert!(!text.contains(TRUNCATION_NOTICE.trim()));
        Ok(())
    }

    #[test]
    fn the_marks_of_items_take_no_text_from_the_preview() -> anyhow::Result<()> {
        let line = "x".repeat(17);
        let breaks = "</w:t><w:br/><w:br/><w:t>";
        let above = item(2, 0, "a") + &item(2, 1, "b");
        for (text, count) in [
            (line.clone(), 21_000),
            (vec![line.as_str(); 100].join(breaks), 270),
            (
                vec![format!("- {line}"); 100].join("</w:t><w:br/><w:t>"),
                260,
            ),
        ] {
            let items = item(2, 2, &text).repeat(count);
            let shown = preview(&(above.clone() + &items))?;
            let lines = text.matches(&line).count();
            assert_eq!(shown.matches(&line).count(), count * lines);
            assert!(!shown.contains(TRUNCATION_NOTICE.trim()));
            assert!(shown.len() <= MARKDOWN_OUTPUT_LIMIT);
        }
        // The text still counts, in many items as in one.
        let text = vec!["xxxxxxxx"; 60_000].join(breaks);
        let short = item(2, 2, &vec!["xxxxxxxx"; 100].join(breaks)).repeat(600);
        for items in [item(2, 2, &text), short] {
            let shown = preview(&(above.clone() + &items))?;
            assert!(shown.ends_with(TRUNCATION_NOTICE.trim()));
            let count = shown.matches("xxxxxxxx").count();
            let most = MARKDOWN_OUTPUT_LIMIT / "xxxxxxxx\n\n".len();
            assert!((most - 300..=most + 100).contains(&count), "{count}");
        }
        Ok(())
    }

    #[test]
    fn the_indent_of_items_has_a_limit() -> anyhow::Result<()> {
        // It costs no text: above the limit, every line starts at the left.
        let levels: String = (0..7).map(|level| item(2, level, "a")).collect();
        let blank_lines = "x</w:t><w:br/><w:br/><w:t>".repeat(150_000);
        let text = preview(&(levels + &item(2, 6, &blank_lines) + &item(2, 0, "last")))?;
        assert_eq!(text.matches('x').count(), 150_000);
        assert!(text.ends_with("last"));
        assert!(text.len() < MARKDOWN_OUTPUT_LIMIT);
        Ok(())
    }

    #[test]
    fn a_long_list_ends_before_the_reader_gives_up() -> anyhow::Result<()> {
        // The reader shows no more than 100,000 blocks and texts, and an item
        // has three.
        let text = preview(&item(2, 1, "part 12345").repeat(35_000))?;
        assert!((26_000..27_000).contains(&text.matches("part").count()));
        // Each nested list has nodes of its own.
        let pair = item(2, 0, "part") + &item(2, 1, "part");
        let text = preview(&(pair.repeat(14_000) + &item(0, 0, "text")))?;
        assert!(text.starts_with("1. part\n  1. part\n2. part\n  2. part\n"));
        assert!(text.ends_with("\n- text"));
        assert_eq!(text.matches("part").count(), 28_000);
        // So do bullets that no list of the file has.
        let pair = styled("ListBullet", "part") + &item(0, 0, "part");
        let text = preview(&pair.repeat(14_000))?;
        assert_eq!(text.matches("- part\n").count(), 27_999);
        let pair = item(2, 0, "part") + &item(2, 1, "part");
        let text = preview(&pair.repeat(6_000))?;
        assert!(text.starts_with("1. part\n   1. part\n2. part\n   1. part\n"));
        // Text in bold has nodes of its own too, but few.
        let bold = |text: &str| {
            let run = format!("<w:r><w:rPr><w:b/></w:rPr><w:t>{text}</w:t></w:r>");
            item(2, 1, " text").replace("<w:r>", &(run + "<w:r>"))
        };
        let text = preview(&(item(2, 0, "a") + &bold("part").repeat(9_000)))?;
        assert!(text.ends_with("\n   9000. **part** text"));
        // Each mark of a list that the text spells out starts a list.
        let typed = styled("Normal", "- - - a").repeat(10_000);
        let text = preview(&(pair.clone() + &typed))?;
        assert!(text.starts_with("1. part\n  1. part\n\n- - - a\n"));
        // The reader counts the first row of a table twice.
        let run = "<w:r><w:rPr><w:b/></w:rPr><w:t>AB</w:t></w:r><w:r><w:t> </w:t></w:r>";
        let table = table_of(&format!("<w:p>{}</w:p>", run.repeat(100)));
        let two_lists = item(2, 0, "x") + &item(4, 0, "x");
        let text = preview(&(table.repeat(60) + &two_lists.repeat(4_500)))?;
        assert!(text.ends_with("\n4500. x\n4500. x"));
        // An address in angle brackets is a link, and text can follow it.
        let links = "Tel &lt;tel:1> or &lt;tel:1> or &lt;tel:1> or &lt;tel:1>";
        let links = styled("Normal", links).repeat(4_500);
        let text = preview(&(links + &two_lists.repeat(3_000)))?;
        assert!(text.ends_with("\n3000. x\n3000. x"));
        // The numbers start again below the paragraph, but not in Word.
        let list = item(2, 0, "part 12345").repeat(10);
        let text = preview(&(list + &styled("Normal", "text")).repeat(2_900))?;
        assert_eq!(text.matches("part").count(), 29_000);
        assert!(text.ends_with("text"));
        Ok(())
    }

    #[test]
    fn a_list_beside_many_tables_keeps_its_marks() -> anyhow::Result<()> {
        let table = |rows: usize| {
            let cell = format!("<w:tc>{}</w:tc>", styled("Normal", "text"));
            let row = format!("<w:tr>{}</w:tr>", cell.repeat(4));
            format!("<w:tbl>{}</w:tbl>", row.repeat(rows))
        };
        let last = |tables: &str| -> anyhow::Result<String> {
            let text = preview(&(item(2, 0, "a") + tables + &item(2, 0, "b")))?;
            Ok(text.lines().last().unwrap_or_default().to_owned())
        };
        assert_eq!(last(&table(3).repeat(1_500))?, "2. b");
        assert_eq!(last(&table(6_000))?, "2. b");
        // The reader makes 14 nodes of each of these rows, and gives up.
        assert_eq!(last(&table(7_200))?, "1. b");
        Ok(())
    }

    #[test]
    fn plain_marks_go_by_the_item_and_the_definition_alone() -> anyhow::Result<()> {
        let level = |level: usize, more: &str| format!(r#"<w:lvl w:ilvl="{level}">{more}</w:lvl>"#);
        let decimal = r#"<w:numFmt w:val="decimal"/>"#;
        let numbering = format!(
            r#"<w:abstractNum w:abstractNumId="1">{}{}{}</w:abstractNum>
            <w:num w:numId="1"><w:abstractNumId w:val="1"/><w:lvlOverride w:ilvl="0">{}</w:lvlOverride></w:num>"#,
            level(0, decimal),
            level(1, ""),
            level(6, decimal),
            level(0, r#"<w:numFmt w:val="bullet"/>"#),
        );
        let deep = style(
            "Deep",
            "Normal",
            r#"<w:ilvl w:val="2"/><w:numId w:val="1"/>"#,
        );
        // This one names a list and no level.
        let styled = item(1, 0, "b").replace(
            r#"<w:numPr><w:ilvl w:val="0"/>"#,
            r#"<w:pStyle w:val="Deep"/><w:numPr>"#,
        );
        let body = [
            item(1, 0, "x@y").repeat(NODE_LIMIT / 7),
            table_of(""),
            item(1, 0, "a"),
            styled,
            item(1, 1, "c"),
            item(1, 9, "d"),
            item(1, 0, "e").replace(r#"numId w:val="1""#, r#"numId w:val="01""#),
        ];
        let text = preview_with(&body.concat(), &numbering, &deep)?;
        let end = "\n\n1. a\n2. b\n  - c\n            1. d\n- e";
        assert!(text.starts_with("1. x@y\n2. x@y\n") && text.ends_with(end));
        Ok(())
    }

    #[test]
    fn a_paragraph_taken_out_of_a_list_shows_as_text() -> anyhow::Result<()> {
        let text = item(
            0,
            0,
            "# a</w:t><w:br/><w:br/><w:tab/><w:t>b</w:t><w:br/><w:t>---",
        );
        assert_eq!(preview(&text)?, "\\# a\n\nb\n\\---");
        assert_eq!(
            preview(&(item(2, 0, "x") + &text + &item(2, 1, "y")))?,
            "1. x\n\n   \\# a\n\n   b\n\\---\n\n   1. y"
        );
        Ok(())
    }

    #[test]
    fn a_typed_number_and_an_item_leave_each_other_as_they_are() -> anyhow::Result<()> {
        let x = || item(2, 0, "x");
        let typed = |text: &str| styled("Normal", &text.replace('|', "</w:t><w:br/><w:t>"));
        let heading = |text: &str| styled("Heading3", text);
        for (body, shown) in [
            // A heading or a quote opens no list, and neither does the text
            // after another number than 1.
            (
                [heading("1. a"), x(), typed("1) b")],
                "### 1. a\n\n1. x\n\n1) b",
            ),
            (
                [styled("Quote", "1. a"), x(), typed("1) b")],
                "> 1. a\n\n1. x\n\n1) b",
            ),
            (
                [typed("see|2. a"), x(), typed("1) b")],
                "see\n2. a\n\n1. x\n\n1) b",
            ),
            (
                [typed("1.\u{a0}a"), x(), typed("1) b")],
                "1.\u{a0}a\n\n1. x\n\n1) b",
            ),
            // Only the last of two lists is open.
            ([typed("1. a|1) b"), x(), x()], "1. a\n1) b\n\n1. x\n2. x"),
            ([typed("1. a||b"), x(), x()], "1. a\n\nb\n\n1. x\n2. x"),
            ([typed("1. a|- b"), x(), x()], "1. a\n- b\n\n1. x\n2. x"),
            // These would be one list.
            (
                [typed("see|1. a"), x(), typed("1) b")],
                "see\n1. a\n\n1) x\n\n1\\) b",
            ),
            ([typed("1. a"), typed("2. b"), x()], "1. a\n\n2. b\n\n1) x"),
            ([x(), typed("1. b"), x()], "1. x\n\n1\\. b\n\n2. x"),
            (
                [x(), typed("1. b|5. c"), typed("4. d")],
                "1. x\n\n1\\. b\n5. c\n\n4. d",
            ),
            (
                [typed("- a|b|5. c"), x(), typed("4. d|9. e")],
                "- a\nb\n5. c\n\n1) x\n\n4. d\n9\\. e",
            ),
            // The tab makes the first line code, which does not go on.
            (
                [typed("a||\t3. b|10. c"), x(), x()],
                "a\n\n\t3. b\n10. c\n\n1) x\n2) x",
            ),
            // A line is in an item from the column of its text on.
            (
                [typed("1.  a|   1) b"), x(), x()],
                "1.  a\n   1) b\n\n1. x\n2. x",
            ),
            (
                [typed("1.\ta|   1) b"), x(), x()],
                "1.\ta\n   1) b\n\n1. x\n2. x",
            ),
            (
                [typed("-  a|  1. b"), x(), x()],
                "-  a\n  1. b\n\n1) x\n2) x",
            ),
            // The last line is code.
            (
                [x(), typed("100000) a||     5) b"), x()],
                "1. x\n\n100000) a\n\n     5) b\n\n2. x",
            ),
            // And these are one with the numbers that they have.
            ([x(), typed("2. b"), typed("3. c")], "1. x\n\n2. b\n\n3. c"),
        ] {
            assert_eq!(preview(&body.concat())?, shown);
        }
        Ok(())
    }

    #[test]
    fn a_number_typed_below_a_heading_starts_a_list() -> anyhow::Result<()> {
        let lines = "a\n===\n7. b".replace('\n', "</w:t><w:br/><w:t>");
        let text = preview(&(styled("Normal", &lines) + &item(2, 0, "x")))?;
        assert_eq!(text, "a\n===\n7. b\n\n1) x");
        Ok(())
    }

    #[test]
    fn a_typed_number_far_from_its_text_stays_text() -> anyhow::Result<()> {
        for (text, shown) in [
            ("1) a\n1986) b\n    1. c", "1) a\n1986\\) b\n    1\\. c"),
            ("1) a\n5) b\n\n   1.     c", "1) a\n5\\) b\n\n   1\\.     c"),
            // These are code.
            ("1) a\n5) b\n\n        1. c", "1) a\n5\\) b\n\n        1. c"),
            ("7. a\n- - -\n     8) b", "7\\. a\n- - -\n     8) b"),
            ("7. a\n-\n\n    8) b", "7\\. a\n-\n\n    8) b"),
            (
                "7. a\n- b\n  ***\n      8) c",
                "7\\. a\n- b\n  ***\n      8) c",
            ),
        ] {
            let lines = text.replace('\n', "</w:t><w:br/><w:t xml:space=\"preserve\">");
            let text = preview(&(item(2, 0, "x") + &styled("Normal", &lines)))?;
            assert_eq!(text, format!("1. x\n\n{shown}"));
        }
        Ok(())
    }

    #[test]
    fn a_line_of_code_beside_a_list_gets_no_mark() -> anyhow::Result<()> {
        let typed = |text: &str| styled("Normal", &text.replace('|', "</w:t><w:br/><w:t>"));
        let x = || item(2, 0, "x");
        let sample = ["```", "10. LET A=1", "20. PRINT A", "```"].map(typed);
        for (body, shown) in [
            (
                [x(), sample.concat(), typed("1. b"), x()],
                "1. x\n\n```\n\n10. LET A=1\n\n20. PRINT A\n\n```\n\n1. b\n\n2. x",
            ),
            // Below the block a line can get one again.
            (
                [x(), typed("~~~ a|1. b|3. c|~~~~|5. d|7. e"), x(), x()],
                "1. x\n\n~~~ a\n1. b\n3. c\n~~~~\n5. d\n7\\. e\n\n2) x\n3) x",
            ),
            // An item can be in the code, too.
            (
                [
                    x(),
                    typed("```"),
                    item(2, 0, "# y") + &x(),
                    typed("```") + &x(),
                ],
                "1. x\n\n```\n\n2. # y\n3. x\n\n```\n\n4. x",
            ),
            (
                [
                    x(),
                    typed("1) `a|5) b`"),
                    typed("&lt;pre>"),
                    typed("5. c|7. d"),
                ],
                "1. x\n\n1) `a\n5) b`\n\n<pre>\n\n5. c\n7. d",
            ),
            // This is no fence, and the item ends the one that is.
            (
                [
                    x(),
                    typed("``` a ```|1) b|7) c"),
                    typed("1. b|   ```"),
                    typed("9. c|3. d"),
                ],
                "1. x\n\n``` a ```\n1) b\n7) c\n\n1. b\n   ```\n\n9\\. c\n3. d",
            ),
        ] {
            assert_eq!(preview(&body.concat())?, shown);
        }
        Ok(())
    }

    #[test]
    fn an_item_does_not_join_a_list_in_the_text_before_it() -> anyhow::Result<()> {
        let text = |style: &str, line: &str| {
            styled(style, &format!("a</w:t><w:br/><w:br/><w:t>{line}")) + "<w:p/>"
        };
        let items = item(2, 1, "x") + &item(4, 0, "y");
        for (line, shown) in [
            ("1. b", "1) x\n1. y"),
            ("1) b", "1. x\n1) y"),
            ("1.b", "1. x\n1) y"),
        ] {
            for (style, mark) in [("Normal", ""), ("Heading4", "#### ")] {
                assert_eq!(
                    preview(&(text(style, line) + &items))?,
                    format!("{mark}a\n\n{line}\n\n{shown}")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_paragraph_that_its_style_puts_in_a_list_counts() -> anyhow::Result<()> {
        // List 8 names the style Heading2 for its first level.
        let body = [
            styled("Heading2", "a"),
            item(8, 1, "x"),
            item(8, 1, "y"),
            styled("Heading2", "b"),
            item(8, 1, "z"),
            item(8, 0, "c"),
        ];
        assert_eq!(
            preview(&body.concat())?,
            "## a\n\n1. x\n2. y\n\n## b\n\n1. z\n\n3) c"
        );
        // The number 0 takes a heading out of the list of its style.
        let unnumbered =
            item(0, 0, "b").replace("<w:pPr>", r#"<w:pPr><w:pStyle w:val="Heading2"/>"#);
        let body = [item(8, 1, "x"), unnumbered, item(8, 1, "y")];
        assert_eq!(preview(&body.concat())?, "1. x\n\n## b\n\n2. y");
        Ok(())
    }

    #[test]
    fn deep_items_count() -> anyhow::Result<()> {
        let deep = |open: &str, close: &str| {
            let body = [
                item(2, 0, "a"),
                open.repeat(DEEP),
                item(2, 0, "x"),
                close.repeat(DEEP),
                item(2, 0, "b"),
            ];
            preview(&body.concat())
        };
        assert_eq!(
            deep("<w:sdt><w:sdtContent>", "</w:sdtContent></w:sdt>")?,
            "1. a\n2. x\n3. b"
        );
        // The preview does not draw a table in a cell.
        assert_eq!(
            deep("<w:tbl><w:tr><w:tc>", "</w:tc></w:tr></w:tbl>")?,
            "1. a\n\n|  |\n| --- |\n\n3. b"
        );
        Ok(())
    }

    #[test]
    fn no_item_joins_the_numbers_of_another_list() -> anyhow::Result<()> {
        // In one Markdown list with the item before it, each last item here
        // would show as 2.
        let body = [
            item(4, 0, "a"),
            item(4, 0, "b"),
            styled("Normal", "p"),
            item(2, 0, "c"),
            item(4, 0, "d"),
        ];
        assert_eq!(preview(&body.concat())?, "1. a\n2. b\n\np\n\n1. c\n\n3) d");
        let body = item(2, 0, "b") + &item(4, 0, "c");
        assert_eq!(preview(&body)?, "1. b\n1) c");
        Ok(())
    }

    #[test]
    fn items_after_a_paragraph_taken_out_of_a_list_keep_their_nesting() -> anyhow::Result<()> {
        let items = [
            item(2, 0, "a"),
            item(0, 0, "cont"),
            item(2, 1, "x"),
            item(2, 1, "y"),
            item(2, 0, "b"),
        ];
        assert_eq!(
            preview(&items.concat())?,
            "1. a\n\n   cont\n\n   1. x\n   2. y\n2. b"
        );
        let items = [
            item(2, 0, "a"),
            item(2, 1, "x"),
            item(0, 0, "one</w:t><w:br/><w:br/><w:t>two"),
            item(2, 1, "y"),
            item(2, 0, "b"),
        ];
        assert_eq!(
            preview(&items.concat())?,
            "1. a\n   1. x\n\n      one\n\n      two\n\n   2. y\n2. b"
        );
        assert_eq!(preview(&item(0, 0, "alone"))?, "alone");
        Ok(())
    }

    #[test]
    fn a_title_in_text_that_does_not_show_leaves_the_title_property() -> anyhow::Result<()> {
        let report = "<w:r><w:t>Report</w:t></w:r>";
        let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
        let markdown = |first: &str| -> anyhow::Result<String> {
            let dir = tempdir()?;
            let path = dir.path().join("report.docx");
            fs::write(
                &path,
                synthetic_test_docx("Report", "", &format!("<w:p/>{first}{body}")),
            )?;
            Ok(extract_docx(&path, &CancelToken::new())?.markdown)
        };
        let hidden = format!("<w:p><w:customXml>{report}</w:customXml></w:p>");
        assert_eq!(markdown(&hidden)?, "# Report\n\nBody");
        let shown = format!("<w:p><w:ins>{report}</w:ins></w:p>");
        assert_eq!(markdown(&shown)?, "Report\n\nBody");
        Ok(())
    }

    #[test]
    fn a_title_that_a_deep_first_text_repeats_shows_once() -> anyhow::Result<()> {
        for (open, close) in [
            ("<w:ins>", "</w:ins>"),
            ("<w:smartTag>", "</w:smartTag>"),
            ("<w:hyperlink>", "</w:hyperlink>"),
            ("<w:sdt><w:sdtContent>", "</w:sdtContent></w:sdt>"),
        ] {
            let (open, close) = (open.repeat(DEEP), close.repeat(DEEP));
            let first = format!("<w:p>{open}<w:r><w:t>Report</w:t></w:r>{close}</w:p>");
            assert_eq!(report_of(&first)?, "Report");
            // The preview draws a later paragraph to compare it.
            assert_eq!(report_of(&format!("<w:p/>{first}"))?, "Report");
        }
        Ok(())
    }

    #[test]
    fn the_first_text_takes_linear_time_in_nested_elements() -> anyhow::Result<()> {
        let (open, close) = ("<ins>".repeat(DEEP), "</ins>".repeat(DEEP));
        let runs = "<r><t>x</t></r>".repeat(100_000);
        let xml = format!("<body><p>{open}{runs}{close}</p></body>");
        let doc = Document::parse(&xml)?;
        let p = child(doc.root_element(), "p").unwrap();
        assert_eq!(drawn_text(p).len(), 100_000);
        Ok(())
    }

    #[test]
    fn a_title_in_a_field_or_a_move_does_not_hide_the_title_property() -> anyhow::Result<()> {
        let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
        for element in ["fldSimple", "moveTo"] {
            let first =
                format!("<w:p/><w:p><w:{element}><w:r><w:t>Report</w:t></w:r></w:{element}></w:p>");
            let dir = tempdir()?;
            let path = dir.path().join("report.docx");
            fs::write(
                &path,
                synthetic_test_docx("Report", "", &format!("{first}{body}")),
            )?;
            let doc = extract_docx(&path, &CancelToken::new())?;
            assert_eq!(doc.markdown, "# Report\n\nBody", "{element}");
        }
        Ok(())
    }

    #[test]
    fn a_later_paragraph_that_breaks_the_title_does_not_hide_the_title_property()
    -> anyhow::Result<()> {
        let markdown = |title: &str, first: &str| -> anyhow::Result<String> {
            let dir = tempdir()?;
            let path = dir.path().join("report.docx");
            fs::write(
                &path,
                synthetic_test_docx(title, "", &format!("<w:p/>{first}")),
            )?;
            Ok(extract_docx(&path, &CancelToken::new())?.markdown)
        };
        let bold = |text: &str| {
            format!(r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
        };
        // The marks of runs that meet inside a word show in it.
        let split = format!("<w:p>{}{}</w:p>", bold("Rep"), bold("ort"));
        assert_eq!(markdown("Report", &split)?, "# Report\n\n**Rep****ort**");
        // A heading ends at a line break.
        let lines = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r>
            <w:t xml:space="preserve">Annual </w:t><w:br/><w:t>Report</w:t></w:r></w:p>"#;
        assert_eq!(
            markdown("Annual Report", lines)?,
            "# Annual Report\n\n# Annual \nReport"
        );
        let whole = format!("<w:p>{}{}</w:p>", bold("Annual "), bold("Report"));
        assert_eq!(markdown("Annual Report", &whole)?, "**Annual** **Report**");
        Ok(())
    }

    #[test]
    fn an_item_with_a_blank_line_in_its_text_keeps_its_sub_items() -> anyhow::Result<()> {
        let mut items = vec![item(2, 0, "z"); 9];
        items.push(item(2, 0, "a</w:t><w:br/><w:br/><w:t>A"));
        items.push(item(1, 1, "b"));
        let markdown = preview(&items.concat())?;
        assert!(
            markdown.ends_with("\n10. a\n\n    A\n    - b"),
            "{markdown}"
        );
        Ok(())
    }

    #[test]
    fn blanks_of_a_long_target_do_not_cut_the_text_of_a_cell() -> anyhow::Result<()> {
        let url = format!("http://x{}y", " ".repeat(WALK_OUTPUT_LIMIT / 2));
        let ctx = RenderCtx {
            rels: &HashMap::from([("a".to_owned(), Target::new(&url))]),
            numbering: &Numbering::default(),
            cancel: &CancelToken::new(),
        };
        let link = r#"<hyperlink id="a"><r><t>a</t></r></hyperlink>"#;
        let run = "<r><t>shown</t></r>";
        for (open, close) in [
            ("<ins>", "</ins>"),
            ("<smartTag>", "</smartTag>"),
            ("<sdt><sdtContent>", "</sdtContent></sdt>"),
        ] {
            let xml = format!(
                "<tbl><tr><tc><p>{link}{open}{link}{run}{link}{link}{run}{close}{run}</p></tc></tr></tbl>"
            );
            assert_eq!(
                render_table(Document::parse(&xml)?.root_element(), &ctx),
                "| [a](http://x y)[a](http://x y)shown[a](http://x y) |\n| --- |\n",
                "{open}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_list_starts_again_where_its_styles_cannot_be_read() -> anyhow::Result<()> {
        let heading = style("Heading1", "", r#"<w:numId w:val="1"/>"#);
        let circle = style("A", "B", "") + &style("B", "A", "");
        let dir = tempdir()?;
        let path = dir.path().join("styles.docx");
        // The number of the item after a paragraph of the style `id`.
        let number = |id: &str, styles: &str, change: &dyn Fn(&mut Vec<u8>)| {
            let body = item(1, 1, "x") + &styled(id, "A") + &item(1, 1, "y");
            let mut bytes = test_docx(["", ""], &body, &numbered(1, ""), styles);
            change(&mut bytes);
            fs::write(&path, bytes)?;
            let text = extract_docx(&path, &CancelToken::new())?.markdown;
            anyhow::Ok(text.lines().last().unwrap_or_default().to_owned())
        };
        let rename = |bytes: &mut Vec<u8>, name: &str| {
            for place in 0..bytes.len() - name.len() {
                if bytes[place..].starts_with(name.as_bytes()) {
                    bytes[place] = b'W';
                }
            }
        };
        let rename_styles = |bytes: &mut Vec<u8>| rename(bytes, "word/styles.xml");
        let long = format!("<!--{}-->", "a".repeat(5 << 20));
        assert_eq!(number("Heading1", &heading, &|_| {})?, "1. y");
        assert_eq!(number("Heading1", &(long + &heading), &|_| {})?, "1. y");
        assert_eq!(number("Heading1", "<w:style>", &|_| {})?, "1. y");
        assert_eq!(number("A", &circle, &|_| {})?, "1. y");
        let level_only = r#"Heading1"/><w:numPr><w:ilvl w:val="0"/></w:numPr><w:keepNext w:val=""#;
        assert_eq!(number(level_only, "<w:style>", &|_| {})?, "1. y");
        // The file still says that it has styles.
        assert_eq!(number("Heading1", &heading, &rename_styles)?, "1. y");
        assert!(parse_styles("<html/>", &Numbering::default()).is_none());
        // Here the paragraph is in no list, as far as the file goes.
        assert_eq!(number("Heading1", "", &|_| {})?, "2. y");
        // Without a part that tells, it can be.
        let rename_both = |bytes: &mut Vec<u8>| {
            rename_styles(bytes);
            rename(bytes, "word/_rels/document.xml.rels");
        };
        assert_eq!(number("Heading1", &heading, &rename_both)?, "1. y");
        assert!(names_styles(Some("Type='a/relationships/styles' Target")));
        assert!(!names_styles(Some(
            "Type='a/relationships/stylesWithEffects'"
        )));
        Ok(())
    }

    #[test]
    fn a_damaged_part_does_not_hide_the_text() -> anyhow::Result<()> {
        let heading = style("Heading1", "", r#"<w:numId w:val="1"/>"#);
        let body = styled("Heading1", "A") + &item(1, 0, "x");
        let whole = test_docx(["Title", ""], &body, &numbered(1, ""), &heading);
        for part in [
            "docProps/core.xml",
            "word/_rels/document.xml.rels",
            "word/numbering.xml",
            "word/styles.xml",
        ] {
            // The bytes of the local and of the central header of the part.
            for (local, central, bits) in [(14, 16, 0xff), (8, 10, 0x63), (6, 8, 1)] {
                let mut bytes = whole.clone();
                for place in 46..bytes.len() - part.len() {
                    if bytes[place..].starts_with(part.as_bytes()) {
                        if bytes[place - 46..].starts_with(b"PK\x01\x02") {
                            bytes[place - 46 + central] ^= bits;
                        } else {
                            bytes[place - 30 + local] ^= bits;
                        }
                    }
                }
                let dir = tempdir()?;
                let path = dir.path().join("damaged.docx");
                fs::write(&path, bytes)?;
                let text = extract_docx(&path, &CancelToken::new())?.markdown;
                assert!(text.contains("# A\n\n"), "{part}: {text}");
            }
        }
        Ok(())
    }

    #[test]
    fn corrupt_docx_returns_decode_error() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("bad.docx");
        fs::write(&path, b"not a zip")?;
        let err = extract_docx(&path, &CancelToken::new()).unwrap_err();
        assert!(matches!(err, PreviewError::Decode(_)), "{err:?}");
        Ok(())
    }
}
