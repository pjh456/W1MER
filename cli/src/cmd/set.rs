//! `set` for non-task types: update a document's frontmatter state.

use anyhow::{anyhow, Result};
use std::path::Path;

use super::series::{find_file, valid_state};
use crate::frontmatter;
use crate::schema::Schema;
use crate::wstore;

pub fn run_set(
    cwd: &Path,
    schema: &Schema,
    kind: &str,
    id: &str,
    state: Option<&str>,
) -> Result<()> {
    let tdef = schema.type_def(kind)?;
    let state = state.ok_or_else(|| anyhow!("--state required for non-task types"))?;
    valid_state(tdef, state)?;
    let _guard = crate::state::lock(cwd)?;
    let path = find_file(cwd, tdef, id)?;
    let (mut meta, body) = frontmatter::read(&path)?;
    let old = frontmatter::get(&meta, "state").unwrap_or("-").to_string();
    frontmatter::set(&mut meta, "state", state);
    frontmatter::write(&path, &meta, &body)?;
    let rel = path.strip_prefix(cwd).unwrap_or(&path);
    println!("{}: state -> {state}", rel.display());
    wstore::commit_paths(cwd, &format!("set: {kind} {id} {old}→{state}"), &[path]);
    Ok(())
}
