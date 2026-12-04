# fileshred JSON interfaces (for the desktop widget and scripts)

All machine output goes to stdout; human text, warnings and progress events
go to stderr. Fields may be added in later versions; consumers must ignore
fields they do not know. `guaranteed_physical_erasure` is always `false`.

| command | non-interactive | shape |
|---|---|---|
| `fileshred --json inspect PATH` | yes (read-only) | `privsec.report/v1` + `inspection` |
| `fileshred delete --preview-json PATH…` | yes (changes nothing) | `fileshred.delete` v3, `phase: "preview"` |
| `fileshred --json delete --yes [--confirm-token T] [--progress-jsonl] PATH…` | yes (deletes) | `fileshred.delete` v3, `phase: "result"` + JSON-lines events on stderr |
| `fileshred --json --dry-run delete … PATH…` | yes (changes nothing) | `fileshred.delete` v3, outcomes `dry_run` |
| `fileshred --json config` | yes (read-only) | `fileshred.config` |
| `fileshred --json explain` | yes | `{ "text": "…markdown…" }` |
| `fileshred --json wipe-free-space DIR --i-understand --dry-run` | yes | `{ schema_version: 2, path, storage_class, performed, dry_run, message, guaranteed_physical_erasure }` |

## Recommended widget flow

1. User adds files (drag and drop / picker) → run
   `fileshred delete --preview-json [--i-understand|--force|--unlink-only] FILES…`.
2. Show the file inventory: `files[].path`, `size_bytes`, `filesystem_type`,
   `mount_point`, `storage_class`, `plan`, `blocked`, `limitations`, plus the
   top-level `guidance` and `summary.filesystems`.
3. Ask for confirmation in the widget (PsConfirm), listing every file.
4. Run the same command with the **same flags** plus
   `--json --yes --confirm-token <confirm_token> --progress-jsonl`.
   If any file (device, inode, size, ctime, link count) or setting changed
   since the preview, nothing is done and every file is `not_started`
   (exit 3): show the new preview instead.
5. Show `files[].outcome` / `message` and `summary`. To cancel, send
   SIGINT to the process (exactly what Ctrl+C does): the current file stops
   at the next 1 MiB chunk (reported `overwrite_incomplete`, not unlinked)
   and the rest are `not_started`; exit 130.

The token is a change-detection checksum (FNV-1a), not an authorisation
mechanism. Without `--yes`, a non-terminal caller is always refused.

## `inspect --json` (`privsec.report/v1`)

Envelope per privsec-tools `docs/schema/privsec-report-v1.md`:
`schema, tool: "fileshred", version, operation {id, kind: "inspect",
started_at, finished_at, duration_ms}, state, findings[], limitations[],
errors[]`, plus the additive `inspection` object (shape below).

`state`: `succeeded`; `partial` if any finding is `unavailable`; `failed`
with `errors: [{code: "not_found"}]` and exit 5 when the path does not exist.

Stable finding ids:

| id | when | severity |
|---|---|---|
| `storage.filesystem` | always (unavailable if no mount found) | informational |
| `storage.medium` | always: HDD / flash / mixed / not block-backed / unavailable | flash → attention_recommended |
| `storage.cow` | btrfs, zfs, bcachefs, f2fs, nilfs2 | attention_recommended |
| `storage.snapshots` | snapshot-capable fs; `observed` if `.snapshots`/`.zfs/snapshot` exists, else `unverified` | attention_recommended |
| `storage.encryption` | dm-crypt/LUKS below the fs: detected / not detected / unavailable | not detected on flash → attention_recommended |
| `storage.file_encryption` | fscrypt (statx) or ecryptfs/gocryptfs/cryfs/encfs | informational |
| `storage.discard` | online discard mount option + device discard support | informational |
| `storage.journal` | ext3/4 `data=` mode (from `/proc/fs/ext4/<dev>/options`, else mount options, else "ordered" default as `unverified`), xfs metadata-only, CoW… | `data=journal` → attention_recommended |
| `storage.network` | NFS, CIFS/SMB, 9p, virtiofs, sshfs/rclone/other FUSE | attention_recommended |
| `storage.volatile` | tmpfs/ramfs | informational |
| `storage.overlay` | overlayfs | attention_recommended |
| `storage.mount_boundary` | path is a mount point, or resolved through a symlinked directory (crossing into another fs → attention) | |
| `file.hard_links`, `file.sparse`, `file.symlink` | file properties | |
| `storage.overwrite_assessment` | always; `remediation_hints` carry the storage/encryption guidance | HDD → informational, otherwise attention_recommended |

