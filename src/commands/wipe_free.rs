use crate::cli::Cli;
use crate::commands::opts_from;
use crate::exit_codes;
use crate::fs::{self, StorageClass};
use crate::output::{self, print_json};
use anyhow::{Context, Result};
use serde::Serialize;
use std::fs::{self as stdfs, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Serialize)]
struct WipeFreeOut {
    schema_version: u32,
    path: PathBuf,
    storage_class: StorageClass,
    performed: bool,
    dry_run: bool,
    message: String,
    guaranteed_physical_erasure: bool,
}

pub fn run(cli: &Cli, path: PathBuf, i_understand: bool, force: bool, yes: bool) -> Result<i32> {
    let opts = opts_from(cli);
    let insp = fs::inspect_path(&path)?;
    let ack = i_understand || force;

    if !ack {
        let msg = "refusing wipe-free-space without --i-understand or --force (often ineffective on SSD/CoW)".to_string();
        output::warn(opts, &msg);
        if opts.json {
            print_json(
                opts,
                &WipeFreeOut {
                    schema_version: 2,
                    path,
                    storage_class: insp.storage_class,
                    performed: false,
                    dry_run: cli.dry_run,
                    message: msg,
                    guaranteed_physical_erasure: false,
                },
            )?;
        }
        return Ok(exit_codes::REFUSED);
    }

    output::warn(
        opts,
        "Free-space wiping does NOT securely erase deleted file contents on SSD/CoW/journaled systems.",
    );

    if cli.dry_run {
        let msg = format!(
            "dry-run: would create large temp file(s) under {} until ENOSPC, then remove",
            path.display()
        );
        emit(
            opts,
            &WipeFreeOut {
                schema_version: 2,
                path,
                storage_class: insp.storage_class,
                performed: false,
                dry_run: true,
                message: msg,
                guaranteed_physical_erasure: false,
            },
        )?;
        return Ok(0);
    }

    let target_dir = if insp.is_dir {
        path.clone()
    } else {
        path.parent().unwrap_or(Path::new(".")).to_path_buf()
    };

    if !yes && !confirm_fill(opts, &target_dir)? {
        let msg = "not confirmed: pass --yes, or answer 'yes' at the prompt (nothing was changed)"
            .to_string();
        output::warn(opts, &msg);
        emit(
            opts,
            &WipeFreeOut {
                schema_version: 2,
                path,
                storage_class: insp.storage_class,
                performed: false,
                dry_run: false,
                message: msg,
                guaranteed_physical_erasure: false,
            },
        )?;
        return Ok(exit_codes::REFUSED);
    }

    let cancelled = {
        let _coop = crate::cancel::Cooperative::enter();
        fill_until_full(&target_dir, crate::cancel::flag())?
    };
    if cancelled {
        emit(
            opts,
            &WipeFreeOut {
                schema_version: 2,
                path,
                storage_class: insp.storage_class,
                performed: false,
                dry_run: false,
                message: "cancelled: the fill was stopped and its temp files were removed".into(),
                guaranteed_physical_erasure: false,
            },
        )?;
        return Ok(exit_codes::INTERRUPTED);
    }

    emit(
        opts,
        &WipeFreeOut {
            schema_version: 2,
            path,
            storage_class: insp.storage_class,
            performed: true,
            dry_run: false,
            message:
                "free-space fill completed and temp files removed; physical erasure NOT guaranteed"
                    .into(),
            guaranteed_physical_erasure: false,
        },
    )?;
    Ok(0)
}

/// Fill free space with zero-filled temp files until ENOSPC, then remove
/// them. Returns `Ok(true)` if cancelled (temp files are removed either way).
fn fill_until_full(dir: &Path, cancel: &AtomicBool) -> Result<bool> {
    let mut temps = Vec::new();
    let chunk = vec![0u8; 1024 * 1024]; // 1 MiB zeros
    let mut idx = 0u32;
    let result = (|| -> Result<bool> {
        loop {
            if idx > 10_000 {
                return Ok(false);
            }
            let p = dir.join(format!(".fileshred-freewipe-{idx}.tmp"));
            idx += 1;
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&p)
            {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("create temp"),
            };
            temps.push(p.clone());
            let mut written: u64 = 0;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(true);
                }
                match file.write_all(&chunk) {
                    Ok(()) => written += chunk.len() as u64,
                    Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => {
                        let _ = file.sync_all();
                        return Ok(false);
                    }
                    Err(e) => return Err(e).context("write temp"),
                }
                // soft cap per file 256 MiB then next file
                if written >= 256 * 1024 * 1024 {
                    break;
                }
            }
        }
    })();
    cleanup(&temps);
    result
}

/// Ask on the terminal. Non-interactive callers must pass --yes.
fn confirm_fill(opts: output::OutputOpts, dir: &Path) -> Result<bool> {
    use std::io::{BufRead, IsTerminal};
    if !std::io::stdin().is_terminal() || opts.json {
        return Ok(false);
    }
    eprint!(
        "Fill the free space of the filesystem holding {} with temporary files (removed afterwards)? Type 'yes' to continue: ",
        dir.display()
    );
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

fn cleanup(temps: &[PathBuf]) {
    for p in temps {
        let _ = stdfs::remove_file(p);
    }
}

fn emit(opts: output::OutputOpts, out: &WipeFreeOut) -> Result<()> {
    if opts.json {
        print_json(opts, out)?;
    } else if !opts.quiet {
        println!("{}", out.message);
        println!("guaranteed_physical_erasure: false");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_fill_removes_its_temp_files() {
        let d = tempfile::tempdir().unwrap();
        let c = AtomicBool::new(true);
        assert!(fill_until_full(d.path(), &c).unwrap());
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0);
    }

    #[test]
    fn fill_create_error_is_reported_and_cleaned() {
        let d = tempfile::tempdir().unwrap();
        let c = AtomicBool::new(false);
        assert!(fill_until_full(&d.path().join("missing-dir"), &c).is_err());
    }
}
