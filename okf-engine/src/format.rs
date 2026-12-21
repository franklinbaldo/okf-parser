//! The canonical Markdown form: a surgical formatter.
//!
//! The document is parsed with pulldown-cmark and only syntax tokens are
//! rewritten, at their source offsets: list markers and numbering, `_`
//! emphasis, setext headings, table rows, hard breaks, blank lines, trailing
//! whitespace and the final newline, plus the physical order of simple
//! frontmatter. Every other byte (text, code, HTML, links) is kept verbatim.
//!
//! The rewrite must parse to the same event stream as the original. If the
//! full set of rewrites would not, only the core ones (markers, numbering,
//! whitespace) are tried; if even those would not, the document is refused
//! rather than changed.

use std::fmt;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use pulldown_cmark::{Alignment, Event, Options, Parser, Tag, TagEnd};
use serde::Serialize;

use crate::LoadError;
use crate::engine::{FrontmatterSplit, discover, normalized_newlines, split_source};

/// The Markdown dialect the canonical form is defined over.
const DIALECT: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);

/// CommonMark allows at most nine digits in an ordered-list marker.
const MAX_MARKER: u64 = 999_999_999;

/// Frontmatter keys that lead the physical order, in this order.
const LEADING_KEYS: [&str; 3] = ["type", "title", "description"];

/// Why a document was left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatError {
    /// Every rewrite, even the core one, would change what the document means.
    ChangesStructure,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ChangesStructure => {
                f.write_str("formatting would change the document's structure")
            }
        }
    }
}

impl std::error::Error for FormatError {}

/// What formatting a tree found, and did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatReport {
    pub markdown_count: usize,
    /// Documents not in canonical form (rewritten, with `written`).
    pub changed_paths: Vec<String>,
    /// Documents left alone: unreadable, not UTF-8, or refused.
    pub skipped: Vec<Skipped>,
    pub written: bool,
}

/// A document formatting left alone, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

impl FormatReport {
    /// Every document read and already canonical.
    pub fn clean(&self) -> bool {
        self.changed_paths.is_empty() && self.skipped.is_empty()
    }

    /// No formatting work left behind: a write never resolves skipped files.
    pub fn succeeded(&self) -> bool {
        self.skipped.is_empty() && (self.written || self.changed_paths.is_empty())
    }
}

/// Why a tree could not be formatted at all.
#[derive(Debug)]
pub enum FormatTreeError {
    Load(LoadError),
    /// Writing failed; reports whether previously replaced files were restored
    /// or lists any paths that could not be restored.
    Write(io::Error),
}

impl fmt::Display for FormatTreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::Write(error) => write!(f, "could not write the formatted files: {error}"),
        }
    }
}

impl std::error::Error for FormatTreeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Write(error) => Some(error),
        }
    }
}

