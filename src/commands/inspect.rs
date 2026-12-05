//! `inspect`: storage capability findings for one path, as
//! `privsec.report/v1` with `--json`.

use crate::cli::Cli;
use crate::commands::delete::class_name;
use crate::commands::opts_from;
use crate::exit_codes;
use crate::fs::detect::{Detection, Medium, PathInspection};
use crate::fs::{self, DeleteAdvice, StorageClass};
use crate::output::print_json;
use crate::report::{
    Clock, Confidence, Finding, Report, ReportError, Severity, State, Status, REPORT_SCHEMA,
};
use anyhow::Result;
use std::path::PathBuf;

const LIMITATIONS: &[&str] = &[
    "Read-only, unprivileged inspection of mount tables and sysfs; snapshots, journals and device internals cannot be enumerated without privileges.",
    "Hardware (OPAL/SED) encryption and ZFS native encryption are not detected.",
    "Whether a periodic fstrim runs is not checked.",
    "No storage stack lets fileshred guarantee physical erasure; findings describe limits, not guarantees.",
];

pub fn findings(i: &PathInspection) -> Vec<Finding> {
    use Confidence::{High, Low};
    let med = Confidence::Medium;
    use Severity::*;
    use Status::*;
    let mut v = Vec::new();
    let s = &i.storage;

    match &i.mount {
        Some(m) => {
            let conf = if m.match_method == fs::mountinfo::MatchMethod::Device {
                High
            } else {
                med
            };
            v.push(
                Finding::new(
                    "storage.filesystem",
                    format!(
                        "Filesystem {} mounted at {}",
                        m.fs_type,
                        m.mount_point.display()
                    ),
                    Informational,
                    Observed,
                    conf,
                )
                .evidence(
                    m.source_of_truth,
                    format!(
                        "fstype={} source={} options={} match={:?}",
                        m.fs_type,
                        m.source,
                        m.options.join(","),
                        m.match_method
                    ),
                ),
            );
        }
        None => v.push(Finding::unavailable(
            "storage.filesystem",
            "Filesystem could not be determined",
            "no matching entry in /proc/self/mountinfo (or findmnt fallback)",
        )),
    }

    let stack_ev = s
        .block_stack
        .as_ref()
        .map(|b| {
            b.layers
                .iter()
                .map(|l| match &l.detail {
                    Some(d) => format!("{}({:?}:{d})", l.name, l.kind),
                    None => format!("{}({:?})", l.name, l.kind),
                })
                .collect::<Vec<_>>()
                .join(" -> ")
        })
        .unwrap_or_default();
    match s.medium {
        Medium::Hdd => v.push(
            Finding::new(
                "storage.medium",
                "Rotational disk (HDD)",
                Informational,
                Observed,
                High,
            )
            .evidence("sysfs queue/rotational", stack_ev.clone())
            .limitation(
                "Remapped sectors and earlier copies are out of reach of a file overwrite.",
            ),
        ),
        Medium::Ssd | Medium::Mixed => v.push(
            Finding::new(
                "storage.medium",
                if s.medium == Medium::Mixed {
                    "Device stack includes flash storage (mixed with rotational)"
                } else {
                    "Flash storage (SSD/NVMe): overwrite cannot guarantee erasure"
                },
                AttentionRecommended,
                Observed,
                High,
            )
            .evidence("sysfs queue/rotational", stack_ev.clone())
            .limitation(
                "Wear-leveling remaps writes; old physical pages are not addressable from the OS.",
            )
            .hint("Rely on full-disk encryption and key destruction rather than file overwrite."),
        ),
        Medium::NotBlockBacked => v.push(
            Finding::new(
                "storage.medium",
                "Not backed by a local block device",
                Informational,
                Observed,
                med,
            )
            .evidence("mountinfo", i.filesystem_type.clone().unwrap_or_default()),
        ),
        Medium::Unknown => v.push(Finding::unavailable(
            "storage.medium",
            "Could not determine whether the storage is rotational or flash",
            "no sysfs block device found for this mount",
        )),
    }

    if s.copy_on_write {
        v.push(
            Finding::new(
                "storage.cow",
                format!(
                    "{} writes out of place (copy-on-write/log-structured)",
                    i.filesystem_type.as_deref().unwrap_or("filesystem")
                ),
                AttentionRecommended,
                Observed,
                High,
            )
            .evidence(
                "mountinfo fstype",
                i.filesystem_type.clone().unwrap_or_default(),
            )
            .limitation("Old extents remain until reused; overwriting a path does not reach them."),
        );
    }
    if s.snapshots.possible {
        let mut f = Finding::new(
            "storage.snapshots",
            match &s.snapshots.snapshot_dir {
                Some(d) => format!("Snapshot directory present: {}", d.display()),
                None => "Filesystem supports snapshots that can retain old data".into(),
            },
            AttentionRecommended,
            if s.snapshots.snapshot_dir.is_some() { Observed } else { Unverified },
            if s.snapshots.snapshot_dir.is_some() { High } else { Low },
        )
        .limitation("Snapshots are not enumerated without privileges; absence of a snapshot directory does not mean there are no snapshots.")
        .hint("Remove or expire snapshots that contain the file with your snapshot tool.");
        if let Some(n) = s.snapshots.snapshot_entries {
            f = f.evidence("snapshot directory", format!("{n} entries"));
        }
        v.push(f);
    }

    match s.encryption.block_layer {
        Detection::Detected => v.push(
            Finding::new(
                "storage.encryption",
                format!(
                    "Block-layer encryption detected ({})",
                    s.encryption
                        .block_layer_type
                        .as_deref()
                        .unwrap_or("dm-crypt")
                ),
                Informational,
                Observed,
                High,
            )
            .evidence("sysfs dm/uuid", stack_ev.clone()),
        ),
        Detection::NotDetected => v.push(
            Finding::new(
                "storage.encryption",
                "No dm-crypt layer below this filesystem",
                if matches!(s.medium, Medium::Ssd | Medium::Mixed) {
                    AttentionRecommended
                } else {
                    Informational
                },
                Observed,
                med,
            )
            .evidence("sysfs block stack", stack_ev.clone())
            .limitation("Hardware self-encrypting drives are not detected."),
        ),
        Detection::Unknown => v.push(Finding::unavailable(
            "storage.encryption",
            "Block-layer encryption could not be determined",
            "no block device stack available for this mount",
        )),
    }
    if s.encryption.file_level == Detection::Detected {
        v.push(
            Finding::new(
                "storage.file_encryption",
                format!(
                    "File-level encryption: {}",
                    s.encryption
                        .file_level_type
                        .as_deref()
                        .unwrap_or("detected")
                ),
                Informational,
                Observed,
                High,
            )
            .evidence("statx / fstype", "encrypted"),
        );
    }

    let discard_obs = format!(
        "mount option: {}; device accepts discard: {}",
        s.discard.mount_option.as_deref().unwrap_or("none"),
        s.discard
            .device_supported
            .map(|b| b.to_string())
            .unwrap_or_else(|| "unknown".into())
    );
    v.push(
        Finding::new(
            "storage.discard",
            match s.discard.mount_option.as_deref() {
                Some("nodiscard") | None => "Online discard (TRIM on delete) is not enabled",
                Some(_) => "Online discard (TRIM on delete) is enabled",
            },
            Informational,
            if i.mount.is_some() { Observed } else { Unavailable },
            High,
        )
        .evidence("mount options / sysfs", discard_obs)
        .limitation("TRIM tells the drive blocks are free; when they are physically erased is firmware-dependent."),
    );

    let j = &s.journal;
    if j.mode == "unknown" {
        v.push(Finding::unavailable(
            "storage.journal",
            "Journaling mode not determinable",
            j.source.clone(),
        ));
    } else {
        v.push(
            Finding::new(
                "storage.journal",
                format!("Journaling mode: {}", j.mode),
                if j.mode == "journal" {
                    AttentionRecommended
                } else {
                    Informational
                },
                if j.confident { Observed } else { Unverified },
                if j.confident { High } else { med },
            )
            .evidence(j.source.clone(), j.mode.clone()),
        );
    }
    if s.network {
        v.push(
            Finding::new(
                "storage.network",
                "Network or FUSE filesystem",
                AttentionRecommended,
                Observed,
                High,
            )
            .evidence(
                "mountinfo fstype",
                i.filesystem_type.clone().unwrap_or_default(),
            )
            .hint("Server-side snapshots and backups are outside fileshred's reach."),
        );
    }
    if s.volatile {
        v.push(
            Finding::new(
                "storage.volatile",
                "RAM-backed filesystem (tmpfs/ramfs)",
                Informational,
                Observed,
                High,
            )
            .evidence(
                "mountinfo fstype",
                i.filesystem_type.clone().unwrap_or_default(),
            )
            .limitation("Pages may have been written to swap."),
        );
    }
    if s.layered {
        v.push(
            Finding::new(
                "storage.overlay",
                "Layered (overlay) filesystem",
                AttentionRecommended,
                Observed,
                High,
            )
            .limitation("Lower layers keep the original file."),
        );
    }
    let b = &i.mount_boundary;
    if b.is_mount_point || b.crosses_filesystem || b.resolved_through_symlink {
        v.push(
            Finding::new(
                "storage.mount_boundary",
                if b.is_mount_point {
                    "Path is itself a mount point"
                } else if b.crosses_filesystem {
                    "Path crosses into another filesystem through a symlinked directory"
                } else {
                    "Path resolves through a symlinked directory"
                },
                if b.is_mount_point || b.crosses_filesystem {
                    AttentionRecommended
                } else {
                    Informational
                },
                Observed,
                High,
            )
            .evidence(
                "stat / mountinfo",
                format!(
                    "canonical={}",
                    i.canonical_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                ),
            ),
        );
    }
    if i.hard_links.is_some_and(|n| n > 1) {
        v.push(
            Finding::new(
                "file.hard_links",
                format!("File has {} hard links", i.hard_links.unwrap_or(0)),
                AttentionRecommended,
                Observed,
                High,
            )
            .evidence("lstat", "st_nlink > 1"),
        );
    }
    if i.sparse == Some(true) {
        v.push(
            Finding::new(
                "file.sparse",
                "File is sparse",
                Informational,
                Observed,
                High,
            )
            .evidence("lstat", "allocated < size"),
        );
    }
    if i.is_symlink {
        v.push(
            Finding::new(
                "file.symlink",
                "Path is a symlink (never followed)",
                Informational,
                Observed,
                High,
            )
            .evidence("lstat", "S_IFLNK"),
        );
    }

    let mut a = Finding::new(
        "storage.overwrite_assessment",
        match i.advice {
            DeleteAdvice::OverwriteMeaningful => {
                "Overwrite may reduce recoverability (not a guarantee)".to_string()
            }
            DeleteAdvice::NotApplicable => "Overwrite not applicable (not a regular file)".into(),
            _ => format!(
                "Overwrite is not meaningful on {} storage",
                class_name(i.storage_class)
            ),
        },
        if i.storage_class == StorageClass::HddTraditional
            || i.advice == DeleteAdvice::NotApplicable
        {
            Informational
        } else {
            AttentionRecommended
        },
        if i.storage_class == StorageClass::Unknown {
            Unverified
        } else {
            Observed
        },
        med,
    )
    .evidence("fileshred classification", class_name(i.storage_class))
    .limitation("No software overwrite guarantees physical erasure.");
    for g in &i.guidance {
        a = a.hint(g.clone());
    }
    v.push(a);
    v
}

