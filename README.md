# fileshred

**Honest secure-delete** — best-effort overwrite with loud, accurate limitations for SSDs, NVMe, TRIM, Btrfs, ZFS, CoW, journaling, encryption, and backups.

Owner: **r3dg0d** · License: **MIT**

> This tool will **never** claim a file is guaranteed physically gone when the storage stack cannot guarantee it.

## Install

```bash
cargo build --release
nix build   # optional
```

## Commands

```bash
fileshred inspect ./secret.txt                 # storage capabilities + limitations
fileshred --json inspect ./secret.txt          # privsec.report/v1
fileshred explain
fileshred delete a.txt b.pdf c.key             # preview all → one confirmation → per-file results
fileshred delete a.txt --dry-run
fileshred delete a.txt --i-understand          # SSD/CoW/unknown: unlink only, after ack
fileshred delete a.txt --force                 # overwrite anyway + loud warning
fileshred delete a.txt b.txt --yes             # skip the prompt (required in scripts)
fileshred delete ./a-link --unlink-only        # remove a symlink itself, never its target
fileshred delete --preview-json a.txt b.txt    # JSON preview for GUIs; changes nothing
fileshred config                               # effective configuration
fileshred wipe-free-space /mnt/data --i-understand --dry-run
fileshred completions bash
```

### Global flags

`--json --verbose --quiet --config PATH --dry-run` plus `--help` / `--version`.
Machine output goes to stdout; warnings, prompts and progress go to stderr.

### `delete` (batch queue)

1. Every path is inspected **on its own**: the mount is looked up by the
   file's device number (not the argument text), so a path that leads
   through a symlinked directory into another filesystem is classified by
   where the file really is.
2. A preview lists every file with size, filesystem, storage class, plan and
   limitations. Blocked entries (missing, directory, symlink without
   `--unlink-only`, mount point, duplicate, hard-linked, or needing
   acknowledgement) are shown with the reason; the rest of the batch still
   runs.
3. **One** confirmation covers the batch (type `yes`; `--yes` for scripts;
   without a terminal and without `--yes` nothing happens).
4. Files are processed in order. **Ctrl+C** stops the current overwrite at
   the next 1 MiB chunk — that file is reported `overwrite_incomplete` and is
   **not** unlinked — and no further file is started. A second Ctrl+C exits
   immediately.
5. Each file is re-checked before it is touched: if its device, inode or
   ctime changed since the preview it is refused.
6. Per-file results and a summary (outcome counts, bytes overwritten,
   filesystems involved, duration) are printed; `--json` gives one document.

Delete flags: `--i-understand`, `--force`, `--unlink-only`, `-n/--passes N`
(1–35), `--pattern cycle|random|zeros|random-then-zero`, `-y/--yes`,
`--allow-hardlinked`, `--preview-json`, `--confirm-token TOKEN` (proceed
only if nothing changed since that preview), `--progress-jsonl`.

There is no recursive mode; directories are always refused. More than
`max_batch_files` paths (default 256) is a usage error, so an unexpected glob
expansion cannot queue thousands of files.

### Exit codes

| code | meaning |
|---|---|
| 0 | success (for `inspect`: a report was produced; findings carry severity) |
| 1 | error |
| 2 | usage error (bad `--passes`, batch larger than `max_batch_files`, bad config) |
| 3 | something was refused or not confirmed (nothing changed for those files) |
| 5 | path not found (`inspect`; `delete` when nothing else went wrong) |
| 6 | an overwrite failed or was incomplete, or the name could not be unlinked after overwrite |
| 130 | interrupted (Ctrl+C); files not reached were not touched |

For batches the most serious applies: 130 > 6 > 3 > 5 > 0.

### Configuration

`$XDG_CONFIG_HOME/fileshred/config.json` (or `--config PATH`), read-only:

```json
{
  "schema_version": 2,
  "hdd_overwrite": { "passes": 3, "pattern": "cycle" },
  "max_batch_files": 256
}
```

| key | default | meaning |
|---|---|---|
| `hdd_overwrite.passes` | 3 | passes per overwrite (1–35) |
| `hdd_overwrite.pattern` | `cycle` | `cycle` (random, 0xFF, zeros, …), `random`, `zeros`, `random-then-zero` |
| `max_batch_files` | 256 | refuse larger batches |