/// Check, or with `write` rewrite, every Markdown file below `root` that the
/// exclusion rules leave in. Every file is formatted before any is written,
/// and the writes replace all of them or none.
pub fn format_tree(
    root: &Path,
    exclude: &[String],
    write: bool,
) -> Result<FormatReport, FormatTreeError> {
    let root = fs::canonicalize(root).map_err(|source| {
        FormatTreeError::Load(LoadError::Root {
            path: root.to_path_buf(),
            source,
        })
    })?;
    let paths = discover(&root, exclude).map_err(FormatTreeError::Load)?;
    let mut changed_paths = Vec::new();
    let mut skipped = Vec::new();
    let mut replacements: Vec<(PathBuf, String, Vec<u8>, Vec<u8>)> = Vec::new();
    for path in &paths {
        let relative = path
            .strip_prefix(&root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let text = match fs::read(path).map(String::from_utf8) {
            Ok(Ok(text)) => text,
            Ok(Err(_)) => {
                skipped.push(Skipped {
                    path: relative,
                    reason: "not UTF-8".to_owned(),
                });
                continue;
            }
            Err(error) => {
                skipped.push(Skipped {
                    path: relative,
                    reason: error.to_string(),
                });
                continue;
            }
        };
        match format_markdown(&text) {
            Ok(formatted) if formatted != text => {
                changed_paths.push(relative.clone());
                replacements.push((
                    path.clone(),
                    relative,
                    text.into_bytes(),
                    formatted.into_bytes(),
                ));
            }
            Ok(_) => {}
            Err(error) => skipped.push(Skipped {
                path: relative,
                reason: error.to_string(),
            }),
        }
    }
    if write && !replacements.is_empty() {
        let _lock = crate::write::lock_bundle(&root).map_err(FormatTreeError::Write)?;
        for (path, relative, original, _) in &replacements {
            let current = fs::read(path).map_err(FormatTreeError::Write)?;
            if current != *original {
                return Err(FormatTreeError::Write(io::Error::other(format!(
                    "{relative} changed while formatting"
                ))));
            }
        }
        let pending: Vec<(PathBuf, Vec<u8>)> = replacements
            .into_iter()
            .map(|(path, _, _, formatted)| (path, formatted))
            .collect();
        crate::write::commit_all(&pending, |from, to| fs::rename(from, to))
            .map_err(|error| FormatTreeError::Write(error.into()))?;
    }
    Ok(FormatReport {
        markdown_count: paths.len(),
        changed_paths,
        skipped,
        written: write,
    })
}

/// The canonical form of one Markdown document.
pub fn format_markdown(text: &str) -> Result<String, FormatError> {
    let text = normalized_newlines(text);
    let (frontmatter, body) = match split_source(&text) {
        FrontmatterSplit::Present { frontmatter, body } => (Some(frontmatter), body),
        FrontmatterSplit::Absent { body } | FrontmatterSplit::Unclosed { body } => (None, body),
    };
    let body = format_body(body)?;
    let Some(block) = frontmatter else {
        return Ok(body);
    };
    let block = ordered_frontmatter(block);
    let mut out = String::from("---\n");
    if !block.is_empty() {
        out.push_str(&block);
        out.push('\n');
    }
    out.push_str("---\n");
    if !body.is_empty() {
        out.push('\n');
        out.push_str(&body);
    }
    Ok(out)
}

/// Which rewrites to attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Markers, numbering, hard breaks and whitespace.
    Core,
    /// Core, plus emphasis, setext headings, tables and block spacing.
    Full,
}

fn format_body(body: &str) -> Result<String, FormatError> {
    let original = events(body);
    for tier in [Tier::Full, Tier::Core] {
        let candidate = tidy_lines(&apply(body, &edits(body, tier)));
        if events(&candidate) == original {
            return Ok(candidate);
        }
    }
    Err(FormatError::ChangesStructure)
}

fn events(text: &str) -> Vec<Event<'_>> {
    Parser::new_ext(text, DIALECT).collect()
}

/// One replacement of `range` in the source.
struct Edit {
    range: Range<usize>,
    text: String,
}

fn apply(source: &str, edits: &[Edit]) -> String {
    let mut sorted: Vec<&Edit> = edits.iter().collect();
    sorted.sort_by_key(|edit| (edit.range.start, edit.range.end));
    let mut out = String::with_capacity(source.len() + 16);
    let mut cursor = 0;
    for edit in sorted {
        if edit.range.start < cursor {
            // Overlapping rewrites of one token: the first one wins.
            continue;
        }
        out.push_str(&source[cursor..edit.range.start]);
        out.push_str(&edit.text);
        cursor = edit.range.end;
    }
    out.push_str(&source[cursor..]);
    out
}

/// What a list uses as its marker, so an adjacent sibling list can differ.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Marker {
    Bullet(char),
    Ordered(char),
}

enum ListState {
    Bullet {
        marker: char,
    },
    Ordered {
        delimiter: char,
        start: u64,
        items: u64,
    },
}

