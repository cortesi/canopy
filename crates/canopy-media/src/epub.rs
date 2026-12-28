//! Pure-Rust EPUB preview extractor with progressive chapter streaming.
//!
//! Reads `META-INF/container.xml`, the OPF package metadata/manifest/spine,
//! and spine XHTML chapters within strict ZIP bounds, emitting clean Markdown
//! progressively as chapters parse so even long books appear immediately.

use std::{borrow::Cow, collections::HashMap, fmt::Write as _, iter, path::Path};

use roxmltree::{Children, Document, Node, NodeId};

use crate::{
    CancelToken, PreviewError,
    archive::{
        DOCUMENT_ARCHIVE_LIMIT, MARKDOWN_OUTPUT_LIMIT, NESTED_MARK_LIMIT, TOTAL_READ_LIMIT,
        TRUNCATION_NOTICE, WALK_OUTPUT_LIMIT, collapse_whitespace, escape_table_cell,
        format_markdown_table, open_zip, push_bounded, read_entry_text, resolve_relative,
    },
};

/// File extensions treated as EPUB ebooks.
pub const EPUB_EXTENSIONS: &[&str] = &["epub"];

/// Extracted EPUB preview as clean Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpubDocument {
    /// Book title from OPF metadata, if present.
    pub title: Option<String>,
    /// Book author(s) from OPF metadata, if present.
    pub author: Option<String>,
    /// Extracted Markdown content ready for rendering.
    pub markdown: String,
}

/// Return whether `path` has an `.epub` extension (case-insensitive).
#[must_use]
pub fn has_epub_extension(path: &Path) -> bool {
    crate::has_extension(path, EPUB_EXTENSIONS)
}

/// Return whether `path` is a previewable EPUB file (matching extension,
/// regular file, within [`DOCUMENT_ARCHIVE_LIMIT`]).
#[must_use]
pub fn is_previewable_epub(path: &Path) -> bool {
    has_epub_extension(path) && crate::is_regular_within(path, Some(DOCUMENT_ARCHIVE_LIMIT))
}

/// Extract an EPUB at `path` into Markdown.
pub fn extract_epub(path: &Path, cancel: &CancelToken) -> Result<EpubDocument, PreviewError> {
    extract_epub_progressive(path, cancel, &mut |_| {})
}

/// Extract an EPUB at `path` progressively, invoking `on_progress` with the
/// accumulated Markdown after the book header / opening chapter and as further
/// chapters finish parsing.
pub fn extract_epub_progressive(
    path: &Path,
    cancel: &CancelToken,
    on_progress: &mut dyn FnMut(String),
) -> Result<EpubDocument, PreviewError> {
    if cancel.is_cancelled() {
        return Err(PreviewError::Cancelled);
    }
    let mut archive = open_zip(path)?;
    let mut budget = TOTAL_READ_LIMIT;

    let Some(container_xml) = read_entry_text(&mut archive, "META-INF/container.xml", &mut budget)?
    else {
        return Err(PreviewError::Decode(
            "EPUB archive is missing META-INF/container.xml".into(),
        ));
    };
    let opf_path = parse_container_opf(&container_xml).ok_or_else(|| {
        PreviewError::Decode("EPUB container.xml has no rootfile full-path".into())
    })?;
    let opf_dir = opf_path
        .rsplit_once('/')
        .map_or("", |(dir, _)| dir)
        .to_owned();

    let Some(opf_xml) = read_entry_text(&mut archive, &opf_path, &mut budget)? else {
        return Err(PreviewError::Decode(format!(
            "EPUB package file {opf_path} is missing"
        )));
    };
    let opf = parse_opf(&opf_xml, &opf_dir)?;

    let mut out = String::new();
    let mut truncated = false;
    if let Some(title) = &opf.title {
        truncated |= !push_bounded(&mut out, &format!("# {title}\n\n"));
    }
    let mut meta_parts = Vec::new();
    if let Some(author) = &opf.author {
        meta_parts.push(author.clone());
    }
    if let Some(publisher) = &opf.publisher {
        meta_parts.push(publisher.clone());
    }
    if let Some(date) = &opf.date {
        meta_parts.push(date.clone());
    }
    if let Some(lang) = &opf.language {
        meta_parts.push(lang.clone());
    }
    if !meta_parts.is_empty() && !truncated {
        truncated |= !push_bounded(&mut out, &format!("*{}*\n\n", meta_parts.join(" · ")));
    }
    if let Some(desc) = &opf.description
        && !truncated
    {
        let clean = collapse_whitespace(&strip_tags_fallback(desc));
        if !clean.is_empty() {
            truncated |= !push_bounded(&mut out, &format!("> {clean}\n\n"));
        }
    }
    if !out.is_empty() && !truncated {
        truncated |= !push_bounded(&mut out, "---\n\n");
    }

    let total_chapters = opf.spine_paths.len();
    let mut emitted_any = false;
    for (idx, chapter_path) in opf.spine_paths.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(PreviewError::Cancelled);
        }
        if truncated || budget == 0 {
            truncated = true;
            break;
        }
        let Some(xhtml) = read_entry_text(&mut archive, chapter_path, &mut budget)? else {
            continue;
        };
        let chapter_md = xhtml_to_markdown(&xhtml);
        let trimmed = chapter_md.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with("---\n\n") {
            truncated |= !push_bounded(&mut out, "\n\n---\n\n");
        }
        truncated |= !push_bounded(&mut out, trimmed);

        // Stream progressively after chapter 0 and every 3 chapters on multi-
        // chapter books so readers see content immediately.
        let more_remaining = idx + 1 < total_chapters && !truncated;
        if more_remaining && (!emitted_any || (idx + 1) % 3 == 0) {
            emitted_any = true;
            on_progress(out.clone());
        }
    }

    if truncated {
        out.push_str(TRUNCATION_NOTICE);
    }

    let markdown = out.trim().to_owned();
    let markdown = if markdown.is_empty() {
        "*(empty ebook)*".to_owned()
    } else {
        markdown
    };

    Ok(EpubDocument {
        title: opf.title,
        author: opf.author,
        markdown,
    })
}

struct OpfPackage {
    title: Option<String>,
    author: Option<String>,
    publisher: Option<String>,
    language: Option<String>,
    date: Option<String>,
    description: Option<String>,
    spine_paths: Vec<String>,
}

fn parse_container_opf(xml: &str) -> Option<String> {
    let xml = strip_doctype(xml);
    let doc = Document::parse(&xml).ok()?;
    doc.descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "rootfile")
        .and_then(|n| n.attribute("full-path"))
        .map(ToOwned::to_owned)
}