Version-1 files (`overwrite_passes`, `prefer_shred`) are migrated in memory;
`prefer_shred` is ignored. Unknown keys and newer schema versions are
refused. The options apply wherever fileshred overwrites (HDD by default,
other storage only with `--force`).

## JSON

See [docs/json.md](docs/json.md): `inspect --json` emits `privsec.report/v1`
(storage capability findings with stable ids); `delete` emits
`fileshred.delete` schema_version 3 (file inventory, classification,
limitations, plan, per-file results, summary) and optional JSON-lines
progress events.

## File-manager integration

`contrib/` has a `fileshred-preview` launcher plus Nautilus, Dolphin and
desktop-entry hooks. They only open a terminal with fileshred's preview;
nothing is deleted until you type `yes`. They never pass `--yes`/`--force`.
See [contrib/README.md](contrib/README.md).

## Storage inspection

| Storage class | Default `delete` |
|---------------|------------------|
| HDD + non-CoW (ext4/xfs/…) | Multi-pass overwrite, then unlink |
| SSD / NVMe / mixed RAID | **Refuse** unless `--i-understand` (unlink) / `--force` (overwrite) |
| Btrfs / ZFS / bcachefs / f2fs / nilfs2 | **Refuse** unless ack |
| Network / FUSE / tmpfs / overlay / loop | **Refuse** unless ack |
| Unknown | **Refuse** unless ack |

`inspect` reads `/proc/self/mountinfo` and sysfs (no root, no subprocess;
a bounded `findmnt` — 5 s timeout, 1 MiB output cap, killed and reaped — is
only used if mountinfo is unreadable) and reports: filesystem and options,
the block stack (partition → dm-crypt/LUKS, LVM, md RAID → disks), rotational
flag and transport, discard support and the discard mount option, ext3/4
`data=` journaling mode (from `/proc/fs/ext4/<dev>/options`), CoW and
snapshot directories (`.snapshots`, `.zfs/snapshot`), fscrypt/stacked
encryption, network/volatile/overlay filesystems, mount-point and
symlinked-directory crossings, hard links, sparseness.

Output always states that physical erasure is not guaranteed, and adds
encryption-aware guidance — e.g. on LUKS over SSD, remnants are ciphertext
and only destroying the volume key (a whole-volume action fileshred never
performs) makes them unrecoverable; on unencrypted SSD, use full-disk
encryption for future data.

### Safety mechanics

- The target is resolved once: the parent directory is opened, the file is
  opened relative to it with `O_NOFOLLOW` (plus an `O_PATH` pin), and its
  device/inode are recorded. Overwrite happens through that descriptor;
  `unlinkat` runs only if the name still refers to the same inode.
- Symlinks are never followed. `--unlink-only` removes the link itself.
- Directories are refused; there is no recursive mode. Mount points are
  refused.
- Files with more than one hard link are not overwritten unless you pass
  `--allow-hardlinked`.
- Overwrite status (`completed` / `incomplete` / `failed` / `skipped`) and
  unlink status are reported separately. A file is only unlinked after every
  pass completed and was synced; an unlink failure after a completed
  overwrite is reported (`overwritten_not_unlinked`, exit 6).
- `wipe-free-space` asks for confirmation (`--yes` for scripts); Ctrl+C
  stops the fill and removes its temporary files.
- No hidden deletion, no log or history destruction, no anti-forensic modes.

## Limitations (mandatory reading)

Run `fileshred explain` or see SECURITY.md. Short version: wear-leveling, TRIM, CoW snapshots, journals, and backups defeat file-level overwrite theater.

Not detected / not done:

- Hardware (OPAL/SED) encryption, ZFS native encryption, and the members of
  multi-device Btrfs beyond the mount source.
- Snapshots are not enumerated (needs privileges); only a visible snapshot
  directory is reported.
- Whether a periodic `fstrim` timer runs.
- The ext4 default journaling mode is reported as unverified when
  `/proc/fs/ext4` is unavailable.
- The change-detection token and identity re-checks narrow, but cannot
  remove, the window between preview and execution; the final safety net is
  the descriptor-based identity check.
- Tests use temp directories and synthetic sysfs/mountinfo fixtures only (no
  loop devices or real mounts), so btrfs/LUKS/NFS paths are covered by
  fixtures, not by real filesystems.

## Architecture

```
src/fs/     # mountinfo, sysfs block stack, per-file detection + classification
src/wipe/   # descriptor-based overwrite + verified unlink
src/commands/
```

## License

MIT © r3dg0d