impl ListState {
    fn marker(&self) -> Marker {
        match *self {
            Self::Bullet { marker } => Marker::Bullet(marker),
            Self::Ordered { delimiter, .. } => Marker::Ordered(delimiter),
        }
    }
}

/// Per container depth: the marker of the list that just closed there, if
/// the last block at that depth was a list.
#[derive(Default)]
struct ContainerFrame {
    previous_list: Option<Marker>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TopLevelSpacing {
    BeforeFirstBlock,
    AfterBlock,
}

enum TableState {
    Outside,
    InTable {
        alignments: Vec<Alignment>,
        row_cells: Vec<Range<usize>>,
    },
}

enum Container {
    BlockQuote(ContainerFrame),
    List(ListState),
    Item(ContainerFrame),
}

/// Walks the parsed document and records the rewrites of one tier.
struct Collector<'a> {
    source: &'a str,
    tier: Tier,
    edits: Vec<Edit>,
    root: ContainerFrame,
    containers: Vec<Container>,
    top_level: TopLevelSpacing,
    table: TableState,
}

fn edits(source: &str, tier: Tier) -> Vec<Edit> {
    let mut collector = Collector {
        source,
        tier,
        edits: Vec::new(),
        root: ContainerFrame::default(),
        containers: Vec::new(),
        top_level: TopLevelSpacing::BeforeFirstBlock,
        table: TableState::Outside,
    };
    for (event, range) in Parser::new_ext(source, DIALECT).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if is_block(&tag) {
                    collector.block_start(&tag, &range);
                }
                match tag {
                    Tag::List(start) => collector.list_start(start),
                    Tag::Item => collector.item_start(&range),
                    Tag::BlockQuote(_) => collector.enter_blockquote(),
                    Tag::Emphasis => collector.emphasis(&range, 1),
                    Tag::Strong => collector.emphasis(&range, 2),
                    Tag::Heading { level, .. } => collector.heading(&range, level as usize),
                    Tag::Table(alignments) => collector.table_start(alignments),
                    Tag::TableCell => collector.table_cell(range),
                    _ => {}
                }
            }
            Event::End(end) => {
                match end {
                    TagEnd::List(_) => collector.list_end(),
                    TagEnd::Item => collector.leave_item(),
                    TagEnd::BlockQuote(_) => collector.leave_blockquote(),
                    TagEnd::TableHead => collector.table_row_end(&range, true),
                    TagEnd::TableRow => collector.table_row_end(&range, false),
                    TagEnd::Table => collector.table_end(),
                    _ => {}
                }
                if is_block_end(end) && collector.is_top_level() {
                    collector.top_level = TopLevelSpacing::AfterBlock;
                }
            }
            Event::HardBreak => collector.hard_break(&range),
            Event::Rule => collector.rule(&range),
            _ => {}
        }
    }
    collector.edits
}

fn is_block(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Table(_)
            | Tag::FootnoteDefinition(_)
    )
}

fn is_block_end(end: TagEnd) -> bool {
    matches!(
        end,
        TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::List(_)
            | TagEnd::Table
            | TagEnd::FootnoteDefinition
    )
}

/// The first non-space byte at or after `at`: pulldown-cmark block ranges
/// start at the line's indentation, not at the token.
fn token_start(source: &str, at: usize) -> usize {
    at + source[at..].len() - source[at..].trim_start_matches(' ').len()
}

fn line_start(source: &str, at: usize) -> usize {
    source[..at].rfind('\n').map_or(0, |newline| newline + 1)
}

fn line_end(source: &str, at: usize) -> usize {
    source[at..]
        .find('\n')
        .map_or(source.len(), |newline| at + newline)
}

enum ContinuationLine {
    Outside,
    Inside { indent_at: usize, spaces: usize },
}

