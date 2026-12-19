//! Logical lines (rows joined across soft wraps), with URL detection and search.

use crate::cell::Flags;
use crate::grid::Grid;
use crate::selection::Point;

/// Most rows a logical line may span. Bounds work on pathological output.
const MAX_WRAPPED_ROWS: i64 = 256;

const URL_SCHEMES: [&str; 9] =
    ["https://", "http://", "file://", "ftp://", "sftp://", "ssh://", "git://", "gemini://", "mailto:"];

/// A `path:line[:col]` file reference parsed from terminal text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    pub path: String,
    pub line: u32,
    pub col: Option<u32>,
}

/// Characters of a logical line and the cell each one came from.
pub struct LogicalLine {
    pub chars: Vec<char>,
    pub points: Vec<Point>,
    pub first: i64,
    pub last: i64,
}

impl LogicalLine {
    /// The logical line containing absolute line `line`, if retained.
    pub fn at(grid: &Grid, line: i64) -> Option<Self> {
        grid.line(line)?;
        let mut first = line;
        while line - first < MAX_WRAPPED_ROWS && grid.line(first - 1).is_some_and(|r| r.wrapped) {
            first -= 1;
        }
        let mut last = line;
        while last - line < MAX_WRAPPED_ROWS && last < grid.last_line() && grid.line(last).is_some_and(|r| r.wrapped) {
            last += 1;
        }
        let mut chars = Vec::new();
        let mut points = Vec::new();
        for number in first..=last {
            let Some(row) = grid.line(number) else { break };
            for (col, cell) in row.cells.iter().enumerate() {
                if cell.flags.contains(Flags::WIDE_SPACER) {
                    continue;
                }
                chars.push(if cell.ch == '\0' { ' ' } else { cell.ch });
                points.push(Point::new(number, col));
            }
        }
        Some(Self { chars, points, first, last })
    }

    /// Index of the character drawn at `point`, including the right half of wide characters.
    fn index_of(&self, point: Point) -> Option<usize> {
        match self.points.binary_search(&point) {
            Ok(i) => Some(i),
            Err(i) => i.checked_sub(1).filter(|&j| self.points[j].line == point.line),
        }
    }

    /// All URLs in this logical line, as `(first, last)` inclusive character indices.
    pub fn all_urls(&self) -> Vec<(usize, usize)> {
        let lower: Vec<char> = self.chars.iter().map(|c| c.to_ascii_lowercase()).collect();
        let mut urls = Vec::new();
        let mut start = 0;
        while start < lower.len() {
            let Some(scheme) = URL_SCHEMES.iter().find(|s| starts_with(&lower[start..], s)) else {
                start += 1;
                continue;
            };
            let boundary = start == 0 || !lower[start - 1].is_alphanumeric();
            let mut end = start + scheme.len();
            while end < self.chars.len() && is_url_char(self.chars[end]) {
                end += 1;
            }
            let end = trim_url_end(&self.chars[start..end]) + start;
            if boundary && end > start + scheme.len() {
                urls.push((start, end - 1));
                start = end;
            } else {
                start += 1;
            }
        }
        urls
    }

    /// A URL covering `point`, as (first, last) inclusive character indices.
    pub fn url_at(&self, point: Point) -> Option<(usize, usize)> {
        let target = self.index_of(point)?;
        self.all_urls().into_iter().find(|&(first, last)| (first..=last).contains(&target))
    }

    /// All `path:line[:col]` file references in this logical line, as
    /// `(first, last, link)` with inclusive character indices.
    pub fn all_file_links(&self) -> Vec<(usize, usize, FileLink)> {
        let is_token = |c: char| is_file_path_char(c) || c == ':';
        let mut links = Vec::new();
        let mut pos = 0;
        while pos < self.chars.len() {
            if !is_token(self.chars[pos]) {
                pos += 1;
                continue;
            }
            let token_start = pos;
            while pos + 1 < self.chars.len() && is_token(self.chars[pos + 1]) {
                pos += 1;
            }
            let token_end = pos;
            self.collect_file_links_in_token(token_start, token_end, &mut links);
            pos += 1;
        }
        links
    }

