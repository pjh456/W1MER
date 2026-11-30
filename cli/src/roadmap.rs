//! `ROADMAP.md` parsing and rewriting.
//!
//! This is a deliberate line-for-line port of the Python implementation: the
//! same byte-level formatting, the same `<| ... |>` escaping, the same
//! deterministic `re-rank` order. Byte-identical output matters because a
//! roadmap that churns on every run is noise in every diff.

use anyhow::{anyhow, bail, Result};
use std::sync::OnceLock;

use crate::util::{esc_cell, split_cells};

/// A task row: id plus the five cells `[task, doc, status, defer, effect]`.
#[derive(Debug, Clone)]
pub struct TaskRow {
    pub section: String,
    pub id: String,
    pub cells: Vec<String>,
    /// Cell count before padding; > 5 means an unescaped `|` broke the row.
    pub raw_len: usize,
}

impl TaskRow {
    pub fn status(&self) -> &str {
        &self.cells[2]
    }
    pub fn defer(&self) -> i64 {
        self.cells[3].trim().parse().unwrap_or(0)
    }
    pub fn title(&self) -> &str {
        &self.cells[0]
    }
    pub fn doc(&self) -> &str {
        &self.cells[1]
    }
    pub fn is_open(&self) -> bool {
        matches!(self.status(), "todo" | "issue")
    }

    /// Schema-aware openness: an empty `open_states` keeps the built-in set.
    pub fn is_open_in(&self, open_states: &[String]) -> bool {
        if open_states.is_empty() {
            self.is_open()
        } else {
            open_states.iter().any(|s| s == self.status())
        }
    }
}

#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    /// Byte offset immediately after the `<!-- w1mer:task:<name> -->` marker.
    pub pos: usize,
    /// Line indexes (within `text[pos..]`) of the contiguous row block.
    pub row_start: usize,
    pub row_end: usize,
    pub rows: Vec<String>,
}

fn marker_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"<!-- w1mer:task:([A-Za-z0-9_]+) -->").unwrap())
}

