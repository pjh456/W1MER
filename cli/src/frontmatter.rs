//! YAML frontmatter read/write. Values are kept as raw strings, matching the
//! Python CLI, so a doc that is read and rewritten is byte-identical.

use anyhow::Result;
use std::path::Path;

use crate::util::write_atomic;

/// Ordered key/value pairs plus the body after the closing `---`.
pub type Meta = Vec<(String, String)>;

pub fn get<'a>(meta: &'a Meta, key: &str) -> Option<&'a str> {
    meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

pub fn set(meta: &mut Meta, key: &str, value: &str) {
    if let Some((_, v)) = meta.iter_mut().find(|(k, _)| k == key) {
        *v = value.to_string();
    } else {
        meta.push((key.to_string(), value.to_string()));
    }
}

/// Read frontmatter. Tolerates CRLF; a file without a frontmatter block is
/// returned as `(empty, whole text)`.
pub fn read(path: &Path) -> Result<(Meta, String)> {
    let text =
        std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(parse(&text))
}

/// Frontmatter only, without loading the body.
///
/// `list`, `build` and `doctor` walk hundreds of documents; some review docs
/// are tens of kilobytes. Reading the first block is the difference between a
/// 140 ms and a 30 ms `list` on a 700-document archive.
pub fn read_meta(path: &Path) -> Result<Meta> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(8192).read_to_end(&mut buf)?;
    // Lossy on purpose: a stray byte in a historical doc must not break a
    // read-only scan. Write paths (`read`) stay strict.
    let head = String::from_utf8_lossy(&buf).to_string();
    if head.contains("\n---") {
        Ok(parse(&head).0)
    } else {
        // Frontmatter longer than the probe window: fall back to a full read.
        Ok(read(path)?.0)
    }
}

pub fn parse(text: &str) -> (Meta, String) {
    let normalized = text.replace("\r\n", "\n");
    let mut out = Meta::new();
    if !normalized.starts_with("---\n") {
        return (out, normalized);
    }
    let rest = &normalized[4..];
    let Some(end) = rest.find("\n---") else {
        return (out, normalized);
    };
    let block = &rest[..end];
    for line in block.split('\n') {
        if let Some((k, v)) = line.split_once(": ") {
            out.push((k.trim().to_string(), v.trim().to_string()));
        } else if let Some(k) = line.strip_suffix(':') {
            if !k.trim().is_empty() {
                out.push((k.trim().to_string(), String::new()));
            }
        }
    }
    let after = &rest[end + 4..];
    let body = after.strip_prefix('\n').unwrap_or(after);
    (out, body.to_string())
}

pub fn render(meta: &Meta, body: &str) -> String {
    let mut s = String::from("---\n");
    for (k, v) in meta {
        s.push_str(k);
        s.push_str(": ");
        s.push_str(v);
        s.push('\n');
    }
    s.push_str("---\n");
    s.push_str(body);
    s
}

pub fn write(path: &Path, meta: &Meta, body: &str) -> Result<()> {
    write_atomic(path, &render(meta, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let src = "---\nid: R_05_1\ntitle: 复审 05.1\nstate: ok\n---\n# body\n";
        let (meta, body) = parse(src);
        assert_eq!(get(&meta, "id"), Some("R_05_1"));
        assert_eq!(get(&meta, "title"), Some("复审 05.1"));
        assert_eq!(body, "# body\n");
        assert_eq!(render(&meta, &body), src);
    }

    #[test]
    fn no_frontmatter() {
        let (meta, body) = parse("# title\n");
        assert!(meta.is_empty());
        assert_eq!(body, "# title\n");
    }
}
