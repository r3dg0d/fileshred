//! Best-effort overwrite and unlink, performed through file descriptors.
//!
//! The target is resolved exactly once: the parent directory is opened, the
//! file is opened relative to it with `O_NOFOLLOW`, and its identity
//! (device + inode) is recorded. Every later step works on those
//! descriptors, and the final `unlinkat` only happens if the name still
//! refers to the same inode. Swapping the path for a symlink or another file
//! at any point makes the operation stop instead of touching something the
//! user did not name.
//!
//! Overwrite and unlink are reported separately: an overwrite can fail or be
//! cancelled part-way, and that is never reported as success.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OverwriteStatus {
    /// Not attempted (unlink-only, dry-run, or refused).
    Skipped { reason: String },
    /// All requested passes written and synced.
    Completed { passes: u32, bytes_per_pass: u64 },
    /// Stopped early; the file content is partially destroyed.
    Incomplete {
        passes_completed: u32,
        reason: String,
    },
    /// Could not overwrite at all.
    Failed { reason: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct WipeResult {
    pub overwrite: OverwriteStatus,
    pub unlinked: bool,
    /// Why the name could not be removed after a completed overwrite.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlink_error: Option<String>,
    pub notes: Vec<String>,
}

/// What each overwrite pass writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Pattern {
    /// Random, 0xFF, zeros, repeating (three passes end on zeros).
    #[default]
    Cycle,
    /// Random data on every pass.
    Random,
    /// Zeros on every pass.
    Zeros,
    /// Random data, final pass zeros.
    RandomThenZero,
}

enum Fill {
    Random,
    Byte(u8),
}

impl Pattern {
    fn fill(self, pass: u32, passes: u32) -> Fill {
        match self {
            Pattern::Cycle => match pass % 3 {
                0 => Fill::Random,
                1 => Fill::Byte(0xFF),
                _ => Fill::Byte(0),
            },
            Pattern::Random => Fill::Random,
            Pattern::Zeros => Fill::Byte(0),
            Pattern::RandomThenZero if pass + 1 == passes => Fill::Byte(0),
            Pattern::RandomThenZero => Fill::Random,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Pattern::Cycle => "cycle",
            Pattern::Random => "random",
            Pattern::Zeros => "zeros",
            Pattern::RandomThenZero => "random-then-zero",
        }
    }
}

/// Facts about the target captured from the opened descriptor.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub nlink: u64,
    pub allocated_bytes: u64,
}

impl Identity {
    pub fn is_sparse(&self) -> bool {
        self.allocated_bytes < self.size
    }
}

fn cstr(s: &OsStr) -> Result<CString> {
    CString::new(s.as_bytes()).context("path contains a NUL byte")
}

fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}

/// An opened target: directory fd + file name + (optionally) file fd.
pub struct Target {
    dir: OwnedFd,
    name: CString,
    /// O_PATH handle on the file itself. Holding it keeps the inode
    /// allocated, so its number cannot be reused by a replacement file while
    /// the identity checks rely on it.
    _pin: OwnedFd,
    pub ident: Identity,
}

fn fstat(fd: i32) -> Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(errno()).context("fstat");
    }
    Ok(st)
}

// `st_nlink` is u64 on x86-64 but u32 on aarch64; widen portably.
#[allow(clippy::useless_conversion)]
fn ident_of(st: &libc::stat) -> Identity {
    Identity {
        dev: st.st_dev,
        ino: st.st_ino,
        size: st.st_size as u64,
        nlink: u64::from(st.st_nlink),
        allocated_bytes: (st.st_blocks as u64).saturating_mul(512),
    }
}

