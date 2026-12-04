//! Block-device facts from sysfs: rotational flag, discard support, and the
//! stacking chain (partition → dm-crypt / LVM / md RAID → disks).
//!
//! Everything is read from a sysfs root that tests can replace with a fake
//! directory tree. Nothing here needs root.

use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerKind {
    Partition,
    /// dm-crypt mapping; `detail` holds the type from dm/uuid (e.g. LUKS2).
    DmCrypt,
    Lvm,
    DmOther,
    MdRaid,
    Loop,
    Disk,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Layer {
    /// Kernel name (e.g. `nvme0n1p2`, `dm-0`, `sda`).
    pub name: String,
    pub kind: LayerKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Disk {
    pub name: String,
    pub rotational: Option<bool>,
    /// `queue/discard_max_bytes > 0`: the device accepts TRIM/discard.
    pub discard_supported: Option<bool>,
    /// `nvme`, `mmc`, `virtio`, `scsi-or-sata` — inferred from the name.
    pub transport: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct BlockStack {
    /// Kernel name of the device the filesystem sits on.
    pub top: String,
    pub layers: Vec<Layer>,
    pub disks: Vec<Disk>,
}

impl BlockStack {
    pub fn crypt_layer(&self) -> Option<&Layer> {
        self.layers.iter().find(|l| l.kind == LayerKind::DmCrypt)
    }

    /// `Some(true)` if every disk is rotational, `Some(false)` if any disk
    /// is not (conservative: one flash device makes the stack "flash").
    pub fn rotational(&self) -> Option<bool> {
        if self.disks.is_empty() || self.disks.iter().any(|d| d.rotational.is_none()) {
            if self.disks.iter().any(|d| d.rotational == Some(false)) {
                return Some(false);
            }
            return None;
        }
        Some(self.disks.iter().all(|d| d.rotational == Some(true)))
    }

    pub fn mixed_media(&self) -> bool {
        self.disks.iter().any(|d| d.rotational == Some(true))
            && self.disks.iter().any(|d| d.rotational == Some(false))
    }

    pub fn discard_supported(&self) -> Option<bool> {
        if self.disks.iter().any(|d| d.discard_supported.is_none()) || self.disks.is_empty() {
            return None;
        }
        Some(self.disks.iter().all(|d| d.discard_supported == Some(true)))
    }
}

pub struct Sysfs {
    pub root: PathBuf,
}

impl Default for Sysfs {
    fn default() -> Self {
        Self {
            root: PathBuf::from("/sys"),
        }
    }
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

fn transport(name: &str) -> String {
    if name.starts_with("nvme") {
        "nvme"
    } else if name.starts_with("mmcblk") {
        "mmc"
    } else if name.starts_with("vd") {
        "virtio"
    } else if name.starts_with("sd") || name.starts_with("hd") {
        "scsi-or-sata"
    } else {
        "unknown"
    }
    .to_string()
}

impl Sysfs {
    /// Resolve `/sys/dev/block/MAJ:MIN` to the device directory.
    fn device_dir(&self, major: u32, minor: u32) -> Option<PathBuf> {
        let link = self.root.join(format!("dev/block/{major}:{minor}"));
        std::fs::canonicalize(link).ok()
    }

    pub fn stack(&self, major: u32, minor: u32) -> Option<BlockStack> {
        let dir = self.device_dir(major, minor)?;
        let top = dir.file_name()?.to_string_lossy().into_owned();
        let mut st = BlockStack {
            top,
            ..Default::default()
        };
        self.walk(&dir, &mut st, 0);
        Some(st)
    }

    fn walk(&self, dir: &Path, st: &mut BlockStack, depth: u32) {
        if depth > 16 {
            return;
        }
        let Some(name) = dir.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        // A partition's queue lives on its parent disk.
        if dir.join("partition").exists() {
            st.layers.push(Layer {
                name,
                kind: LayerKind::Partition,
                detail: None,
            });
            if let Some(parent) = dir.parent() {
                self.walk(parent, st, depth + 1);
            }
            return;
        }
        let slaves: Vec<PathBuf> = std::fs::read_dir(dir.join("slaves"))
            .map(|rd| {
                let mut v: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok())
                    .filter_map(|e| std::fs::canonicalize(e.path()).ok())
                    .collect();
                v.sort();
                v
            })
            .unwrap_or_default();
        if !slaves.is_empty() {
            let (kind, detail) = if let Some(uuid) = read_trim(&dir.join("dm/uuid")) {
                if let Some(rest) = uuid.strip_prefix("CRYPT-") {
                    let t = rest.split('-').next().unwrap_or("").to_string();
                    (
                        LayerKind::DmCrypt,
                        Some(if t.is_empty() { "dm-crypt".into() } else { t }),
                    )
                } else if uuid.starts_with("LVM-") {
                    (LayerKind::Lvm, None)
                } else {
                    (
                        LayerKind::DmOther,
                        Some(uuid.split('-').next().unwrap_or("").to_string()),
                    )
                }
            } else if let Some(level) = read_trim(&dir.join("md/level")) {
                (LayerKind::MdRaid, Some(level))
            } else {
                (LayerKind::DmOther, None)
            };
            st.layers.push(Layer { name, kind, detail });
            for s in slaves {
                self.walk(&s, st, depth + 1);
            }
            return;
        }
        if name.starts_with("loop") {
            st.layers.push(Layer {
                name: name.clone(),
                kind: LayerKind::Loop,
                detail: read_trim(&dir.join("loop/backing_file")).map(|_| "file-backed".into()),
            });
        }
        let rotational = read_trim(&dir.join("queue/rotational")).map(|v| v == "1");
        let discard_supported = read_trim(&dir.join("queue/discard_max_bytes"))
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v > 0);
        if !st.disks.iter().any(|d| d.name == name) {
            st.layers.push(Layer {
                name: name.clone(),
                kind: LayerKind::Disk,
                detail: None,
            });
            st.disks.push(Disk {
                transport: transport(&name),
                name,
                rotational,
                discard_supported,
            });
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// Build a fake sysfs:
    ///   1008:1    -> sda/sda1 (HDD partition)
    ///   1259:2  -> nvme0n1/nvme0n1p2 (flash partition)
    ///   1254:0  -> dm-0 (LUKS2) on nvme0n1p2
    ///   1254:1  -> dm-1 (LVM) on dm-0
    ///   1009:0    -> md0 raid1 on sda1 + nvme0n1p2 (mixed)
    pub fn fake_sysfs() -> (tempfile::TempDir, Sysfs) {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        let dev = r.join("devices");
        let mk = |p: &Path, files: &[(&str, &str)]| {
            fs::create_dir_all(p).unwrap();
            for (f, v) in files {
                let fp = p.join(f);
                fs::create_dir_all(fp.parent().unwrap()).unwrap();
                fs::write(fp, v).unwrap();
            }
        };
        let sda = dev.join("pci/ata1/block/sda");
        mk(
            &sda,
            &[
                ("queue/rotational", "1\n"),
                ("queue/discard_max_bytes", "0\n"),
            ],
        );
        mk(&sda.join("sda1"), &[("partition", "1\n")]);
        let nvme = dev.join("pci/nvme/nvme0/nvme0n1");
        mk(
            &nvme,
            &[
                ("queue/rotational", "0\n"),
                ("queue/discard_max_bytes", "2199023255040\n"),
            ],
        );
        mk(&nvme.join("nvme0n1p2"), &[("partition", "2\n")]);
        let dm0 = dev.join("virtual/block/dm-0");
        mk(
            &dm0,
            &[
                ("dm/uuid", "CRYPT-LUKS2-0123abcd-root\n"),
                ("queue/rotational", "0\n"),
            ],
        );
        fs::create_dir_all(dm0.join("slaves")).unwrap();
        symlink(nvme.join("nvme0n1p2"), dm0.join("slaves/nvme0n1p2")).unwrap();
        let dm1 = dev.join("virtual/block/dm-1");
        mk(&dm1, &[("dm/uuid", "LVM-abcdef\n")]);
        fs::create_dir_all(dm1.join("slaves")).unwrap();
        symlink(&dm0, dm1.join("slaves/dm-0")).unwrap();
        let md0 = dev.join("virtual/block/md0");
        mk(&md0, &[("md/level", "raid1\n")]);
        fs::create_dir_all(md0.join("slaves")).unwrap();
        symlink(sda.join("sda1"), md0.join("slaves/sda1")).unwrap();
        symlink(nvme.join("nvme0n1p2"), md0.join("slaves/nvme0n1p2")).unwrap();
        let db = r.join("dev/block");
        fs::create_dir_all(&db).unwrap();
        symlink(sda.join("sda1"), db.join("1008:1")).unwrap();
        symlink(nvme.join("nvme0n1p2"), db.join("1259:2")).unwrap();
        symlink(&dm0, db.join("1254:0")).unwrap();
        symlink(&dm1, db.join("1254:1")).unwrap();
        symlink(&md0, db.join("1009:0")).unwrap();
        let s = Sysfs {
            root: r.to_path_buf(),
        };
        (t, s)
    }

    #[test]
    fn hdd_partition() {
        let (_t, s) = fake_sysfs();
        let st = s.stack(1008, 1).unwrap();
        assert_eq!(st.top, "sda1");
        assert_eq!(st.rotational(), Some(true));
        assert_eq!(st.discard_supported(), Some(false));
        assert!(st.crypt_layer().is_none());
        assert_eq!(st.disks[0].transport, "scsi-or-sata");
    }

    #[test]
    fn luks_on_lvm_on_nvme() {
        let (_t, s) = fake_sysfs();
        let st = s.stack(1254, 1).unwrap();
        assert_eq!(st.top, "dm-1");
        let kinds: Vec<_> = st.layers.iter().map(|l| l.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                LayerKind::Lvm,
                LayerKind::DmCrypt,
                LayerKind::Partition,
                LayerKind::Disk
            ]
        );
        assert_eq!(st.crypt_layer().unwrap().detail.as_deref(), Some("LUKS2"));
        assert_eq!(st.rotational(), Some(false));
        assert_eq!(st.discard_supported(), Some(true));
        assert_eq!(st.disks[0].transport, "nvme");
    }

    #[test]
    fn mixed_raid_counts_as_flash() {
        let (_t, s) = fake_sysfs();
        let st = s.stack(1009, 0).unwrap();
        assert!(st.mixed_media());
        assert_eq!(st.rotational(), Some(false));
        assert_eq!(st.layers[0].detail.as_deref(), Some("raid1"));
        assert_eq!(st.discard_supported(), Some(false));
    }

    #[test]
    fn unknown_device_is_none() {
        let (_t, s) = fake_sysfs();
        assert!(s.stack(1, 1).is_none());
    }
}
