//! Per-file storage inspection.
//!
//! Every path is inspected on its own: the mount is found from the file's
//! device number, the block-device stack from sysfs, and the result is
//! classified for that file only. Nothing here modifies the system and no
//! subprocess runs unless `/proc/self/mountinfo` is unreadable (then a
//! bounded `findmnt` is tried).

use super::blockdev::{BlockStack, Sysfs};
use super::classify::{advise, DeleteAdvice, StorageClass};
use super::mountinfo::{self, MatchMethod, MountEntry};
use anyhow::Result;
use serde::Serialize;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Deadline for the `findmnt` fallback.
pub const FINDMNT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MountDetails {
    pub mount_point: PathBuf,
    pub source: String,
    pub fs_type: String,
    /// Mount and superblock options.
    pub options: Vec<String>,
    /// Root of the mount inside its filesystem (subvolume / bind source).
    pub root: String,
    pub match_method: MatchMethod,
    /// `proc_mountinfo` or `findmnt` (fallback, bounded).
    pub source_of_truth: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    Hdd,
    Ssd,
    /// Stack mixes rotational and flash devices; treated as flash.
    Mixed,
    /// Not backed by a local block device (tmpfs, network, ZFS pool…).
    NotBlockBacked,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Detection {
    Detected,
    NotDetected,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct Encryption {
    /// dm-crypt anywhere below the filesystem.
    pub block_layer: Detection,
    /// e.g. `LUKS2`, `LUKS1`, `PLAIN`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_layer_type: Option<String>,
    /// fscrypt (statx attribute) or a stacked encrypting filesystem.
    pub file_level: Detection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_level_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Discard {
    /// The discard-related mount option, if any (`discard`, `discard=async`, `nodiscard`).
    pub mount_option: Option<String>,
    /// Whether every underlying device accepts discard (sysfs).
    pub device_supported: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Journal {
    /// `ordered`, `journal`, `writeback`, `metadata_only`, `none`,
    /// `copy_on_write`, `log_structured`, `not_applicable` or `unknown`.
    pub mode: String,
    /// Where the mode came from.
    pub source: String,
    pub confident: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshots {
    /// The filesystem supports snapshots that can keep old data.
    pub possible: bool,
    /// A snapshot directory seen at the mount point (`.snapshots`, `.zfs/snapshot`).
    pub snapshot_dir: Option<PathBuf>,
    pub snapshot_entries: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageCapabilities {
    pub medium: Medium,
    pub block_stack: Option<BlockStack>,
    pub copy_on_write: bool,
    pub network: bool,
    pub volatile: bool,
    pub layered: bool,
    pub encryption: Encryption,
    pub discard: Discard,
    pub journal: Journal,
    pub snapshots: Snapshots,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MountBoundary {
    /// The path itself is a mount point (e.g. a bind-mounted file).
    pub is_mount_point: bool,
    /// The parent directory was reached through a symlink or `..`.
    pub resolved_through_symlink: bool,
    /// Following that symlink led onto a different filesystem than the
    /// directory holding the symlink.
    pub crosses_filesystem: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PathInspection {
    pub path: PathBuf,
    /// Parent directory resolved, final component kept (symlinks not followed).
    pub canonical_path: Option<PathBuf>,
    pub exists: bool,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub hard_links: Option<u64>,
    pub sparse: Option<bool>,
    pub size_bytes: Option<u64>,
    pub identity: Option<FileIdentity>,
    // Flat fields kept from schema_version 2.
    pub filesystem_type: Option<String>,
    pub mount_point: Option<String>,
    pub mount_options: Vec<String>,
    pub source_device: Option<String>,
    pub storage_class: StorageClass,
    pub advice: DeleteAdvice,
    pub rotational: Option<bool>,
    pub notes: Vec<String>,
    pub mount: Option<MountDetails>,
    pub storage: StorageCapabilities,
    pub mount_boundary: MountBoundary,
    /// What deleting this file cannot achieve on this storage.
    pub limitations: Vec<String>,
    /// Storage- and encryption-aware advice (never applied automatically).
    pub guidance: Vec<String>,
    /// ctime in ns, used for the preview change-detection token.
    #[serde(skip)]
    pub ctime_ns: i128,
}

/// Where inspection reads system facts from (replaceable in tests).
pub struct Probe {
    pub mounts: Option<Vec<MountEntry>>,
    pub sysfs: Sysfs,
    pub proc_root: PathBuf,
}

impl Probe {
    pub fn live() -> Self {
        Self {
            mounts: mountinfo::read_live().ok(),
            sysfs: Sysfs::default(),
            proc_root: PathBuf::from("/proc"),
        }
    }
}

pub fn inspect_path(path: &Path) -> Result<PathInspection> {
    Ok(inspect_with(&Probe::live(), path))
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|c| c.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    }
}

/// Drop `.` components (purely lexical).
fn lexical_clean(p: &Path) -> PathBuf {
    p.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// First symlinked directory on the lexical path, and whether following it
/// lands on another filesystem than the directory containing it.
fn symlink_crossing(lex_parent: &Path, file_dev: Option<u64>) -> bool {
    let mut acc = PathBuf::new();
    for c in lex_parent.components() {
        let before = acc.clone();
        acc.push(c);
        if let Ok(m) = std::fs::symlink_metadata(&acc) {
            if m.file_type().is_symlink() {
                let holder = std::fs::metadata(&before).map(|m| m.dev()).ok();
                return matches!((holder, file_dev), (Some(a), Some(b)) if a != b);
            }
        }
    }
    false
}

fn statx_encrypted(path: &Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    let r = unsafe {
        libc::statx(
            libc::AT_FDCWD,
            c.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
            libc::STATX_BASIC_STATS,
            &mut stx,
        )
    };
    if r != 0 {
        return None;
    }
    let bit = libc::STATX_ATTR_ENCRYPTED as u64;
    if stx.stx_attributes_mask & bit == 0 {
        return None;
    }
    Some(stx.stx_attributes & bit != 0)
}

fn findmnt_fallback(path: &Path) -> Option<MountEntry> {
    let out = crate::proc::run_bounded(
        "findmnt",
        &[
            Path::new("-rn"),
            Path::new("-o"),
            Path::new("MAJ:MIN,TARGET,SOURCE,FSTYPE,OPTIONS"),
            Path::new("-T"),
            path,
        ],
        FINDMNT_TIMEOUT,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_findmnt_raw(out.stdout.lines().next()?)
}

/// Parse one `findmnt -r` line (`\xNN` escapes).
pub fn parse_findmnt_raw(line: &str) -> Option<MountEntry> {
    fn unx(s: &str) -> String {
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
                if let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    let p: Vec<&str> = line.split(' ').collect();
    if p.len() < 5 {
        return None;
    }
    let (ma, mi) = p[0].split_once(':')?;
    Some(MountEntry {
        mount_id: 0,
        major: ma.parse().ok()?,
        minor: mi.parse().ok()?,
        root: "/".into(),
        mount_point: PathBuf::from(unx(p[1])),
        mount_options: p[4].split(',').map(String::from).collect(),
        fs_type: p[3].to_string(),
        source: unx(p[2]),
        super_options: Vec::new(),
    })
}

const NETWORK_FS: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "9p",
    "virtiofs",
    "ceph",
    "glusterfs",
    "afs",
    "fuse.sshfs",
    "fuse.rclone",
    "davfs",
    "fuse.davfs2",
    "fuse.s3fs",
    "fuse.gvfsd-fuse",
];

fn is_network(fs: &str) -> bool {
    NETWORK_FS.contains(&fs) || fs.starts_with("nfs")
}

fn is_cow(fs: &str) -> bool {
    matches!(fs, "btrfs" | "zfs" | "bcachefs")
}

fn is_log_structured(fs: &str) -> bool {
    matches!(fs, "f2fs" | "nilfs2")
}

fn stacked_encryption(fs: &str) -> Option<&'static str> {
    match fs {
        "ecryptfs" => Some("ecryptfs"),
        "fuse.gocryptfs" => Some("gocryptfs"),
        "fuse.cryfs" => Some("cryfs"),
        "fuse.encfs" => Some("encfs"),
        _ => None,
    }
}

fn stack_for(probe: &Probe, m: &MountEntry) -> Option<BlockStack> {
    if m.major != 0 {
        if let Some(s) = probe.sysfs.stack(m.major, m.minor) {
            return Some(s);
        }
    }
    // Btrfs and others report an anonymous device: follow the source node.
    if m.source.starts_with("/dev/") {
        let rdev = std::fs::metadata(&m.source).ok()?.rdev();
        return probe
            .sysfs
            .stack(mountinfo::dev_major(rdev), mountinfo::dev_minor(rdev));
    }
    None
}

fn journal_for(probe: &Probe, fs: &str, m: &MountEntry, stack: Option<&BlockStack>) -> Journal {
    let j = |mode: &str, source: &str, confident: bool| Journal {
        mode: mode.into(),
        source: source.into(),
        confident,
    };
    match fs {
        "ext3" | "ext4" => {
            if let Some(top) = stack.map(|s| s.top.clone()) {
                let p = probe.proc_root.join("fs/ext4").join(&top).join("options");
                if let Ok(text) = std::fs::read_to_string(p) {
                    if let Some(v) = text.lines().find_map(|l| l.trim().strip_prefix("data=")) {
                        return j(v, "/proc/fs/ext4/<dev>/options", true);
                    }
                }
            }
            match m.option_value("data") {
                Some(v) => j(v, "mount options", true),
                None => j("ordered", "ext4 default (not confirmed)", false),
            }
        }
        "ext2" | "vfat" | "exfat" | "msdos" => j("none", "filesystem type", true),
        "xfs" | "jfs" | "reiserfs" => j("metadata_only", "filesystem type", true),
        "ntfs" | "ntfs3" => j("metadata_only", "filesystem type", true),
        _ if is_cow(fs) => j("copy_on_write", "filesystem type", true),
        _ if is_log_structured(fs) => j("log_structured", "filesystem type", true),
        "tmpfs" | "ramfs" => j("not_applicable", "filesystem type", true),
        _ => j("unknown", "not determinable for this filesystem", false),
    }
}

fn snapshots_for(fs: &str, m: &MountEntry) -> Snapshots {
    let possible = is_cow(fs) || is_log_structured(fs) && fs == "nilfs2";
    let mut snapshot_dir = None;
    let mut snapshot_entries = None;
    if possible {
        for rel in [".snapshots", ".zfs/snapshot"] {
            let p = m.mount_point.join(rel);
            if std::fs::symlink_metadata(&p).is_ok_and(|md| md.is_dir()) {
                snapshot_entries = std::fs::read_dir(&p)
                    .ok()
                    .map(|rd| rd.take(10_000).filter(|e| e.is_ok()).count());
                snapshot_dir = Some(p);
                break;
            }
        }
    }
    Snapshots {
        possible,
        snapshot_dir,
        snapshot_entries,
    }
}

pub fn inspect_with(probe: &Probe, path: &Path) -> PathInspection {
    let meta = std::fs::symlink_metadata(path).ok();
    let exists = meta.is_some();
    let is_symlink = meta.as_ref().is_some_and(|m| m.file_type().is_symlink());
    let is_file = meta.as_ref().is_some_and(|m| m.is_file());
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    let reg = meta.as_ref().filter(|m| m.is_file());
    let size_bytes = reg.map(|m| m.len());
    let hard_links = reg.map(|m| m.nlink());
    let sparse = reg.map(|m| m.blocks().saturating_mul(512) < m.len());
    let identity = meta.as_ref().map(|m| FileIdentity {
        dev: m.dev(),
        ino: m.ino(),
    });
    let ctime_ns = meta
        .as_ref()
        .map(|m| m.ctime() as i128 * 1_000_000_000 + m.ctime_nsec() as i128)
        .unwrap_or(0);

    // Resolve the parent, keep the final component as named.
    let lex_parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let canon_parent = std::fs::canonicalize(&lex_parent).ok();
    let canonical_path = match (path.file_name(), &canon_parent) {
        (Some(n), Some(cp)) => Some(cp.join(n)),
        _ => std::fs::canonicalize(path).ok(),
    };
    let lookup_path = canonical_path
        .clone()
        .or_else(|| canon_parent.clone())
        .unwrap_or_else(|| absolute(path));

    let mut boundary = MountBoundary::default();
    if let (Some(cp), Some(id)) = (&canon_parent, identity) {
        let parent_dev = std::fs::metadata(cp).map(|m| m.dev()).ok();
        boundary.is_mount_point = path.file_name().is_some() && parent_dev != Some(id.dev);
        boundary.resolved_through_symlink = lexical_clean(&absolute(&lex_parent)) != *cp;
        if boundary.resolved_through_symlink {
            boundary.crosses_filesystem = symlink_crossing(&absolute(&lex_parent), Some(id.dev));
        }
    }

    // Mount lookup by device number first.
    let (mount_entry, method, src) = match &probe.mounts {
        Some(ms) => match mountinfo::lookup(ms, identity.map(|i| i.dev), &lookup_path) {
            Some((m, how)) => (Some(m.clone()), how, "proc_mountinfo"),
            None => (None, MatchMethod::PathPrefix, "proc_mountinfo"),
        },
        None => (
            findmnt_fallback(&lookup_path),
            MatchMethod::PathPrefix,
            "findmnt",
        ),
    };
    if let (Some(m), Some(cp)) = (&mount_entry, &canonical_path) {
        if !is_dir && m.mount_point == *cp {
            boundary.is_mount_point = true;
        }
    }

    let fs = mount_entry
        .as_ref()
        .map(|m| m.fs_type.to_ascii_lowercase())
        .unwrap_or_default();
    let stack = mount_entry.as_ref().and_then(|m| stack_for(probe, m));
    let network = is_network(&fs) || fs.starts_with("fuse") && stacked_encryption(&fs).is_none();
    let volatile = matches!(fs.as_str(), "tmpfs" | "ramfs");
    let layered = matches!(fs.as_str(), "overlay" | "overlayfs" | "aufs");
    let copy_on_write = is_cow(&fs) || is_log_structured(&fs);
    let has_loop = stack.as_ref().is_some_and(|s| {
        s.layers
            .iter()
            .any(|l| l.kind == super::blockdev::LayerKind::Loop)
    });

    let medium = match &stack {
        Some(s) if s.mixed_media() => Medium::Mixed,
        Some(s) => match s.rotational() {
            Some(true) => Medium::Hdd,
            Some(false) => Medium::Ssd,
            None => Medium::Unknown,
        },
        None if network || volatile || fs == "zfs" => Medium::NotBlockBacked,
        None => {
            if mount_entry
                .as_ref()
                .is_some_and(|m| m.source.contains("nvme"))
            {
                Medium::Ssd
            } else {
                Medium::Unknown
            }
        }
    };

    let file_crypt = statx_encrypted(path);
    let encryption = Encryption {
        block_layer: match &stack {
            Some(s) if s.crypt_layer().is_some() => Detection::Detected,
            Some(_) => Detection::NotDetected,
            None => Detection::Unknown,
        },
        block_layer_type: stack
            .as_ref()
            .and_then(|s| s.crypt_layer().and_then(|l| l.detail.clone())),
        file_level: match (stacked_encryption(&fs), file_crypt) {
            (Some(_), _) | (_, Some(true)) => Detection::Detected,
            (None, Some(false)) => Detection::NotDetected,
            (None, None) => Detection::Unknown,
        },
        file_level_type: stacked_encryption(&fs)
            .map(String::from)
            .or_else(|| (file_crypt == Some(true)).then(|| "fscrypt".to_string())),
    };
    let discard = Discard {
        mount_option: mount_entry.as_ref().and_then(|m| {
            m.all_options()
                .into_iter()
                .find(|o| o == "discard" || o.starts_with("discard=") || o == "nodiscard")
        }),
        device_supported: stack.as_ref().and_then(|s| s.discard_supported()),
    };
    let journal = match &mount_entry {
        Some(m) => journal_for(probe, &fs, m, stack.as_ref()),
        None => Journal {
            mode: "unknown".into(),
            source: "mount not found".into(),
            confident: false,
        },
    };
    let snapshots = match &mount_entry {
        Some(m) => snapshots_for(&fs, m),
        None => Snapshots {
            possible: false,
            snapshot_dir: None,
            snapshot_entries: None,
        },
    };
    let storage = StorageCapabilities {
        medium,
        block_stack: stack.clone(),
        copy_on_write,
        network,
        volatile,
        layered,
        encryption,
        discard,
        journal,
        snapshots,
    };

    let (storage_class, mut notes) =
        super::classify::classify(&fs, mount_entry.is_some(), &storage, has_loop);
    let advice = advise(storage_class, is_file);
    if mount_entry.as_ref().is_some_and(|m| m.has_option("ro")) {
        notes.push("Mount is read-only.".into());
    }
    if method == MatchMethod::PathPrefix && mount_entry.is_some() {
        notes.push(
            "Mount matched by path prefix, not by device number (nested subvolume or fallback); filesystem details are less certain.".into(),
        );
    }

    let mut insp = PathInspection {
        path: path.to_path_buf(),
        canonical_path,
        exists,
        is_file,
        is_dir,
        is_symlink,
        hard_links,
        sparse,
        size_bytes,
        identity,
        filesystem_type: mount_entry.as_ref().map(|m| m.fs_type.clone()),
        mount_point: mount_entry
            .as_ref()
            .map(|m| m.mount_point.to_string_lossy().into_owned()),
        mount_options: mount_entry
            .as_ref()
            .map(|m| m.all_options())
            .unwrap_or_default(),
        source_device: mount_entry.as_ref().map(|m| m.source.clone()),
        storage_class,
        advice,
        rotational: stack.as_ref().and_then(|s| s.rotational()),
        notes,
        mount: mount_entry.map(|m| MountDetails {
            options: m.all_options(),
            mount_point: m.mount_point,
            source: m.source,
            fs_type: m.fs_type,
            root: m.root,
            match_method: method,
            source_of_truth: src,
        }),
        storage,
        mount_boundary: boundary,
        limitations: Vec::new(),
        guidance: Vec::new(),
        ctime_ns,
    };
    let (l, g) = super::classify::limitations_and_guidance(&insp);
    insp.limitations = l;
    insp.guidance = g;
    insp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::blockdev::tests::fake_sysfs;

    fn probe_with(mounts: &str, sysfs: Sysfs, proc_root: PathBuf) -> Probe {
        Probe {
            mounts: Some(mountinfo::parse(mounts)),
            sysfs,
            proc_root,
        }
    }

    /// Make the fake sysfs resolve the device in `line` to `target`.
    fn point_dev(sysfs: &Sysfs, line: &str, target: &str) {
        let majmin = line.split(' ').nth(2).unwrap();
        let link = sysfs.root.join(format!("dev/block/{majmin}"));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(sysfs.root.join(target), link).unwrap();
    }

    /// A real temp file, with a synthetic mount table whose device number
    /// matches it, so detection runs end to end without root.
    fn file_on(fs_line: impl Fn(u32, u32) -> String) -> (tempfile::TempDir, PathBuf, String) {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f.txt");
        std::fs::write(&f, b"hello").unwrap();
        let dev = std::fs::metadata(&f).unwrap().dev();
        let line = fs_line(mountinfo::dev_major(dev), mountinfo::dev_minor(dev));
        (d, f, line)
    }

    #[test]
    fn luks_ssd_ext4_data_journal() {
        let (_s, sysfs) = fake_sysfs();
        let proc_root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(proc_root.path().join("fs/ext4/dm-1")).unwrap();
        std::fs::write(
            proc_root.path().join("fs/ext4/dm-1/options"),
            "rw\ndata=journal\n",
        )
        .unwrap();
        let (_d, f, line) = file_on(|ma, mi| {
            format!("1 0 {ma}:{mi} / / rw,relatime - ext4 /dev/mapper/vg-root rw,discard\n")
        });
        // Point the file's device at the LVM-on-LUKS-on-NVMe stack.
        point_dev(&sysfs, &line, "devices/virtual/block/dm-1");
        let p = probe_with(&line, sysfs, proc_root.path().to_path_buf());
        let i = inspect_with(&p, &f);
        assert!(i.is_file && i.exists);
        assert_eq!(i.filesystem_type.as_deref(), Some("ext4"));
        assert_eq!(i.storage.medium, Medium::Ssd);
        assert_eq!(i.storage_class, StorageClass::SsdFlash);
        assert_eq!(i.storage.encryption.block_layer, Detection::Detected);
        assert_eq!(
            i.storage.encryption.block_layer_type.as_deref(),
            Some("LUKS2")
        );
        assert_eq!(i.storage.journal.mode, "journal");
        assert!(i.storage.journal.confident);
        assert_eq!(i.storage.discard.mount_option.as_deref(), Some("discard"));
        assert_eq!(i.storage.discard.device_supported, Some(true));
        assert!(
            i.guidance.iter().any(|g| g.contains("LUKS")),
            "{:?}",
            i.guidance
        );
        assert!(i.limitations.iter().any(|l| l.contains("data=journal")));
        assert_eq!(i.mount.as_ref().unwrap().match_method, MatchMethod::Device);
    }

    #[test]
    fn btrfs_is_cow_with_snapshot_warning() {
        let (_s, sysfs) = fake_sysfs();
        let (d, f, line) = file_on(|ma, mi| {
            format!("1 0 {ma}:{mi} /@ / rw - btrfs /dev/nonexistent rw,ssd,subvol=/@\n")
        });
        let mp = d.path().to_path_buf();
        let line = line.replace(" /@ / ", &format!(" /@ {} ", mp.display()));
        std::fs::create_dir(mp.join(".snapshots")).unwrap();
        std::fs::create_dir(mp.join(".snapshots/1")).unwrap();
        let i = inspect_with(&probe_with(&line, sysfs, "/nonexistent".into()), &f);
        assert_eq!(i.storage_class, StorageClass::CowFilesystem);
        assert!(i.storage.copy_on_write && i.storage.snapshots.possible);
        assert_eq!(i.storage.snapshots.snapshot_entries, Some(1));
        assert!(i.limitations.iter().any(|l| l.contains("napshot")));
    }

    #[test]
    fn tmpfs_and_network_are_not_block_backed() {
        let (_s, sysfs) = fake_sysfs();
        let (_d, f, line) = file_on(|ma, mi| format!("1 0 {ma}:{mi} / / rw - tmpfs tmpfs rw\n"));
        let i = inspect_with(&probe_with(&line, sysfs, "/x".into()), &f);
        assert!(i.storage.volatile);
        assert_eq!(i.storage.medium, Medium::NotBlockBacked);
        assert_eq!(i.storage_class, StorageClass::NetworkOrVirtual);
        assert!(i.limitations.iter().any(|l| l.contains("swap")));

        let (_s, sysfs) = fake_sysfs();
        let (_d, f, line) =
            file_on(|ma, mi| format!("1 0 {ma}:{mi} / / rw - nfs4 192.0.2.1:/e rw\n"));
        let i = inspect_with(&probe_with(&line, sysfs, "/x".into()), &f);
        assert!(i.storage.network);
        assert_eq!(i.storage_class, StorageClass::NetworkOrVirtual);
        assert!(i.limitations.iter().any(|l| l.contains("server")));
    }

    #[test]
    fn hdd_ext4_is_overwrite_meaningful() {
        let (_s, sysfs) = fake_sysfs();
        let (_d, f, line) = file_on(|ma, mi| format!("1 0 {ma}:{mi} / / rw - ext4 /dev/sda1 rw\n"));
        point_dev(&sysfs, &line, "devices/pci/ata1/block/sda/sda1");
        let i = inspect_with(&probe_with(&line, sysfs, "/x".into()), &f);
        assert_eq!(i.storage.medium, Medium::Hdd);
        assert_eq!(i.storage_class, StorageClass::HddTraditional);
        assert_eq!(i.advice, DeleteAdvice::OverwriteMeaningful);
        assert_eq!(i.storage.journal.mode, "ordered");
        assert!(!i.storage.journal.confident);
        assert_eq!(i.storage.encryption.block_layer, Detection::NotDetected);
    }

    #[test]
    fn unknown_mount_is_unknown() {
        let (_s, sysfs) = fake_sysfs();
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        let i = inspect_with(&probe_with("", sysfs, "/x".into()), &f);
        assert!(i.mount.is_none());
        assert_eq!(i.storage_class, StorageClass::Unknown);
        assert_eq!(i.advice, DeleteAdvice::RequireAcknowledgement);
    }

    #[test]
    fn symlinked_directory_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("f"), b"x").unwrap();
        std::os::unix::fs::symlink(&real, d.path().join("via")).unwrap();
        let i = inspect_path(&d.path().join("via/f")).unwrap();
        assert!(i.mount_boundary.resolved_through_symlink);
        assert!(!i.mount_boundary.is_mount_point);
        assert!(
            !i.mount_boundary.crosses_filesystem,
            "same temp dir, same fs"
        );
        assert_eq!(
            i.canonical_path.unwrap(),
            std::fs::canonicalize(&real).unwrap().join("f")
        );
        let i = inspect_path(&real.join("f")).unwrap();
        assert!(!i.mount_boundary.resolved_through_symlink);
    }

    #[test]
    fn symlink_into_another_filesystem_is_detected_when_available() {
        // Opportunistic: only meaningful when the temp dir and the cargo
        // target dir live on different filesystems.
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let (da, db) = (
            std::fs::metadata(a.path()).unwrap().dev(),
            std::fs::metadata(b.path()).unwrap().dev(),
        );
        std::fs::write(b.path().join("f"), b"x").unwrap();
        std::os::unix::fs::symlink(b.path(), a.path().join("link")).unwrap();
        let i = inspect_path(&a.path().join("link/f")).unwrap();
        assert!(i.mount_boundary.resolved_through_symlink);
        assert_eq!(i.mount_boundary.crosses_filesystem, da != db);
    }

    #[test]
    fn root_and_missing_paths() {
        let i = inspect_path(Path::new("/")).unwrap();
        assert!(i.is_dir && i.mount.is_some());
        assert_eq!(i.advice, DeleteAdvice::NotApplicable);
        let i = inspect_path(Path::new("/nonexistent/fileshred-x")).unwrap();
        assert!(!i.exists && i.identity.is_none());
    }

    #[test]
    fn findmnt_raw_line() {
        let m = parse_findmnt_raw("259:3 /mnt/a\\x20b /dev/nvme0n1p3 ext4 rw,relatime").unwrap();
        assert_eq!(m.mount_point, PathBuf::from("/mnt/a b"));
        assert_eq!((m.major, m.minor), (259, 3));
        assert!(parse_findmnt_raw("short line").is_none());
    }
}