fn parse_opf(xml: &str, opf_dir: &str) -> Result<OpfPackage, PreviewError> {
    let xml = strip_doctype(xml);
    let doc = Document::parse(&xml)
        .map_err(|error| PreviewError::Decode(format!("invalid EPUB OPF: {error}")))?;

    let mut title = None;
    let mut authors = Vec::new();
    let mut publisher = None;
    let mut language = None;
    let mut date = None;
    let mut description = None;

    if let Some(meta) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    {
        for child in meta.children().filter(Node::is_element) {
            let text = child.text().map(str::trim).filter(|s| !s.is_empty());
            let Some(text) = text else { continue };
            match child.tag_name().name() {
                "title" if title.is_none() => title = Some(text.to_owned()),
                "creator" => authors.push(text.to_owned()),
                "publisher" if publisher.is_none() => publisher = Some(text.to_owned()),
                "language" if language.is_none() => language = Some(text.to_owned()),
                "date" if date.is_none() => {
                    date = Some(text.split('T').next().unwrap_or(text).to_owned());
                }
                "description" if description.is_none() => description = Some(text.to_owned()),
                _ => {}
            }
        }
    }

    let mut manifest: HashMap<String, String> = HashMap::new();
    if let Some(man) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "manifest")
    {
        for item in man
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            if let (Some(id), Some(href)) = (item.attribute("id"), item.attribute("href")) {
                manifest.insert(id.to_owned(), resolve_relative(opf_dir, href));
            }
        }
    }

    let mut spine_paths = Vec::new();
    if let Some(spine) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spine")
    {
        for itemref in spine
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            if let Some(idref) = itemref.attribute("idref")
                && let Some(path) = manifest.get(idref)
            {
                spine_paths.push(path.clone());
            }
        }
    }

    let author = (!authors.is_empty()).then(|| authors.join(", "));
    Ok(OpfPackage {
        title,
        author,
        publisher,
        language,
        date,
        description,
        spine_paths,
    })
}

/// Convert an EPUB XHTML chapter into Markdown, sanitizing common HTML
/// entities and falling back to safe tag stripping if XML parsing fails.
fn xhtml_to_markdown(xhtml: &str) -> String {
    let cleaned = prepare_xhtml_for_xml(xhtml);
    let Ok(doc) = Document::parse(&cleaned) else {
        return strip_tags_fallback(xhtml);
    };
    let root = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("body"))
        .unwrap_or_else(|| doc.root_element());

    let mut out = String::new();
    render_html_blocks(root, &mut out);
    normalize_blank_lines(&out)
}

/// The name of `node` in lower case, copied only if it has a capital.
fn tag_name<'a>(node: Node<'a, '_>) -> Cow<'a, str> {
    let name = node.tag_name().name();
    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

/// What the end of an element that holds blocks adds.
enum BlockEnd {
    /// Nothing, as for `div` and `section`.
    Container,
    /// The last of the open quotes, with its mark.
    Quote,
    /// A break after a quote that gives its text alone.
    PlainQuote,
}

/// Append the blocks in `root` to `out`. The walks of a chapter keep the open
/// elements in lists, as a chapter can nest them deeper than the stack reaches.
fn render_html_blocks(root: Node<'_, '_>, out: &mut String) {
    let mut open = vec![(root.children(), BlockEnd::Container)];
    // The text of each open quote that shows its mark.
    let mut quotes: Vec<String> = Vec::new();
    while let Some((children, _)) = open.last_mut() {
        let marked = quotes.len() < NESTED_MARK_LIMIT;
        let text = quotes.last_mut().unwrap_or(&mut *out);
        let Some(child) = children.next() else {
            match open.pop() {
                Some((_, BlockEnd::Quote)) => {
                    let quote = quotes.pop().unwrap_or_default();
                    push_quote(&quote, quotes.last_mut().unwrap_or(&mut *out));
                }
                Some((_, BlockEnd::PlainQuote)) => ensure_blank_line(text),
                Some((_, BlockEnd::Container)) | None => {}
            }
            continue;
        };
        if child.is_text() {
            let content = child.text().unwrap_or_default().trim();
            if !content.is_empty() {
                text.push_str(&collapse_whitespace(content));
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        let tag = tag_name(child);
        match tag.as_ref() {
            // Each level of quotes adds a mark to every line, so quotes stop
            // where nothing more can show.
            "blockquote" if text.len() > WALK_OUTPUT_LIMIT => {}
            "blockquote" if marked => {
                quotes.push(String::new());
                open.push((child.children(), BlockEnd::Quote));
            }
            "blockquote" => {
                ensure_blank_line(text);
                open.push((child.children(), BlockEnd::PlainQuote));
            }
            tag => {
                if render_html_element(child, tag, text) {
                    open.push((child.children(), BlockEnd::Container));
                }
            }
        }
    }
}

fn push_quote(quote: &str, out: &mut String) {
    let trimmed = quote.trim();
    if trimmed.is_empty() {
        return;
    }
    ensure_blank_line(out);
    for line in trimmed.lines() {
        if out.len() > WALK_OUTPUT_LIMIT {
            break;
        }
        if line.trim().is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
}

/// Append `node` to `out`, unless it is a container of blocks: then return
/// `true`, for the walk to enter it.
fn render_html_element(node: Node<'_, '_>, tag: &str, out: &mut String) -> bool {
    match tag {
        "head" | "script" | "style" | "svg" => {}
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(2).clamp(1, 6);
            let text = render_inline_html(node);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                ensure_blank_line(out);
                out.push_str(&"#".repeat(level));
                out.push(' ');
                out.push_str(trimmed);
                out.push_str("\n\n");
            }
        }
        "pre" => {
            let code = collect_raw_text(node);
            if !code.trim().is_empty() {
                ensure_blank_line(out);
                out.push_str("```\n");
                out.push_str(code.trim_end());
                out.push_str("\n```\n\n");
            }
        }
        "hr" => {
            ensure_blank_line(out);
            out.push_str("---\n\n");
        }
        "ul" | "ol" => render_html_list(node, tag == "ol", out),
        "table" => {
            let table = render_html_table(node);
            if !table.is_empty() {
                ensure_blank_line(out);
                out.push_str(&table);
                out.push('\n');
            }
        }
        "br" => out.push('\n'),
        "img" => {
            if let Some(alt) = node
                .attribute("alt")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, "*[image: {alt}]*");
            }
        }
        // Container elements (`div`, `section`, `article`, `main`, etc.) may
        // contain either block children or inline text.
        _ if tag != "p" && has_block_child(node) => return true,
        _ => {
            let text = render_inline_html(node);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                ensure_blank_line(out);
                out.push_str(trimmed);
                out.push_str("\n\n");
            }
        }
    }
    false
}

