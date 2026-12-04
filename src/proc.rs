//! Bounded subprocess execution: argv only (no shell), closed stdin, a hard
//! timeout, capped output, and kill + reap on timeout.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Captured output is truncated beyond this many bytes per stream.
pub const OUTPUT_CAP: usize = 1 << 20;

#[allow(dead_code)] // stderr/truncated are part of the helper's contract
pub struct BoundedOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

fn drain(mut r: impl Read + Send + 'static, cap: usize) -> thread::JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut truncated = false;
        let mut chunk = [0u8; 8192];
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let room = cap.saturating_sub(buf.len());
            if room < n {
                truncated = true;
            }
            buf.extend_from_slice(&chunk[..n.min(room)]);
        }
        (buf, truncated)
    })
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `program args...` with a deadline. On timeout the child is killed and
/// reaped and an error is returned.
pub fn run_bounded(program: &str, args: &[&Path], timeout: Duration) -> Result<BoundedOutput> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to execute {program}"))?;
    let out = drain(child.stdout.take().expect("piped stdout"), OUTPUT_CAP);
    let err = drain(child.stderr.take().expect("piped stderr"), OUTPUT_CAP);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_reap(&mut child);
                bail!("{program} timed out after {} ms", timeout.as_millis());
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(e) => {
                kill_and_reap(&mut child);
                return Err(e).context("waiting for child process");
            }
        }
    };
    let (o, t1) = out.join().unwrap_or_default();
    let (e, t2) = err.join().unwrap_or_default();
    Ok(BoundedOutput {
        status,
        stdout: String::from_utf8_lossy(&o).into_owned(),
        stderr: String::from_utf8_lossy(&e).into_owned(),
        truncated: t1 || t2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_out_and_reaps() {
        let start = Instant::now();
        let r = run_bounded("sleep", &[Path::new("5")], Duration::from_millis(200));
        let e = match r {
            Err(e) => e.to_string(),
            Ok(_) => panic!("sleep 5 must time out"),
        };
        assert!(e.contains("timed out"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn captures_output() {
        let r = run_bounded("echo", &[Path::new("hello")], Duration::from_secs(5)).unwrap();
        assert!(r.status.success());
        assert_eq!(r.stdout.trim(), "hello");
        assert!(!r.truncated);
    }

    #[test]
    fn missing_program_is_an_error() {
        assert!(run_bounded("fileshred-no-such-program", &[], Duration::from_secs(1)).is_err());
    }
}
