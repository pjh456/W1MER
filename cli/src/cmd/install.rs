//! `w1mer install`: copy embedded host agents and put this binary on PATH.
//!
//! Because the agent definitions are embedded, installing never depends on the
//! skill directory layout — the same binary works on every migrated machine.

use anyhow::{bail, Context, Result};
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