/// A list that waits for the items in it.
struct OpenList<'a, 'input> {
    items: Children<'a, 'input>,
    ordered: bool,
    /// Whether its items show their markers.
    shown: bool,
    index: usize,
    /// What is left of the open item.
    item: Option<Children<'a, 'input>>,
}

impl<'a, 'input> OpenList<'a, 'input> {
    /// Open a list inside those that `counts` holds: of bullets, and of
    /// numbers.
    fn new(node: Node<'a, 'input>, ordered: bool, counts: &mut [usize; 2]) -> Self {
        let count = &mut counts[usize::from(ordered)];
        *count += 1;
        Self {
            items: node.children(),
            ordered,
            shown: *count <= NESTED_MARK_LIMIT,
            index: 0,
            item: None,
        }
    }
}

/// The text of an item that waits for its end.
#[derive(Default)]
struct OpenItem {
    text: String,
    /// The markers in front of `text`, with the last character first.
    markers: String,
    /// How many blanks are left out in front of the markers.
    dropped: usize,
    /// How long the texts around this one are.
    before: usize,
}

impl OpenItem {
    /// How long the texts are up to the end of this one. The blanks left out
    /// count too.
    fn held(&self) -> usize {
        self.before + self.dropped + self.markers.len() + self.text.len()
    }

    /// Start this item, which holds only blanks, with an item that ended. The
    /// blanks and the indent do not show, and the text moves here as it is:
    /// hundreds of levels can each start with one long text or indent.
    fn start_with(&mut self, item: Self, marker: &str, indent: usize) {
        self.dropped = self.text.len() + indent;
        self.markers = item.markers;
        self.markers.extend(marker.chars().rev());
        self.text = item.text;
        self.text.truncate(self.text.trim_end().len());
        let blanks = self.text.len() - self.text.trim_start().len();
        self.text.drain(..blanks);
        self.text.push('\n');
    }
}

/// Append a list, and the lists in it, to `out`.
fn render_html_list(node: Node<'_, '_>, ordered: bool, out: &mut String) {
    ensure_blank_line(out);
    let mut counts = [0; 2];
    let mut lists = vec![OpenList::new(node, ordered, &mut counts)];
    // The text of each open item that shows its marker.
    let mut texts: Vec<OpenItem> = Vec::new();
    let mut marker = String::new();
    loop {
        let depth = lists.len();
        let held = texts.last().map_or(out.len(), OpenItem::held);
        let text = texts.last_mut().map_or(&mut *out, |item| &mut item.text);
        let Some(list) = lists.last_mut() else { break };
        let Some(item) = &mut list.item else {
            // The indent of an item grows with its level, so lists stop where
            // nothing more can show, also when the items drop their blanks and
            // the indents of the lists that they start with.
            let next = if held > WALK_OUTPUT_LIMIT + MARKDOWN_OUTPUT_LIMIT {
                None
            } else {
                list.items
                    .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("li"))
            };
            if let Some(next) = next {
                list.index += 1;
                list.item = Some(next.children());
                if list.shown {
                    texts.push(OpenItem {
                        before: held,
                        ..OpenItem::default()
                    });
                }
            } else {
                counts[usize::from(list.ordered)] -= 1;
                lists.pop();
            }
            continue;
        };
        let Some(sub) = item.next() else {
            list.item = None;
            if list.shown {
                let item = texts.pop().unwrap_or_default();
                let trimmed = item.text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                marker.clear();
                if list.ordered {
                    let _ = write!(marker, "{}. ", list.index);
                } else {
                    marker.push_str("- ");
                }
                match texts.last_mut() {
                    Some(around) if around.text.trim_end().is_empty() => {
                        around.start_with(item, &marker, 2 * (depth - 1));
                    }
                    around => {
                        let text = around.map_or(&mut *out, |around| &mut around.text);
                        text.extend(iter::repeat_n("  ", depth - 1));
                        text.push_str(&marker);
                        text.extend(item.markers.chars().rev());
                        text.push_str(trimmed);
                        text.push('\n');
                    }
                }
            } else {
                ensure_line_end(text);
            }
            continue;
        };
        let tag = tag_name(sub);
        match tag.as_ref() {
            "ul" | "ol" => {
                ensure_line_end(text);
                lists.push(OpenList::new(sub, tag == "ol", &mut counts));
            }
            "p" | "div" => {
                let para = render_inline_html(sub);
                let trimmed_para = para.trim();
                if !trimmed_para.is_empty() {
                    if !text.is_empty() && !text.ends_with([' ', '\n']) {
                        text.push(' ');
                    }
                    text.push_str(trimmed_para);
                }
            }
            _ => render_inline(Some(sub), None, None, text),
        }
    }
    out.push('\n');
}

/// Return whether an element holds blocks, and not only inline text.
fn has_block_child(node: Node<'_, '_>) -> bool {
    node.children().any(|c| {
        c.is_element()
            && matches!(
                tag_name(c).as_ref(),
                "p" | "div"
                    | "section"
                    | "article"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "ul"
                    | "ol"
                    | "table"
                    | "blockquote"
                    | "pre"
                    | "hr"
            )
    })
}

/// The text of the cells past [`NESTED_MARK_LIMIT`] others. The blanks at the
/// start of a cell depend on what comes before it, so each cell has a text to
/// follow nothing, a blank, and a word.
type DeepCells = HashMap<NodeId, [String; 3]>;

fn render_inline_html(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    render_inline_children(node, None, &mut out);
    out
}

/// Append the inline content of `node` to `out`, with the text in `deep` for
/// the cells in it.
fn render_inline_children(node: Node<'_, '_>, deep: Option<&DeepCells>, out: &mut String) {
    let mut children = node.children();
    render_inline(children.next(), Some(children), deep, out);
}

/// Render the inline content of `cell` for each text that can come before it.
fn render_deep_cell(cell: Node<'_, '_>) -> [String; 3] {
    ["", " ", "x"].map(|before| {
        let mut text = before.to_owned();
        render_inline_children(cell, None, &mut text);
        text.split_off(before.len())
    })
}

/// Append the text in `cell` that follows the end of `out`.
fn push_deep_cell(cell: &[String; 3], out: &mut String) {
    let [first, after_blank, after_word] = cell;
    let text = match out.chars().last() {
        None => first,
        Some(last) if last.is_whitespace() => after_blank,
        Some(_) => after_word,
    };
    out.push_str(text);
}