pub fn run(cli: &Cli, path: PathBuf) -> Result<i32> {
    let opts = opts_from(cli);
    let clock = Clock::start();
    let insp = fs::inspect_path(&path)?;
    let mut errors = Vec::new();
    let (state, fnd, code) = if !insp.exists {
        errors.push(ReportError {
            code: "not_found".into(),
            message: format!("path does not exist: {}", path.display()),
        });
        (State::Failed, Vec::new(), exit_codes::NOT_FOUND)
    } else {
        let f = findings(&insp);
        let st = if f.iter().any(|x| x.status == Status::Unavailable) {
            State::Partial
        } else {
            State::Succeeded
        };
        (st, f, exit_codes::SUCCESS)
    };

    if opts.json {
        let r = Report {
            schema: REPORT_SCHEMA,
            tool: "fileshred",
            version: env!("CARGO_PKG_VERSION"),
            operation: clock.operation("inspect"),
            state,
            findings: fnd,
            limitations: LIMITATIONS.iter().map(|s| s.to_string()).collect(),
            errors,
            inspection: Some(insp),
        };
        print_json(opts, &r)?;
    } else if !opts.quiet {
        if let Some(e) = errors.first() {
            eprintln!("error: {}", e.message);
            return Ok(code);
        }
        let s = &insp.storage;
        println!("path:        {}", insp.path.display());
        if let Some(sz) = insp.size_bytes {
            println!("size:        {sz} bytes");
        }
        println!(
            "filesystem:  {} on {} ({})",
            insp.filesystem_type.as_deref().unwrap_or("unknown"),
            insp.mount_point.as_deref().unwrap_or("?"),
            insp.source_device.as_deref().unwrap_or("?")
        );
        println!("medium:      {:?}", s.medium);
        println!("class:       {}", class_name(insp.storage_class));
        println!(
            "encryption:  block={:?}{} file={:?}",
            s.encryption.block_layer,
            s.encryption
                .block_layer_type
                .as_ref()
                .map(|t| format!(" ({t})"))
                .unwrap_or_default(),
            s.encryption.file_level
        );
        println!(
            "discard:     mount={} device={}",
            s.discard.mount_option.as_deref().unwrap_or("none"),
            s.discard
                .device_supported
                .map(|b| b.to_string())
                .unwrap_or_else(|| "unknown".into())
        );
        println!("journal:     {} ({})", s.journal.mode, s.journal.source);
        println!();
        for f in &fnd {
            println!("[{:?}/{:?}] {}: {}", f.severity, f.status, f.id, f.title);
        }
        println!();
        println!("Limitations:");
        for l in &insp.limitations {
            println!("  - {l}");
        }
        if !insp.guidance.is_empty() {
            println!("Guidance:");
            for g in &insp.guidance {
                println!("  - {g}");
            }
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_is_never_a_pass() {
        let i = fs::inspect_path(std::path::Path::new("/")).unwrap();
        let f = findings(&i);
        assert!(f.iter().any(|x| x.id == "storage.overwrite_assessment"));
        for x in &f {
            if x.status == Status::Unavailable {
                assert_ne!(x.severity, Severity::Informational, "{}", x.id);
            }
        }
        let ids: Vec<_> = f.iter().map(|x| x.id.as_str()).collect();
        let mut dedup = ids.clone();
        dedup.dedup();
        assert_eq!(ids.len(), dedup.len(), "ids are unique");
    }
}
