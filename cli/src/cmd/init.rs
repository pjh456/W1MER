//! `w1mer init`: scaffold `.w1mer/` from the assets embedded in the binary.

use anyhow::{bail, Context, Result};
use std::path::Path;

use crate::assets;
use crate::util::PLANNING_DIR;

pub fn run(cwd: &Path) -> Result<()> {
    let dst = cwd.join(PLANNING_DIR);
    if dst.exists() {
        let mut it = std::fs::read_dir(&dst)?;
        if it.next().is_some() {
            bail!("{PLANNING_DIR}/ already exists and is not empty");
        }
    }
    std::fs::create_dir_all(&dst)?;

    for asset in assets::TEMPLATES {
        // asset paths look like `w1mer/ROADMAP.md`; the leading `w1mer/` is
        // the template's planning dir name, not a physical directory.
        let rel = asset.path.strip_prefix("w1mer/").unwrap_or(asset.path);
        let path = dst.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, asset.bytes)
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    let schema = dst.join("schema.yaml");
    std::fs::write(&schema, assets::SCHEMA)
        .with_context(|| format!("cannot write {}", schema.display()))?;

    println!("scaffolded {PLANNING_DIR}/ from embedded templates (incl. schema.yaml)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolds_and_refuses_non_empty() {
        let tmp = tempfile::tempdir().unwrap();
        run(tmp.path()).unwrap();
        assert!(tmp.path().join(".w1mer/ROADMAP.md").exists());
        assert!(tmp.path().join(".w1mer/schema.yaml").exists());
        assert!(tmp.path().join(".w1mer/codebase/INDEX.md").exists());
        assert!(run(tmp.path()).is_err());
        // An empty existing dir is fine.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".w1mer")).unwrap();
        run(tmp.path()).unwrap();
    }
}