/// Section name from a `<!-- w1mer:task:<name> -->` line.
pub fn section_marker(line: &str) -> Option<&str> {
    marker_re()
        .captures(line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
}

/// Normalize CRLF input so the line-oriented parser (anchored `$`, byte
/// offsets) behaves the same on Windows-authored roadmaps.
fn lf(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\r') {
        std::borrow::Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn row_re() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^\| (\d+(?:\.\d+)*) \|(.*)\|$").unwrap())
}

/// `re.match(r"^\| \d", line)`.
fn is_row_start(line: &str) -> bool {
    let mut it = line.chars();
    it.next() == Some('|')
        && it.next() == Some(' ')
        && it.next().map(|c| c.is_ascii_digit()).unwrap_or(false)
}

pub fn sections(text: &str) -> Vec<Section> {
    let text = lf(text);
    let text = text.as_ref();
    let mut out = Vec::new();
    for caps in marker_re().captures_iter(text) {
        let m = caps.get(0).unwrap();
        let pos = m.end();
        let lines: Vec<&str> = text[pos..].split('\n').collect();
        let mut i = 0;
        while i < lines.len() && lines[i].trim().is_empty() {
            i += 1;
        }
        let mut end = i;
        while end < lines.len() && is_row_start(lines[end]) {
            end += 1;
        }
        out.push(Section {
            name: caps[1].to_string(),
            pos,
            row_start: i,
            row_end: end,
            rows: lines[i..end].iter().map(|s| s.to_string()).collect(),
        });
    }
    out
}

/// First task section marker in the file, used as the default for new rows.
pub fn first_section(text: &str) -> Option<String> {
    sections(text).into_iter().next().map(|s| s.name)
}

/// Parse one row line into `(id, padded cells, raw cell count)`.
pub fn parse_row(line: &str) -> Option<(String, Vec<String>, usize)> {
    let caps = row_re().captures(line.trim_end_matches('\r'))?;
    let id = caps[1].to_string();
    let mut cells: Vec<String> = split_cells(&caps[2])
        .into_iter()
        .map(|c| c.trim().to_string())
        .collect();
    while cells.first().map(|c| c.is_empty()).unwrap_or(false) {
        cells.remove(0);
    }
    let raw_len = cells.len();
    while cells.len() < 5 {
        cells.push(String::new());
    }
    Some((id, cells, raw_len))
}

pub fn fmt_row(id: &str, cells: &[String]) -> String {
    let mut body = cells
        .iter()
        .map(|c| esc_cell(c))
        .collect::<Vec<_>>()
        .join(" | ");
    if cells.last().map(|c| c.is_empty()).unwrap_or(false) {
        body.truncate(body.len().saturating_sub(3));
    }
    format!("| {id} | {body} |")
}

fn id_key(id: &str) -> Vec<u64> {
    id.split('.')
        .filter_map(|p| p.parse::<u64>().ok())
        .collect()
}

pub fn row_key(row: &str) -> Vec<u64> {
    row_re()
        .captures(row.trim_end_matches('\r'))
        .map(|c| id_key(&c[1]))
        .unwrap_or_else(|| vec![0])
}

/// Insert a row into a section's contiguous block, keeping pre-order sort.
pub fn insert_row_into_section(text: &str, id: &str, row: &str, section: &str) -> Result<String> {
    let text = lf(text);
    let text = text.as_ref();
    let marker = format!("<!-- w1mer:task:{section} -->");
    let idx = text.find(&marker).ok_or_else(|| {
        let known: Vec<String> = sections(text).into_iter().map(|s| s.name).collect();
        anyhow!(
            "ROADMAP.md has no section `{section}` (marker {marker}); \
             existing sections: {}",
            if known.is_empty() {
                "-".to_string()
            } else {
                known.join(", ")
            }
        )
    })?;
    let pos = idx + marker.len();
    let rest = &text[pos..];
    let mut lines: Vec<String> = rest.split('\n').map(str::to_string).collect();
    let mut i = 0;
    while i < lines.len() && lines[i].trim().is_empty() {
        i += 1;
    }
    lines.drain(..i);
    let mut end = 0;
    while end < lines.len() && is_row_start(&lines[end]) {
        end += 1;
    }
    let mut rows: Vec<String> = lines[..end].to_vec();
    let tail = lines[end..].join("\n");
    rows.push(row.to_string());
    let _ = id;
    rows.sort_by_key(|r| row_key(r));
    let block = format!("{}\n\n{}\n", rows.join("\n"), tail.trim_end());
    Ok(format!("{}\n{}", &text[..pos], block))
}

pub fn insert_row(text: &str, id: &str, title: &str, doc: &str, section: &str) -> Result<String> {
    // New rows keep an explicit empty Effect cell (`... | 0 | |`); a later
    // `re-rank` rewrites them through `fmt_row` and trims it. Matching the
    // original byte-for-byte keeps diffs clean.
    let row = format!(
        "| {id} | {} | {} | todo | 0 | |",
        esc_cell(title),
        esc_cell(doc)
    );
    insert_row_into_section(text, id, &row, section)
}

pub fn task_ids(text: &str) -> Vec<String> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let text = lf(text);
    let re = RE.get_or_init(|| regex::Regex::new(r"(?m)^\| (\d+(?:\.\d+)*) ").unwrap());
    re.captures_iter(text.as_ref())
        .map(|c| c[1].to_string())
        .collect()
}

pub fn all_rows(text: &str) -> Vec<TaskRow> {
    let text = lf(text);
    let mut out = Vec::new();
    for sec in sections(text.as_ref()) {
        for line in &sec.rows {
            if let Some((id, cells, raw_len)) = parse_row(line) {
                out.push(TaskRow {
                    section: sec.name.clone(),
                    id,
                    cells,
                    raw_len,
                });
            }
        }
    }
    out
}

pub fn row_section(text: &str, id: &str) -> Option<String> {
    let pat = format!("| {id} |");
    sections(text)
        .into_iter()
        .find(|s| s.rows.iter().any(|r| r.starts_with(&pat)))
        .map(|s| s.name)
}

/// Deterministic re-rank: open rows by `(defer desc, id asc)`, closed rows
/// below by id with the defer counter reset. Unknown states are kept at the
/// end instead of being dropped (a silent data-loss footgun in the original).
pub fn re_rank(text: &str) -> (String, Vec<(String, Vec<String>)>) {
    re_rank_with_states(text, &[], &[])
}

