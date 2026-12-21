//! `w1mer install`: copy embedded host agents and put this binary on PATH.
//!
//! Because the agent definitions are embedded, installing never depends on the
//! skill directory layout — the same binary works on every migrated machine.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::assets;
use crate::cmd::doctor::host_dir;

pub struct InstallArgs {
    pub host: String,
    pub no_cli: bool,
    pub link: bool,
    pub bin_dir: Option<String>,
    pub list_only: bool,
    /// Explicit agent directory (project-scoped installs).
    pub dir: Option<String>,
    /// Show what would change without writing.
    pub dry_run: bool,
}

fn all_hosts() -> [&'static str; 3] {
    ["opencode", "claude-code", "codex"]
}

/// Hosts that already have a config directory on this machine.
fn detect_hosts() -> Vec<&'static str> {
    let found: Vec<&'static str> = all_hosts()
        .into_iter()
        .filter(|h| {
            host_dir(h)
                .and_then(|d| d.parent().map(|p| p.exists()))
                .unwrap_or(false)
        })
        .collect();
    if found.is_empty() {
        vec!["opencode"]
    } else {
        found
    }
}

pub fn pick_bin_dir() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let home = crate::util::home_dir();
    if let Some(home) = home {
        for cand in [home.join(".local/bin"), home.join(".opencode/bin")] {
            if dirs.contains(&cand) && cand.is_dir() && is_writable(&cand) {
                return Some(cand);
            }
        }
    }
    dirs.into_iter().find(|d| d.is_dir() && is_writable(d))
}

/// Probe writability by actually creating a temp file. Permission bits alone
/// lie on Unix: `/usr/local/bin` is root-owned `0755`, so `0o222` is non-zero
/// even though a normal user cannot write there. `tempfile` tests the real
/// effective permission on every platform.
fn is_writable(dir: &Path) -> bool {
    tempfile::NamedTempFile::new_in(dir).is_ok()
}

pub fn run(args: &InstallArgs) -> Result<()> {
    let hosts: Vec<&str> = match args.host.as_str() {
        "auto" => detect_hosts(),
        "all" => all_hosts().to_vec(),
        other => vec![other],
    };
    for h in &hosts {
        if !all_hosts().contains(h) {
            bail!(
                "unknown host '{h}'. Known: {} or 'all'/'auto'",
                all_hosts().join(", ")
            );
        }
    }
    if args.dir.is_some() && hosts.len() != 1 {
        bail!(
            "--dir requires exactly one host (got: {})",
            hosts.join(", ")
        );
    }

    if args.list_only {
        for h in &hosts {
            let dest = args.dir.clone().map(PathBuf::from).or_else(|| host_dir(h));
            match dest {
                Some(d) => println!("[{h}] {}  <- embedded agent definitions", d.display()),
                None => println!("[{h}] (HOME unset; cannot resolve target)"),
            }
            match mcp_config_path(h) {
                Some(p) => println!("[{h}] {}  <- mcp server config", p.display()),
                None => println!("[{h}] mcp: (HOME unset; cannot resolve config)"),
            }
        }
        if !args.no_cli {
            let target = args
                .bin_dir
                .clone()
                .map(PathBuf::from)
                .or_else(pick_bin_dir);
            match target {
                Some(d) => println!(
                    "[cli] {}  <- current executable",
                    d.join(exe_name()).display()
                ),
                None => println!("[cli] NO WRITABLE PATH DIR"),
            }
        }
        return Ok(());
    }

    for h in &hosts {
        let dest = match &args.dir {
            Some(dir) => PathBuf::from(dir),
            None => {
                host_dir(h).with_context(|| format!("cannot resolve the {h} agent directory"))?
            }
        };
        if args.dry_run {
            let mut changed = 0;
            let mut same = 0;
            for (host, rel, bytes) in assets::HOST_AGENTS {
                if host != h {
                    continue;
                }
                let path = dest.join(rel);
                match std::fs::read(&path) {
                    Ok(existing) if existing == *bytes => same += 1,
                    Ok(_) => {
                        changed += 1;
                        println!("would update {}", path.display());
                    }
                    Err(_) => {
                        changed += 1;
                        println!("would create {}", path.display());
                    }
                }
            }
            println!(
                "would install {changed} agent(s) into {} ({same} unchanged)",
                dest.display()
            );
            register_mcp(h, true)?;
            continue;
        }
        std::fs::create_dir_all(&dest)?;
        let mut n = 0;
        for (host, rel, bytes) in assets::HOST_AGENTS {
            if host != h {
                continue;
            }
            std::fs::write(dest.join(rel), bytes)
                .with_context(|| format!("cannot write {}", dest.join(rel).display()))?;
            n += 1;
        }
        println!("installed {n} agent(s) -> {}", dest.display());
        register_mcp(h, false)?;
    }

    if !args.no_cli {
        let bin_dir = match &args.bin_dir {
            Some(d) => PathBuf::from(d),
            None => pick_bin_dir().ok_or_else(|| {
                anyhow::anyhow!("no writable directory on PATH; run with --bin-dir <dir>")
            })?,
        };
        std::fs::create_dir_all(&bin_dir)?;
        install_self(&bin_dir, args.link)?;
    }
    Ok(())
}