impl Target {
    /// Resolve `path` once. Refuses symlinks, non-regular files and paths
    /// without a file name (`.`, `..`, `/`).
    pub fn open(path: &Path) -> Result<Self> {
        let name = match path.file_name() {
            Some(n) => n,
            None => bail!("{} does not name a file", path.display()),
        };
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let pc = cstr(parent.as_os_str())?;
        let dfd = unsafe {
            libc::open(
                pc.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if dfd < 0 {
            return Err(errno()).with_context(|| format!("open directory {}", parent.display()));
        }
        let dir = unsafe { OwnedFd::from_raw_fd(dfd) };
        let name = cstr(name)?;
        let pfd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if pfd < 0 {
            return Err(errno()).with_context(|| format!("open {}", path.display()));
        }
        let pin = unsafe { OwnedFd::from_raw_fd(pfd) };
        let st = fstat(pin.as_raw_fd())?;
        match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => {}
            libc::S_IFLNK => bail!(
                "refusing: {} is a symlink; name the file it points to explicitly, or use --unlink-only to remove just the link",
                path.display()
            ),
            libc::S_IFDIR => bail!("refusing: {} is a directory (fileshred never deletes recursively)", path.display()),
            _ => bail!("refusing: {} is not a regular file", path.display()),
        }
        Ok(Self {
            dir,
            name,
            _pin: pin,
            ident: ident_of(&st),
        })
    }

    /// Open the file for writing relative to the directory, without
    /// following symlinks, and confirm it is still the inode we inspected.
    fn open_for_write(&self) -> Result<File> {
        let fd = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                self.name.as_ptr(),
                libc::O_WRONLY
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NOCTTY
                    | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(errno()).context("open file for overwrite");
        }
        let f = unsafe { File::from_raw_fd(fd) };
        let st = fstat(f.as_raw_fd())?;
        if st.st_mode & libc::S_IFMT != libc::S_IFREG
            || st.st_dev != self.ident.dev
            || st.st_ino != self.ident.ino
        {
            bail!("the file was replaced after it was inspected; stopping without changes");
        }
        Ok(f)
    }

    /// Unlink the name, but only if it still refers to our inode.
    fn unlink(&self) -> Result<()> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::fstatat(
                self.dir.as_raw_fd(),
                self.name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return Err(errno()).context("re-check before unlink");
        }
        if st.st_dev != self.ident.dev || st.st_ino != self.ident.ino {
            bail!("the path now refers to a different file; not unlinking it");
        }
        if unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0) } != 0 {
            return Err(errno()).context("unlink");
        }
        // Persist the directory entry removal.
        let _ = unsafe { libc::fsync(self.dir.as_raw_fd()) };
        Ok(())
    }
}

pub struct Options<'a> {
    pub passes: u32,
    pub pattern: Pattern,
    /// Device/inode recorded at preview time; the operation stops if the
    /// name now refers to something else.
    pub expect: Option<(u64, u64)>,
    /// Called after each completed pass with the number of passes done.
    pub on_pass: Option<&'a dyn Fn(u32)>,
    pub dry_run: bool,
    pub cancel: &'a AtomicBool,
    /// Allow overwriting a file that has other hard links (their content is destroyed too).
    pub allow_hardlinked: bool,
}

fn write_passes(f: &mut File, size: u64, opts: &Options<'_>) -> OverwriteStatus {
    let mut urandom = match File::open("/dev/urandom") {
        Ok(u) => u,
        Err(e) => {
            return OverwriteStatus::Failed {
                reason: format!("open /dev/urandom: {e}"),
            }
        }
    };
    write_passes_with(f, size, opts, &mut urandom)
}

fn write_passes_with(
    f: &mut File,
    size: u64,
    opts: &Options<'_>,
    urandom: &mut dyn Read,
) -> OverwriteStatus {
    let mut buf = vec![0u8; 1 << 20];
    for pass in 0..opts.passes {
        let fail = |reason: String| {
            if pass == 0 {
                OverwriteStatus::Failed { reason }
            } else {
                OverwriteStatus::Incomplete {
                    passes_completed: pass,
                    reason,
                }
            }
        };
        if let Err(e) = f.seek(SeekFrom::Start(0)) {
            return fail(format!("seek: {e}"));
        }
        let fill = opts.pattern.fill(pass, opts.passes);
        let mut remaining = size;
        while remaining > 0 {
            if opts.cancel.load(Ordering::SeqCst) {
                return OverwriteStatus::Incomplete {
                    passes_completed: pass,
                    reason: "cancelled; the file is partially overwritten and was NOT unlinked"
                        .into(),
                };
            }
            let n = remaining.min(buf.len() as u64) as usize;
            match fill {
                Fill::Random => {
                    if let Err(e) = urandom.read_exact(&mut buf[..n]) {
                        return fail(format!("read /dev/urandom: {e}"));
                    }
                }
                Fill::Byte(b) => buf[..n].fill(b),
            }
            if let Err(e) = f.write_all(&buf[..n]) {
                return fail(format!(
                    "write after {} of {size} bytes: {e}",
                    size - remaining
                ));
            }
            remaining -= n as u64;
        }
        if let Err(e) = f.sync_all() {
            return fail(format!("fsync: {e}"));
        }
        if let Some(cb) = opts.on_pass {
            cb(pass + 1);
        }
    }
    OverwriteStatus::Completed {
        passes: opts.passes,
        bytes_per_pass: size,
    }
}