/// An element that puts a mark around the text in it.
#[derive(Clone, Copy)]
enum MarkTag {
    Strong,
    B,
    Em,
    I,
    Del,
    S,
    A,
}

impl MarkTag {
    /// How many there are.
    const COUNT: usize = Self::A as usize + 1;

    fn new(tag: &str) -> Option<Self> {
        Some(match tag {
            "strong" => Self::Strong,
            "b" => Self::B,
            "em" => Self::Em,
            "i" => Self::I,
            "del" => Self::Del,
            "s" => Self::S,
            "a" => Self::A,
            _ => return None,
        })
    }
}

/// A mark that waits for the text in its element.
struct OpenMark<'a, 'input> {
    node: Node<'a, 'input>,
    tag: MarkTag,
    /// How many elements wait for the walk to return while it is in this one.
    depth: usize,
    text: String,
}

/// Append the inline Markdown of `next`, and of the nodes in `children` after
/// it, to `out`, with the text in `deep` for the cells in them.
fn render_inline<'a, 'input>(
    mut next: Option<Node<'a, 'input>>,
    mut children: Option<Children<'a, 'input>>,
    deep: Option<&DeepCells>,
    out: &mut String,
) {
    // What is left of the elements around `children`.
    let mut open: Vec<Children<'_, '_>> = Vec::new();
    let mut marks: Vec<OpenMark<'_, '_>> = Vec::new();
    // How many marks of each tag are open.
    let mut counts = [0; MarkTag::COUNT];
    loop {
        let text = marks.last_mut().map_or(&mut *out, |mark| &mut mark.text);
        if let Some(node) = next {
            let tag = tag_name(node);
            if let Some(cell) = deep.and_then(|deep| deep.get(&node.id())) {
                push_deep_cell(cell, text);
            } else if !render_inline_leaf(node, &tag, text) && node.has_children() {
                open.extend(children.replace(node.children()));
                if let Some(tag) = MarkTag::new(&tag)
                    && counts[tag as usize] < NESTED_MARK_LIMIT
                {
                    counts[tag as usize] += 1;
                    marks.push(OpenMark {
                        node,
                        tag,
                        depth: open.len(),
                        text: String::new(),
                    });
                }
            }
        } else {
            if let Some(mark) = marks.pop_if(|mark| mark.depth == open.len()) {
                counts[mark.tag as usize] -= 1;
                let text = marks.last_mut().map_or(&mut *out, |mark| &mut mark.text);
                push_marked(&mark, text);
            }
            children = open.pop();
        }
        let Some(rest) = &mut children else {
            return;
        };
        next = rest.next();
    }
}

/// Append `node` to `out`, unless it is an element with inline content of its
/// own: then return `false`, for the walk to enter it.
fn render_inline_leaf(node: Node<'_, '_>, tag: &str, out: &mut String) -> bool {
    if node.is_text() {
        let mut prev_ws = out.chars().last().is_none_or(char::is_whitespace);
        for ch in node.text().unwrap_or_default().chars() {
            if ch.is_whitespace() {
                if !prev_ws {
                    out.push(' ');
                    prev_ws = true;
                }
            } else {
                out.push(ch);
                prev_ws = false;
            }
        }
        return true;
    }
    if !node.is_element() {
        return true;
    }
    match tag {
        "script" | "style" | "svg" => {}
        "br" => out.push('\n'),
        "code" => {
            let text = collect_raw_text(node);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                if trimmed.contains('`') {
                    out.push_str(trimmed);
                } else {
                    out.push('`');
                    out.push_str(trimmed);
                    out.push('`');
                }
            }
        }
        "img" => {
            if let Some(alt) = node
                .attribute("alt")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, "*[image: {alt}]*");
            }
        }
        _ => return false,
    }
    true
}

fn push_marked(open: &OpenMark<'_, '_>, out: &mut String) {
    let inner = &open.text;
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return;
    }
    let marker = match open.tag {
        MarkTag::Strong | MarkTag::B => "**",
        MarkTag::Em | MarkTag::I => "*",
        MarkTag::Del | MarkTag::S => "~~",
        MarkTag::A => {
            let external = open
                .node
                .attribute("href")
                .filter(|h| h.starts_with("http://") || h.starts_with("https://"));
            match external {
                Some(url) => {
                    let _ = write!(out, "[{trimmed}]({url})");
                }
                None => out.push_str(inner),
            }
            return;
        }
    };
    if inner.starts_with(char::is_whitespace) && !out.ends_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(marker);
    out.push_str(trimmed);
    out.push_str(marker);
    if inner.ends_with(char::is_whitespace) {
        out.push(' ');
    }
}

/// Render the rows of `table`, and of the tables in its cells, whose text the
/// outer cell holds too. A table inside many cells gives no rows of its own.
fn render_html_table(table: Node<'_, '_>) -> String {
    let is_cell = |n: &Node<'_, '_>| cell_kind(n).is_some();
    let is_row =
        |n: &Node<'_, '_>| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("tr");
    let mut rows = Vec::new();
    // The cells past the limit. Each row around them shows their text, so they
    // are read once, and the rows in them show nowhere else.
    let mut deep = DeepCells::new();
    let mut deep_end = 0;
    // Where each cell around the node ends in the source, and its kind.
    let mut around: Vec<(usize, usize)> = Vec::new();
    let mut counts = [0; 2];
    for node in table.descendants() {
        let row = is_row(&node);
        let cell = if row { None } else { cell_kind(&node) };
        if !row && cell.is_none() {
            continue;
        }
        let range = node.range();
        while let Some((_, kind)) = around.pop_if(|(end, _)| *end <= range.start) {
            counts[kind] -= 1;
        }
        if range.start < deep_end {
            continue;
        }
        if row {
            let mut kinds = node.children().filter_map(|n| cell_kind(&n));
            if kinds.any(|kind| counts[kind] < NESTED_MARK_LIMIT) {
                rows.push(node);
            }
        } else if let Some(kind) = cell
            && node.parent().is_some_and(|parent| is_row(&parent))
        {
            around.push((range.end, kind));
            counts[kind] += 1;
            if counts[kind] > NESTED_MARK_LIMIT {
                deep.insert(node.id(), render_deep_cell(node));
                deep_end = range.end;
            }
        }
    }
    // The rows of nested tables repeat one text, so they stop to hold it where
    // the table stops to show it. The blanks that a table drops do not count.
    let deep = (!deep.is_empty()).then_some(&deep);
    let mut bytes = 0;
    let mut rendered = Vec::new();
    for row in rows {
        let mut cells = Vec::new();
        for cell in row.children().filter(is_cell) {
            let mut text = String::new();
            if bytes <= MARKDOWN_OUTPUT_LIMIT {
                render_inline_children(cell, deep, &mut text);
                text = escape_table_cell(&text);
            }
            bytes += text.len();
            cells.push(text);
        }
        if !cells.is_empty() {
            rendered.push(cells);
        }
    }
    format_markdown_table(&rendered)
}

