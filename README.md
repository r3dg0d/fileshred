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
fileshred inspect ./secret.txt
fileshred explain
fileshred delete ./secret.txt --dry-run
fileshred delete ./secret.txt                  # HDD/non-CoW: overwrite+unlink (asks first)
fileshred delete ./secret.txt --i-understand   # SSD/CoW: unlink only, after ack
fileshred delete ./secret.txt --force          # overwrite anyway + loud warning
fileshred delete ./secret.txt --yes            # skip the prompt (required in scripts)
fileshred delete ./a-link --unlink-only        # remove a symlink itself, never its target
fileshred wipe-free-space /mnt/data --i-understand --dry-run
```

### Global flags

`--json --verbose --quiet --config --dry-run` plus `--help` / `--version`.

Exit codes: `0` ok, `1` error, `3` refused or not confirmed (nothing changed),
`5` not found, `6` overwrite failed or incomplete (file **not** unlinked), `130`
Ctrl+C during overwrite (file partially overwritten, **not** unlinked).

`delete` always asks for confirmation on a terminal. Without a terminal (scripts,
the desktop widget) it refuses unless `--yes` is given.

## Behavior

| Storage class | Default `delete` |
|---------------|------------------|
| HDD + non-CoW (ext4/xfs/…) | Multi-pass overwrite, then unlink |
| SSD / NVMe | **Refuse** unless `--i-understand` / `--force` |
| Btrfs / ZFS | **Refuse** unless ack |
| Network / FUSE / overlay | **Refuse** unless ack |
| Unknown | **Refuse** unless ack |

`inspect` reports fstype (findmnt/statfs), mount options, rotational sysfs flag,
hard-link count, whether the file is sparse, whether the path is a symlink, and advice.

### Safety mechanics

- The target is resolved once: the parent directory is opened, the file is
  opened relative to it with `O_NOFOLLOW`, and its device/inode are recorded.
  Overwrite happens through that descriptor; `unlinkat` runs only if the name
  still refers to the same inode. Swapping the path for a symlink or another
  file mid-operation stops the operation.
- Symlinks are never followed. `--unlink-only` removes the link itself.
- Directories are refused; there is no recursive mode.
- Files with more than one hard link are not overwritten unless you pass
  `--allow-hardlinked` (overwriting would destroy the data under the other
  names too, and unlinking one name would not remove it).
- Overwrite status (`completed` / `incomplete` / `failed` / `skipped`) and unlink
  status are reported separately. A file is only unlinked after every pass
  completed and was synced.
- Sparse files are reported; their holes get filled during overwrite.
- `prefer_shred` in the config is ignored: running `shred` by path would
  reopen the file by name and follow symlinks.

## Limitations (mandatory reading)

Run `fileshred explain` or see SECURITY.md. Short version: wear-leveling, TRIM, CoW snapshots, journals, and backups defeat file-level overwrite theater.

## Architecture

```
src/fs/     # detect + classify storage
src/wipe/   # descriptor-based overwrite + verified unlink
src/commands/
```

## License

MIT © r3dg0d