/// Schema-aware re-rank. Empty state lists keep the built-in task protocol.
pub fn re_rank_with_states(
    text: &str,
    open_states: &[String],
    closed_states: &[String],
) -> (String, Vec<(String, Vec<String>)>) {
    let is_open = |state: &str| {
        if open_states.is_empty() {
            matches!(state, "todo" | "issue")
        } else {
            open_states.iter().any(|s| s == state)
        }
    };
    let is_closed = |state: &str| {
        if closed_states.is_empty() {
            matches!(state, "done" | "reviewed")
        } else {
            closed_states.iter().any(|s| s == state)
        }
    };
    let mut text = lf(text).into_owned();
    let mut moves = Vec::new();
    let secs = sections(&text);
    for sec in secs.iter().rev() {
        let parsed: Vec<(String, Vec<String>)> = sec
            .rows
            .iter()
            .filter_map(|r| parse_row(r).map(|(id, cells, _)| (id, cells)))
            .collect();
        let mut open: Vec<(String, Vec<String>)> = parsed
            .iter()
            .filter(|(_, c)| is_open(&c[2]))
            .cloned()
            .collect();
        let mut closed: Vec<(String, Vec<String>)> = parsed
            .iter()
            .filter(|(_, c)| !is_open(&c[2]) && is_closed(&c[2]))
            .cloned()
            .collect();
        let other: Vec<(String, Vec<String>)> = parsed
            .iter()
            .filter(|(_, c)| !is_open(&c[2]) && !is_closed(&c[2]))
            .cloned()
            .collect();
        open.sort_by(|a, b| {
            let da = a.1[3].trim().parse::<i64>().unwrap_or(0);
            let db = b.1[3].trim().parse::<i64>().unwrap_or(0);
            db.cmp(&da).then_with(|| id_key(&a.0).cmp(&id_key(&b.0)))
        });
        closed.sort_by_key(|a| id_key(&a.0));
        for (_, c) in closed.iter_mut() {
            c[3] = "0".into();
        }
        let new_rows: Vec<String> = open
            .iter()
            .chain(closed.iter())
            .chain(other.iter())
            .map(|(id, c)| fmt_row(id, c))
            .collect();
        if new_rows == sec.rows {
            continue;
        }
        let rest = &text[sec.pos..];
        let mut lines: Vec<String> = rest.split('\n').map(str::to_string).collect();
        lines.splice(sec.row_start..sec.row_end, new_rows);
        let mut next = String::with_capacity(text.len());
        next.push_str(&text[..sec.pos]);
        next.push_str(&lines.join("\n"));
        text = next;
        moves.push((
            sec.name.clone(),
            open.iter().map(|(id, _)| id.clone()).collect(),
        ));
    }
    (text, moves)
}

/// Locate a row's line range, if present.
fn find_row_span(text: &str, id: &str) -> Option<(usize, usize)> {
    let pat = format!("| {id} |");
    for (line_start, line) in line_starts(text) {
        if line.starts_with(&pat) {
            let mut end = line_start + line.len();
            if text[end..].starts_with('\n') {
                end += 1;
            }
            return Some((line_start, end));
        }
    }
    None
}

fn line_starts(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    text.split('\n').map(move |line| {
        let start = offset;
        offset += line.len() + 1;
        (start, line)
    })
}

