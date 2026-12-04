use super::detect::{Detection, Medium, PathInspection, StorageCapabilities};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StorageClass {
    HddTraditional,
    SsdFlash,
    CowFilesystem,
    NetworkOrVirtual,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeleteAdvice {
    /// Multi-pass overwrite may be meaningful (classic HDD + non-CoW).
    OverwriteMeaningful,
    /// Overwrite is theater; refuse guaranteed wipe.
    OverwriteNotMeaningful,
    /// Need user force / acknowledgment.
    RequireAcknowledgement,
    /// Path unsuitable (dir, missing, etc.)
    NotApplicable,
}

pub fn advise(class: StorageClass, is_file: bool) -> DeleteAdvice {
    if !is_file {
        return DeleteAdvice::NotApplicable;
    }
    match class {
        StorageClass::HddTraditional => DeleteAdvice::OverwriteMeaningful,
        StorageClass::SsdFlash
        | StorageClass::CowFilesystem
        | StorageClass::NetworkOrVirtual
        | StorageClass::Unknown => DeleteAdvice::RequireAcknowledgement,
    }
}

impl StorageClass {
    pub fn explain(self) -> &'static str {
        match self {
            Self::HddTraditional => {
                "Traditional rotational disk with non-CoW FS: multi-pass overwrite can reduce recoverability of current file contents, but journaling, remapped sectors, and prior copies may remain."
            }
            Self::SsdFlash => {
                "SSD/NVMe: wear-leveling and TRIM mean overwriting a file's logical blocks does not guarantee physical erasure."
            }
            Self::CowFilesystem => {
                "Copy-on-write filesystem (Btrfs/ZFS/etc.): old extents can remain until GC/balance; snapshots retain data."
            }
            Self::NetworkOrVirtual => {
                "Remote or virtualized storage: local overwrite does not control remote retention, snapshots, or backups."
            }
            Self::Unknown => {
                "Storage characteristics unknown: treat secure delete as unproven."
            }
        }
    }
}

/// Classify one file's storage from its detected capabilities.
pub fn classify(
    fs: &str,
    mount_known: bool,
    caps: &StorageCapabilities,
    has_loop: bool,
) -> (StorageClass, Vec<String>) {
    let mut notes = Vec::new();
    if !mount_known {
        notes.push("Could not determine the mount for this path; storage is unknown.".into());
        return (StorageClass::Unknown, notes);
    }
    if caps.network {
        notes.push(format!(
            "{fs}: network/FUSE filesystem; the physical media is remote or abstracted."
        ));
        return (StorageClass::NetworkOrVirtual, notes);
    }
    if caps.volatile || caps.layered {
        notes.push(format!(
            "{fs}: volatile or layered filesystem; underlying layers or swap may retain data."
        ));
        return (StorageClass::NetworkOrVirtual, notes);
    }
    if caps.copy_on_write {
        notes.push(format!(
            "{fs} writes out of place (copy-on-write/log-structured); overwrites do not reliably reach old extents."
        ));
        return (StorageClass::CowFilesystem, notes);
    }
    if has_loop {
        notes.push("Filesystem is on a loop device backed by a file on another filesystem.".into());
        return (StorageClass::NetworkOrVirtual, notes);
    }
    match caps.medium {
        Medium::Hdd => {
            notes.push("Block device reports rotational=1 (classic HDD behaviour likely).".into());
            (StorageClass::HddTraditional, notes)
        }
        Medium::Ssd | Medium::Mixed => {
            notes.push("Block device reports rotational=0 (SSD/NVMe/flash). Wear-leveling and TRIM defeat overwrite guarantees.".into());
            if caps.medium == Medium::Mixed {
                notes.push(
                    "The device stack mixes rotational and flash devices; treated as flash.".into(),
                );
            }
            (StorageClass::SsdFlash, notes)
        }
        Medium::NotBlockBacked | Medium::Unknown => {
            notes.push("Could not determine whether the device is rotational; treating storage as unknown.".into());
            (StorageClass::Unknown, notes)
        }
    }
}