/// Whether `node` is a table cell: 0 for `td` and 1 for `th`.
fn cell_kind(node: &Node<'_, '_>) -> Option<usize> {
    let name = node.tag_name().name();
    ["td", "th"]
        .iter()
        .position(|cell| name.eq_ignore_ascii_case(cell))
}

fn collect_raw_text(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    for desc in node.descendants() {
        if desc.is_text()
            && let Some(text) = desc.text()
        {
            out.push_str(text);
        }
    }
    out
}

/// End the last line of `out`, also when it is empty.
fn ensure_line_end(out: &mut String) {
    if !out.ends_with('\n') {
        out.push('\n');
    }
}

fn ensure_blank_line(out: &mut String) {
    if out.is_empty() || out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn normalize_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

/// Strip `<!DOCTYPE ...>` declarations and normalize HTML named entities in a
/// single pass so `roxmltree` parses EPUB2/EPUB3 XHTML chapters without
/// failing on HTML entities.
fn prepare_xhtml_for_xml(xhtml: &str) -> String {
    let stripped = strip_doctype(xhtml);
    normalize_entities(&stripped, true)
}

/// The longest name of an entity reference, in bytes, that is decoded.
const MAX_ENTITY_NAME: usize = 16;

/// Normalize `&entity;` references in a single pass. When `for_xml` is true,
/// the five built-in XML entities and numeric character references pass through
/// untouched while unknown named entities are escaped (`&amp;name;`) so XML
/// parsing succeeds; when `for_xml` is false (fallback plain-text mode), XML
/// built-ins and numeric references are also decoded to characters.
fn normalize_entities(input: &str, for_xml: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        // Look no further than the longest name, so that text with many `&` and
        // no `;` is not read again for each.
        let end = after
            .bytes()
            .take(MAX_ENTITY_NAME + 1)
            .position(|byte| byte == b';')
            .filter(|&idx| idx > 0);
        let Some(semi) = end else {
            out.push_str(if for_xml { "&amp;" } else { "&" });
            rest = after;
            continue;
        };
        let token = &after[..semi];
        if !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'#')
        {
            out.push_str(if for_xml { "&amp;" } else { "&" });
            rest = after;
            continue;
        }
        if let Some(num) = token.strip_prefix('#') {
            if for_xml {
                out.push('&');
                out.push_str(token);
                out.push(';');
            } else if let Some(ch) = decode_numeric_entity(num) {
                out.push(ch);
            }
            rest = &after[semi + 1..];
            continue;
        }
        if let Some(builtin) = xml_builtin_entity(token) {
            if for_xml {
                out.push('&');
                out.push_str(token);
                out.push(';');
            } else {
                out.push(builtin);
            }
            rest = &after[semi + 1..];
            continue;
        }
        if let Some(decoded) = html_named_entity(token) {
            out.push_str(decoded);
        } else if for_xml {
            out.push_str("&amp;");
            out.push_str(token);
            out.push(';');
        } else {
            out.push('&');
            out.push_str(token);
            out.push(';');
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn xml_builtin_entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => None,
    }
}

fn decode_numeric_entity(num: &str) -> Option<char> {
    let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        num.parse::<u32>().ok()?
    };
    char::from_u32(code)
}

fn html_named_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "nbsp" => "\u{00A0}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "shy" => "",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "rsquo" => "’",
        "lsquo" => "‘",
        "rdquo" => "”",
        "ldquo" => "“",
        "sbquo" => "‚",
        "bdquo" => "„",
        "laquo" => "«",
        "raquo" => "»",
        "lsaquo" => "‹",
        "rsaquo" => "›",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "times" => "×",
        "divide" => "÷",
        "minus" => "−",
        "plusmn" => "±",
        "deg" => "°",
        "middot" => "·",
        "bull" => "•",
        "sect" => "§",
        "para" => "¶",
        "dagger" => "†",
        "Dagger" => "‡",
        "permil" => "‰",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "frac14" => "¼",
        "frac12" => "½",
        "frac34" => "¾",
        "eacute" => "é",
        "Eacute" => "É",
        "egrave" => "è",
        "Egrave" => "È",
        "ecirc" => "ê",
        "euml" => "ë",
        "aacute" => "á",
        "Aacute" => "Á",
        "agrave" => "à",
        "Agrave" => "À",
        "acirc" => "â",
        "auml" => "ä",
        "Auml" => "Ä",
        "aring" => "å",
        "aelig" => "æ",
        "AElig" => "Æ",
        "ccedil" => "ç",
        "Ccedil" => "Ç",
        "iacute" => "í",
        "igrave" => "ì",
        "icirc" => "î",
        "iuml" => "ï",
        "ntilde" => "ñ",
        "Ntilde" => "Ñ",
        "oacute" => "ó",
        "ograve" => "ò",
        "ocirc" => "ô",
        "ouml" => "ö",
        "Ouml" => "Ö",
        "oelig" => "œ",
        "OElig" => "Œ",
        "uacute" => "ú",
        "ugrave" => "ù",
        "ucirc" => "û",
        "uuml" => "ü",
        "Uuml" => "Ü",
        "szlig" => "ß",
        _ => return None,
    })
}

/// Return where the document type declaration of `input` starts. A comment and
/// character data may quote one.
fn find_doctype(input: &str) -> Option<usize> {
    let mut from = 0;
    loop {
        let start = from + input[from..].find("<!")?;
        let rest = &input[start..];
        let quote = if rest.starts_with("<!--") {
            Some("-->")
        } else if rest.starts_with("<![CDATA[") {
            Some("]]>")
        } else {
            None
        };
        from = match quote {
            Some(end) => start + rest.find(end)?,
            None if rest
                .get(..9)
                .is_some_and(|word| word.eq_ignore_ascii_case("<!doctype")) =>
            {
                return Some(start);
            }
            None => start + 2,
        };
    }
}