## `inspection` object (also `files[].inspection` in delete)

```json
{
  "path": "/home/user/report.pdf",
  "canonical_path": "/home/user/report.pdf",
  "exists": true, "is_file": true, "is_dir": false, "is_symlink": false,
  "hard_links": 1, "sparse": false, "size_bytes": 48213,
  "identity": { "dev": 66307, "ino": 1234567 },
  "filesystem_type": "ext4", "mount_point": "/", "mount_options": ["rw", "relatime"],
  "source_device": "/dev/nvme0n1p3",
  "storage_class": "ssd-flash",
  "advice": "require-acknowledgement",
  "rotational": false,
  "notes": ["…"],
  "mount": {
    "mount_point": "/", "source": "/dev/nvme0n1p3", "fs_type": "ext4",
    "options": ["rw", "relatime"], "root": "/",
    "match_method": "device",
    "source_of_truth": "proc_mountinfo"
  },
  "storage": {
    "medium": "ssd",
    "block_stack": {
      "top": "nvme0n1p3",
      "layers": [ { "name": "nvme0n1p3", "kind": "partition" }, { "name": "nvme0n1", "kind": "disk" } ],
      "disks": [ { "name": "nvme0n1", "rotational": false, "discard_supported": true, "transport": "nvme" } ]
    },
    "copy_on_write": false, "network": false, "volatile": false, "layered": false,
    "encryption": { "block_layer": "not_detected", "file_level": "not_detected" },
    "discard": { "mount_option": null, "device_supported": true },
    "journal": { "mode": "ordered", "source": "/proc/fs/ext4/<dev>/options", "confident": true },
    "snapshots": { "possible": false, "snapshot_dir": null, "snapshot_entries": null }
  },
  "mount_boundary": { "is_mount_point": false, "resolved_through_symlink": false, "crosses_filesystem": false },
  "limitations": ["No software overwrite guarantees physical erasure; fileshred never claims it.", "…"],
  "guidance": ["…encryption-aware advice…"]
}
```

Enumerations:

- `storage_class`: `hdd-traditional`, `ssd-flash`, `cow-filesystem`, `network-or-virtual`, `unknown`
- `advice`: `overwrite-meaningful`, `overwrite-not-meaningful`, `require-acknowledgement`, `not-applicable`
- `storage.medium`: `hdd`, `ssd`, `mixed`, `not_block_backed`, `unknown`
- `block_stack.layers[].kind`: `partition`, `dm_crypt` (`detail`: `LUKS1`/`LUKS2`/`PLAIN`), `lvm`, `dm_other`, `md_raid` (`detail`: level), `loop`, `disk`
- `encryption.block_layer` / `file_level`: `detected`, `not_detected`, `unknown` (+ `block_layer_type`, `file_level_type` when detected)
- `journal.mode`: `ordered`, `journal`, `writeback`, `metadata_only`, `none`, `copy_on_write`, `log_structured`, `not_applicable`, `unknown`
- `mount.match_method`: `device` (mount found by the file's `st_dev`) or `path_prefix` (fallback)
- `mount.source_of_truth`: `proc_mountinfo`, or `findmnt` (bounded fallback: 5 s timeout, 1 MiB output cap)

## `delete` document (`kind: "fileshred.delete"`, `schema_version: 3`)

```jsonc
{
  "schema_version": 3,
  "kind": "fileshred.delete",
  "phase": "preview",                // or "result"
  "tool_version": "0.2.0",
  "confirm_token": "5c1bb598596a4227",
  "confirmed": false,
  "cancelled": false,
  "dry_run": false,
  "guaranteed_physical_erasure": false,
  "settings": { "passes": 3, "pattern": "cycle", "unlink_only": false, "force": false,
                "i_understand": true, "allow_hardlinked": false, "dry_run": false },
  "files": [
    {
      "index": 0,
      "path": "/home/user/report.pdf",
      "size_bytes": 48213,
      "filesystem_type": "ext4",
      "mount_point": "/",
      "storage_class": "ssd-flash",
      "plan": "unlink",                 // overwrite_then_unlink | unlink | none
      "blocked": null,                  // or { "code": "...", "message": "..." }
      "limitations": ["…"],
      "outcome": "planned",
      "result": null,                   // WipeResult after execution
      "message": "unlink only (no overwrite; data may remain on the device)",
      "duration_ms": null,
      "inspection": { "…": "see above" }
    }
  ],
  "summary": {
    "files_total": 1, "actionable": 1, "blocked": 0,
    "outcomes": { "planned": 1 },
    "bytes_total": 48213, "bytes_overwritten": 0, "duration_ms": 3,
    "filesystems": [ { "filesystem_type": "ext4", "mount_point": "/", "storage_class": "ssd-flash", "files": 1, "bytes": 48213 } ]
  },
  "guidance": ["…deduplicated across files…"],
  "exit_code": 0,
  "message": "preview only: nothing was changed"
}
```

`blocked.code`: `not_found`, `symlink` (use `--unlink-only`), `directory`
(never recursive), `not_regular`, `mount_point`, `duplicate` (same file
named twice), `hard_links` (use `--allow-hardlinked` or `--unlink-only`),
`needs_acknowledgement` (non-HDD storage without `--i-understand`/`--force`).

`outcome`:

| value | meaning |
|---|---|
| `planned` | preview only |
| `dry_run` | `--dry-run`; nothing changed |
| `overwritten_and_unlinked` | every pass written and synced, then unlinked |
| `unlinked` | unlinked without overwrite |
| `overwritten_not_unlinked` | passes completed, `unlinkat` failed (`result.unlink_error`) |
| `overwrite_failed` | could not overwrite; not unlinked |
| `overwrite_incomplete` | stopped part-way (error or Ctrl+C); not unlinked |
| `refused` | blocked, or the file changed since the preview / failed a safety check |
| `not_found` | path does not exist |
| `not_started` | not confirmed, token mismatch, or batch cancelled before this file |

`result` (WipeResult):

```jsonc
{
  "overwrite": { "status": "completed", "passes": 3, "bytes_per_pass": 48213 },
  "unlinked": true,
  "unlink_error": "…",                // only when unlinking failed
  "notes": ["…"]
}
```

`overwrite.status`: `completed {passes, bytes_per_pass}`, `incomplete
{passes_completed, reason}`, `failed {reason}`, `skipped {reason}`.

`exit_code` (also the process exit status): 130 cancelled > 6 any
failed/incomplete/not-unlinked > 3 any refused or not started > 5 any not
found > 0. `--preview-json` exits 0 whenever the preview was produced.

## Progress events (`--progress-jsonl`, stderr, one JSON object per line)

```json
{"event":"file_started","index":0,"path":"/home/user/a.bin","plan":"overwrite_then_unlink","size_bytes":1048576}
{"event":"pass_completed","index":0,"pass":1,"passes":3}
{"event":"file_finished","index":0,"outcome":"overwritten_and_unlinked"}
{"event":"batch_finished","cancelled":false}
```

Other stderr lines (warnings) are not JSON; skip lines that do not parse.

## `config --json` (`kind: "fileshred.config"`)

```json
{
  "schema_version": 1,
  "kind": "fileshred.config",
  "config": { "schema_version": 2, "hdd_overwrite": { "passes": 3, "pattern": "cycle" }, "max_batch_files": 256 },
  "path": null,
  "file_schema_version": null,
  "notes": [],
  "default_path": "/home/user/.config/fileshred/config.json"
}
```
