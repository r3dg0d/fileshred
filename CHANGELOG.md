# Changelog

## [Unreleased] — 0.2.0

### Security
- Update serde_json to 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  RUSTSEC-2026-0659) and serde to 1.0.230. Lockfile-only change.

### Added
- Batch deletion queue: `delete` takes several paths, previews all of them
  (size, filesystem, storage class, plan, limitations), asks **once**, then
  reports per-file outcomes and an operation summary.
- `delete --preview-json` (changes nothing) and `--confirm-token` so a GUI can
  show its own confirmation and proceed only if nothing changed since the
  preview; `--progress-jsonl` progress events on stderr.
- `inspect --json` emits `privsec.report/v1` with stable finding ids
  (`storage.medium`, `storage.encryption`, `storage.discard`,
  `storage.journal`, `storage.snapshots`, `storage.cow`, `storage.network`,
  `storage.mount_boundary`, `storage.overwrite_assessment`, …).
- Storage capability inspection from `/proc/self/mountinfo` and sysfs:
  block stack (partition, dm-crypt/LUKS, LVM, md RAID, loop, disks),
  rotational/transport, discard support and mount option, ext3/4 `data=`
  mode, snapshot directories, fscrypt/stacked encryption, network, tmpfs,
  overlay.
- Filesystem-specific limitations and encryption-aware guidance per file.
- Config `schema_version` 2: `hdd_overwrite.passes`, `hdd_overwrite.pattern`
  (`cycle`, `random`, `zeros`, `random-then-zero`), `max_batch_files`;
  `--pattern` flag; `fileshred config` (read-only, `--json`).
- `contrib/`: `fileshred-preview` launcher with Nautilus, Dolphin and
  desktop-entry hooks that only open a preview requiring a typed `yes`.
- `docs/json.md` documenting every JSON interface for the widget.

### Changed (breaking)
- `delete --json` output is now the batch document (`kind:
  "fileshred.delete"`, `schema_version` 3) with a `files[]` array, even for
  one file. The schema_version 2 single-file shape is gone.
- `inspect --json` output is now `privsec.report/v1`; the former top-level
  inspection object is available as its `inspection` field. `inspect` of a
  missing path exits 5 (was 0).
- `wipe-free-space` asks for confirmation; non-interactive use needs `--yes`.
- Config v1 files are migrated in memory; unknown keys are now refused.
- `--passes` above 35 is rejected (usage error, exit 2).

### Fixed
- Ctrl+C during an overwrite killed the process immediately (the per-command
  handler could never be installed), so no result was reported. Ctrl+C is now
  cooperative while data is being modified: the current overwrite stops at
  the next chunk, the batch starts no further file, and a full report is
  printed (exit 130). A second Ctrl+C exits at once.
- Ctrl+C during `wipe-free-space` left large temporary files behind; they are
  now removed.
- An `unlinkat` failure after a completed overwrite was reported as a refusal
  without the overwrite status; it is now `overwritten_not_unlinked` (exit 6)
  with `unlink_error`.
- The mount was chosen by path text; it is now found by the file's device
  number, so symlinked directories and nested mounts are classified by where
  the file really is, and a path that is itself a mount point is refused.
- `findmnt` ran without a timeout; it is now only a fallback and runs bounded
  (5 s, output capped, killed and reaped).
- A file replaced between preview and execution (even with a reused inode
  number) is refused (device, inode and ctime re-checked).

## Unreleased

- Fix the build on aarch64 Linux: `st_nlink` is `u32` there; it is now widened portably. CI tests on ARM64 as well.
### Fixed
- Overwrite never follows a symlink: it used to overwrite the link's *target* and
  then unlink only the link, destroying a file the user did not name. A symlink is
  now refused for overwrite (`--unlink-only` still removes just the link).
- The built-in random pass ignored `/dev/urandom` read errors and could write stale
  buffer contents; it now opens `/dev/urandom` once and fails loudly. The predictable
  "weak fallback" generator is removed.
- `--passes 0` is rejected instead of reporting a successful overwrite that wrote nothing.

### Tests
- Overwrite contents/length, symlink refusal, zero passes, and link-only unlink.

## [Unreleased]

### Fixed
- Time-of-check/time-of-use race: overwrite reopened the file by path after
  the symlink check, so a swapped path could redirect the overwrite to another
  file. All operations now go through a directory fd + `O_NOFOLLOW` file fd with
  device/inode verification, and `unlinkat` re-checks identity first.
- `--force` reported success when the overwrite failed and it fell back to
  unlinking; overwrite and unlink are now reported separately, and a file is
  never unlinked after a failed or interrupted overwrite.
- `shred` was executed on the path (following symlinks); it is no longer used.
- Hard-linked files were overwritten (destroying the data under every name)
  while the other names kept the file alive; they are now refused by default.
- Ctrl+C during overwrite now stops between chunks and reports exactly how many
  passes completed.
- `inspect` described a symlink's target rather than the link.

### Added
- Interactive confirmation for `delete`; `--yes` for non-interactive use.
- `--allow-hardlinked`.
- `inspect` reports hard-link count, sparseness and whether the path is a symlink.
- Exit code 6 (overwrite failed or incomplete).
- JSON output `schema_version: 2` with `plan` and structured `overwrite` status.

### Changed
- `delete` without a terminal now requires `--yes`.
- `prefer_shred` config key is ignored.

## [0.1.0] - 2026-09-21

### Added
- `inspect`, `explain`, `delete`, `wipe-free-space`, `completions`
- Storage classification (HDD/SSD/CoW/network)
- Refusal without `--i-understand`/`--force` on non-guaranteed media
- Prefer coreutils `shred` when available
- Honest `guaranteed_physical_erasure: false` in all outputs
