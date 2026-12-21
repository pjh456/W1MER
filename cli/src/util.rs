//! Small shared helpers: time, slugging, table cells, atomic writes, globs.

use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const PLANNING_DIR: &str = ".w1mer";

/// Walk upward from `start` to the nearest ancestor that holds a
/// `.w1mer/schema.yaml`.
///
/// Running `w1mer list` from a project subdirectory must address the same
/// archive as running it from the project root. Uninitialized directories
/// return `start` unchanged, so `w1mer init` (and the standard "schema.yaml
/// not found" error) keep working exactly as before.
pub fn find_project_root(start: &Path) -> PathBuf {
    for dir in start.ancestors() {
        if dir.join(PLANNING_DIR).join("schema.yaml").is_file() {
            return dir.to_path_buf();
        }
    }
    start.to_path_buf()
}

/// Hand-rolled UTC ISO-8601 (`2026-11-30T07:00:00Z`), avoiding a date crate.
pub fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn today_iso() -> String {
    now_iso()[..10].to_string()
}

/// User home directory. Native Windows shells usually expose `USERPROFILE`
/// (or `HOMEDRIVE` + `HOMEPATH`) rather than `HOME`.
pub fn home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home));
    }
    let drive = std::env::var_os("HOMEDRIVE")?;
    let tail = std::env::var_os("HOMEPATH")?;
    let mut path = PathBuf::from(drive);
    path.push(tail);
    Some(path)
}

/// Howard Hinnant's civil-from-days (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Filename slug: non-word runs become `_`, edges trimmed, lowercased.
/// `\w` is Unicode-aware in the `regex` crate, so CJK titles survive.
pub fn slugify(title: &str) -> String {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"[^\w]+").unwrap());
    let s = re.replace_all(title, "_");
    let mut s = s.trim_matches('_').to_lowercase();
    // Keep `<id>_<slug>.md` under the usual 255-byte name limit. Long CJK
    // titles hit ENAMETOOLONG during batch adopt otherwise.
    const MAX_SLUG_BYTES: usize = 180;
    if s.len() > MAX_SLUG_BYTES {
        let mut end = MAX_SLUG_BYTES;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s = s.trim_end_matches('_').to_string();
    }
    if s.is_empty() {
        "untitled".to_string()
    } else {
        s
    }
}

pub fn esc_cell(s: &str) -> String {
    s.replace('\\', "\\\\").replace('|', "\\|")
}

/// First `n` characters of `s`, with a trailing ellipsis when truncated.
///
/// Counting characters (not bytes) keeps CJK titles at a stable visual
/// length; the read paths (`list`, `brief`, `show --brief`) share this.
pub fn truncate_chars(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// Split a table row's inner text on unescaped `|`, unescaping cells.
pub fn split_cells(s: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next == '|' || next == '\\' {
                    chars.next();
                    cur.push(next);
                    continue;
                }
            }
        }
        if c == '|' {
            cells.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push(c);
    }
    cells.push(cur);
    cells
}

/// Atomic replace (temp file in the same directory + rename).
pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("no parent directory for {}", path.display()))?;
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("cannot create temp file in {}", parent.display()))?;
    tmp.write_all(content.as_bytes())?;
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// Git pathspecs that hide `patterns` at any depth (and at the repo root).
///
/// Doing the filtering in `git diff` itself keeps paths with spaces/quotes
/// correct without parsing diff headers by hand.
pub fn exclude_pathspecs(patterns: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(patterns.len() * 2);
    for pattern in patterns {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            continue;
        }
        out.push(format!(":(exclude,glob){pattern}"));
        if !pattern.starts_with("**/") {
            out.push(format!(":(exclude,glob)**/{pattern}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_keeps_cjk() {
        assert_eq!(slugify("测试A 方案"), "测试a_方案");
        assert_eq!(slugify("!!!"), "untitled");
    }

    #[test]
    fn slug_is_bounded() {
        let long = "很长的标题".repeat(100);
        let s = slugify(&long);
        assert!(s.len() <= 180, "slug is {} bytes", s.len());
        assert!(s.is_char_boundary(s.len()));
    }

    #[test]
    fn cells_roundtrip() {
        let raw = "a\\|b | c\\\\d | ";
        let cells = split_cells(raw);
        assert_eq!(cells[0].trim(), "a|b");
        assert_eq!(cells[1].trim(), "c\\d");
        assert_eq!(esc_cell("a|b"), "a\\|b");
    }

    #[test]
    fn iso_date_is_plausible() {
        let s = now_iso();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z'));
    }

    #[test]
    fn find_project_root_walks_up_and_falls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(PLANNING_DIR)).unwrap();
        std::fs::write(root.join(PLANNING_DIR).join("schema.yaml"), "types: {}\n").unwrap();
        let deep = root.join("sub").join("deep");
        std::fs::create_dir_all(&deep).unwrap();

        assert_eq!(find_project_root(&deep), root);
        assert_eq!(find_project_root(root), root);

        // No ancestor has an archive: the start directory is returned as-is.
        let other = tempfile::tempdir().unwrap();
        let orphan = other.path().join("a").join("b");
        std::fs::create_dir_all(&orphan).unwrap();
        assert_eq!(find_project_root(&orphan), orphan);
    }

    #[test]
    fn exclude_pathspecs_cover_root_and_nested() {
        let specs = exclude_pathspecs(&["Cargo.lock".into(), "*.lock".into()]);
        assert!(specs.contains(&":(exclude,glob)Cargo.lock".to_string()));
        assert!(specs.contains(&":(exclude,glob)**/Cargo.lock".to_string()));
        assert!(specs.contains(&":(exclude,glob)**/*.lock".to_string()));
    }
}

/// Numeric dotted-version comparison: `0.2.1` vs `0.10.1`.
pub fn version_ge(current: &str, minimum: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| {
                p.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0)
            })
            .collect()
    }
    let (mut a, mut b) = (parts(current), parts(minimum));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a >= b
}

#[cfg(test)]
mod version_tests {
    use super::version_ge;
    #[test]
    fn compares_numerically() {
        assert!(version_ge("0.2.0", "0.2.0"));
        assert!(version_ge("0.10.0", "0.9.9"));
        assert!(!version_ge("0.1.9", "0.2.0"));
        assert!(version_ge("1.0", "0.99.99"));
    }
}
