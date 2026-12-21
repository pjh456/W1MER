//! `w1mer init`: scaffold `.w1mer/` from the assets embedded in the binary.

use anyhow::{Context, Result};
use std::path::Path;

use crate::assets;
use crate::util::PLANNING_DIR;
use crate::wstore;

fn project_name(cwd: &Path) -> String {
    cwd.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("Project")
        .to_string()
}

pub fn run(cwd: &Path) -> Result<()> {
    let dst = cwd.join(PLANNING_DIR);
    // An existing non-empty archive takes the adoption path: the missing
    // templates are filled in, existing files are never overwritten, and the
    // current state becomes the repo's initial commit (the migration).
    let adopt = dst.is_dir() && std::fs::read_dir(&dst)?.next().is_some();
    std::fs::create_dir_all(&dst)?;
    let project = project_name(cwd);

    for asset in assets::TEMPLATES {
        // asset paths look like `w1mer/ROADMAP.md`; the leading `w1mer/` is
        // the template's planning dir name, not a physical directory.
        let rel = asset.path.strip_prefix("w1mer/").unwrap_or(asset.path);
        let path = dst.join(rel);
        if adopt && path.exists() {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = String::from_utf8_lossy(asset.bytes);
        let rendered = if text.contains("{project}") {
            text.replace("{project}", &project)
        } else {
            text.into_owned()
        };
        std::fs::write(&path, rendered)
            .with_context(|| format!("cannot write {}", path.display()))?;
    }
    let schema = dst.join("schema.yaml");
    if !(adopt && schema.exists()) {
        std::fs::write(&schema, assets::SCHEMA)
            .with_context(|| format!("cannot write {}", schema.display()))?;
    }

    // The archive becomes its own git repo — a recovery device, not a
    // distribution channel: no push, no hooks, no branches, no review.
    let message = if adopt {
        "init: adopt existing planning state"
    } else {
        "init: scaffold planning state"
    };
    wstore::ensure_repo(cwd, message);

    if adopt {
        println!("adopted {PLANNING_DIR}/ into the archive repo");
    } else {
        println!("scaffolded {PLANNING_DIR}/ from embedded templates (incl. schema.yaml)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaffolds_adopts_existing_and_stays_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        run(tmp.path()).unwrap();
        assert!(tmp.path().join(".w1mer/ROADMAP.md").exists());
        assert!(tmp.path().join(".w1mer/tasks/.gitkeep").exists());
        assert!(tmp.path().join(".w1mer/schema.yaml").exists());
        assert!(tmp.path().join(".w1mer/codebase/INDEX.md").exists());
        let roadmap = std::fs::read_to_string(tmp.path().join(".w1mer/ROADMAP.md")).unwrap();
        assert_eq!(
            roadmap,
            "# Roadmap（tasks/ 导出视图）\n\n\
             > 本文件由 `w1mer roadmap export` 从 `.w1mer/tasks/` 生成，是只读视图：\n\
             > 改任务请走 CLI（`set`/`new`/`defer`），不要手改本文件。\n"
        );
        // The archive is a repo from the first init on.
        assert!(tmp.path().join(".w1mer/.git").exists());

        // Repeated init on a clean archive: idempotent, no overwrite.
        run(tmp.path()).unwrap();
        let roadmap2 = std::fs::read_to_string(tmp.path().join(".w1mer/ROADMAP.md")).unwrap();
        assert_eq!(roadmap, roadmap2);

        // An existing non-empty archive is adopted, not refused.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".w1mer")).unwrap();
        std::fs::write(tmp.path().join(".w1mer/ROADMAP.md"), "# legacy archive\n").unwrap();
        run(tmp.path()).unwrap();
        let legacy = std::fs::read_to_string(tmp.path().join(".w1mer/ROADMAP.md")).unwrap();
        assert_eq!(
            legacy, "# legacy archive\n",
            "adoption overwrote the archive"
        );
        // Missing templates were filled in around it.
        assert!(tmp.path().join(".w1mer/schema.yaml").exists());
        assert!(tmp.path().join(".w1mer/.git").exists());

        // An empty existing dir is fine.
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".w1mer")).unwrap();
        run(tmp.path()).unwrap();
    }
}