fn strip_doctype(input: &str) -> String {
    let Some(start) = find_doctype(input) else {
        return input.to_owned();
    };
    let rest = &input[start..];
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    for (i, byte) in rest.bytes().enumerate() {
        if let Some(q) = quote {
            if byte == q {
                quote = None;
            }
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'<' => depth += 1,
            b'>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let mut out = String::with_capacity(input.len());
                    out.push_str(&input[..start]);
                    out.push_str(&rest[i + 1..]);
                    return out;
                }
            }
            _ => {}
        }
    }
    input.to_owned()
}

/// Last-resort plain text extractor for malformed HTML chapters that fail XML
/// parsing. Skips `<head>`, `<style>`, and `<script>` blocks and decodes
/// HTML/XML entities.
fn strip_tags_fallback(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut skip_until: Option<&'static str> = None;
    while !rest.is_empty() {
        if let Some(close) = skip_until {
            let close_bytes = close.as_bytes();
            if let Some(pos) = rest
                .as_bytes()
                .windows(close_bytes.len())
                .position(|w| w.eq_ignore_ascii_case(close_bytes))
            {
                rest = &rest[pos + close.len()..];
                skip_until = None;
            } else {
                break;
            }
            continue;
        }
        let Some(lt) = rest.find('<') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag_header = after_lt[..gt].trim_start();
        let tag_name = tag_header
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if tag_name.eq_ignore_ascii_case("head") {
            skip_until = Some("</head>");
        } else if tag_name.eq_ignore_ascii_case("style") {
            skip_until = Some("</style>");
        } else if tag_name.eq_ignore_ascii_case("script") {
            skip_until = Some("</script>");
        } else {
            out.push(' ');
        }
        rest = &after_lt[gt + 1..];
    }
    collapse_whitespace(&normalize_entities(&out, false))
}