/// Apply `--state` / `--effect` / `--section` to an existing row.
pub fn set_row(
    text: &str,
    id: &str,
    state: Option<&str>,
    effect: Option<&str>,
    section: Option<&str>,
    doc: Option<&str>,
) -> Result<String> {
    let mut text = lf(text).into_owned();
    let (mut start, mut end) =
        find_row_span(&text, id).ok_or_else(|| anyhow!("task {id} not found in ROADMAP.md"))?;

    if let Some(target) = section {
        if row_section(&text, id).as_deref() != Some(target) {
            let row = text[start..end].trim_end_matches('\n').to_string();
            let cur = row_section(&text, id);
            text.replace_range(start..end, "");
            text = insert_row_into_section(&text, id, &row, target)?;
            let (s, e) = find_row_span(&text, id)
                .ok_or_else(|| anyhow!("task {id} not found after move"))?;
            start = s;
            end = e;
            if let Some(cur) = cur {
                println!("task {id}: moved {cur} -> {target}");
            }
        }
    }

    let line = text[start..end].trim_end_matches('\n').to_string();
    let (_, mut cells, _) = parse_row(&line).ok_or_else(|| anyhow!("task {id}: malformed row"))?;
    if let Some(s) = state {
        cells[2] = s.to_string();
    }
    if let Some(e) = effect {
        cells[4] = e.to_string();
    }
    if let Some(d) = doc {
        cells[1] = d.to_string();
    }
    let new_row = fmt_row(id, &cells);
    let trailing = if text[start..end].ends_with('\n') {
        "\n"
    } else {
        ""
    };
    text.replace_range(start..end, &format!("{new_row}{trailing}"));
    Ok(text)
}

pub fn defer_row(text: &str, id: &str) -> Result<(String, i64)> {
    let text = lf(text);
    let text = text.as_ref();
    let (start, end) =
        find_row_span(text, id).ok_or_else(|| anyhow!("task {id} not found in ROADMAP.md"))?;
    let line = text[start..end].trim_end_matches('\n');
    let (_, mut cells, _) = parse_row(line).ok_or_else(|| anyhow!("task {id}: malformed row"))?;
    let cur = cells[3].trim();
    if !cur.chars().all(|c| c.is_ascii_digit()) {
        bail!("task {id} defer cell is not a number: {cur:?}");
    }
    let n: i64 = if cur.is_empty() {
        1
    } else {
        cur.parse::<i64>()? + 1
    };
    cells[3] = n.to_string();
    let new_row = fmt_row(id, &cells);
    let trailing = if text[start..end].ends_with('\n') {
        "\n"
    } else {
        ""
    };
    let mut out = text.to_string();
    out.replace_range(start..end, &format!("{new_row}{trailing}"));
    Ok((out, n))
}

