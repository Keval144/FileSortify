# 100x Watchdog Architecture & Performance Design

This document explains how **FileSortify v2** achieves a **~100x improvement in efficiency, startup speed, and idle overhead** compared to a naive Python organizer / polling watchdog — **without** sorting files right after download.

> **Honesty note:** Measured Linux numbers (`x86_64`, AMD Ryzen 5 5600H, `v0.2.0` release build) are recorded in [`README.md`](../README.md#measured-resource-usage--performance). Windows RSS/startup metrics remain targets until measured on Windows hardware.

---

## 1. Why Naive File Organizers & Watchdogs Waste Resources

| Bottleneck in Naive Approach | What Happens | Better Design in FileSortify v2 |
| --- | --- | --- |
| **Polling loop** (`sleep(1)` + `scandir`) | Wakes CPU 3,600×/hour, scans every file repeatedly even when nothing changed, hurts laptop battery | Coarse timer (`5–10m` default, custom allowed) = **6–12 wakeups/hour** (~300–600× fewer wakeups) |
| **Per-run Python startup** (cron/timer invoking `python`) | Loads interpreter + stdlib every run (~30–80 ms CPU, ~15–30 MB RSS spike) | Static Rust binary (~1–5 ms startup, ~1–5 MB RSS target) |
| **Instant event-driven sorting** | Browser download fires thousands of `MODIFY` events per second; organizer repeatedly stats/fails/moves partial files | Event callback only inserts filename into a `HashSet` (O(1)), **never** sorts inline; flushes only on the `5–10m` tick |
| **O(N) full directory scan on every tick** | Directories with 20,000 files cause repeated `readdir` + `stat` storms | Hybrid mode touches only the **dirty set** (`O(changed)`), falling back to full scan only on startup or watcher overflow |
| **Repeated string splitting & dynamic dict lookup** | Allocates strings per file, case-sensitive `split('.')`, breaks on `.tar.gz` / dotfiles | Zero-allocation byte-slice suffix extraction + ASCII lowercasing + `HashMap`/`phf` lookup |
| **Unnecessary `mkdir` & `stat` calls** | Legacy `FileOrganizer.py` created folders before verifying moves and missed `os.makedirs` for `"Miscilanious"` | Track created/known destination dirs in a run-local set; create only when a move actually targets it |
| **File content hashing / MIME sniffing** | Reads megabytes from disk just to sort `.mp4` or `.zip` | Extension/glob rules only by default (0 bytes of file contents read) |
| **Copy-then-delete moves** | Wastes disk I/O and SSD write cycles | Same-volume atomic `rename` (metadata-only O(1) syscall), cross-volume fallback only on `EXDEV` |

### Combined ~100x Efficiency Breakdown (Target Estimates)

| Metric | Naive Python Polling (1s loop) / Cron | FileSortify v2 (Rust, 7m Deferred) | Improvement |
| --- | --- | --- | --- |
| Wakeups per hour (idle) | 3,600 (1s poll) | 6–12 (5–10m tick) | **300–600× fewer** |
| CPU work per idle hour | Repeated `scandir` + Python bytecode | ~0.0% (kernel `epoll`/`WaitForSingleObject` sleep) | **>100× less** |
| Idle RAM footprint | ~20–45 MB (Python + watchdog + stdlib) | ~1–5 MB target (single native binary) | **~8–20× less** |
| Cold CLI invocation | ~30–80 ms | ~1–5 ms target | **~10–30× faster** |
| Work on 10,000-file dir (3 new files) | Scans 10,000 entries every poll | Hybrid mode checks **3 dirty filenames** | **>1,000× fewer stats** |
| File reads for sorting | Optional/often full reads | **0 bytes** read (extension + metadata only) | **∞ less I/O** |

---

## 2. Two Watchdog Modes (Both Zero-Bloat)

### Mode A: `hybrid` (Recommended Default)

Best for large folders (thousands of files) and minimal disk wakeups:

1. Subscribe to **non-recursive** top-level events only (`inotify` on Linux, `ReadDirectoryChangesW` on Windows).
2. Event thread does almost nothing:
   - Filters out destination folders and ignored temp extensions immediately.
   - Inserts the filename (`OsString`) into a bounded `HashSet` (dirty queue).
   - If the set exceeds a cap (e.g. `10_000` unique names during an unzip storm), sets `needs_full_rescan = true` and clears the set to keep memory strictly bounded.
3. Scheduler thread sleeps unconditionally until `next_tick = now + interval` (default `7m`).
4. On tick:
   - Atomically swaps out the dirty set (`mem::take`) or runs one top-level `readdir` if `needs_full_rescan`.
   - Runs the dual-gate safety check + pure `plan_sort()`.
   - Moves eligible files; keeps **not-yet-aged** files in a small `pending` map so they are checked on the next tick without rescanning the entire folder.

### Mode B: `timer` (Simplest, Zero OS Watch Descriptors)

Best for tiny folders, network drives (SMB/NFS/OneDrive), or extreme minimalism:

1. Holds **zero** OS file-watch handles.
2. Sleeps for `interval` (default `7m`), or can be invoked as a one-shot via **`systemd --user` timer** (Linux) / **Task Scheduler** (Windows) so **0 MB RAM** is used between checks!
3. On tick: single top-level `readdir`, dual-gate check, atomic moves, exit or sleep.

> **Pro tip for Arch Linux & Windows power users:** Running `filesortify run` from a `systemd --user` timer (every 7 min) or Windows Task Scheduler gives literally **0 MB idle RAM** because no daemon stays resident between ticks!

---

## 3. Dual-Gate Guarantee: Never Sort Right After Download

A file is **never** moved simply because it appeared in `Downloads`. Every candidate must pass **all** gates:

```text
  [File appears / modified]
             │
             ▼
  Gate 1: Extension / name filter
    - Skip dotfiles (unless opted in), directories, symlinks/reparse points
    - Skip active download / temp extensions:
      .crdownload, .part, .partial, .tmp, .download, .opdownload, .aria2, .!qB, .filepart
    - Skip user ignore globs (e.g. "*.iso", "keep_*")
             │
             ▼
  Gate 2: Coarse interval tick (default: 7m, custom: 5m, 10m, 90s, 30m, 1h...)
    - Nothing runs until the scheduled sweep tick fires
             │
             ▼
  Gate 3: Quiet period (min_age, default: 3m)
    - Check (now - max(mtime, ctime_if_reliable)) >= min_age
    - Track (size, mtime) across ticks when stability_check = true
    - If size/mtime changed since last tick → defer to next tick!
             │
             ▼
  Gate 4: In-use / lock check
    - Windows: probe non-blocking exclusive open (fails with ERROR_SHARING_VIOLATION if still open)
    - Linux: optional non-blocking flock/open check; if EBUSY/ETXTBSY → defer
             │
             ▼
  [Eligible → Pure SortPlan → Atomic Move → Append Undo Journal]
```

**Real-world timeline example** (default `interval = 7m`, `min_age = 3m`):
- `12:00` — User downloads `report.pdf` (`report.pdf.crdownload`). Ignored.
- `12:01` — Download finishes, browser renames to `report.pdf`. Added to `dirty` set. **Not moved.**
- `12:03` — Tick fires. Age is only `2m < 3m` (`min_age`). **Deferred.**
- `12:10` — Next tick fires. Age is `9m >= 3m`, size stable, unlocked. Moved cleanly to `Documents/PDF/report.pdf` and journaled.

---

## 4. Proposed Configuration Schema (`config.toml`)

Stored via OS standards (`directories` crate):
- Linux: `$XDG_CONFIG_HOME/filesortify/config.toml` (typically `~/.config/filesortify/config.toml`)
- Windows: `%APPDATA%\FileSortify\config\config.toml`

```toml
[general]
mode = "hybrid"                 # "hybrid" or "timer"
interval = "7m"                 # Default 5-10m range; custom allowed: "90s", "5m", "10m", "30m", "1h"
min_age = "3m"                  # Must be untouched for at least this long before sorting
stability_check = true          # Require unchanged (size, mtime) across a check window
fallback_dir = "Miscellaneous"  # Where unknown extensions go (or set "" to leave unsorted)
conflict_strategy = "rename"    # "rename" ("file (1).ext") or "skip"
dry_run = false
journal_enabled = true

[ignore]
dotfiles = true
symlinks = true
extensions = [
  "crdownload", "part", "partial", "tmp", "download",
  "opdownload", "aria2", "filepart", "!qb", "unfinished",
]
globs = ["*.swp", "~$*", "desktop.ini", "Thumbs.db", ".DS_Store"]

[[watch]]
path = "~/Downloads"
recursive = false               # Never recurse into sorted category folders by default

[rules]
# Multi-part extensions are matched longest-first before single extensions
"pkg.tar.zst" = "Installers/Linux"
"tar.gz" = "Archives/TAR"
"tar.zst" = "Archives/TAR"
"tar.xz" = "Archives/TAR"
"user.js" = "Web/Userscripts"

# Balanced 2-level categories (see `filesortify rules list` for full set)
jpg = "Images/Photos"
jpeg = "Images/Photos"
png = "Images/PNG"
gif = "Images/Animated"
webp = "Images/WebP"
svg = "Images/Vector"
raw = "Images/RAW"
ico = "Images/Icons"
psd = "Images/Editing"

mp4 = "Videos/Standard"
mkv = "Videos/MKV"
webm = "Videos/WebM"
srt = "Videos/Subtitles"

mp3 = "Audio/Lossy"
flac = "Audio/Lossless"
wav = "Audio/Lossless"
mid = "Audio/MIDI"

pdf = "Documents/PDF"
docx = "Documents/Word"
xlsx = "Documents/Spreadsheets"
pptx = "Documents/Presentations"
txt = "Documents/Text"
md = "Documents/Markdown"
epub = "Documents/eBooks"
tex = "Documents/LaTeX"

csv = "Data/Tabular"
json = "Data/JSON"
yaml = "Data/Config"
sql = "Data/Databases"

zip = "Archives/ZIP"
rar = "Archives/RAR"
"7z" = "Archives/7z"
iso = "Disk Images"

exe = "Installers/Windows"
deb = "Installers/Linux"
apk = "Installers/Android"
dmg = "Installers/macOS"

py = "Code/Python"
rs = "Code/Rust"
ts = "Code/TypeScript"
js = "Code/JavaScript"
cs = "Code/CSharp"
html = "Code/Web"

drawio = "Design/Diagrams"
fig = "Design/UI"
blend = "Design/3D-CAD"
woff2 = "Fonts/Web"
ttf = "Fonts/Desktop"
pem = "Security/Certificates"
kdbx = "Security/Vaults"
mhtml = "Web/Saves"
ics = "Personal/Calendar-Contacts"
mcworld = "Games/Packages"
torrent = "Torrents"
```

---

## 5. Cross-Platform Specifics (Linux & Windows)

| Area | Linux | Windows |
| --- | --- | --- |
| **OS Watcher** | `inotify` (via `notify` crate, non-recursive) | `ReadDirectoryChangesW` (via `notify` crate, non-recursive) |
| **Scheduled One-Shot** | `systemd --user` `.service` + `.timer` | Task Scheduler task |
| **Case Sensitivity** | Case-sensitive (`ext4`, `btrfs`, `xfs`) — normalize extension lookup to ASCII lowercase, preserve filename case | Case-insensitive (`NTFS`) — collision checks must compare case-insensitively! |
| **Locked Files** | Usually rename succeeds even while open; check `min_age` + stability + optional lock check | Browser/AV often holds handle — non-blocking share-mode open probe skips `ERROR_SHARING_VIOLATION` |
| **Reserved Names** | Avoid `/` and `\0` | Guard against `CON`, `PRN`, `AUX`, `NUL`, `COM1–9`, `LPT1–9`, trailing dots/spaces |
| **Long Paths** | Standard UTF-8 `OsStr` | Support `\\?\` extended-length paths safely |
| **Cross-Volume Moves** | `rename` returns `EXDEV` → copy + `sync_all` + atomic rename + remove source | `MoveFileEx` across drives → same safe fallback |
| **Single-Instance Guard** | Lockfile in `$XDG_RUNTIME_DIR/filesortify.lock` | Named mutex or lockfile in `%LOCALAPPDATA%\FileSortify\` |

---

## 6. CLI vs. GUI: Which Is Most Efficient?

**Verdict: Build the headless Rust daemon + CLI first. Make GUI optional later.**

| Approach | Idle RAM | Startup | Testability | npm / AUR Packaging | Maintenance |
| --- | --- | --- | --- | --- | --- |
| **Rust Daemon + CLI** *(Recommended)* | ~1–5 MB (or **0 MB** via timer) | ~1–5 ms | Excellent (pure core + JSON CLI) | Trivial | Low |
| **+ Optional TUI (`ratatui`)** | 0 MB when closed | ~5 ms | Good | Still single small binary | Low–Medium |
| **+ Optional Tray / Native GUI (`egui` / `iced`)** | ~10–35 MB while open | ~50–150 ms | Moderate | Separate optional package/feature | Medium |
| **Electron / heavy WebView GUI** | 120–300+ MB | Slow | Hard | Huge download, poor AUR/npm fit | High |

Because `filesortify-core` exposes clean Rust APIs (and `filesortify-cli` exposes `--json`), a future tray app or GUI can sit cleanly on top without ever making the background sorter heavier.

---

## 7. Safety & Undo Journal

Every executed batch appends JSON Lines to the state directory (`$XDG_STATE_HOME/filesortify/journal.jsonl` or `%LOCALAPPDATA%\FileSortify\journal.jsonl`):

```json
{"batch_id":"2026-12-28T11-45-00Z","ts":1798438500,"src":"/home/u/Downloads/report.pdf","dst":"/home/u/Downloads/Documents/pdf/report.pdf","size":245120}
```

- `filesortify undo` replays the latest batch in reverse order (`dst -> src`), verifying the source path is free before moving back.
- Rotate/truncate the journal cleanly (e.g., keep last 100 batches or 5 MB) so it never grows unbounded.

---

## 8. Avoiding Infinite Sort Loops & Edge Cases

- **Never recurse** into category folders created by FileSortify.
- **Ignore symlinks / Windows junctions** by default.
- **Unicode & spaces** in filenames work cleanly via `Path`/`OsStr` (no shell interpolation, no naive UTF-8 panics).
- **Double extensions** (`.tar.gz`, `.tar.xz`, `.tar.zst`, `.user.js`) matched before single extensions.
- **Dotfiles** (`.gitignore`, `.env`) skipped by default because leading `.` is not a file extension.
- **Extensionless files** (`Makefile`, `README`) go to `fallback_dir` only if configured, never matched by whole filename.
- **Idempotency:** running `filesortify run` twice in a row with no new files performs **zero** moves.
