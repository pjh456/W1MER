//! Small shared helpers: time, slugging, table cells, atomic writes, globs.

use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const PLANNING_DIR: &str = ".w1mer";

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

/// Simple `*` / `?` glob over a path or file name. `**` is treated as `*`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Whether a changed file is excluded from `show` output by schema patterns.
pub fn excluded(path: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pat| {
        glob_match(pat, path) || glob_match(pat, path.rsplit('/').next().unwrap_or(path))
    })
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
    fn globs() {
        assert!(glob_match("*.lock", "Cargo.lock"));
        assert!(glob_match(
            "benchmark_baseline.json",
            "benchmark_baseline.json"
        ));
        assert!(!glob_match("*.lock", "Cargo.toml"));
    }
}

/// Numeric dotted-version comparison: `0.2.0` vs `0.10.1`.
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