    fn collect_file_links_in_token(
        &self,
        token_start: usize,
        token_end: usize,
        out: &mut Vec<(usize, usize, FileLink)>,
    ) {
        let mut segments = Vec::new();
        let mut seg_start = token_start;
        for (offset, &ch) in self.chars[token_start..=token_end].iter().enumerate() {
            if ch == ':' {
                let pos = token_start + offset;
                segments.push((seg_start, pos));
                seg_start = pos + 1;
            }
        }
        segments.push((seg_start, token_end + 1));

        let mut i = 0;
        while i + 1 < segments.len() {
            let (p_start, p_end) = segments[i];
            if p_start >= p_end || (i > 0 && self.chars[p_start..p_end].starts_with(&['/', '/'])) {
                i += 1;
                continue;
            }
            let path: String = self.chars[p_start..p_end].iter().collect();
            if !looks_like_file_path(&path) {
                i += 1;
                continue;
            }
            let (l_start, l_end) = segments[i + 1];
            let line_is_last = i + 1 == segments.len() - 1;
            let Some((line, line_len)) = parse_positive_u32(&self.chars[l_start..l_end], line_is_last) else {
                i += 1;
                continue;
            };
            let (col, last, next_i) = if line_len == l_end - l_start && i + 2 < segments.len() {
                let (c_start, c_end) = segments[i + 2];
                let col_is_last = i + 2 == segments.len() - 1;
                if let Some((col_num, col_len)) = parse_positive_u32(&self.chars[c_start..c_end], col_is_last) {
                    (Some(col_num), c_start + col_len - 1, i + 3)
                } else {
                    (None, l_start + line_len - 1, i + 2)
                }
            } else {
                (None, l_start + line_len - 1, i + 2)
            };
            out.push((p_start, last, FileLink { path, line, col }));
            i = next_i;
        }
    }

    /// Finds a `path:line[:col]` file reference covering `point`, as
    /// `(first, last, link)` with inclusive character indices.
    pub fn file_link_at(&self, point: Point) -> Option<(usize, usize, FileLink)> {
        let idx = self.index_of(point)?;
        self.all_file_links().into_iter().find(|(first, last, _)| (*first..=*last).contains(&idx))
    }

    pub fn text(&self, first: usize, last: usize) -> String {
        self.chars[first..=last].iter().collect()
    }
}

fn starts_with(chars: &[char], prefix: &str) -> bool {
    let mut it = chars.iter();
    prefix.chars().all(|p| it.next() == Some(&p))
}

fn is_url_char(c: char) -> bool {
    !c.is_whitespace() && !c.is_control() && !matches!(c, '<' | '>' | '"' | '`' | '\'' | '│')
}

fn is_file_path_char(c: char) -> bool {
    !c.is_whitespace()
        && !c.is_control()
        && !matches!(
            c,
            ':' | '=' | '<' | '>' | '"' | '`' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '|' | '│'
        )
}

fn looks_like_file_path(path: &str) -> bool {
    if path.is_empty() || path.ends_with('/') || path.ends_with('.') {
        return false;
    }
    if !(path.contains('/') || path.contains('.')) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.is_empty() || matches!(name, "." | ".." | "~") {
        return false;
    }
    // Reject IPv4 addresses (`127.0.0.1`) and dotted versions (`1.2.3`).
    if !path.contains('/') && path.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return false;
    }
    path.chars().any(char::is_alphanumeric)
}

