# Changelog

## Unreleased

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