fn exe_name() -> &'static str {
    if cfg!(windows) {
        "w1mer.exe"
    } else {
        "w1mer"
    }
}

// ---------------------------------------------------------------------------
// MCP server registration
// ---------------------------------------------------------------------------

/// Absolute path of the running binary: host PATHs need not include the
/// install location, and a bare `w1mer` would fail to start the MCP server.
fn mcp_exe() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "w1mer".to_string())
}

/// The config file each host reads the `w1mer mcp` server from. claude-code
/// only reads project-scoped MCP config (`.mcp.json` in the project root),
/// so that one is cwd-based; the other two are user-global.
fn mcp_config_path(host: &str) -> Option<PathBuf> {
    match host {
        "opencode" => Some(crate::util::home_dir()?.join(".config/opencode/opencode.json")),
        "claude-code" => Some(std::env::current_dir().ok()?.join(".mcp.json")),
        "codex" => Some(crate::util::home_dir()?.join(".codex/config.toml")),
        _ => None,
    }
}

/// Register the server in the host's config, preserving every existing key
/// (only the `w1mer` entry of the MCP section is added or refreshed).
/// Returns whether the file was written. An unparseable existing config is
/// reported and skipped rather than overwritten: losing the user's config is
/// worse than a missing server entry.
fn register_mcp(host: &str, dry_run: bool) -> Result<bool> {
    let Some(path) = mcp_config_path(host) else {
        eprintln!("[{host}] mcp: HOME unset; cannot resolve the config file");
        return Ok(false);
    };
    match host {
        "opencode" => merge_json_mcp(
            host,
            &path,
            "mcp.servers",
            json!({"type": "local", "command": [mcp_exe(), "mcp"], "enabled": true}),
            dry_run,
        ),
        "claude-code" => merge_json_mcp(
            host,
            &path,
            "mcpServers",
            json!({"type": "stdio", "command": mcp_exe(), "args": ["mcp"]}),
            dry_run,
        ),
        "codex" => merge_toml_mcp(host, &path, dry_run),
        _ => Ok(false),
    }
}

fn merge_json_mcp(
    host: &str,
    path: &Path,
    section: &str,
    entry: Value,
    dry_run: bool,
) -> Result<bool> {
    let existing = std::fs::read_to_string(path);
    let mut root: Value = match &existing {
        Ok(text) => match serde_json::from_str::<Value>(text) {
            Ok(v) if v.is_object() => v,
            _ => {
                eprintln!(
                    "[{host}] mcp: {} is not parseable JSON; left untouched",
                    path.display()
                );
                return Ok(false);
            }
        },
        Err(_) => json!({}),
    };
    let keys: Vec<&str> = section.split('.').collect();
    // One-shot migration: earlier builds registered at the first segment
    // (mcp.w1mer); the entry belongs one level deeper now (mcp.servers.w1mer).
    if keys.len() > 1 {
        if let Some(obj) = root.get_mut(keys[0]).and_then(Value::as_object_mut) {
            obj.remove("w1mer");
        }
    }
    let mut section_value = root.clone();
    for k in &keys {
        section_value = section_value
            .get(*k)
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
    }
    if section_value.get("w1mer") == Some(&entry) {
        println!(
            "[{host}] mcp: 'w1mer' already registered in {}",
            path.display()
        );
        return Ok(false);
    }
    if dry_run {
        println!("[{host}] would register mcp 'w1mer' -> {}", path.display());
        return Ok(true);
    }
    section_value
        .as_object_mut()
        .expect("object")
        .insert("w1mer".to_string(), entry);
    let mut cursor = &mut root;
    for k in &keys {
        cursor = cursor
            .as_object_mut()
            .expect("object")
            .entry((*k).to_string())
            .or_insert_with(|| json!({}));
    }
    *cursor = section_value;
    let text = serde_json::to_string_pretty(&root)? + "\n";
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))?;
    println!("[{host}] registered mcp 'w1mer' -> {}", path.display());
    Ok(true)
}

