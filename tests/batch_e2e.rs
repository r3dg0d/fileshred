//! End-to-end tests of the batch delete queue and inspect report.
//! Everything happens inside fresh temp directories.

use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_fileshred"));
    c.stdin(Stdio::null());
    // Never pick up the developer's own config.
    c.env("XDG_CONFIG_HOME", "/nonexistent-fileshred-test");
    c
}

fn run(args: &[&str], paths: &[&Path]) -> Output {
    bin().args(args).args(paths).output().unwrap()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "bad json ({e}): stdout={} stderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    })
}

fn files(dir: &Path, n: usize, size: usize) -> Vec<PathBuf> {
    (0..n)
        .map(|i| {
            let p = dir.join(format!("file{i}.bin"));
            std::fs::write(&p, vec![b'A' + i as u8; size]).unwrap();
            p
        })
        .collect()
}

#[test]
fn batch_reports_every_file_and_continues_past_blocked_ones() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 2, 3000);
    let missing = d.path().join("missing");
    let o = run(
        &["--json", "delete", "--force", "--yes", "-n", "1"],
        &[&f[0], d.path(), &missing, &f[1]],
    );
    assert_eq!(o.status.code(), Some(3), "a directory was refused");
    let v = json(&o);
    assert_eq!(v["schema_version"], 3);
    assert_eq!(v["kind"], "fileshred.delete");
    assert_eq!(v["phase"], "result");
    assert_eq!(v["guaranteed_physical_erasure"], false);
    let outs: Vec<_> = v["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["outcome"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        outs,
        [
            "overwritten_and_unlinked",
            "refused",
            "not_found",
            "overwritten_and_unlinked"
        ]
    );
    assert_eq!(v["files"][1]["blocked"]["code"], "directory");
    assert_eq!(v["summary"]["files_total"], 4);
    assert_eq!(v["summary"]["bytes_overwritten"], 6000);
    assert_eq!(v["exit_code"], 3);
    assert!(!f[0].exists() && !f[1].exists());
    assert!(d.path().exists());
}

#[test]
fn preview_json_changes_nothing_and_token_gates_execution() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 2, 100);
    let args = ["delete", "--i-understand", "--force", "-n", "1"];
    let mut pa = args.to_vec();
    pa.push("--preview-json");
    let o = run(&pa, &[&f[0], &f[1]]);
    assert!(o.status.success());
    let v = json(&o);
    assert_eq!(v["phase"], "preview");
    assert_eq!(v["files"][0]["outcome"], "planned");
    assert!(v["files"][0]["inspection"]["storage"]["journal"]["mode"].is_string());
    assert!(!v["files"][0]["limitations"].as_array().unwrap().is_empty());
    assert!(f[0].exists() && f[1].exists());
    let tok = v["confirm_token"].as_str().unwrap().to_string();

    // A file changes after the preview: execution refuses everything.
    std::fs::write(&f[1], b"changed").unwrap();
    let mut ea = vec!["--json"];
    ea.extend_from_slice(&args);
    ea.extend_from_slice(&["--yes", "--confirm-token", &tok]);
    let o = run(&ea, &[&f[0], &f[1]]);
    assert_eq!(o.status.code(), Some(3));
    assert_eq!(json(&o)["files"][0]["outcome"], "not_started");
    assert!(f[0].exists() && f[1].exists());

    // Fresh preview, matching token: proceeds.
    let v = json(&run(&pa, &[&f[0], &f[1]]));
    let tok = v["confirm_token"].as_str().unwrap().to_string();
    let mut ea = vec!["--json"];
    ea.extend_from_slice(&args);
    ea.extend_from_slice(&["--yes", "--confirm-token", &tok]);
    let o = run(&ea, &[&f[0], &f[1]]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!f[0].exists() && !f[1].exists());
}

#[test]
fn without_yes_nothing_happens_to_any_file() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 3, 10);
    let o = run(&["--json", "delete", "--force"], &[&f[0], &f[1], &f[2]]);
    assert_eq!(o.status.code(), Some(3));
    let v = json(&o);
    assert_eq!(v["confirmed"], false);
    assert_eq!(v["summary"]["outcomes"]["not_started"], 3);
    assert!(f.iter().all(|p| p.exists()));
}

#[test]
fn dry_run_batch_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 2, 10);
    let o = run(
        &["--json", "--dry-run", "delete", "--force"],
        &[&f[0], &f[1]],
    );
    assert!(o.status.success());
    let v = json(&o);
    assert_eq!(v["files"][0]["outcome"], "dry_run");
    assert_eq!(v["dry_run"], true);
    assert!(f.iter().all(|p| p.exists()));
}

#[test]
fn human_preview_lists_files_class_size_and_limitations() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 2, 2048);
    let o = run(&["delete", "--i-understand"], &[&f[0], &f[1]]);
    assert_eq!(o.status.code(), Some(3), "no terminal, no --yes");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("Preview: 2 file(s)"), "{out}");
    assert!(out.contains("file0.bin") && out.contains("file1.bin"));
    assert!(out.contains("2.0 KiB"));
    assert!(out.contains("plan:"));
    assert!(out.contains("guaranteed_physical_erasure: false"));
    assert!(f.iter().all(|p| p.exists()));
}

#[test]
fn batch_size_limit_from_config() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 3, 1);
    let cfg = d.path().join("cfg.json");
    std::fs::write(&cfg, r#"{"schema_version":2,"max_batch_files":2}"#).unwrap();
    let o = run(
        &[
            "--config",
            cfg.to_str().unwrap(),
            "delete",
            "--force",
            "--yes",
        ],
        &[&f[0], &f[1], &f[2]],
    );
    assert_eq!(o.status.code(), Some(2));
    assert!(f.iter().all(|p| p.exists()));
}

