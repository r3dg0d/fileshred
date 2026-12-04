//! `/proc/self/mountinfo` parsing and per-file mount lookup.
//!
//! The mount a file lives on is found from the file's own device number
//! (`st_dev`), not from the argument string, so a path that leads through a
//! symlinked directory or into a nested mount is classified by where the
//! file really is. When no mount matches the device (for example a nested
//! Btrfs subvolume that was not mounted separately) the longest mount point
//! that prefixes the canonical path is used, and the result says so.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MountEntry {
    pub mount_id: u64,
    pub major: u32,
    pub minor: u32,
    /// Root of the mount within its filesystem (bind mounts / subvolumes).
    pub root: String,
    pub mount_point: PathBuf,
    pub mount_options: Vec<String>,
    pub fs_type: String,
    pub source: String,
    pub super_options: Vec<String>,
}

impl MountEntry {
    /// Mount and superblock options combined (deduplicated).
    pub fn all_options(&self) -> Vec<String> {
        let mut v = self.mount_options.clone();
        for o in &self.super_options {
            if !v.contains(o) {
                v.push(o.clone());
            }
        }
        v
    }

    pub fn has_option(&self, name: &str) -> bool {
        self.mount_options
            .iter()
            .chain(self.super_options.iter())
            .any(|o| o == name || o.starts_with(&format!("{name}=")))
    }

    pub fn option_value(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}=");
        self.mount_options
            .iter()
            .chain(self.super_options.iter())
            .find_map(|o| o.strip_prefix(&prefix))
    }
}

/// Undo the octal escapes mountinfo uses for space, tab, newline and `\`.
pub fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') as u32 * 64
                + (b[i + 2] - b'0') as u32 * 8
                + (b[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn split_opts(s: &str) -> Vec<String> {
    s.split(',')
        .filter(|o| !o.is_empty())
        .map(unescape)
        .collect()
}

pub fn parse_line(line: &str) -> Option<MountEntry> {
    let (left, right) = line.split_once(" - ")?;
    let l: Vec<&str> = left.split(' ').collect();
    let r: Vec<&str> = right.split(' ').collect();
    if l.len() < 6 || r.len() < 2 {
        return None;
    }
    let (maj, min) = l[2].split_once(':')?;
    Some(MountEntry {
        mount_id: l[0].parse().ok()?,
        major: maj.parse().ok()?,
        minor: min.parse().ok()?,
        root: unescape(l[3]),
        mount_point: PathBuf::from(unescape(l[4])),
        mount_options: split_opts(l[5]),
        fs_type: r[0].to_string(),
        source: unescape(r[1]),
        super_options: r.get(2).map(|s| split_opts(s)).unwrap_or_default(),
    })
}

pub fn parse(text: &str) -> Vec<MountEntry> {
    text.lines().filter_map(parse_line).collect()
}

pub fn read_live() -> std::io::Result<Vec<MountEntry>> {
    Ok(parse(&std::fs::read_to_string("/proc/self/mountinfo")?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMethod {
    /// The mount's device number equals the file's `st_dev`.
    Device,
    /// No mount had the file's device; longest mount-point prefix used.
    PathPrefix,
}

pub fn dev_major(dev: u64) -> u32 {
    libc::major(dev as libc::dev_t) as u32
}

pub fn dev_minor(dev: u64) -> u32 {
    libc::minor(dev as libc::dev_t) as u32
}

/// Pick the mount for a file with device `dev` at canonical path `canon`.
/// Later entries in mountinfo shadow earlier ones on the same mount point.
pub fn lookup<'a>(
    mounts: &'a [MountEntry],
    dev: Option<u64>,
    canon: &Path,
) -> Option<(&'a MountEntry, MatchMethod)> {
    let best_prefix = |it: &mut dyn Iterator<Item = &'a MountEntry>| {
        let mut best: Option<&'a MountEntry> = None;
        for m in it {
            if canon.starts_with(&m.mount_point)
                && best.map_or(true, |b| {
                    m.mount_point.as_os_str().len() >= b.mount_point.as_os_str().len()
                })
            {
                best = Some(m);
            }
        }
        best
    };
    if let Some(d) = dev {
        let (ma, mi) = (dev_major(d), dev_minor(d));
        let mut same = mounts.iter().filter(|m| m.major == ma && m.minor == mi);
        if let Some(m) = best_prefix(&mut same) {
            return Some((m, MatchMethod::Device));
        }
        // Device matches but the path is not under any of its mount points
        // (e.g. reached through a different bind mount): take the last one.
        if let Some(m) = mounts.iter().rfind(|m| m.major == ma && m.minor == mi) {
            return Some((m, MatchMethod::Device));
        }
    }
    best_prefix(&mut mounts.iter()).map(|m| (m, MatchMethod::PathPrefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
22 1 259:3 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p3 rw,data=ordered
45 22 0:30 / /run rw,nosuid,nodev shared:2 - tmpfs tmpfs rw,size=812k,mode=755
60 22 0:51 /@home /home rw,relatime shared:3 - btrfs /dev/sda2 rw,ssd,discard=async,space_cache=v2,subvolid=257,subvol=/@home
61 22 8:17 / /mnt/my\\040disk rw,relatime - ext4 /dev/sdb1 rw,data=journal
62 22 0:52 / /mnt/share rw - nfs4 192.0.2.10:/export rw,vers=4.2
";

    #[test]
    fn parses_fields_and_escapes() {
        let m = parse(SAMPLE);
        assert_eq!(m.len(), 5);
        assert_eq!(m[0].fs_type, "ext4");
        assert_eq!((m[0].major, m[0].minor), (259, 3));
        assert_eq!(m[2].root, "/@home");
        assert_eq!(m[2].option_value("subvol"), Some("/@home"));
        assert!(m[2].has_option("discard"));
        assert_eq!(m[3].mount_point, PathBuf::from("/mnt/my disk"));
        assert_eq!(m[3].option_value("data"), Some("journal"));
        assert_eq!(m[4].source, "192.0.2.10:/export");
    }

    #[test]
    fn lookup_by_device_beats_prefix() {
        let m = parse(SAMPLE);
        let dev = libc::makedev(8, 17) as u64;
        // Path text says /home but the device is the external disk: the file
        // was reached through a symlink into another filesystem.
        let (e, how) = lookup(&m, Some(dev), Path::new("/home/x/f")).unwrap();
        assert_eq!(e.mount_point, PathBuf::from("/mnt/my disk"));
        assert_eq!(how, MatchMethod::Device);
    }

    #[test]
    fn lookup_falls_back_to_longest_prefix() {
        let m = parse(SAMPLE);
        let dev = libc::makedev(0, 99) as u64; // nested subvolume, unmounted
        let (e, how) = lookup(&m, Some(dev), Path::new("/home/u/snap/f")).unwrap();
        assert_eq!(e.fs_type, "btrfs");
        assert_eq!(how, MatchMethod::PathPrefix);
        let (e, _) = lookup(&m, None, Path::new("/etc/hosts")).unwrap();
        assert_eq!(e.mount_point, PathBuf::from("/"));
        assert!(lookup(&[], None, Path::new("/x")).is_none());
    }

    #[test]
    fn malformed_lines_are_skipped() {
        assert!(parse_line("garbage").is_none());
        assert!(parse_line("1 2 x:y / / rw - ext4 /dev/a rw").is_none());
        assert_eq!(unescape("a\\134b"), "a\\b");
        assert_eq!(unescape("trail\\04"), "trail\\04");
    }
}