/// Overwrite the file through a verified descriptor, then unlink it if (and
/// only if) every pass completed.
pub fn overwrite_and_unlink(path: &Path, opts: &Options<'_>) -> Result<WipeResult> {
    if opts.passes == 0 {
        bail!("--passes must be at least 1");
    }
    let t = Target::open(path)?;
    check_expected(path, opts.expect, t.ident.dev, t.ident.ino)?;
    let mut notes = Vec::new();
    if t.ident.nlink > 1 && !opts.allow_hardlinked {
        bail!(
            "refusing to overwrite: {} has {} hard links, so other names still show this data and would be destroyed too. \
             Remove the other links first, or use --unlink-only to remove just this name",
            path.display(),
            t.ident.nlink
        );
    }
    if t.ident.is_sparse() {
        notes.push(format!(
            "file is sparse ({} of {} bytes allocated); holes will be filled during overwrite",
            t.ident.allocated_bytes, t.ident.size
        ));
    }
    if opts.dry_run {
        return Ok(WipeResult {
            overwrite: OverwriteStatus::Skipped {
                reason: format!(
                    "dry-run: would write {} pass(es) of {} bytes, then unlink",
                    opts.passes, t.ident.size
                ),
            },
            unlinked: false,
            unlink_error: None,
            notes,
        });
    }
    let status = match t.open_for_write() {
        Ok(mut f) => write_passes(&mut f, t.ident.size, opts),
        Err(e) => OverwriteStatus::Failed {
            reason: format!("{e:#}"),
        },
    };
    let mut unlink_error = None;
    let unlinked = if matches!(status, OverwriteStatus::Completed { .. }) {
        match t.unlink() {
            Ok(()) => true,
            Err(e) => {
                unlink_error = Some(format!("{e:#}"));
                notes.push(
                    "the overwrite completed but the name could not be removed; the file now holds overwritten data"
                        .into(),
                );
                false
            }
        }
    } else {
        notes.push("not unlinked because the overwrite did not complete".into());
        false
    };
    Ok(WipeResult {
        overwrite: status,
        unlinked,
        unlink_error,
        notes,
    })
}

fn check_expected(path: &Path, expect: Option<(u64, u64)>, dev: u64, ino: u64) -> Result<()> {
    if let Some((d, i)) = expect {
        if (d, i) != (dev, ino) {
            bail!(
                "{} changed since the preview (it is now a different file); not touching it",
                path.display()
            );
        }
    }
    Ok(())
}

/// Remove one directory entry. Symlinks are removed themselves (never
/// followed); directories are refused.
#[cfg(test)]
pub fn unlink_only(path: &Path, dry_run: bool) -> Result<WipeResult> {
    unlink_only_checked(path, dry_run, None)
}