#[test]
fn config_pattern_and_passes_are_used() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 1, 10);
    let cfg = d.path().join("cfg.json");
    std::fs::write(
        &cfg,
        r#"{"schema_version":2,"hdd_overwrite":{"passes":2,"pattern":"zeros"}}"#,
    )
    .unwrap();
    let v = json(&run(
        &[
            "--json",
            "--config",
            cfg.to_str().unwrap(),
            "delete",
            "--force",
            "--preview-json",
        ],
        &[&f[0]],
    ));
    assert_eq!(v["settings"]["passes"], 2);
    assert_eq!(v["settings"]["pattern"], "zeros");
    let v = json(&run(
        &["--json", "--config", cfg.to_str().unwrap(), "config"],
        &[],
    ));
    assert_eq!(v["config"]["hdd_overwrite"]["pattern"], "zeros");
    // Legacy v1 file is migrated.
    std::fs::write(&cfg, r#"{"overwrite_passes":4,"prefer_shred":true}"#).unwrap();
    let v = json(&run(
        &["--json", "--config", cfg.to_str().unwrap(), "config"],
        &[],
    ));
    assert_eq!(v["file_schema_version"], 1);
    assert_eq!(v["config"]["hdd_overwrite"]["passes"], 4);
    // Invalid passes are refused before anything happens.
    let o = run(&["delete", "--force", "--yes", "-n", "0"], &[&f[0]]);
    assert_eq!(o.status.code(), Some(2));
    assert!(f[0].exists());
}

#[test]
fn write_failure_is_reported_and_file_kept() {
    use std::os::unix::process::CommandExt;
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 1, 64 * 1024);
    let mut c = bin();
    c.args(["--json", "delete", "--force", "--yes", "-n", "1"])
        .arg(&f[0]);
    // Limit the maximum file size so the overwrite's write fails (EFBIG);
    // SIGXFSZ is ignored so the write returns an error instead of killing.
    unsafe {
        c.pre_exec(|| {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let lim = libc::rlimit {
                rlim_cur: 4096,
                rlim_max: libc::RLIM_INFINITY,
            };
            libc::setrlimit(libc::RLIMIT_FSIZE, &lim);
            Ok(())
        });
    }
    let o = c.output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(6),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v = json(&o);
    assert_eq!(v["files"][0]["outcome"], "overwrite_failed");
    assert_eq!(v["files"][0]["result"]["unlinked"], false);
    assert_eq!(v["files"][0]["result"]["overwrite"]["status"], "failed");
    assert!(f[0].exists());
}

#[test]
fn ctrl_c_stops_the_batch_at_a_safe_point() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 2, 16 << 20);
    let mut child = bin()
        .args([
            "--json",
            "delete",
            "--force",
            "--yes",
            "--progress-jsonl",
            "-n",
            "35",
            "--pattern",
            "random",
        ])
        .args(&f)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(err.read_line(&mut line).unwrap() > 0, "no progress event");
        if line.contains("\"file_started\"") {
            break;
        }
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut err, &mut rest).unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(130), "{rest}");
    let v = json(&o);
    assert_eq!(v["cancelled"], true);
    assert_eq!(v["files"][0]["outcome"], "overwrite_incomplete");
    assert_eq!(v["files"][1]["outcome"], "not_started");
    assert!(rest.contains("batch_finished"));
    assert!(f[0].exists(), "interrupted file is not unlinked");
    assert_eq!(std::fs::read(&f[1]).unwrap(), vec![b'B'; 16 << 20]);
}

#[test]
fn inspect_report_v1_shape() {
    let d = tempfile::tempdir().unwrap();
    let f = files(d.path(), 1, 10);
    let o = run(&["--json", "inspect"], &[&f[0]]);
    assert!(o.status.success());
    let v = json(&o);
    assert_eq!(v["schema"], "privsec.report/v1");
    assert_eq!(v["operation"]["kind"], "inspect");
    assert!(["succeeded", "partial"].contains(&v["state"].as_str().unwrap()));
    let ids: Vec<_> = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect();
    for id in [
        "storage.filesystem",
        "storage.medium",
        "storage.encryption",
        "storage.discard",
        "storage.journal",
        "storage.overwrite_assessment",
    ] {
        assert!(ids.iter().any(|x| x == id), "missing {id} in {ids:?}");
    }
    for x in v["findings"].as_array().unwrap() {
        if x["status"] == "unavailable" {
            assert_ne!(x["severity"], "informational");
        }
    }
    assert!(!v["limitations"].as_array().unwrap().is_empty());

    let o = run(&["--json", "inspect"], &[&d.path().join("nope")]);
    assert_eq!(o.status.code(), Some(5));
    let v = json(&o);
    assert_eq!(v["state"], "failed");
    assert_eq!(v["errors"][0]["code"], "not_found");
}

#[test]
fn file_manager_hooks_never_skip_confirmation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("contrib");
    for name in [
        "fileshred-preview",
        "fileshred-preview.desktop",
        "fileshred-preview-dolphin.desktop",
    ] {
        let text = std::fs::read_to_string(root.join(name)).unwrap();
        let code: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        for bad in ["--yes", " -y", "--force", "--confirm-token"] {
            assert!(!code.contains(bad), "{name} must not contain {bad}");
        }
    }
}