/// Build a valid minimal multi-chapter EPUB file in memory for tests.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn synthetic_test_epub(title: &str, author: &str, chapters: &[(&str, &str)]) -> Vec<u8> {
    use std::{
        fmt::Write as _,
        io::{Cursor, Write as _},
    };

    use zip::{ZipWriter, write::SimpleFileOptions};

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();

        let _ = zip.start_file("mimetype", opts);
        let _ = zip.write_all(b"application/epub+zip");

        let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
        let _ = zip.start_file("META-INF/container.xml", opts);
        let _ = zip.write_all(container.as_bytes());

        let mut manifest = String::new();
        let mut spine = String::new();
        for (i, (heading, body)) in chapters.iter().enumerate() {
            let id = format!("ch{i}");
            let href = format!("ch{i}.xhtml");
            let _ = writeln!(
                manifest,
                r#"    <item id="{id}" href="{href}" media-type="application/xhtml+xml"/>"#
            );
            let _ = writeln!(spine, r#"    <itemref idref="{id}"/>"#);

            let xhtml = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>{heading}</title></head>
  <body>
    <h2>{heading}</h2>
    {body}
  </body>
</html>"#
            );
            let _ = zip.start_file(format!("OEBPS/{href}"), opts);
            let _ = zip.write_all(xhtml.as_bytes());
        }

        let opf = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
{manifest}  </manifest>
  <spine>
{spine}  </spine>
</package>"#
        );
        let _ = zip.start_file("OEBPS/content.opf", opts);
        let _ = zip.write_all(opf.as_bytes());

        let _ = zip.finish();
    }
    cursor.into_inner()
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::mpsc, thread, time::Duration};

    use tempfile::tempdir;

    use super::*;

    /// More levels than a walk that recurses finds stack for.
    const DEEP: usize = 20_000;

    /// The Markdown of a chapter with `inner` inside [`DEEP`] levels of `open`.
    fn nested(open: &str, inner: &str, close: &str) -> String {
        xhtml_to_markdown(&format!(
            "<html><body><p>before</p>{}{inner}{}<p>after</p></body></html>",
            open.repeat(DEEP),
            close.repeat(DEEP)
        ))
    }

    /// The Markdown of a chapter that nests `open` past the limit, with a word
    /// at the start and at the end of each level, and those words.
    fn nested_words(open: &str, close: &str) -> (String, Vec<String>) {
        let levels = 0..NESTED_MARK_LIMIT + 100;
        let start = levels.clone().map(|level| format!("start{level}"));
        let end = levels.rev().map(|level| format!("end{level}"));
        let xhtml = start
            .clone()
            .map(|word| format!("{open}{word} "))
            .chain(end.clone().map(|word| format!(" {word}{close}")))
            .collect::<String>();
        let markdown = xhtml_to_markdown(&format!("<html><body>{xhtml}</body></html>"));
        (markdown, start.chain(end).collect())
    }

    /// The words of `markdown` that hold a letter.
    fn words(markdown: &str) -> Vec<&str> {
        markdown
            .split_whitespace()
            .filter(|word| word.contains(char::is_alphabetic))
            .collect()
    }

    #[test]
    fn deep_containers_keep_their_text_in_place() {
        for (open, close) in [("<div>", "</div>"), ("<font>", "</font>")] {
            assert_eq!(
                nested(open, "<p>d <b>e</b></p>", close),
                "before\n\nd **e**\n\nafter\n\n",
                "{open}"
            );
        }
    }

    #[test]
    fn deep_quotes_keep_their_text_and_the_marks_of_the_outer_ones() {
        assert_eq!(
            nested("<blockquote>", "<p>deep</p>", "</blockquote>"),
            format!(
                "before\n\n{}deep\n\nafter\n\n",
                "> ".repeat(NESTED_MARK_LIMIT)
            )
        );
        let (markdown, expected) = nested_words("<blockquote>", "</blockquote>");
        assert_eq!(words(&markdown), expected);
    }

    #[test]
    fn deep_lists_keep_their_text_and_the_marks_of_the_outer_ones() {
        assert_eq!(
            nested("<ul><li>", "deep", "</li></ul>"),
            format!(
                "before\n\n{}deep\n\nafter\n\n",
                "- ".repeat(NESTED_MARK_LIMIT)
            )
        );
        let (markdown, expected) = nested_words("<ol><li>", "</li></ol>");
        assert_eq!(words(&markdown), expected);
    }

    #[test]
    fn deep_inline_elements_keep_their_text_and_the_marks_of_the_outer_ones() {
        let marks = |mark: &str| mark.repeat(NESTED_MARK_LIMIT);
        for (open, close, start, end) in [
            ("<span>", "</span>", String::new(), String::new()),
            ("<b>", "</b>", marks("**"), marks("**")),
            ("<s>", "</s>", marks("~~"), marks("~~")),
            (
                "<a href='http://a.b'>",
                "</a>",
                marks("["),
                marks("](http://a.b)"),
            ),
        ] {
            assert_eq!(
                nested(open, "deep", close),
                format!("before\n\n{start}deep{end}\n\nafter\n\n"),
                "{open}"
            );
        }
    }

    #[test]
    fn a_mark_in_a_list_item_holds_all_of_its_text() {
        let list = "<ul><li><b>one <span>two</span> three</b> four</li></ul>";
        assert_eq!(
            xhtml_to_markdown(&format!("<html><body>{list}</body></html>")).trim(),
            "- **one two three** four"
        );
    }

    #[test]
    fn each_kind_of_mark_counts_alone() {
        // More than the limit together, but not of one kind.
        let half = NESTED_MARK_LIMIT / 2 + 1;
        let nested = |open: &str, inner: &str, close: &str| {
            xhtml_to_markdown(&format!(
                "<html><body><p>x</p>{}{inner}{}</body></html>",
                open.repeat(half),
                close.repeat(half)
            ))
        };
        let marks = "*****".repeat(half);
        assert_eq!(
            nested("<span><b><strong><i>", "y", "</i></strong></b></span>"),
            format!("x\n\n{marks}y{marks}\n\n")
        );
        let lists = nested("<ul><li><ol><li>", "y", "</li></ol></li></ul>");
        assert_eq!(lists, format!("x\n\n{}y\n\n", "- 1. ".repeat(half)));
        let tables = nested(
            "<table><tr><td><table><tr><th>",
            "y",
            "</th></tr></table></td></tr></table>",
        );
        assert_eq!(tables.matches("| y |").count(), 2 * half);
    }

    #[test]
    fn deep_tables_keep_their_text_in_the_rows_of_the_outer_ones() {
        let markdown = nested("<table><tr><td>", "deep", "</td></tr></table>");
        assert_eq!(markdown.matches("| deep |").count(), NESTED_MARK_LIMIT);
        let (markdown, expected) = nested_words("<table><tr><td>", "</td></tr></table>");
        assert!(markdown.starts_with(&format!("| {} |", expected.join(" "))));
    }

    #[test]
    fn extracts_epub_metadata_and_streams_chapters_progressively() -> anyhow::Result<()> {
        let chapters = [
            (
                "Chapter One",
                "<p>It was a <em>bright</em> day&mdash;truly <strong>great</strong>.</p><ul><li>One</li><li>Two</li></ul>",
            ),
            (
                "Chapter Two",
                "<blockquote><p>A wise quote.</p></blockquote><table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>",
            ),
            ("Chapter Three", "<p>The ending.</p>"),
        ];
        let bytes = synthetic_test_epub("Sample Book", "Grace Hopper", &chapters);
        let dir = tempdir()?;
        let path = dir.path().join("book.epub");
        fs::write(&path, bytes)?;

        let mut progress = Vec::new();
        let doc = extract_epub_progressive(&path, &CancelToken::new(), &mut |partial| {
            progress.push(partial);
        })?;

        assert_eq!(doc.title.as_deref(), Some("Sample Book"));
        assert_eq!(doc.author.as_deref(), Some("Grace Hopper"));
        assert!(
            !progress.is_empty(),
            "multi-chapter EPUB emits progressive updates"
        );
        assert!(progress[0].contains("## Chapter One"), "{}", progress[0]);
        assert!(
            !progress[0].contains("## Chapter Three"),
            "first progressive update arrives before last chapter"
        );
        assert!(doc.markdown.contains("# Sample Book"), "{}", doc.markdown);
        assert!(
            doc.markdown.contains("*Grace Hopper · en*"),
            "{}",
            doc.markdown
        );
        assert!(
            doc.markdown
                .contains("It was a *bright* day—truly **great**."),
            "{}",
            doc.markdown
        );
        assert!(doc.markdown.contains("- One\n- Two"), "{}", doc.markdown);
        assert!(doc.markdown.contains("> A wise quote."), "{}", doc.markdown);
        assert!(
            doc.markdown.contains("| A | B |\n| --- | --- |\n| 1 | 2 |"),
            "{}",
            doc.markdown
        );
        assert!(
            doc.markdown.contains("## Chapter Three"),
            "{}",
            doc.markdown
        );
        Ok(())
    }

    #[test]
    fn a_package_with_a_doctype_opens() -> anyhow::Result<()> {
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE package PUBLIC "+//ISBN 0-9673008-1-9//DTD OEB 1.2 Package//EN" "http://openebook.org/dtds/oeb-1.2/oebpkg12.dtd">
<package>
  <manifest><item id="one" href="one.html"/></manifest>
  <spine><itemref idref="one"/></spine>
</package>"#;
        assert_eq!(parse_opf(xml, "OEBPS")?.spine_paths, ["OEBPS/one.html"]);
        Ok(())
    }

    #[test]
    fn a_doctype_in_a_comment_or_in_character_data_is_text() {
        let comment = "<!-- was <!DOCTYPE package>, don't add it --><package id='one'/>";
        assert_eq!(strip_doctype(comment), comment);
        let data = "<package><![CDATA[<!DOCTYPE html> isn't it]]></package>";
        assert_eq!(strip_doctype(data), data);
        assert_eq!(
            strip_doctype(&format!("<!-- <!DOCTYPE a> --><!DOCTYPE b>{data}")),
            format!("<!-- <!DOCTYPE a> -->{data}")
        );
    }

    #[test]
    fn corrupt_epub_returns_decode_error() -> anyhow::Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("bad.epub");
        fs::write(&path, b"not an epub")?;
        let err = extract_epub(&path, &CancelToken::new()).unwrap_err();
        assert!(matches!(err, PreviewError::Decode(_)), "{err:?}");
        Ok(())
    }

    #[test]
    fn bare_ampersands_take_linear_time() {
        let (sender, done) = mpsc::channel();
        thread::spawn(move || sender.send(normalize_entities(&"&".repeat(1024 * 1024), true)));
        let escaped = done
            .recv_timeout(Duration::from_secs(5))
            .expect("entities normalize in time");
        assert_eq!(escaped.len(), 5 * 1024 * 1024);
    }

    #[test]
    fn blanks_that_the_preview_drops_do_not_cut_a_later_quote() {
        let blanks = "<br/>".repeat(MARKDOWN_OUTPUT_LIMIT + 1);
        assert_eq!(
            xhtml_to_markdown(&format!(
                "<html><body><p>a</p>{blanks}<blockquote><p>b</p></blockquote></body></html>"
            )),
            "a\n\n> b\n\n"
        );
    }

    #[test]
    fn nested_quotes_stop_at_the_walk_limit() {
        let (start, end) = ("<blockquote>".repeat(100), "</blockquote>".repeat(100));
        let lines = "a\n".repeat(40_000);
        let quoted = xhtml_to_markdown(&format!(
            "<html><body>{start}<pre>{lines}</pre>{end}</body></html>"
        ));
        assert!(quoted.len() > WALK_OUTPUT_LIMIT, "{}", quoted.len());
        assert!(quoted.len() < WALK_OUTPUT_LIMIT + 1024, "{}", quoted.len());
    }

    #[test]
    fn a_cell_past_the_limit_keeps_the_blanks_around_its_text() {
        let (start, end) = ("<table><tr><td>", "</td></tr></table>");
        let outer = NESTED_MARK_LIMIT;
        for (before, inner, after, expected) in [
            ("one", " two", " three", "one two three"),
            ("one ", " two ", "three", "one two three"),
            ("one", "two", "three", "onetwothree"),
            ("one", "<b><br/>two</b>", "", "one **two**"),
            ("one<b>", "<b><br/>two</b>", "</b>", "one ****two****"),
        ] {
            let table = xhtml_to_markdown(&format!(
                "<html><body>{}{before}{start}{inner}{end}{after}{}</body></html>",
                start.repeat(outer),
                end.repeat(outer)
            ));
            let row = table.lines().next().unwrap_or_default();
            assert_eq!(row, format!("| {expected} |"), "{before}{inner}{after}");
        }
    }

    #[test]
    fn nested_tables_take_linear_time() {
        let (sender, done) = mpsc::channel();
        thread::spawn(move || {
            let (start, end) = ("<table><tr><td>", "</td></tr></table>");
            let text = "a ".repeat(500_000);
            sender.send(xhtml_to_markdown(&format!(
                "<html><body>{}{text}{}</body></html>",
                start.repeat(50_000),
                end.repeat(50_000)
            )))
        });
        let table = done
            .recv_timeout(Duration::from_secs(10))
            .expect("the table renders in time");
        assert!(table.len() > MARKDOWN_OUTPUT_LIMIT, "{}", table.len());
    }

    #[test]
    fn an_item_that_starts_with_an_item_writes_no_indent_and_copies_no_text() {
        let (levels, indent) = (500, 360_000);
        let mut item = OpenItem {
            text: "\n x \n".to_owned(),
            ..OpenItem::default()
        };
        let buffer = item.text.as_ptr();
        for _ in 0..levels {
            let mut around = OpenItem {
                text: "\n".to_owned(),
                ..OpenItem::default()
            };
            around.start_with(item, "1. ", indent);
            item = around;
        }
        assert_eq!((item.text.as_str(), item.text.as_ptr()), ("x\n", buffer));
        assert_eq!(item.markers, " .1".repeat(levels));
        // The limit counts the blanks of the last level too.
        assert_eq!(item.held(), "\n".len() + indent + 3 * levels + "x\n".len());
    }

    #[test]
    fn items_that_start_with_items_keep_the_order_of_their_markers() {
        let inner = "<ul><li> <ul><li>x</li><li>y</li></ul>z</li></ul>";
        let list = format!(
            "<ul><li><br/><ol>{}<li>{inner}</li></ol></li></ul>",
            "<li/>".repeat(11)
        );
        assert_eq!(
            xhtml_to_markdown(&format!("<html><body>{list}</body></html>")).trim_end(),
            "- 12. - - x\n      - y\nz"
        );
    }

    #[test]
    fn an_indent_counts_the_levels_that_show_no_marker() {
        let levels = NESTED_MARK_LIMIT + 100;
        let list = xhtml_to_markdown(&format!(
            "<html><body>{}<ol><li>x</li><li>y</li></ol>{}</body></html>",
            "<ul><li>".repeat(levels),
            "</li></ul>".repeat(levels)
        ));
        let (markers, indent) = ("- ".repeat(NESTED_MARK_LIMIT), "  ".repeat(levels));
        assert_eq!(list.trim_end(), format!("{markers}1. x\n{indent}2. y"));
    }

    #[test]
    fn a_deep_list_stops_at_the_item_where_its_open_texts_pass_the_limit() {
        // The walk adds up the open texts as it opens items. The total holds
        // the text before the list, and the text of each open item once.
        let levels = 100;
        let own = "a".repeat(20_000);
        let list = xhtml_to_markdown(&format!(
            "<html><body><ul><li>first</li></ul>{}<ul>{}</ul>{}</body></html>",
            format!("<ul><li>{own}").repeat(levels),
            "<li>x</li>".repeat(30_000),
            "</li><li>last</li></ul>".repeat(levels)
        ));
        let before = "- first\n\n".len() + levels * (own.len() + "\n".len());
        let item = 2 * levels + "- x\n".len();
        let room = WALK_OUTPUT_LIMIT + MARKDOWN_OUTPUT_LIMIT - before;
        assert_eq!(list.matches("- x\n").count(), room / item + 1);
        // The text of an item that ends stays in the total.
        assert_eq!(list.matches("last").count(), 0);
    }

    #[test]
    fn nested_lists_stop_at_the_walk_limit() {
        let (start, end) = ("<ul><li>a".repeat(100), "</li></ul>".repeat(100));
        let items = "<li>a</li>".repeat(60_000);
        let listed = xhtml_to_markdown(&format!(
            "<html><body>{start}<ul>{items}</ul>{end}</body></html>"
        ));
        assert!(listed.len() > WALK_OUTPUT_LIMIT, "{}", listed.len());
        let bound = WALK_OUTPUT_LIMIT + MARKDOWN_OUTPUT_LIMIT + 64 * 1024;
        assert!(listed.len() < bound, "{}", listed.len());
    }

    #[test]
    fn handles_html_entities_unknown_entities_list_paragraphs_and_malformed_fallback() {
        let xhtml = r#"<!DocType html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://example.com/a>b">
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <h1>Caf&eacute; &amp; &unknownent; &euro;10</h1>
    <ul><li><p>First para.</p><p>Second para.</p></li></ul>
  </body>
</html>"#;
        let md = xhtml_to_markdown(xhtml);
        assert!(md.contains("# Café & &unknownent; €10"), "{md}");
        assert!(md.contains("- First para. Second para."), "{md}");

        let broken = "<head><title>Hidden</title><style>body { color: red; }</style></head><body><p>Unclosed &rsquo;quote&#8230;";
        let fallback = xhtml_to_markdown(broken);
        assert!(!fallback.contains("Hidden"), "{fallback}");
        assert!(!fallback.contains("color: red"), "{fallback}");
        assert!(fallback.contains("Unclosed ’quote…"), "{fallback}");
    }
}