/// Like [`unlink_only`], but stops if the entry is no longer the
/// device/inode recorded at preview time.
pub fn unlink_only_checked(
    path: &Path,
    dry_run: bool,
    expect: Option<(u64, u64)>,
) -> Result<WipeResult> {
    let name = path
        .file_name()
        .with_context(|| format!("{} does not name a file", path.display()))?;
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let pc = cstr(parent.as_os_str())?;
    let dfd = unsafe {
        libc::open(
            pc.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if dfd < 0 {
        return Err(errno()).with_context(|| format!("open directory {}", parent.display()));
    }
    let dir = unsafe { OwnedFd::from_raw_fd(dfd) };
    let n = cstr(name)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            n.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(errno()).with_context(|| format!("stat {}", path.display()));
    }
    check_expected(path, expect, st.st_dev, st.st_ino)?;
    let kind = st.st_mode & libc::S_IFMT;
    if kind == libc::S_IFDIR {
        bail!(
            "refusing: {} is a directory (fileshred never deletes recursively)",
            path.display()
        );
    }
    let what = if kind == libc::S_IFLNK {
        "symlink (its target was not touched)"
    } else {
        "file"
    };
    if dry_run {
        return Ok(WipeResult {
            overwrite: OverwriteStatus::Skipped {
                reason: "unlink-only".into(),
            },
            unlinked: false,
            unlink_error: None,
            notes: vec![format!("dry-run: would unlink {what} {}", path.display())],
        });
    }
    if unsafe { libc::unlinkat(dir.as_raw_fd(), n.as_ptr(), 0) } != 0 {
        return Err(errno()).with_context(|| format!("unlink {}", path.display()));
    }
    let _ = unsafe { libc::fsync(dir.as_raw_fd()) };
    let mut notes = vec![format!("unlinked {what} without overwriting")];
    if kind == libc::S_IFREG {
        notes.push(
            "data may remain on the storage device until the blocks are reused or trimmed".into(),
        );
        if st.st_nlink > 1 {
            notes.push(format!(
                "{} other hard link(s) still reference this data",
                st.st_nlink - 1
            ));
        }
    }
    Ok(WipeResult {
        overwrite: OverwriteStatus::Skipped {
            reason: "unlink-only".into(),
        },
        unlinked: true,
        unlink_error: None,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn opts(c: &AtomicBool) -> Options<'_> {
        Options {
            passes: 3,
            pattern: Pattern::Cycle,
            expect: None,
            on_pass: None,
            dry_run: false,
            cancel: c,
            allow_hardlinked: false,
        }
    }

    #[test]
    fn overwrite_completes_then_unlinks() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("secret.txt");
        fs::write(&f, vec![b'A'; 3 << 20]).unwrap();
        // Keep a handle to observe the inode after unlink.
        let mut keep = File::open(&f).unwrap();
        let c = AtomicBool::new(false);
        let r = overwrite_and_unlink(&f, &opts(&c)).unwrap();
        assert_eq!(
            r.overwrite,
            OverwriteStatus::Completed {
                passes: 3,
                bytes_per_pass: 3 << 20
            }
        );
        assert!(r.unlinked && !f.exists());
        let mut after = Vec::new();
        keep.read_to_end(&mut after).unwrap();
        assert_eq!(after.len(), 3 << 20);
        assert!(after.iter().all(|&b| b == 0), "three passes end on zeros");
    }

    #[test]
    fn symlink_is_refused_and_target_untouched() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("precious.txt");
        fs::write(&target, b"keep me").unwrap();
        let link = d.path().join("link");
        symlink(&target, &link).unwrap();
        let c = AtomicBool::new(false);
        let err = overwrite_and_unlink(&link, &opts(&c)).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(fs::read(&target).unwrap(), b"keep me");
    }

    #[test]
    fn swap_after_inspection_is_detected() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        let precious = d.path().join("precious");
        fs::write(&f, b"victim").unwrap();
        fs::write(&precious, b"keep me").unwrap();
        let t = Target::open(&f).unwrap();
        // Attacker swaps the name for a symlink to another file.
        fs::remove_file(&f).unwrap();
        symlink(&precious, &f).unwrap();
        assert!(t.open_for_write().is_err());
        assert!(t.unlink().is_err());
        assert_eq!(fs::read(&precious).unwrap(), b"keep me");
        // And for a different regular file.
        fs::remove_file(&f).unwrap();
        fs::write(&f, b"other").unwrap();
        assert!(t
            .open_for_write()
            .unwrap_err()
            .to_string()
            .contains("replaced"));
        assert!(t.unlink().is_err());
        assert_eq!(fs::read(&f).unwrap(), b"other");
    }

    #[test]
    fn hard_links_are_refused_by_default() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a");
        fs::write(&f, b"shared").unwrap();
        fs::hard_link(&f, d.path().join("b")).unwrap();
        let c = AtomicBool::new(false);
        let err = overwrite_and_unlink(&f, &opts(&c)).unwrap_err();
        assert!(err.to_string().contains("hard links"));
        assert_eq!(fs::read(d.path().join("b")).unwrap(), b"shared");
        let r = unlink_only(&f, false).unwrap();
        assert!(r.notes.iter().any(|n| n.contains("hard link")));
    }

    #[test]
    fn cancellation_reports_incomplete_and_does_not_unlink() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        fs::write(&f, vec![1u8; 4096]).unwrap();
        let c = AtomicBool::new(true);
        let r = overwrite_and_unlink(&f, &opts(&c)).unwrap();
        assert!(matches!(
            r.overwrite,
            OverwriteStatus::Incomplete {
                passes_completed: 0,
                ..
            }
        ));
        assert!(!r.unlinked && f.exists());
    }

    #[test]
    fn failed_open_is_failed_not_success() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("ro");
        fs::write(&f, b"x").unwrap();
        let t = Target::open(&f).unwrap();
        // Make the file unwritable (as non-root this makes openat fail).
        fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o400)).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert!(t.open_for_write().is_err());
            let c = AtomicBool::new(false);
            let r = overwrite_and_unlink(&f, &opts(&c)).unwrap();
            assert!(matches!(r.overwrite, OverwriteStatus::Failed { .. }));
            assert!(!r.unlinked && f.exists());
        }
    }

    #[test]
    fn sparse_files_are_reported() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("sparse");
        let file = File::create(&f).unwrap();
        file.set_len(64 << 20).unwrap();
        let t = Target::open(&f).unwrap();
        // tmpfs and most local filesystems support holes.
        if t.ident.allocated_bytes < t.ident.size {
            let c = AtomicBool::new(false);
            let mut o = opts(&c);
            o.dry_run = true;
            let r = overwrite_and_unlink(&f, &o).unwrap();
            assert!(r.notes.iter().any(|n| n.contains("sparse")));
        }
    }

    #[test]
    fn directories_and_zero_passes_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let c = AtomicBool::new(false);
        assert!(overwrite_and_unlink(d.path(), &opts(&c)).is_err());
        assert!(unlink_only(d.path(), false).is_err());
        let f = d.path().join("f");
        fs::write(&f, b"data").unwrap();
        let mut o = opts(&c);
        o.passes = 0;
        assert!(overwrite_and_unlink(&f, &o).is_err());
        assert_eq!(fs::read(&f).unwrap(), b"data");
    }

    #[test]
    fn unlink_only_removes_just_the_link() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("t");
        fs::write(&target, b"x").unwrap();
        let link = d.path().join("l");
        symlink(&target, &link).unwrap();
        unlink_only(&link, false).unwrap();
        assert!(fs::symlink_metadata(&link).is_err() && target.exists());
    }

    /// Random source that fails or requests cancellation after `n` reads.
    struct Scripted<'a> {
        reads: u32,
        fail_at: Option<u32>,
        cancel_at: Option<(u32, &'a AtomicBool)>,
    }

    impl Read for Scripted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            if self.fail_at == Some(self.reads) {
                return Err(std::io::Error::other("entropy source failed"));
            }
            if let Some((n, c)) = self.cancel_at {
                if self.reads == n {
                    c.store(true, Ordering::SeqCst);
                }
            }
            buf.fill(0xAB);
            Ok(buf.len())
        }
    }

    fn scratch(size: usize) -> (tempfile::TempDir, File) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        fs::write(&p, vec![1u8; size]).unwrap();
        let f = fs::OpenOptions::new().write(true).open(&p).unwrap();
        (d, f)
    }

    #[test]
    fn random_source_failure_on_first_pass_is_failed() {
        let (_d, mut f) = scratch(4096);
        let c = AtomicBool::new(false);
        let mut o = opts(&c);
        o.pattern = Pattern::Random;
        let mut rng = Scripted {
            reads: 0,
            fail_at: Some(1),
            cancel_at: None,
        };
        let st = write_passes_with(&mut f, 4096, &o, &mut rng);
        assert!(
            matches!(st, OverwriteStatus::Failed { ref reason } if reason.contains("urandom")),
            "{st:?}"
        );
    }

    #[test]
    fn failure_on_later_pass_is_incomplete_with_count() {
        let size = (1 << 20) + 10; // two reads per pass
        let (_d, mut f) = scratch(size);
        let c = AtomicBool::new(false);
        let mut o = opts(&c);
        o.pattern = Pattern::Random;
        let mut rng = Scripted {
            reads: 0,
            fail_at: Some(3),
            cancel_at: None,
        };
        let st = write_passes_with(&mut f, size as u64, &o, &mut rng);
        assert!(
            matches!(
                st,
                OverwriteStatus::Incomplete {
                    passes_completed: 1,
                    ..
                }
            ),
            "{st:?}"
        );
    }

    #[test]
    fn cancel_mid_pass_reports_completed_passes() {
        let size = (1 << 20) + 10;
        let (_d, mut f) = scratch(size);
        let c = AtomicBool::new(false);
        let mut o = opts(&c);
        o.pattern = Pattern::Random;
        let done = std::cell::Cell::new(0);
        let cb = |n: u32| done.set(n);
        o.on_pass = Some(&cb);
        let mut rng = Scripted {
            reads: 0,
            fail_at: None,
            cancel_at: Some((3, &c)),
        };
        let st = write_passes_with(&mut f, size as u64, &o, &mut rng);
        assert!(
            matches!(st, OverwriteStatus::Incomplete { passes_completed: 1, ref reason } if reason.contains("cancelled")),
            "{st:?}"
        );
        assert_eq!(done.get(), 1, "progress callback saw one completed pass");
    }

    #[test]
    fn patterns_write_expected_final_bytes() {
        for (pat, passes, last) in [
            (Pattern::Zeros, 1, Some(0u8)),
            (Pattern::RandomThenZero, 2, Some(0)),
            (Pattern::Cycle, 2, Some(0xFF)),
            (Pattern::Random, 1, None),
        ] {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("f");
            fs::write(&p, vec![7u8; 8192]).unwrap();
            let mut keep = File::open(&p).unwrap();
            let c = AtomicBool::new(false);
            let mut o = opts(&c);
            o.passes = passes;
            o.pattern = pat;
            let r = overwrite_and_unlink(&p, &o).unwrap();
            assert!(r.unlinked, "{pat:?}");
            let mut after = Vec::new();
            keep.read_to_end(&mut after).unwrap();
            match last {
                Some(b) => assert!(after.iter().all(|&x| x == b), "{pat:?}"),
                None => assert!(after.iter().any(|&x| x != 7), "{pat:?}"),
            }
        }
    }

    #[test]
    fn unlink_failure_after_overwrite_is_reported_not_raised() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("locked");
        fs::create_dir(&sub).unwrap();
        let f = sub.join("f");
        fs::write(&f, vec![9u8; 4096]).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o500)).unwrap();
        let c = AtomicBool::new(false);
        let r = overwrite_and_unlink(&f, &opts(&c));
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o700)).unwrap();
        let r = r.unwrap();
        assert!(matches!(r.overwrite, OverwriteStatus::Completed { .. }));
        assert!(!r.unlinked);
        assert!(r.unlink_error.is_some());
        assert!(f.exists());
        assert!(fs::read(&f).unwrap().iter().all(|&b| b == 0));
    }

    #[test]
    fn expected_identity_mismatch_stops_before_any_change() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        fs::write(&f, b"original").unwrap();
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(&f).unwrap();
        let c = AtomicBool::new(false);
        let mut o = opts(&c);
        o.expect = Some((m.dev(), m.ino() + 1));
        let e = overwrite_and_unlink(&f, &o).unwrap_err();
        assert!(e.to_string().contains("changed since the preview"));
        assert!(unlink_only_checked(&f, false, Some((m.dev(), m.ino() + 1))).is_err());
        assert_eq!(fs::read(&f).unwrap(), b"original");
        o.expect = Some((m.dev(), m.ino()));
        assert!(overwrite_and_unlink(&f, &o).unwrap().unlinked);
    }
}