/// Codex reads TOML, and the crate has no TOML dependency: the
/// `[mcp_servers.w1mer]` section is edited as text (the section is replaced
/// in place, every other line is preserved).
fn merge_toml_mcp(host: &str, path: &Path, dry_run: bool) -> Result<bool> {
    const HEADER: &str = "[mcp_servers.w1mer]";
    let body = [
        format!("command = \"{}\"", mcp_exe()),
        "args = [\"mcp\"]".to_string(),
    ];
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.trim() == HEADER);
    // The section runs until the next table header or the end of the file.
    let end = match start {
        Some(i) => lines[i + 1..]
            .iter()
            .position(|l| l.trim_start().starts_with('['))
            .map(|p| i + 1 + p)
            .unwrap_or(lines.len()),
        None => lines.len(),
    };
    let body_lines: Vec<String> = lines[start.unwrap_or(0)..end]
        .iter()
        .skip(usize::from(start.is_some()))
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let wanted: Vec<String> = body.iter().map(|s| s.to_string()).collect();
    if body_lines == wanted {
        println!(
            "[{host}] mcp: 'w1mer' already registered in {}",
            path.display()
        );
        return Ok(false);
    }
    if dry_run {
        println!("[{host}] would register mcp 'w1mer' -> {}", path.display());
        return Ok(true);
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 4);
    out.extend(
        lines[..start.unwrap_or(lines.len())]
            .iter()
            .map(|l| l.to_string()),
    );
    out.push(HEADER.to_string());
    out.extend(body.iter().map(|s| s.to_string()));
    out.extend(lines[end..].iter().map(|l| l.to_string()));
    let mut rendered = out.join("\n");
    rendered.push('\n');
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, rendered).with_context(|| format!("cannot write {}", path.display()))?;
    println!("[{host}] registered mcp 'w1mer' -> {}", path.display());
    Ok(true)
}

fn install_self(bin_dir: &Path, link: bool) -> Result<()> {
    // `link` is only honored on Unix; Windows always copies.
    #[cfg(not(unix))]
    let _ = link;
    let src = std::env::current_exe().context("cannot resolve the current executable")?;
    let dst = bin_dir.join(exe_name());
    if src == dst {
        println!("CLI already installed at {}", dst.display());
        return Ok(());
    }
    #[cfg(unix)]
    if link {
        let _ = std::fs::remove_file(&dst);
        std::os::unix::fs::symlink(&src, &dst)
            .with_context(|| format!("cannot symlink {}", dst.display()))?;
        println!("linked CLI -> {}", dst.display());
        return Ok(());
    }
    // Copy to a temp file then rename: replacing a running binary in place is
    // not allowed on some platforms.
    let tmp = bin_dir.join(format!(".w1mer.tmp.{}", std::process::id()));
    std::fs::copy(&src, &tmp).with_context(|| format!("cannot copy to {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&tmp)?.permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmp, perms)?;
    }
    std::fs::rename(&tmp, &dst).with_context(|| format!("cannot install {}", dst.display()))?;
    println!("installed CLI -> {}", dst.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_writable_probes_the_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_writable(dir.path()));
        // A path that does not exist cannot host a temp file.
        assert!(!is_writable(&dir.path().join("missing")));
        // The probe leaves no file behind.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn is_writable_rejects_a_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let ro = dir.path().join("readonly");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        // Root bypasses permission bits; only assert where the OS denies us.
        let denied = std::fs::File::create(ro.join("probe")).is_err();
        if denied {
            assert!(!is_writable(&ro));
        }
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}
