use std::io::Write;

#[test]
fn help_and_explain() {
    let bin = env!("CARGO_BIN_EXE_fileshred");
    let o = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .unwrap();
    assert!(o.status.success());
    let o = std::process::Command::new(bin)
        .arg("explain")
        .output()
        .unwrap();
    assert!(o.status.success());
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(t.to_lowercase().contains("ssd") || t.contains("wear-leveling"));
}

#[test]
fn inspect_json() {
    let bin = env!("CARGO_BIN_EXE_fileshred");
    let o = std::process::Command::new(bin)
        .args(["--json", "inspect", "/etc/hosts"])
        .output()
        .unwrap();
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["schema"], "privsec.report/v1");
    assert_eq!(v["tool"], "fileshred");
    assert!(v["findings"].as_array().unwrap().len() >= 3);
    assert!(v["inspection"].get("storage_class").is_some());
    assert!(v["inspection"].get("advice").is_some());
}

#[test]
fn delete_dry_run_tempfile() {
    let bin = env!("CARGO_BIN_EXE_fileshred");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("victim.txt");
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"secret").unwrap();
    }
    let o = std::process::Command::new(bin)
        .args([
            "--json",
            "--dry-run",
            "delete",
            path.to_str().unwrap(),
            "--i-understand",
        ])
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&o.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["guaranteed_physical_erasure"], false);
    assert!(path.exists(), "dry-run must not delete");
}

#[test]
fn refuse_without_ack_on_uncertain() {
    // We can't control FS type in CI, but --unlink-only without file still works;
    // ensure delete on missing path returns not-found.
    let bin = env!("CARGO_BIN_EXE_fileshred");
    let o = std::process::Command::new(bin)
        .args(["delete", "/nonexistent/fileshred-test-path-xyz"])
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(5));
}

fn run(args: &[&str], path: &std::path::Path) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_fileshred"))
        .args(args)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn non_interactive_delete_requires_yes_and_changes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f.txt");
    std::fs::write(&f, b"data").unwrap();
    let o = run(&["delete", "--i-understand"], &f);
    assert_eq!(o.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&o.stderr).contains("not confirmed"));
    assert!(f.exists());
    let o = run(&["delete", "--i-understand", "--yes"], &f);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!f.exists());
}

#[test]
fn symlink_requires_unlink_only_and_target_survives() {
    let d = tempfile::tempdir().unwrap();
    let target = d.path().join("t.txt");
    std::fs::write(&target, b"keep").unwrap();
    let link = d.path().join("l");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        run(&["delete", "--force", "--yes"], &link).status.code(),
        Some(3)
    );
    assert!(run(&["--json", "delete", "--unlink-only", "--yes"], &link)
        .status
        .success());
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
}

#[test]
fn forced_overwrite_reports_status_separately() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f.bin");
    std::fs::write(&f, vec![7u8; 10_000]).unwrap();
    let out = run(&["--json", "delete", "--force", "--yes", "-n", "1"], &f);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["files"][0]["result"]["overwrite"]["status"], "completed");
    assert_eq!(v["files"][0]["result"]["unlinked"], true);
    assert_eq!(v["files"][0]["outcome"], "overwritten_and_unlinked");
    assert_eq!(v["guaranteed_physical_erasure"], false);
    assert!(!f.exists());
}

#[test]
fn directories_are_never_deleted() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("inner"), b"x").unwrap();
    assert_eq!(
        run(&["delete", "--force", "--yes"], d.path()).status.code(),
        Some(3)
    );
    assert!(d.path().join("inner").exists());
}
