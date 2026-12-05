# File-manager integration

These hooks only **open a preview**. Every one runs `fileshred-preview`,
which opens a terminal with `fileshred delete --i-understand -- FILES…`:
fileshred lists each file with its size, storage class, plan and
limitations, and deletes nothing unless you type `yes`. None of them pass
`--yes` or `--force`.

| file | install to |
|---|---|
| `fileshred-preview` | `~/.local/bin/` (must be executable and on `PATH`) |
| Nautilus / Files | `ln -s ~/.local/bin/fileshred-preview ~/.local/share/nautilus/scripts/"fileshred preview"` (right-click → Scripts) |
| `fileshred-preview-dolphin.desktop` | `~/.local/share/kio/servicemenus/` (KDE 6; make it executable) |
| `fileshred-preview.desktop` | `~/.local/share/applications/` (appears under "Open With…") |

`--i-understand` means: on SSD, copy-on-write, network or unknown storage
the plan is *unlink only* (no overwrite), which the preview states before you
confirm. Remove it from the script if you prefer such files to be refused.

A GUI that wants its own confirmation dialog should use
`fileshred delete --preview-json FILES…`, show the result, and then run
`fileshred --json delete --yes --confirm-token TOKEN FILES…` with the token
from the preview (see `docs/json.md`).