/// Per-file limitations and storage/encryption-aware guidance.
pub fn limitations_and_guidance(i: &PathInspection) -> (Vec<String>, Vec<String>) {
    let mut lim = Vec::new();
    let mut g = Vec::new();
    let s = &i.storage;
    let fs = i
        .filesystem_type
        .clone()
        .unwrap_or_else(|| "unknown".into());
    let flash = matches!(s.medium, Medium::Ssd | Medium::Mixed);

    lim.push(
        "No software overwrite guarantees physical erasure; fileshred never claims it.".into(),
    );
    match i.storage_class {
        StorageClass::SsdFlash => lim.push(
            "SSD/NVMe/flash: the controller remaps writes (wear-leveling), so overwriting the file's logical blocks does not reach the old physical pages; over-provisioned and retired cells can keep old data.".into(),
        ),
        StorageClass::CowFilesystem => lim.push(format!(
            "{fs} is copy-on-write/log-structured: an overwrite allocates new blocks and the old extents stay until reused."
        )),
        StorageClass::NetworkOrVirtual if s.network => lim.push(
            "Network filesystem: the data lives on a server; local overwrite does not control server-side caching, snapshots or backups.".into(),
        ),
        StorageClass::NetworkOrVirtual if s.volatile => lim.push(
            "tmpfs/ramfs: contents live in RAM and may have been written to swap; nothing on disk is overwritten unless swapped.".into(),
        ),
        StorageClass::NetworkOrVirtual if s.layered => lim.push(
            "overlay filesystem: lower layers keep the original file; only the upper copy is affected.".into(),
        ),
        StorageClass::NetworkOrVirtual => lim.push(
            "Virtual storage (loop/virtual device): the backing store is a file or image elsewhere with its own retention.".into(),
        ),
        StorageClass::Unknown => lim.push("Storage type could not be determined; treat secure deletion as unproven.".into()),
        StorageClass::HddTraditional => lim.push(
            "HDD: overwrite reaches the file's current blocks only; remapped sectors, earlier copies (editor temp files, previous saves) and backups are not touched.".into(),
        ),
    }
    if s.snapshots.possible {
        match (&s.snapshots.snapshot_dir, s.snapshots.snapshot_entries) {
            (Some(d), n) => lim.push(format!(
                "Snapshots: {} exists ({} entr{}); snapshots keep earlier versions of this file.",
                d.display(),
                n.map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                if n == Some(1) { "y" } else { "ies" }
            )),
            (None, _) => lim.push(format!(
                "Snapshots: {fs} supports snapshots, which keep earlier versions of this file; fileshred cannot enumerate them without privileges."
            )),
        }
    }
    match s.journal.mode.as_str() {
        "journal" => lim.push(
            "ext4 data=journal: file contents are written to the journal too, so old data may persist there after overwrite.".into(),
        ),
        "writeback" | "ordered" | "metadata_only" => lim.push(format!(
            "Journal ({}): file names and metadata may remain in the journal.",
            s.journal.mode
        )),
        _ => {}
    }
    if s.discard.mount_option.as_deref() == Some("nodiscard")
        || (flash && s.discard.mount_option.is_none())
    {
        if flash {
            lim.push("TRIM is not issued on delete for this mount (no discard option); freed blocks are trimmed only by a periodic fstrim, if configured. Even TRIM does not guarantee immediate erasure.".into());
        }
    } else if s.discard.mount_option.is_some() && flash {
        lim.push("TRIM/discard is enabled on this mount; the drive is told the blocks are free, but when (and whether) it physically erases them is firmware-dependent.".into());
    }
    if i.hard_links.is_some_and(|n| n > 1) {
        lim.push(format!(
            "{} hard links: other names still reference this data.",
            i.hard_links.unwrap_or(0)
        ));
    }
    if i.sparse == Some(true) {
        lim.push(
            "Sparse file: holes are filled during overwrite (writes more than the allocated size)."
                .into(),
        );
    }
    if i.mount_boundary.is_mount_point {
        lim.push("This path is a mount point (e.g. a bind-mounted file); fileshred will not overwrite or unlink across a mount boundary.".into());
    }
    if i.mount_boundary.crosses_filesystem {
        lim.push("The path goes through a symlinked directory into a different filesystem; it was classified by where the file really is.".into());
    }

    // Encryption-aware guidance.
    let crypt = s.encryption.block_layer == Detection::Detected;
    let ctype = s
        .encryption
        .block_layer_type
        .clone()
        .unwrap_or_else(|| "dm-crypt".into());
    if crypt && flash {
        g.push(format!(
            "This filesystem is on dm-crypt ({ctype}) over flash. Old copies left by wear-leveling are ciphertext and stay unreadable only while the volume key and passphrases stay secret. Making every remnant unrecoverable means destroying the key (erasing the {ctype} header / key slots), which destroys the whole volume — fileshred never does this."
        ));
    } else if crypt {
        g.push(format!(
            "This filesystem is on dm-crypt ({ctype}). Remnants (journal, old copies) are ciphertext under the volume key; protect or retire the key to protect them."
        ));
    } else if flash && s.encryption.block_layer == Detection::NotDetected {
        g.push("No block-layer encryption was detected below this filesystem. Plaintext may persist in flash cells fileshred cannot reach. For sensitive data use full-disk encryption (e.g. LUKS) so that destroying the key is possible; a device-wide sanitize (vendor secure erase / NVMe format with crypto erase) affects the entire drive.".into());
    }
    if s.encryption.file_level == Detection::Detected {
        g.push(format!(
            "The file is under {} encryption; remnants are ciphertext under that key.",
            s.encryption
                .file_level_type
                .as_deref()
                .unwrap_or("file-level")
        ));
    }
    if s.copy_on_write && s.snapshots.possible {
        g.push(format!(
            "On {fs}, delete or expire snapshots that contain the file (e.g. with your snapshot tool) if earlier versions must go too; then rely on encryption for the freed extents."
        ));
    }
    if s.network {
        g.push("Ask the server operator about snapshots, versioning and backups that retain this file.".into());
    }
    if s.volatile {
        g.push(
            "Use encrypted swap (or none) so that tmpfs pages written to swap are protected."
                .into(),
        );
    }
    (lim, g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdd_file_ok() {
        assert_eq!(
            advise(StorageClass::HddTraditional, true),
            DeleteAdvice::OverwriteMeaningful
        );
    }

    #[test]
    fn ssd_requires_ack() {
        assert_eq!(
            advise(StorageClass::SsdFlash, true),
            DeleteAdvice::RequireAcknowledgement
        );
    }

    #[test]
    fn dir_not_applicable() {
        assert_eq!(
            advise(StorageClass::HddTraditional, false),
            DeleteAdvice::NotApplicable
        );
    }
}