/// Parses `chars` as a positive line or column number, optionally stripping
/// trailing periods at the end of a token. Returns `(value, used_chars)`.
fn parse_positive_u32(chars: &[char], trim_dot: bool) -> Option<(u32, usize)> {
    let mut len = chars.len();
    if trim_dot {
        while len > 0 && chars[len - 1] == '.' {
            len -= 1;
        }
    }
    if len == 0 || !chars[..len].iter().all(char::is_ascii_digit) {
        return None;
    }
    let text: String = chars[..len].iter().collect();
    let value: u32 = text.parse().ok()?;
    (value > 0).then_some((value, len))
}

/// Length after dropping trailing punctuation and unbalanced closing brackets.
fn trim_url_end(chars: &[char]) -> usize {
    let mut end = chars.len();
    while end > 0 {
        let c = chars[end - 1];
        let unbalanced = |open: char, close: char| {
            c == close
                && chars[..end].iter().filter(|&&x| x == close).count()
                    > chars[..end].iter().filter(|&&x| x == open).count()
        };
        if matches!(c, '.' | ',' | ':' | ';' | '!' | '?')
            || unbalanced('(', ')')
            || unbalanced('[', ']')
            || unbalanced('{', '}')
        {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

/// A search hit, inclusive.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: Point,
    pub end: Point,
}

/// Case handling for terminal search.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum SearchCase {
    /// Ignore case unless the query contains uppercase characters.
    #[default]
    Smart,
    /// Match exact letter case.
    Sensitive,
    /// Always ignore letter case.
    Insensitive,
}

/// Options controlling terminal search matching.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub regex: bool,
    pub case: SearchCase,
}

impl SearchOptions {
    fn ignore_case(self, query: &str) -> bool {
        match self.case {
            SearchCase::Smart => !query.chars().any(char::is_uppercase),
            SearchCase::Sensitive => false,
            SearchCase::Insensitive => true,
        }
    }
}

/// Finds `query` starting after (or before, when `backwards`) `from`. Wraps
/// around once. Matching ignores case unless the query has uppercase letters.
pub fn search(grid: &Grid, query: &str, from: Point, backwards: bool) -> Option<SearchMatch> {
    search_with(grid, query, from, backwards, SearchOptions::default()).ok().flatten()
}

/// Compiles `query` under `options` into a matcher that returns `(start_char, end_char_inclusive)` ranges.
fn compile_matcher(query: &str, options: SearchOptions) -> Result<Option<regex::Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let ignore_case = options.ignore_case(query);
    let pattern = if options.regex { query.to_owned() } else { regex::escape(query) };
    let re =
        regex::RegexBuilder::new(&pattern).case_insensitive(ignore_case).build().map_err(|error| error.to_string())?;
    Ok(Some(re))
}

fn line_matches(logical: &LogicalLine, re: &regex::Regex) -> Vec<SearchMatch> {
    if logical.chars.is_empty() {
        return Vec::new();
    }
    let mut text = String::with_capacity(logical.chars.len());
    let mut byte_to_char = Vec::with_capacity(logical.chars.len() + 1);
    for (idx, &ch) in logical.chars.iter().enumerate() {
        byte_to_char.resize(text.len() + ch.len_utf8(), idx);
        text.push(ch);
    }
    let mut hits = Vec::new();
    for m in re.find_iter(&text) {
        if m.start() == m.end() {
            continue;
        }
        let start_idx = byte_to_char[m.start()];
        let end_idx = byte_to_char[m.end() - 1];
        hits.push(SearchMatch { start: logical.points[start_idx], end: logical.points[end_idx] });
    }
    hits
}

