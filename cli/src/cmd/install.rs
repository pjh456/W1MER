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
}

fn all_hosts() -> [&'static str; 3] {
    ["opencode", "claude-code", "codex"]
}

pub fn pick_bin_dir() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = home {
        for cand in [home.join(".local/bin"), home.join(".opencode/bin")] {
            if dirs.contains(&cand) && cand.is_dir() && is_writable(&cand) {
                return Some(cand);
            }
        }
    }
    dirs.into_iter().find(|d| d.is_dir() && is_writable(d))
}

#[cfg(unix)]
fn is_writable(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(dir)
        .map(|m| m.permissions().mode() & 0o222 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_writable(dir: &Path) -> bool {
    std::fs::metadata(dir).is_ok()
}

pub fn run(args: &InstallArgs) -> Result<()> {
    let hosts: Vec<&str> = if args.host == "all" {
        all_hosts().to_vec()
    } else {
        vec![args.host.as_str()]
    };
    for h in &hosts {
        if !all_hosts().contains(h) {
            bail!(
                "unknown host '{h}'. Known: {} or 'all'",
                all_hosts().join(", ")
            );
        }
    }

    if args.list_only {
        for h in &hosts {
            match host_dir(h) {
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
        let dest =
            host_dir(h).with_context(|| format!("cannot resolve the {h} agent directory"))?;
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