fn classify_continuation(line: &str, cursor: usize, column: usize) -> ContinuationLine {
    if line.trim().is_empty() || line.len() <= column {
        return ContinuationLine::Outside;
    }
    let Some(prefix) = line.as_bytes().get(..column) else {
        return ContinuationLine::Outside;
    };
    if !prefix.iter().all(|&b| b == b' ' || b == b'>') {
        return ContinuationLine::Outside;
    }
    // Every prefix byte is ASCII (' ' or '>'), so `column` is a UTF-8 boundary.
    let indent = &line[column..];
    ContinuationLine::Inside {
        indent_at: cursor + column,
        spaces: indent.len() - indent.trim_start_matches(' ').len(),
    }
}

impl Collector<'_> {
    fn push(&mut self, range: Range<usize>, text: impl Into<String>) {
        self.edits.push(Edit {
            range,
            text: text.into(),
        });
    }

    fn is_top_level(&self) -> bool {
        self.containers.is_empty()
    }

    fn current_frame(&self) -> &ContainerFrame {
        self.containers
            .iter()
            .rev()
            .find_map(|container| match container {
                Container::BlockQuote(frame) | Container::Item(frame) => Some(frame),
                Container::List(_) => None,
            })
            .unwrap_or(&self.root)
    }

    fn current_frame_mut(&mut self) -> &mut ContainerFrame {
        self.containers
            .iter_mut()
            .rev()
            .find_map(|container| match container {
                Container::BlockQuote(frame) | Container::Item(frame) => Some(frame),
                Container::List(_) => None,
            })
            .unwrap_or(&mut self.root)
    }

    fn enter_blockquote(&mut self) {
        self.containers
            .push(Container::BlockQuote(ContainerFrame::default()));
    }

    fn leave_blockquote(&mut self) {
        if matches!(self.containers.last(), Some(Container::BlockQuote(_))) {
            self.containers.pop();
        }
    }

    fn leave_item(&mut self) {
        if matches!(self.containers.last(), Some(Container::Item(_))) {
            self.containers.pop();
        }
    }

    fn separate_top_level_block(&mut self, range: &Range<usize>) {
        if self.tier == Tier::Full
            && self.is_top_level()
            && self.top_level == TopLevelSpacing::AfterBlock
        {
            let start = line_start(self.source, range.start);
            if start > 0 {
                let before = line_start(self.source, start - 1);
                if !self.source[before..start - 1].trim().is_empty() {
                    self.push(start..start, "\n");
                }
            }
        }
    }

    /// A block begins: forget any adjacent list and, at the top level, make
    /// sure a blank line separates it from the block before.
    fn block_start(&mut self, tag: &Tag<'_>, range: &Range<usize>) {
        if !matches!(tag, Tag::List(_)) {
            self.current_frame_mut().previous_list = None;
        }
        self.separate_top_level_block(range);
    }

    fn rule(&mut self, range: &Range<usize>) {
        self.current_frame_mut().previous_list = None;
        self.separate_top_level_block(range);
        if self.is_top_level() {
            self.top_level = TopLevelSpacing::AfterBlock;
        }
    }

    fn list_start(&mut self, start: Option<u64>) {
        let adjacent = self.current_frame().previous_list;
        let state = match start {
            None => ListState::Bullet {
                marker: if adjacent == Some(Marker::Bullet('-')) {
                    '*'
                } else {
                    '-'
                },
            },
            Some(start) => ListState::Ordered {
                delimiter: if adjacent == Some(Marker::Ordered('.')) {
                    ')'
                } else {
                    '.'
                },
                start,
                items: 0,
            },
        };
        self.containers.push(Container::List(state));
    }

    fn list_end(&mut self) {
        if matches!(self.containers.last(), Some(Container::List(_)))
            && let Some(Container::List(list)) = self.containers.pop()
        {
            self.current_frame_mut().previous_list = Some(list.marker());
        }
    }

    fn item_start(&mut self, range: &Range<usize>) {
        if let Some(Container::List(list)) = self.containers.last_mut() {
            let source = self.source;
            let item = token_start(source, range.start)..range.end;
            let (old_marker_end, new) = match list {
                ListState::Bullet { marker } => (item.start + 1, marker.to_string()),
                ListState::Ordered {
                    delimiter,
                    start,
                    items,
                } => {
                    let index = *items;
                    *items += 1;
                    let digits = source[item.start..]
                        .bytes()
                        .take_while(u8::is_ascii_digit)
                        .count();
                    // Past the marker limit the item would stop being a list item.
                    let new = match *start + index {
                        number if number <= MAX_MARKER => format!("{number}{delimiter}"),
                        _ => format!("{}{delimiter}", &source[item.start..item.start + digits]),
                    };
                    (item.start + digits + 1, new)
                }
            };
            self.remark(&item, old_marker_end, &new);
        }
        self.containers
            .push(Container::Item(ContainerFrame::default()));
    }

    /// Rewrite an item's marker as `new` followed by one space, and move the
    /// item's continuation lines by however much its content column moved.
    fn remark(&mut self, range: &Range<usize>, old_marker_end: usize, new: &str) {
        let source = self.source;
        let rest = &source[old_marker_end..line_end(source, old_marker_end)];
        let spaces = rest.len() - rest.trim_start_matches(' ').len();
        let old_marker_width = old_marker_end - range.start;
        // One to four spaces before content set the content column; an empty
        // first line, a tab or five spaces (indented code) put it one past
        // the marker.
        let aligned = (1..=4).contains(&spaces)
            && !rest[spaces..].is_empty()
            && !rest[spaces..].starts_with('\t');
        let (old_end, old_width, replacement) = if aligned {
            (
                old_marker_end + spaces,
                old_marker_width + spaces,
                format!("{new} "),
            )
        } else {
            (old_marker_end, old_marker_width + 1, new.to_owned())
        };
        let column = range.start - line_start(source, range.start);
        // The item's continuation lines, with the spaces each could give up.
        let mut lines = Vec::new();
        let mut cursor = line_end(source, range.start) + 1;
        while cursor < range.end {
            let end = line_end(source, cursor);
            let line = &source[cursor..end];
            if let ContinuationLine::Inside { indent_at, spaces } =
                classify_continuation(line, cursor, column)
            {
                lines.push((indent_at, spaces));
            }
            cursor = end + 1;
        }
        let new_width = new.len() + 1;
        let cut = old_width.saturating_sub(new_width);
        if lines.iter().any(|&(_, spaces)| spaces < cut) {
            // The body cannot move left that far: keep its column instead.
            if aligned {
                let padded = format!("{new}{}", " ".repeat(old_width - new.len()));
                if source[range.start..old_end] != padded {
                    self.push(range.start..old_end, padded);
                }
            }
            return;
        }
        if source[range.start..old_end] == replacement {
            return;
        }
        self.push(range.start..old_end, replacement);
        for (at, _) in lines {
            if new_width > old_width {
                self.push(at..at, " ".repeat(new_width - old_width));
            } else if cut > 0 {
                self.push(at..at + cut, "");
            }
        }
    }

    fn emphasis(&mut self, range: &Range<usize>, width: usize) {
        if self.tier != Tier::Full {
            return;
        }
        let source = self.source.as_bytes();
        if range.end - range.start < 2 * width + 1 {
            return;
        }
        let opening = &source[range.start..range.start + width];
        let closing = &source[range.end - width..range.end];
        if opening.iter().all(|&b| b == b'_') && closing.iter().all(|&b| b == b'_') {
            let stars = "*".repeat(width);
            self.push(range.start..range.start + width, stars.clone());
            self.push(range.end - width..range.end, stars);
        }
    }

    fn heading(&mut self, range: &Range<usize>, level: usize) {
        if self.tier != Tier::Full {
            return;
        }
        let start = token_start(self.source, range.start);
        let text = &self.source[start..range.end];
        if text.starts_with('#') {
            return;
        }
        let mut lines = text.lines();
        let (Some(content), Some(_underline), None) = (lines.next(), lines.next(), lines.next())
        else {
            return;
        };
        let end = start + text.trim_end_matches('\n').len();
        self.push(
            start..end,
            format!("{} {}", "#".repeat(level), content.trim()),
        );
    }

    fn table_start(&mut self, alignments: Vec<Alignment>) {
        self.table = TableState::InTable {
            alignments,
            row_cells: Vec::new(),
        };
    }

    fn table_cell(&mut self, range: Range<usize>) {
        if let TableState::InTable { row_cells, .. } = &mut self.table {
            row_cells.push(range);
        }
    }

    fn table_end(&mut self) {
        self.table = TableState::Outside;
    }

    fn table_row_end(&mut self, range: &Range<usize>, head: bool) {
        let TableState::InTable {
            alignments,
            row_cells,
        } = &mut self.table
        else {
            return;
        };
        let cells = std::mem::take(row_cells);
        if self.tier != Tier::Full || cells.is_empty() {
            return;
        }
        let source = self.source;
        let cell_texts: Vec<&str> = cells
            .iter()
            .map(|cell| source[cell.clone()].trim())
            .collect();
        let row = format!("| {} |", cell_texts.join(" | "));
        let start = token_start(source, range.start);
        let end = line_end(source, start);
        self.edits.push(Edit {
            range: start..end,
            text: row,
        });
        if head {
            let delimiter_start = end + 1;
            if delimiter_start >= source.len() {
                return;
            }
            let delimiter_end = line_end(source, delimiter_start);
            let line = &source[delimiter_start..delimiter_end];
            let column = start - line_start(source, start);
            let prefix = column.min(line.find(['|', '-', ':']).unwrap_or(line.len()));
            let delimiter_cells: Vec<&str> = alignments
                .iter()
                .map(|alignment| match alignment {
                    Alignment::None => "---",
                    Alignment::Left => ":--",
                    Alignment::Right => "--:",
                    Alignment::Center => ":-:",
                })
                .collect();
            self.edits.push(Edit {
                range: delimiter_start + prefix..delimiter_end,
                text: format!("| {} |", delimiter_cells.join(" | ")),
            });
        }
    }

    fn hard_break(&mut self, range: &Range<usize>) {
        let text = &self.source[range.clone()];
        if text.starts_with(' ') {
            let spaces = text.len() - text.trim_start_matches(' ').len();
            self.push(range.start..range.start + spaces, "\\");
        }
    }
}