/// Next id for a new task row (direct child, or next top-level number).
pub fn next_task_id(text: &str, parent: Option<&str>) -> String {
    let ids = task_ids(text);
    if let Some(parent) = parent {
        let prefix = format!("{parent}.");
        let mut n = 1u32;
        for id in &ids {
            if let Some(rest) = id.strip_prefix(&prefix) {
                if let Ok(v) = rest.parse::<u32>() {
                    n = n.max(v + 1);
                }
            }
        }
        format!("{parent}.{n}")
    } else {
        let max = ids
            .iter()
            .filter_map(|i| i.split('.').next()?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{:02}", max + 1)
    }
}

/// All task rows in display order, honoring frozen sections.
pub fn ordered_rows(
    text: &str,
    include_frozen: bool,
    frozen: &[String],
    open_states: &[String],
) -> Vec<TaskRow> {
    let rows = all_rows(text);
    let mut sections_order: Vec<String> = Vec::new();
    for r in &rows {
        if !sections_order.contains(&r.section) {
            sections_order.push(r.section.clone());
        }
    }
    let mut out = Vec::new();
    for section in sections_order {
        if !include_frozen && frozen.iter().any(|f| f == &section) {
            continue;
        }
        let mut open: Vec<TaskRow> = rows
            .iter()
            .filter(|r| r.section == section && r.is_open_in(open_states))
            .cloned()
            .collect();
        let mut closed: Vec<TaskRow> = rows
            .iter()
            .filter(|r| r.section == section && !r.is_open_in(open_states))
            .cloned()
            .collect();
        open.sort_by(|a, b| {
            b.defer()
                .cmp(&a.defer())
                .then_with(|| id_key(&a.id).cmp(&id_key(&b.id)))
        });
        closed.sort_by_key(|a| id_key(&a.id));
        out.extend(open);
        out.extend(closed);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "\
# Roadmap

## 一、Perf

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:perf -->

## 二、Bugs

| # | Task | Doc | Status | Defer | Effect |
|---|------|-----|--------|-------|--------|
<!-- w1mer:task:bug -->
";

    #[test]
    fn insert_and_parse() {
        let t = insert_row(DOC, "01", "first", "—", "perf").unwrap();
        let t = insert_row(&t, "02", "second", "—", "perf").unwrap();
        let t = insert_row(&t, "01.1", "child", "—", "perf").unwrap();
        let ids: Vec<String> = all_rows(&t).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["01", "01.1", "02"]);
        // Existing rows are untouched by a later insert.
        let t3 = insert_row(&t, "03", "third", "—", "perf").unwrap();
        assert_eq!(t3.matches("| 01 | first |").count(), 1);
        assert_eq!(t3.matches("| 01.1 | child |").count(), 1);
        assert!(t3.contains("\n## 二、Bugs"));
    }

    #[test]
    fn set_effect_keeps_columns() {
        let t = insert_row(DOC, "01", "first", "—", "perf").unwrap();
        let t = set_row(&t, "01", Some("done"), Some("+5%"), None, None).unwrap();
        assert!(t.contains("| 01 | first | — | done | 0 | +5% |"));
    }

    #[test]
    fn move_between_sections() {
        let t = insert_row(DOC, "01", "first", "—", "perf").unwrap();
        let t = set_row(&t, "01", None, None, Some("bug"), None).unwrap();
        assert_eq!(row_section(&t, "01").as_deref(), Some("bug"));
    }

    #[test]
    fn rerank_promotes_deferred() {
        let t = insert_row(DOC, "01", "a", "—", "perf").unwrap();
        let t = insert_row(&t, "02", "b", "—", "perf").unwrap();
        let (t, _) = defer_row(&t, "02").unwrap();
        let (t, _) = re_rank(&t);
        let ids: Vec<String> = all_rows(&t).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["02", "01"]);
    }

    #[test]
    fn section_marker_extracts_the_name() {
        assert_eq!(section_marker("<!-- w1mer:task:perf -->"), Some("perf"));
        assert_eq!(section_marker("<!-- w1mer:task:perf -->\r"), Some("perf"));
        assert_eq!(section_marker("| 01 | a | — | todo | 0 | |"), None);
    }

    #[test]
    fn rerank_uses_custom_open_and_closed_states() {
        let t = insert_row(DOC, "01", "a", "—", "perf").unwrap();
        let t = insert_row(&t, "02", "b", "—", "perf").unwrap();
        let t = insert_row(&t, "03", "c", "—", "perf").unwrap();
        let t = set_row(&t, "02", Some("blocked"), None, None, None).unwrap();
        let t = set_row(&t, "03", Some("cancelled"), None, None, None).unwrap();
        let t = defer_row(&t, "02").unwrap().0;
        let t = defer_row(&t, "03").unwrap().0;
        let t = defer_row(&t, "03").unwrap().0;

        let (ranked, _) =
            re_rank_with_states(&t, &["blocked".to_string()], &["cancelled".to_string()]);
        let rows = all_rows(&ranked);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        // `blocked` is open (and deferred first); `cancelled` is closed and its
        // defer counter resets; `todo` is unknown to this schema and stays last.
        assert_eq!(ids, vec!["02", "03", "01"]);
        assert_eq!(rows[1].defer(), 0);
    }

    #[test]
    fn crlf_documents_are_normalized() {
        let t = insert_row(DOC, "01", "first", "—", "perf").unwrap();
        let t = insert_row(&t, "02", "second", "—", "perf").unwrap();
        let crlf = t.replace('\n', "\r\n");

        // Reads still see rows (a trailing `\r` must not defeat `$`).
        let ids: Vec<String> = all_rows(&crlf).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["01", "02"]);
        assert_eq!(task_ids(&crlf), vec!["01", "02"]);

        // Writes normalize the whole document back to LF.
        let inserted = insert_row(&crlf, "03", "third", "—", "perf").unwrap();
        assert!(!inserted.contains('\r'), "{inserted:?}");
        let ids: Vec<String> = all_rows(&inserted).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["01", "02", "03"]);

        let updated = set_row(&crlf, "01", Some("done"), None, None, None).unwrap();
        assert!(!updated.contains('\r'), "{updated:?}");
        assert_eq!(all_rows(&updated)[0].status(), "done");

        let (ranked, _) = re_rank(&crlf);
        assert!(!ranked.contains('\r'), "{ranked:?}");
        assert_eq!(all_rows(&ranked).len(), 2);
    }
}