/// Finds `query` with `options`, starting after (or before, when `backwards`) `from`.
/// Wraps around once. Returns `Err` when `options.regex` is true and the pattern is invalid.
pub fn search_with(
    grid: &Grid,
    query: &str,
    from: Point,
    backwards: bool,
    options: SearchOptions,
) -> Result<Option<SearchMatch>, String> {
    let Some(re) = compile_matcher(query, options)? else { return Ok(None) };
    let (oldest, newest) = (grid.oldest_line(), grid.last_line());
    let total = (newest - oldest + 1).max(1);

    let mut line = from.line.clamp(oldest, newest);
    let mut scanned = 0;
    let mut wrapped = false;
    while scanned <= total + MAX_WRAPPED_ROWS {
        let Some(logical) = LogicalLine::at(grid, line) else { return Ok(None) };
        let mut hits = line_matches(&logical, &re);
        if backwards {
            hits.reverse();
        }
        for hit in hits {
            let after = if backwards { hit.start < from } else { hit.start > from };
            if after || wrapped {
                return Ok(Some(hit));
            }
        }
        scanned += logical.last - logical.first + 1;
        line = if backwards { logical.first - 1 } else { logical.last + 1 };
        if line < oldest || line > newest {
            if wrapped {
                return Ok(None);
            }
            wrapped = true;
            line = if backwards { newest } else { oldest };
        }
    }
    Ok(None)
}