/// Strip trailing whitespace, collapse blank-line runs and end with exactly
/// one newline, leaving code and HTML blocks untouched.
fn tidy_lines(text: &str) -> String {
    #[derive(Clone, Copy)]
    enum LineState {
        Start,
        Content,
        PendingBlank,
    }

    let mut protected: Vec<Range<usize>> = Vec::new();
    for (event, range) in Parser::new_ext(text, DIALECT).into_offset_iter() {
        if matches!(
            event,
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock)
                | Event::Html(_)
                | Event::InlineHtml(_)
                | Event::Code(_)
        ) {
            protected.push(range);
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut state = LineState::Start;
    let mut cursor = 0;
    for line in text.split_inclusive('\n') {
        let span = cursor..cursor + line.len();
        cursor = span.end;
        let content = line.strip_suffix('\n').unwrap_or(line);
        let is_protected = protected
            .iter()
            .any(|range| range.start < span.end && span.start < range.end);
        if is_protected {
            if matches!(state, LineState::PendingBlank) {
                out.push('\n');
            }
            out.push_str(content);
            out.push('\n');
            state = LineState::Content;
            continue;
        }
        let trimmed = content.trim_end_matches([' ', '\t']);
        if trimmed.is_empty() {
            if matches!(state, LineState::Content) {
                state = LineState::PendingBlank;
            }
        } else {
            if matches!(state, LineState::PendingBlank) {
                out.push('\n');
            }
            out.push_str(trimmed);
            out.push('\n');
            state = LineState::Content;
        }
    }
    out
}

/// Reorder a flat, obviously simple frontmatter block (`type`, `title`,
/// `description`, then the rest by name); any other block is kept as is.
fn ordered_frontmatter(block: &str) -> String {
    let mut rows: Vec<(&str, &str)> = Vec::new();
    for line in block.split('\n') {
        let Some(key) = simple_key(line) else {
            return block.to_owned();
        };
        if rows.iter().any(|(seen, _)| *seen == key) {
            return block.to_owned();
        }
        rows.push((key, line));
    }
    rows.sort_by(|(a, _), (b, _)| frontmatter_order(a).cmp(&frontmatter_order(b)));
    rows.iter()
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn frontmatter_order(key: &str) -> (usize, &str) {
    LEADING_KEYS
        .iter()
        .position(|leading| *leading == key)
        .map_or((LEADING_KEYS.len(), key), |index| (index, ""))
}

/// The key of a `key: plain value` line whose YAML meaning is obvious.
fn simple_key(line: &str) -> Option<&str> {
    let (key, remainder) = line.split_once(':')?;
    if !crate::yaml::is_simple_key(key) {
        return None;
    }
    let value = match remainder {
        "" => "",
        _ if remainder.starts_with("  ") || !remainder.starts_with(' ') => return None,
        _ => &remainder[1..],
    };
    crate::yaml::is_canonical_plain_scalar(value).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(text: &str) -> String {
        let formatted = format_markdown(text).unwrap();
        assert_eq!(
            format_markdown(&formatted).unwrap(),
            formatted,
            "not idempotent"
        );
        formatted
    }

    #[test]
    fn bullets_become_dashes_and_adjacent_lists_stay_distinct() {
        assert_eq!(
            format("# H\n\n*   item\n+ other\n"),
            "# H\n\n- item\n\n* other\n"
        );
        assert_eq!(format("- a\n\n* b\n"), "- a\n\n* b\n");
    }

    #[test]
    fn ordered_lists_are_numbered_consecutively_from_their_start() {
        assert_eq!(
            format("1. first\n1. second\n1. third\n"),
            "1. first\n2. second\n3. third\n"
        );
        assert_eq!(format("3) a\n3) b\n"), "3. a\n4. b\n");
        let ten: String = (1..=10).map(|n| format!("{n}. item{n}\n")).collect();
        assert_eq!(format(&ten), ten);
    }

    #[test]
    fn a_wider_marker_shifts_the_item_body() {
        let source: String = (0..10).map(|_| "1. item\n\n   more\n\n").collect();
        let formatted = format(&source);
        assert!(formatted.contains("10. item\n\n    more\n"), "{formatted}");
    }

    #[test]
    fn emphasis_headings_and_hard_breaks_take_one_spelling() {
        assert_eq!(
            format("Title\n=====\n\n_a_ and __b__ end  \nnext\n"),
            "# Title\n\n*a* and **b** end\\\nnext\n"
        );
    }

    #[test]
    fn tables_are_compact_and_keep_alignment() {
        assert_eq!(
            format("|  a  |b|\n|:---|---:|\n| 1 |  2   |\n"),
            "| a | b |\n| :-- | --: |\n| 1 | 2 |\n"
        );
    }

    #[test]
    fn code_html_and_text_are_verbatim() {
        let source = "Text with x86_64 and #25 and [[wiki]]\n\n```text\n   ┌──┐   \n   └──┘\n```\n\n<div>\n  raw   \n</div>\n";
        assert_eq!(format(source), source);
    }

    #[test]
    fn whitespace_and_blank_lines_are_normalized() {
        assert_eq!(
            format("\n\n# H\ntext   \n\n\n\nmore"),
            "# H\n\ntext\n\nmore\n"
        );
    }

    #[test]
    fn frontmatter_is_ordered_and_separated() {
        assert_eq!(
            format("---\nb: 2\ntype: Note\ntitle: T\n---\n# H\n"),
            "---\ntype: Note\ntitle: T\nb: 2\n---\n\n# H\n"
        );
        let complex = "---\ntype: Note\ntags: [a, b]\ncount: 0012\n---\n\n# H\n";
        assert_eq!(format(complex), complex);
    }

    #[test]
    fn a_tree_is_checked_then_written_and_unreadable_files_are_skipped() {
        let root = std::env::temp_dir().join(format!("okf-format-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.md"), "*   item\n").unwrap();
        std::fs::write(root.join("b.md"), b"# Caf\xe9\n").unwrap();

        let checked = format_tree(&root, &[], false).unwrap();
        let written = format_tree(&root, &[], true).unwrap();
        let text = std::fs::read_to_string(root.join("a.md")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();

        assert_eq!(checked.changed_paths, ["a.md"]);
        assert!(!checked.succeeded() && !checked.clean());
        assert_eq!(checked.skipped[0].path, "b.md");
        assert_eq!(text, "- item\n");
        assert!(
            written.written && !written.succeeded(),
            "b.md stays skipped"
        );
    }

    #[test]
    fn bom_prefixed_frontmatter_is_formatted_cleanly() {
        let input = "\u{feff}---\nb: 2\ntype: Note\n---\n# H\n";
        let formatted = format_markdown(input).unwrap();
        assert_eq!(formatted, "---\ntype: Note\nb: 2\n---\n\n# H\n");
        assert_eq!(format(&formatted), formatted);
    }

    #[test]
    fn bom_prefixed_document_without_frontmatter_strips_bom() {
        let input = "\u{feff}*   item\n";
        let formatted = format_markdown(input).unwrap();
        assert_eq!(formatted, "- item\n");
        assert_eq!(format(&formatted), formatted);
    }

    #[test]
    fn utf8_lazy_continuation_lines_do_not_panic() {
        for input in [" - item\nção\n", "  * item\n日本語\n", "> - item\n>ção\n"] {
            let formatted = format_markdown(input).unwrap();
            assert!(!formatted.is_empty(), "{input:?}");
        }
    }

    #[test]
    fn trailing_colon_frontmatter_is_not_reordered_by_fast_path() {
        let input = "---\ntitle: X\ntype: Note:\n---\n# H\n";
        assert_eq!(
            format_markdown(input).unwrap(),
            "---\ntitle: X\ntype: Note:\n---\n\n# H\n"
        );
    }

    #[test]
    fn nested_lists_tables_and_rules_preserve_boundaries() {
        let input = "---\ntype: Note\n---\n1. first\n   *   nested\n   3) sub\n1. second\n\n---\n\n|  A |B|\n|:---|---:|\n| 1 | 2 |\n";
        assert_eq!(
            format(input),
            "---\ntype: Note\n---\n\n1. first\n   - nested\n   3. sub\n2. second\n\n---\n\n| A | B |\n| :-- | --: |\n| 1 | 2 |\n"
        );
    }

    #[test]
    fn collector_item_start_with_empty_lists_does_not_underflow() {
        let mut collector = Collector {
            source: "- item\n",
            tier: Tier::Core,
            edits: Vec::new(),
            root: ContainerFrame::default(),
            containers: Vec::new(),
            top_level: TopLevelSpacing::BeforeFirstBlock,
            table: TableState::Outside,
        };
        collector.item_start(&(0..2));
        collector.leave_item();
    }

    #[test]
    fn tidy_lines_collapses_blank_runs_and_trims_trailing_blanks() {
        let input = "\n\nalpha\n\n\n\nbeta\n\n```md\na\n\n\nb\n```\n\n\n";
        assert_eq!(tidy_lines(input), "alpha\n\nbeta\n\n```md\na\n\n\nb\n```\n");
    }
}
