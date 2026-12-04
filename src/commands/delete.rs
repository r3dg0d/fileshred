//! `delete`: batch deletion queue.
//!
//! 1. Every named path is inspected on its own (storage class per file).
//! 2. A preview lists every file with its size, storage class, plan and
//!    limitations; blocked files are shown with the reason.
//! 3. One confirmation covers the batch (`--yes` for scripts).
//! 4. Files are processed one at a time. Ctrl+C stops the current overwrite
//!    at the next chunk (that file is reported incomplete and is not
//!    unlinked) and no further file is started.
//! 5. Per-file results and a summary are reported (`--json`: one document).

use crate::cancel;
use crate::cli::Cli;
use crate::commands::opts_from;
use crate::config::{Config, MAX_PASSES};
use crate::exit_codes;
use crate::fs::{self, DeleteAdvice, PathInspection, StorageClass};
use crate::output::{self, print_json, OutputOpts};
use crate::wipe::{self, OverwriteStatus, Pattern, WipeResult};
use anyhow::Result;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub const SCHEMA_VERSION: u32 = 3;

pub struct Flags {
    pub i_understand: bool,
    pub force: bool,
    pub unlink_only: bool,
    pub passes: Option<u32>,
    pub pattern: Option<Pattern>,
    pub yes: bool,
    pub allow_hardlinked: bool,
    pub preview_json: bool,
    pub confirm_token: Option<String>,
    pub progress_jsonl: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    OverwriteThenUnlink,
    Unlink,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Preview only: would be processed.
    Planned,
    DryRun,
    OverwrittenAndUnlinked,
    Unlinked,
    /// Every pass completed but the name could not be removed.
    OverwrittenNotUnlinked,
    OverwriteFailed,
    OverwriteIncomplete,
    Refused,
    NotFound,
    /// Not confirmed, cancelled before it was reached, or token mismatch.
    NotStarted,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::DryRun => "dry_run",
            Self::OverwrittenAndUnlinked => "overwritten_and_unlinked",
            Self::Unlinked => "unlinked",
            Self::OverwrittenNotUnlinked => "overwritten_not_unlinked",
            Self::OverwriteFailed => "overwrite_failed",
            Self::OverwriteIncomplete => "overwrite_incomplete",
            Self::Refused => "refused",
            Self::NotFound => "not_found",
            Self::NotStarted => "not_started",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Blocked {
    /// `not_found`, `symlink`, `directory`, `not_regular`, `mount_point`,
    /// `duplicate`, `hard_links`, `needs_acknowledgement`.
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub index: usize,
    pub path: PathBuf,
    pub size_bytes: Option<u64>,
    pub filesystem_type: Option<String>,
    pub mount_point: Option<String>,
    pub storage_class: StorageClass,
    pub plan: PlanKind,
    pub blocked: Option<Blocked>,
    pub limitations: Vec<String>,
    pub outcome: Outcome,
    pub result: Option<WipeResult>,
    pub message: String,
    pub duration_ms: Option<u64>,
    pub inspection: PathInspection,
}

#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub passes: u32,
    pub pattern: Pattern,
    pub unlink_only: bool,
    pub force: bool,
    pub i_understand: bool,
    pub allow_hardlinked: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FsGroup {
    pub filesystem_type: Option<String>,
    pub mount_point: Option<String>,
    pub storage_class: StorageClass,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub files_total: usize,
    pub actionable: usize,
    pub blocked: usize,
    pub outcomes: BTreeMap<&'static str, usize>,
    /// Sum of sizes of actionable files.
    pub bytes_total: u64,
    /// Bytes written by completed passes (lower bound for partial runs).
    pub bytes_overwritten: u64,
    pub duration_ms: u64,
    pub filesystems: Vec<FsGroup>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BatchDoc {
    pub schema_version: u32,
    pub kind: &'static str,
    /// `preview` (nothing changed) or `result`.
    pub phase: &'static str,
    pub tool_version: &'static str,
    /// Change-detection token over the previewed files and settings.
    pub confirm_token: String,
    pub confirmed: bool,
    pub cancelled: bool,
    pub dry_run: bool,
    /// Always false: no software overwrite can guarantee physical erasure.
    pub guaranteed_physical_erasure: bool,
    pub settings: Settings,
    pub files: Vec<FileEntry>,
    pub summary: Summary,
    /// Storage/encryption guidance, deduplicated across files.
    pub guidance: Vec<String>,
    pub exit_code: i32,
    pub message: String,
}

fn plan_for(
    insp: &PathInspection,
    f: &Flags,
    seen: &mut HashSet<PathBuf>,
) -> (PlanKind, Option<Blocked>) {
    let b = |code, message: String| (PlanKind::None, Some(Blocked { code, message }));
    let p = insp.path.display();
    if let Some(c) = &insp.canonical_path {
        if insp.exists && !seen.insert(c.clone()) {
            return b(
                "duplicate",
                format!("{p} names a file already in this batch"),
            );
        }
    }
    if !insp.exists {
        return b("not_found", format!("path does not exist: {p}"));
    }
    if insp.is_symlink && !f.unlink_only {
        return b(
            "symlink",
            format!("{p} is a symlink; fileshred never follows links. Name the target file, or use --unlink-only to remove just the link"),
        );
    }
    if insp.is_dir {
        return b(
            "directory",
            format!("{p} is a directory; fileshred never deletes recursively"),
        );
    }
    if !insp.is_file && !insp.is_symlink {
        return b("not_regular", format!("{p} is not a regular file"));
    }
    if insp.mount_boundary.is_mount_point {
        return b(
            "mount_point",
            format!("{p} is a mount point of another filesystem; fileshred does not cross mount boundaries"),
        );
    }
    if f.unlink_only || insp.is_symlink {
        return (PlanKind::Unlink, None);
    }
    let plan = match insp.advice {
        DeleteAdvice::OverwriteMeaningful => PlanKind::OverwriteThenUnlink,
        _ if f.force => PlanKind::OverwriteThenUnlink,
        _ if f.i_understand => PlanKind::Unlink,
        _ => {
            return b(
                "needs_acknowledgement",
                format!(
                    "overwriting is not meaningful on {} storage ({}) Re-run with --i-understand to just unlink, --force to overwrite anyway, or --unlink-only. See: fileshred explain",
                    class_name(insp.storage_class),
                    insp.storage_class.explain()
                ),
            )
        }
    };
    if plan == PlanKind::OverwriteThenUnlink
        && insp.hard_links.is_some_and(|n| n > 1)
        && !f.allow_hardlinked
    {
        return b(
            "hard_links",
            format!(
                "{p} has {} hard links; overwriting would destroy the data under the other names too. Remove the other links first, pass --allow-hardlinked, or use --unlink-only",
                insp.hard_links.unwrap_or(0)
            ),
        );
    }
    (plan, None)
}

pub fn class_name(c: StorageClass) -> &'static str {
    match c {
        StorageClass::HddTraditional => "hdd-traditional",
        StorageClass::SsdFlash => "ssd-flash",
        StorageClass::CowFilesystem => "cow-filesystem",
        StorageClass::NetworkOrVirtual => "network-or-virtual",
        StorageClass::Unknown => "unknown",
    }
}

/// FNV-1a over everything the user confirmed. Detects changes between a
/// GUI preview and execution; it is not an authentication mechanism.
pub fn token(files: &[FileEntry], s: &Settings) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut h: u64 = 0xcbf29ce484222325;
    let mut eat = |b: &[u8]| {
        for x in b {
            h ^= *x as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    };
    eat(format!(
        "{}|{:?}|{}|{}|{}|{}",
        s.passes, s.pattern, s.unlink_only, s.force, s.i_understand, s.allow_hardlinked
    )
    .as_bytes());
    for f in files {
        eat(f.path.as_os_str().as_bytes());
        let id = f.inspection.identity;
        eat(format!(
            "{:?}|{:?}|{:?}|{}|{:?}",
            id.map(|i| (i.dev, i.ino)),
            f.size_bytes,
            f.inspection.hard_links,
            f.inspection.ctime_ns,
            f.plan
        )
        .as_bytes());
    }
    format!("{h:016x}")
}

fn human_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn plan_text(p: PlanKind, s: &Settings) -> String {
    match p {
        PlanKind::OverwriteThenUnlink => format!(
            "overwrite ({} pass(es), pattern {}) then unlink",
            s.passes,
            s.pattern.as_str()
        ),
        PlanKind::Unlink => "unlink only (no overwrite; data may remain on the device)".into(),
        PlanKind::None => "skip".into(),
    }
}

fn print_preview(files: &[FileEntry], s: &Settings, guidance: &[String]) {
    let actionable = files.iter().filter(|f| f.blocked.is_none()).count();
    println!(
        "Preview: {} file(s), {} to process, {} blocked{}",
        files.len(),
        actionable,
        files.len() - actionable,
        if s.dry_run { " (dry-run)" } else { "" }
    );
    println!("No software overwrite guarantees physical erasure; fileshred never claims it.");
    for f in files {
        println!();
        println!(
            "[{}] {}  ({}, {} on {}, {})",
            f.index + 1,
            f.path.display(),
            f.size_bytes.map(human_size).unwrap_or_else(|| "-".into()),
            f.filesystem_type.as_deref().unwrap_or("unknown fs"),
            f.mount_point.as_deref().unwrap_or("?"),
            class_name(f.storage_class)
        );
        match &f.blocked {
            Some(b) => println!("    BLOCKED ({}): {}", b.code, b.message),
            None => println!("    plan: {}", plan_text(f.plan, s)),
        }
        if f.blocked.is_none() {
            for l in f.limitations.iter().skip(1) {
                println!("    - {l}");
            }
        }
    }
    if !guidance.is_empty() {
        println!();
        println!("Guidance:");
        for g in guidance {
            println!("  - {g}");
        }
    }
    println!();
}

/// Ask once on the terminal. Non-interactive callers must pass --yes.
fn confirm(opts: OutputOpts, n: usize, overwrite: usize) -> Result<bool> {
    if !std::io::stdin().is_terminal() || opts.json {
        return Ok(false);
    }
    eprint!(
        "Delete {n} file(s) as listed above ({overwrite} with overwrite)? Type 'yes' to continue: "
    );
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

fn progress(enabled: bool, v: serde_json::Value) {
    if enabled {
        let mut e = std::io::stderr().lock();
        let _ = writeln!(e, "{v}");
        let _ = e.flush();
    }
}

fn exit_code_for(files: &[FileEntry], cancelled: bool) -> i32 {
    if cancelled {
        return exit_codes::INTERRUPTED;
    }
    let has = |o: Outcome| files.iter().any(|f| f.outcome == o);
    if has(Outcome::OverwriteFailed)
        || has(Outcome::OverwriteIncomplete)
        || has(Outcome::OverwrittenNotUnlinked)
    {
        exit_codes::INCOMPLETE
    } else if has(Outcome::Refused) || has(Outcome::NotStarted) {
        exit_codes::REFUSED
    } else if has(Outcome::NotFound) {
        exit_codes::NOT_FOUND
    } else {
        exit_codes::SUCCESS
    }
}

fn summarize(files: &[FileEntry], duration_ms: u64) -> Summary {
    let mut outcomes = BTreeMap::new();
    let mut groups: Vec<FsGroup> = Vec::new();
    let mut bytes_total = 0;
    let mut bytes_overwritten = 0;
    for f in files {
        *outcomes.entry(f.outcome.as_str()).or_insert(0) += 1;
        if f.blocked.is_some() {
            continue;
        }
        let size = f.size_bytes.unwrap_or(0);
        bytes_total += size;
        match f.result.as_ref().map(|r| &r.overwrite) {
            Some(OverwriteStatus::Completed {
                passes,
                bytes_per_pass,
            }) => bytes_overwritten += *passes as u64 * bytes_per_pass,
            Some(OverwriteStatus::Incomplete {
                passes_completed, ..
            }) => bytes_overwritten += *passes_completed as u64 * size,
            _ => {}
        }
        match groups
            .iter_mut()
            .find(|g| g.mount_point == f.mount_point && g.filesystem_type == f.filesystem_type)
        {
            Some(g) => {
                g.files += 1;
                g.bytes += size;
            }
            None => groups.push(FsGroup {
                filesystem_type: f.filesystem_type.clone(),
                mount_point: f.mount_point.clone(),
                storage_class: f.storage_class,
                files: 1,
                bytes: size,
            }),
        }
    }
    Summary {
        files_total: files.len(),
        actionable: files.iter().filter(|f| f.blocked.is_none()).count(),
        blocked: files.iter().filter(|f| f.blocked.is_some()).count(),
        outcomes,
        bytes_total,
        bytes_overwritten,
        duration_ms,
        filesystems: groups,
    }
}

fn outcome_of(r: &WipeResult, dry_run: bool) -> (Outcome, String) {
    match (&r.overwrite, r.unlinked) {
        _ if dry_run => (Outcome::DryRun, "dry-run: nothing was changed".into()),
        (OverwriteStatus::Completed { passes, .. }, true) => (
            Outcome::OverwrittenAndUnlinked,
            format!("overwrote {passes} pass(es) and unlinked; physical erasure is NOT guaranteed"),
        ),
        (OverwriteStatus::Completed { .. }, false) => (
            Outcome::OverwrittenNotUnlinked,
            format!(
                "overwrite completed but unlink FAILED: {}. The name still exists (with overwritten content).",
                r.unlink_error.as_deref().unwrap_or("unknown error")
            ),
        ),
        (OverwriteStatus::Skipped { .. }, true) => (
            Outcome::Unlinked,
            "unlinked without overwriting; data may remain on the device".into(),
        ),
        (OverwriteStatus::Skipped { reason }, false) => (Outcome::NotStarted, reason.clone()),
        (
            OverwriteStatus::Incomplete {
                passes_completed,
                reason,
            },
            _,
        ) => (
            Outcome::OverwriteIncomplete,
            format!("overwrite INCOMPLETE after {passes_completed} full pass(es): {reason}. The file was not unlinked."),
        ),
        (OverwriteStatus::Failed { reason }, _) => (
            Outcome::OverwriteFailed,
            format!("overwrite FAILED: {reason}. Nothing was unlinked."),
        ),
    }
}

pub struct Batch {
    pub files: Vec<FileEntry>,
    pub settings: Settings,
    pub guidance: Vec<String>,
}

/// Inspect and plan every path. Changes nothing.
pub fn prepare(paths: &[PathBuf], f: &Flags, settings: Settings) -> Batch {
    let mut seen = HashSet::new();
    let mut guidance: Vec<String> = Vec::new();
    let probe = fs::detect::Probe::live();
    let files = paths
        .iter()
        .enumerate()
        .map(|(index, p)| {
            let insp = fs::detect::inspect_with(&probe, p);
            let (plan, blocked) = plan_for(&insp, f, &mut seen);
            if insp.exists {
                for g in &insp.guidance {
                    if !guidance.contains(g) {
                        guidance.push(g.clone());
                    }
                }
            }
            let outcome = match &blocked {
                Some(b) if b.code == "not_found" => Outcome::NotFound,
                Some(_) => Outcome::Refused,
                None => Outcome::Planned,
            };
            let message = blocked
                .as_ref()
                .map(|b| b.message.clone())
                .unwrap_or_else(|| plan_text(plan, &settings));
            FileEntry {
                index,
                path: p.clone(),
                size_bytes: insp.size_bytes,
                filesystem_type: insp.filesystem_type.clone(),
                mount_point: insp.mount_point.clone(),
                storage_class: insp.storage_class,
                plan,
                blocked,
                limitations: insp.limitations.clone(),
                outcome,
                result: None,
                message,
                duration_ms: None,
                inspection: insp,
            }
        })
        .collect();
    Batch {
        files,
        settings,
        guidance,
    }
}

fn changed_since_preview(i: &PathInspection) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(&i.path) {
        Ok(m) => {
            let ctime = m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128;
            i.identity.map(|x| (x.dev, x.ino)) != Some((m.dev(), m.ino())) || ctime != i.ctime_ns
        }
        Err(_) => true,
    }
}

/// Process the actionable files in order. Stops starting new files once
/// `cancel` is set. `progress_jsonl` emits events on stderr.
pub fn execute(batch: &mut Batch, cancel: &std::sync::atomic::AtomicBool, progress_jsonl: bool) {
    let s = &batch.settings;
    for f in batch.files.iter_mut().filter(|f| f.blocked.is_none()) {
        if cancel.load(Ordering::SeqCst) {
            f.outcome = Outcome::NotStarted;
            f.message = "not started: the batch was cancelled".into();
            continue;
        }
        progress(
            progress_jsonl,
            serde_json::json!({"event": "file_started", "index": f.index, "path": f.path,
                "plan": f.plan, "size_bytes": f.size_bytes}),
        );
        let t0 = Instant::now();
        let expect = f.inspection.identity.map(|i| (i.dev, i.ino));
        // Inode numbers can be reused; ctime also changes on any write,
        // rename or permission change, so compare it as well.
        if !s.dry_run && changed_since_preview(&f.inspection) {
            f.outcome = Outcome::Refused;
            f.message = format!(
                "{} changed since the preview; not touching it",
                f.path.display()
            );
            continue;
        }
        let idx = f.index;
        let passes = s.passes;
        let on_pass = move |n: u32| {
            progress(
                progress_jsonl,
                serde_json::json!({"event": "pass_completed", "index": idx, "pass": n, "passes": passes}),
            )
        };
        let r = match f.plan {
            PlanKind::OverwriteThenUnlink => wipe::overwrite_and_unlink(
                &f.path,
                &wipe::Options {
                    passes: s.passes,
                    pattern: s.pattern,
                    expect,
                    on_pass: Some(&on_pass),
                    dry_run: s.dry_run,
                    cancel,
                    allow_hardlinked: s.allow_hardlinked,
                },
            ),
            PlanKind::Unlink => wipe::unlink_only_checked(&f.path, s.dry_run, expect),
            PlanKind::None => continue,
        };
        f.duration_ms = Some(t0.elapsed().as_millis() as u64);
        match r {
            Ok(r) => {
                let (o, m) = outcome_of(&r, s.dry_run);
                f.outcome = o;
                f.message = m;
                f.result = Some(r);
            }
            Err(e) => {
                f.outcome = Outcome::Refused;
                f.message = format!("{e:#}");
            }
        }
        progress(
            progress_jsonl,
            serde_json::json!({"event": "file_finished", "index": f.index, "outcome": f.outcome}),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    opts: OutputOpts,
    batch: Batch,
    phase: &'static str,
    confirmed: bool,
    cancelled: bool,
    tok: String,
    started: Instant,
    message: String,
    force_code: Option<i32>,
) -> Result<i32> {
    let code = force_code.unwrap_or_else(|| exit_code_for(&batch.files, cancelled));
    let summary = summarize(&batch.files, started.elapsed().as_millis() as u64);
    let doc = BatchDoc {
        schema_version: SCHEMA_VERSION,
        kind: "fileshred.delete",
        phase,
        tool_version: env!("CARGO_PKG_VERSION"),
        confirm_token: tok,
        confirmed,
        cancelled,
        dry_run: batch.settings.dry_run,
        guaranteed_physical_erasure: false,
        settings: batch.settings,
        files: batch.files,
        summary,
        guidance: batch.guidance,
        exit_code: code,
        message,
    };
    if opts.json {
        print_json(opts, &doc)?;
    } else if !opts.quiet && phase == "result" {
        if doc.summary.actionable > 0 && (confirmed || doc.dry_run) {
            println!("Results:");
            for f in &doc.files {
                println!(
                    "[{}] {}: {} — {}",
                    f.index + 1,
                    f.path.display(),
                    f.outcome.as_str(),
                    f.message
                );
                if let Some(r) = &f.result {
                    for n in &r.notes {
                        println!("    note: {n}");
                    }
                }
            }
            println!();
        }
        let s = &doc.summary;
        println!(
            "Summary: {} file(s); {}; {} overwritten in completed passes; {} ms",
            s.files_total,
            s.outcomes
                .iter()
                .map(|(k, v)| format!("{v} {k}"))
                .collect::<Vec<_>>()
                .join(", "),
            human_size(s.bytes_overwritten),
            s.duration_ms
        );
        if !doc.message.is_empty() {
            println!("{}", doc.message);
        }
        println!("guaranteed_physical_erasure: false");
    }
    Ok(code)
}

pub fn run(cli: &Cli, paths: Vec<PathBuf>, f: Flags) -> Result<i32> {
    let started = Instant::now();
    let opts = opts_from(cli);
    let loaded = Config::load(cli.config.as_deref())?;
    let cfg = loaded.config;
    let passes = f.passes.unwrap_or(cfg.hdd_overwrite.passes);
    if passes == 0 || passes > MAX_PASSES {
        eprintln!("error: --passes must be between 1 and {MAX_PASSES}");
        return Ok(exit_codes::USAGE_ERROR);
    }
    if paths.len() > cfg.max_batch_files {
        eprintln!(
            "error: {} paths given but max_batch_files is {}; nothing was changed. Split the batch or raise max_batch_files in the config.",
            paths.len(),
            cfg.max_batch_files
        );
        return Ok(exit_codes::USAGE_ERROR);
    }
    let settings = Settings {
        passes,
        pattern: f.pattern.unwrap_or(cfg.hdd_overwrite.pattern),
        unlink_only: f.unlink_only,
        force: f.force,
        i_understand: f.i_understand,
        allow_hardlinked: f.allow_hardlinked,
        dry_run: cli.dry_run,
    };
    let mut batch = prepare(&paths, &f, settings);
    let tok = token(&batch.files, &batch.settings);

    if f.preview_json {
        let json = OutputOpts { json: true, ..opts };
        return finish(
            json,
            batch,
            "preview",
            false,
            false,
            tok,
            started,
            "preview only: nothing was changed".into(),
            Some(exit_codes::SUCCESS),
        );
    }
    if !opts.json && !opts.quiet {
        print_preview(&batch.files, &batch.settings, &batch.guidance);
    }
    for b in batch.files.iter().filter_map(|x| x.blocked.as_ref()) {
        output::warn(opts, &b.message);
    }
    let actionable = batch.files.iter().filter(|x| x.blocked.is_none()).count();
    if actionable == 0 {
        let m = "nothing to do: every path was blocked (nothing was changed)".to_string();
        return finish(opts, batch, "result", false, false, tok, started, m, None);
    }
    if let Some(t) = &f.confirm_token {
        if *t != tok {
            for x in batch.files.iter_mut().filter(|x| x.blocked.is_none()) {
                x.outcome = Outcome::NotStarted;
                x.message = "not started: files changed since the preview".into();
            }
            let m = "confirm token mismatch: the files or settings changed since the preview; nothing was changed. Preview again.".to_string();
            output::warn(opts, &m);
            return finish(opts, batch, "result", false, false, tok, started, m, None);
        }
    }
    let overwrite_n = batch
        .files
        .iter()
        .filter(|x| x.blocked.is_none() && x.plan == PlanKind::OverwriteThenUnlink)
        .count();
    let confirmed = cli.dry_run || f.yes || confirm(opts, actionable, overwrite_n)?;
    if !confirmed {
        for x in batch.files.iter_mut().filter(|x| x.blocked.is_none()) {
            x.outcome = Outcome::NotStarted;
            x.message = "not started: not confirmed".into();
        }
        let m = "not confirmed: pass --yes, or answer 'yes' at the prompt (nothing was changed)"
            .to_string();
        output::warn(opts, &m);
        return finish(opts, batch, "result", false, false, tok, started, m, None);
    }
    for x in batch
        .files
        .iter()
        .filter(|x| x.blocked.is_none() && x.plan == PlanKind::OverwriteThenUnlink)
    {
        if x.storage_class != StorageClass::HddTraditional && !cli.dry_run {
            output::warn(
                opts,
                &format!(
                    "{}: overwriting on {} storage, where it is unlikely to be effective",
                    x.path.display(),
                    class_name(x.storage_class)
                ),
            );
        }
    }

    let cancelled = {
        let _coop = cancel::Cooperative::enter();
        execute(&mut batch, cancel::flag(), f.progress_jsonl);
        cancel::is_cancelled()
    };
    progress(
        f.progress_jsonl,
        serde_json::json!({"event": "batch_finished", "cancelled": cancelled}),
    );
    let m = if cancelled {
        "cancelled: stopped at a safe point; files not reached were not touched".to_string()
    } else if cli.dry_run {
        "dry-run: nothing was changed".to_string()
    } else {
        String::new()
    };
    finish(
        opts, batch, "result", true, cancelled, tok, started, m, None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn flags() -> Flags {
        Flags {
            i_understand: false,
            force: true,
            unlink_only: false,
            passes: None,
            pattern: None,
            yes: true,
            allow_hardlinked: false,
            preview_json: false,
            confirm_token: None,
            progress_jsonl: false,
        }
    }

    fn settings() -> Settings {
        Settings {
            passes: 1,
            pattern: Pattern::Zeros,
            unlink_only: false,
            force: true,
            i_understand: false,
            allow_hardlinked: false,
            dry_run: false,
        }
    }

    #[test]
    fn plans_block_bad_entries_and_duplicates() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        std::fs::write(&a, b"x").unwrap();
        let dup = d.path().join("./a");
        let link = d.path().join("l");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let hl = d.path().join("h");
        std::fs::write(&hl, b"y").unwrap();
        std::fs::hard_link(&hl, d.path().join("h2")).unwrap();
        let paths = vec![
            a.clone(),
            dup,
            link,
            d.path().to_path_buf(),
            d.path().join("missing"),
            hl,
        ];
        let b = prepare(&paths, &flags(), settings());
        let codes: Vec<_> = b
            .files
            .iter()
            .map(|f| f.blocked.as_ref().map(|b| b.code))
            .collect();
        assert_eq!(
            codes,
            vec![
                None,
                Some("duplicate"),
                Some("symlink"),
                Some("directory"),
                Some("not_found"),
                Some("hard_links")
            ]
        );
        assert_eq!(b.files[0].plan, PlanKind::OverwriteThenUnlink);
        assert_eq!(b.files[4].outcome, Outcome::NotFound);
    }

    #[test]
    fn without_ack_non_hdd_is_blocked_and_with_ack_unlinks() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        std::fs::write(&a, b"x").unwrap();
        let mut f = flags();
        f.force = false;
        let b = prepare(std::slice::from_ref(&a), &f, settings());
        if b.files[0].inspection.advice != DeleteAdvice::OverwriteMeaningful {
            assert_eq!(
                b.files[0].blocked.as_ref().unwrap().code,
                "needs_acknowledgement"
            );
            f.i_understand = true;
            let b = prepare(&[a], &f, settings());
            assert_eq!(b.files[0].plan, PlanKind::Unlink);
        }
    }

    #[test]
    fn cancellation_between_files_leaves_the_rest_untouched() {
        let d = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..3)
            .map(|i| {
                let p = d.path().join(format!("f{i}"));
                std::fs::write(&p, vec![5u8; 2048]).unwrap();
                p
            })
            .collect();
        let mut b = prepare(&paths, &flags(), settings());
        // Cancel as soon as the first file's single pass completes: the
        // first file finishes (its pass is done), the others never start.
        let cancel = AtomicBool::new(false);
        let mut first = b.files.remove(0);
        let mut one = Batch {
            files: vec![first.clone()],
            settings: settings(),
            guidance: vec![],
        };
        execute(&mut one, &cancel, false);
        first = one.files.remove(0);
        assert_eq!(first.outcome, Outcome::OverwrittenAndUnlinked);
        cancel.store(true, Ordering::SeqCst);
        execute(&mut b, &cancel, false);
        assert!(b.files.iter().all(|f| f.outcome == Outcome::NotStarted));
        assert!(!paths[0].exists());
        assert!(paths[1].exists() && paths[2].exists());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), vec![5u8; 2048]);
        let mut all = vec![first];
        all.extend(b.files);
        assert_eq!(exit_code_for(&all, true), exit_codes::INTERRUPTED);
        let s = summarize(&all, 0);
        assert_eq!(s.outcomes["not_started"], 2);
        assert_eq!(s.bytes_overwritten, 2048);
    }

    #[test]
    fn file_replaced_after_preview_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        std::fs::write(&a, b"previewed").unwrap();
        let mut b = prepare(std::slice::from_ref(&a), &flags(), settings());
        // Replace the file (the old inode is freed, so its number may be reused).
        std::fs::remove_file(&a).unwrap();
        std::fs::write(&a, b"new file, same name").unwrap();
        execute(&mut b, &AtomicBool::new(false), false);
        assert_eq!(
            b.files[0].outcome,
            Outcome::Refused,
            "{}",
            b.files[0].message
        );
        assert_eq!(std::fs::read(&a).unwrap(), b"new file, same name");
    }

    #[test]
    fn token_changes_with_content_metadata() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        std::fs::write(&a, b"one").unwrap();
        let t1 = token(
            &prepare(std::slice::from_ref(&a), &flags(), settings()).files,
            &settings(),
        );
        let t1b = token(
            &prepare(std::slice::from_ref(&a), &flags(), settings()).files,
            &settings(),
        );
        assert_eq!(t1, t1b);
        std::fs::write(&a, b"two!").unwrap();
        let t2 = token(
            &prepare(std::slice::from_ref(&a), &flags(), settings()).files,
            &settings(),
        );
        assert_ne!(t1, t2);
        let mut s = settings();
        s.passes = 2;
        assert_ne!(t2, token(&prepare(&[a], &flags(), settings()).files, &s));
    }

    #[test]
    fn exit_code_precedence() {
        let d = tempfile::tempdir().unwrap();
        let mk = |o| {
            let mut e = prepare(&[d.path().join("x")], &flags(), settings())
                .files
                .remove(0);
            e.outcome = o;
            e
        };
        assert_eq!(exit_code_for(&[mk(Outcome::Unlinked)], false), 0);
        assert_eq!(exit_code_for(&[mk(Outcome::NotFound)], false), 5);
        assert_eq!(
            exit_code_for(&[mk(Outcome::NotFound), mk(Outcome::Refused)], false),
            3
        );
        assert_eq!(
            exit_code_for(&[mk(Outcome::Refused), mk(Outcome::OverwriteFailed)], false),
            6
        );
        assert_eq!(
            exit_code_for(&[mk(Outcome::OverwrittenNotUnlinked)], false),
            6
        );
    }
}
