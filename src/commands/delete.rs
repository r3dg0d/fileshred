use crate::cli::Cli;
use crate::commands::opts_from;
use crate::config::Config;
use crate::exit_codes;
use crate::fs::{self, DeleteAdvice, StorageClass};
use crate::output::{self, print_json, OutputOpts};
use crate::wipe::{self, OverwriteStatus, WipeResult};
use anyhow::Result;
use serde::Serialize;
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct Flags {
    pub i_understand: bool,
    pub force: bool,
    pub unlink_only: bool,
    pub passes: Option<u32>,
    pub yes: bool,
    pub allow_hardlinked: bool,
}

#[derive(Serialize)]
struct DeleteOut {
    schema_version: u32,
    path: PathBuf,
    inspection: fs::PathInspection,
    /// What fileshred decided to do: overwrite+unlink, unlink, or nothing.
    plan: &'static str,
    result: Option<WipeResult>,
    refused: bool,
    message: String,
    /// Always false: no software overwrite can guarantee physical erasure.
    guaranteed_physical_erasure: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Plan {
    Overwrite,
    Unlink,
}

fn out(
    path: PathBuf,
    insp: fs::PathInspection,
    plan: &'static str,
    result: Option<WipeResult>,
    refused: bool,
    message: String,
) -> DeleteOut {
    DeleteOut {
        schema_version: 2,
        path,
        inspection: insp,
        plan,
        result,
        refused,
        message,
        guaranteed_physical_erasure: false,
    }
}

fn refuse(opts: OutputOpts, d: DeleteOut, code: i32) -> Result<i32> {
    output::warn(opts, &d.message);
    if opts.json {
        print_json(opts, &d)?;
    }
    Ok(code)
}

/// Ask on the terminal. Non-interactive callers must pass --yes.
fn confirm(opts: OutputOpts, prompt: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() || opts.json {
        return Ok(false);
    }
    eprint!("{prompt} Type 'yes' to continue: ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

pub fn run(cli: &Cli, path: PathBuf, f: Flags) -> Result<i32> {
    let opts = opts_from(cli);
    let (cfg, _) = Config::load(cli.config.as_deref())?;
    let passes = f.passes.unwrap_or(cfg.overwrite_passes);
    let insp = fs::inspect_path(&path)?;

    if !insp.exists {
        let m = format!("path does not exist: {}", path.display());
        return refuse(
            opts,
            out(path, insp, "none", None, true, m),
            exit_codes::NOT_FOUND,
        );
    }
    if insp.is_symlink && !f.unlink_only {
        let m = format!(
            "refusing: {} is a symlink. fileshred never follows links; name the target file, or use --unlink-only to remove just the link",
            path.display()
        );
        return refuse(
            opts,
            out(path, insp, "none", None, true, m),
            exit_codes::REFUSED,
        );
    }
    if !insp.is_file && !insp.is_symlink {
        let m =
            "refusing: only regular files are supported (no directories, no recursion)".to_string();
        return refuse(
            opts,
            out(path, insp, "none", None, true, m),
            exit_codes::REFUSED,
        );
    }

    let plan = if f.unlink_only || insp.is_symlink {
        Plan::Unlink
    } else {
        match insp.advice {
            DeleteAdvice::OverwriteMeaningful => Plan::Overwrite,
            DeleteAdvice::NotApplicable => {
                let m = "not applicable".to_string();
                return refuse(
                    opts,
                    out(path, insp, "none", None, true, m),
                    exit_codes::REFUSED,
                );
            }
            _ if f.force => Plan::Overwrite,
            _ if f.i_understand => Plan::Unlink,
            _ => {
                let m = format!(
                    "refusing: overwriting is not meaningful on {:?} storage ({}). Re-run with --i-understand to just unlink, \
                     --force to overwrite anyway, or --unlink-only. See: fileshred explain",
                    insp.storage_class,
                    insp.storage_class.explain()
                );
                return refuse(
                    opts,
                    out(path, insp, "none", None, true, m),
                    exit_codes::REFUSED,
                );
            }
        }
    };
    let plan_name = if plan == Plan::Overwrite {
        "overwrite_then_unlink"
    } else {
        "unlink"
    };

    if !cli.dry_run && !f.yes {
        let what = match plan {
            Plan::Overwrite => format!(
                "Overwrite {} ({} pass(es)) and delete it?",
                path.display(),
                passes
            ),
            Plan::Unlink => format!("Delete {} (no overwrite)?", path.display()),
        };
        if !confirm(opts, &what)? {
            let m =
                "not confirmed: pass --yes, or answer 'yes' at the prompt (nothing was changed)"
                    .to_string();
            return refuse(
                opts,
                out(path, insp, plan_name, None, true, m),
                exit_codes::REFUSED,
            );
        }
    }

    if plan == Plan::Overwrite && !matches!(insp.storage_class, StorageClass::HddTraditional) {
        output::warn(
            opts,
            &format!(
                "overwriting on storage where it is unlikely to be effective: {}",
                insp.storage_class.explain()
            ),
        );
    }
    if cfg.prefer_shred {
        output::human_verbose(opts, "note: prefer_shred is ignored; fileshred always overwrites through a verified file descriptor");
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let c = cancel.clone();
        let _ = ctrlc::set_handler(move || c.store(true, Ordering::SeqCst));
    }
    let result = match plan {
        Plan::Overwrite => wipe::overwrite_and_unlink(
            &path,
            &wipe::Options {
                passes,
                dry_run: cli.dry_run,
                cancel: &cancel,
                allow_hardlinked: f.allow_hardlinked,
            },
        ),
        Plan::Unlink => wipe::unlink_only(&path, cli.dry_run),
    };
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            let m = format!("{e:#}");
            return refuse(
                opts,
                out(path, insp, plan_name, None, true, m),
                exit_codes::REFUSED,
            );
        }
    };

    let (code, message) = match (&result.overwrite, result.unlinked, cli.dry_run) {
        (_, _, true) => (
            exit_codes::SUCCESS,
            "dry-run: nothing was changed".to_string(),
        ),
        (OverwriteStatus::Completed { passes, .. }, true, _) => (
            exit_codes::SUCCESS,
            format!("overwrote {passes} pass(es) and unlinked; physical erasure is NOT guaranteed"),
        ),
        (OverwriteStatus::Skipped { .. }, true, _) => (
            exit_codes::SUCCESS,
            "unlinked without overwriting; data may remain on the device".to_string(),
        ),
        (
            OverwriteStatus::Incomplete {
                passes_completed,
                reason,
            },
            _,
            _,
        ) => {
            let code = if cancel.load(Ordering::SeqCst) {
                exit_codes::INTERRUPTED
            } else {
                exit_codes::INCOMPLETE
            };
            (code, format!("overwrite INCOMPLETE after {passes_completed} full pass(es): {reason}. The file was not unlinked."))
        }
        (OverwriteStatus::Failed { reason }, _, _) => (
            exit_codes::INCOMPLETE,
            format!("overwrite FAILED: {reason}. Nothing was unlinked."),
        ),
        (_, false, _) => (exit_codes::INCOMPLETE, "not unlinked".to_string()),
    };
    let d = out(path, insp, plan_name, Some(result), false, message);
    if opts.json {
        print_json(opts, &d)?;
    } else if !opts.quiet {
        println!("{}", d.message);
        if let Some(r) = &d.result {
            println!("overwrite: {}", serde_json::to_string(&r.overwrite)?);
            println!("unlinked: {}", r.unlinked);
            for n in &r.notes {
                println!("note: {n}");
            }
        }
        println!("guaranteed_physical_erasure: false");
    }
    Ok(code)
}