/// Finds every match of `query` in logical lines overlapping `first_line..=last_line`.
pub fn search_in_range(
    grid: &Grid,
    query: &str,
    first_line: i64,
    last_line: i64,
    options: SearchOptions,
) -> Result<Vec<SearchMatch>, String> {
    let Some(re) = compile_matcher(query, options)? else { return Ok(Vec::new()) };
    let (oldest, newest) = (grid.oldest_line(), grid.last_line());
    let end = last_line.min(newest);
    let mut line = first_line.max(oldest);
    let mut matches = Vec::new();
    while line <= end {
        let Some(logical) = LogicalLine::at(grid, line) else { break };
        matches.extend(line_matches(&logical, &re));
        line = logical.last + 1;
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Parser, Terminal};

    fn term(cols: usize, rows: usize, input: &str) -> Terminal {
        let mut t = Terminal::new(cols, rows, 100);
        Parser::new().advance(&mut t, input.as_bytes());
        t
    }

    #[test]
    fn finds_urls_across_wraps_and_trims_punctuation() {
        let t = term(20, 4, "see (https://example.com/a_(b)/path?x=1).\r\nno url here");
        let grid = t.grid();
        let line = LogicalLine::at(grid, grid.screen_line(1)).unwrap();
        let (first, last) = line.url_at(Point::new(grid.screen_line(1), 3)).unwrap();
        assert_eq!(line.text(first, last), "https://example.com/a_(b)/path?x=1");
        assert!(line.url_at(Point::new(grid.screen_line(0), 1)).is_none());
        let other = LogicalLine::at(grid, grid.screen_line(2)).unwrap();
        assert!(other.url_at(Point::new(grid.screen_line(2), 1)).is_none());
    }

    #[test]
    fn search_wraps_and_respects_smart_case() {
        let t = term(10, 4, "alpha beta\r\nBeta gamma\r\nbeta");
        let grid = t.grid();
        let bottom = Point::new(grid.last_line(), 9);
        let first = search(grid, "beta", bottom, true).unwrap();
        assert_eq!(first.start, Point::new(grid.screen_line(2), 0));
        let second = search(grid, "beta", first.start, true).unwrap();
        assert_eq!(second.start, Point::new(grid.screen_line(1), 0));
        let exact = search(grid, "Beta", bottom, true).unwrap();
        assert_eq!(exact.start, Point::new(grid.screen_line(1), 0));
        let wrapped = search(grid, "alpha", Point::new(grid.screen_line(0), 0), true).unwrap();
        assert_eq!(wrapped.start, Point::new(grid.screen_line(0), 0));
        assert!(search(grid, "missing", bottom, true).is_none());
    }

    #[test]
    fn search_supports_regex_case_modes_and_range_highlights() {
        let t = term(20, 4, "foo123 BAR\r\nFoo456 baz\r\nfoo789");
        let grid = t.grid();
        let regex_opts = SearchOptions { regex: true, case: SearchCase::Insensitive };
        let all = search_in_range(grid, r"foo\d+", grid.oldest_line(), grid.last_line(), regex_opts).unwrap();
        assert_eq!(all.len(), 3);

        let sensitive = SearchOptions { regex: true, case: SearchCase::Sensitive };
        let only_upper = search_in_range(grid, r"Foo\d+", grid.oldest_line(), grid.last_line(), sensitive).unwrap();
        assert_eq!(only_upper.len(), 1);
        assert_eq!(only_upper[0].start.line, grid.screen_line(1));

        let err = search_with(grid, "[unclosed", Point::new(grid.last_line(), 0), true, regex_opts);
        assert!(err.is_err());
    }

    #[test]
    fn finds_file_line_col_links() {
        let t = term(80, 6, "  --> crates/tron/src/main.rs:2606:5\r\n");
        let grid = t.grid();
        let line = LogicalLine::at(grid, grid.screen_line(0)).unwrap();
        let point = Point::new(grid.screen_line(0), 10);
        assert!(line.url_at(point).is_none(), "url_at only matches URLs");
        let (first, last, file) = line.file_link_at(point).unwrap();
        assert_eq!(line.text(first, last), "crates/tron/src/main.rs:2606:5");
        assert_eq!(file, FileLink { path: "crates/tron/src/main.rs".into(), line: 2606, col: Some(5) });

        // ripgrep / grep / compiler prefix and trailing punctuation.
        let t = term(
            120,
            6,
            "crates/tron/src/main.rs:42:let x = 1;\r\n\
             error:src/lib.rs:10:3: bad\r\n\
             see (~/src/app.ts:14:22) and src/main.rs:7.\r\n\
             127.0.0.1:8080 foo.rs:0 https://example.com:8080/a ..:5 src/:3\r\n",
        );
        let grid = t.grid();
        let l0 = LogicalLine::at(grid, grid.screen_line(0)).unwrap();
        let (f, l, file) = l0.file_link_at(Point::new(grid.screen_line(0), 5)).unwrap();
        assert_eq!(l0.text(f, l), "crates/tron/src/main.rs:42");
        assert_eq!(file, FileLink { path: "crates/tron/src/main.rs".into(), line: 42, col: None });
        assert!(l0.file_link_at(Point::new(grid.screen_line(0), 28)).is_none(), "hovering code after line");

        let l1 = LogicalLine::at(grid, grid.screen_line(1)).unwrap();
        assert!(l1.file_link_at(Point::new(grid.screen_line(1), 2)).is_none(), "hovering prefix label");
        let (f, l, file) = l1.file_link_at(Point::new(grid.screen_line(1), 10)).unwrap();
        assert_eq!(l1.text(f, l), "src/lib.rs:10:3");
        assert_eq!(file, FileLink { path: "src/lib.rs".into(), line: 10, col: Some(3) });
        assert!(l1.file_link_at(Point::new(grid.screen_line(1), 21)).is_none(), "hovering trailing colon");

        let l2 = LogicalLine::at(grid, grid.screen_line(2)).unwrap();
        let (f, l, file) = l2.file_link_at(Point::new(grid.screen_line(2), 10)).unwrap();
        assert_eq!(l2.text(f, l), "~/src/app.ts:14:22");
        assert_eq!(file, FileLink { path: "~/src/app.ts".into(), line: 14, col: Some(22) });
        let (f, l, file) = l2.file_link_at(Point::new(grid.screen_line(2), 35)).unwrap();
        assert_eq!(l2.text(f, l), "src/main.rs:7");
        assert_eq!(file, FileLink { path: "src/main.rs".into(), line: 7, col: None });
        assert!(l2.file_link_at(Point::new(grid.screen_line(2), 42)).is_none(), "hovering trailing period");

        let l3 = LogicalLine::at(grid, grid.screen_line(3)).unwrap();
        for col in [2, 18, 32, 53, 60] {
            assert!(l3.file_link_at(Point::new(grid.screen_line(3), col)).is_none(), "rejected at col {col}");
        }
    }
}
