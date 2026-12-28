<p align="center">
  <img src="assets/icon.png" alt="FileSortify Soft 3D Clay icon" width="128" height="128" />
</p>

<h1 align="center">FileSortify</h1>

<p align="center">
  Calm, ultra-lightweight automatic file organizer for <strong>Linux</strong> and <strong>Windows</strong>.<br />
  Never interrupts active downloads. Sleeps at near-zero CPU. Checks every 7 minutes by default (or your custom interval).
</p>

<p align="center">
  <a href="ROADMAP.md">Roadmap</a> ·
  <a href="docs/WATCHDOG_ARCHITECTURE.md">100x Watchdog Design</a> ·
  <a href="docs/TESTING.md">Testing Blueprint</a> ·
  <a href="docs/PACKAGING.md">npm &amp; Arch/AUR Plan</a> ·
  <a href="AGENTS.md">AGENTS.md</a>
</p>

---

> **Project status:** `v0.2.0` — **Rust rewrite complete** (`filesortify-core`, `filesortify-watch`, `filesortify-cli`, plus optional `filesortify-tui` terminal UI), man page included ([`packaging/man/filesortify.1`](packaging/man/filesortify.1)), legacy Python prototype removed (still available in git history). Packaging manifests for GitHub Releases, npm, and AUR are checked in; publishing to registries has not occurred yet (see [Pre-Publish Status](#pre-publish-status)).

## Why FileSortify?

Inspired by automatic download categorization tools (like IDM), **FileSortify** keeps folders such as `~/Downloads` organized by specific, easy-to-browse 2-level categories without running bloated background apps or moving files while your browser is still writing them.

### Key Features (Implemented in `v0.2.0`)

- **Calm deferred watchdog (`hybrid` & `timer` modes)** — event callbacks only insert dirty filenames in O(1) time (never sort inline). Sleeps unconditionally on a kernel `Condvar` between sweeps (default `7m`; customizable via `s`, `m`, `h`, `d`).
- **Never sorts right after download** — 4-gate safety:
  1. Ignores dotfiles, directories, symlinks/reparse points, Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1–9`, `LPT1–9`), temp globs, and active download extensions (`.crdownload`, `.part`, `.partial`, `.tmp`, `.temp`, `.download`, `.downloading`, `.opdownload`, `.aria2`, `.filepart`, `.!qb`, `.unfinished`).
  2. Coarse sweep interval tick (default `7m`).
  3. Quiet period (`min_age`, default `3m`) + `(size, mtime)` stability check across ticks in `watch` mode.
  4. Non-blocking in-use/lock check (Windows share-mode probe / Unix `File::try_lock`).
- **Rich, balanced 2-level categories** — specific enough to find files quickly later without exploding into clutter (e.g. `Images/Photos`, `Images/PNG`, `Images/WebP`, `Images/Vector`, `Images/RAW`, `Videos/MKV`, `Videos/Subtitles`, `Audio/Lossless`, `Documents/PDF`, `Documents/Spreadsheets`, `Documents/eBooks`, `Data/Tabular`, `Data/Databases`, `Archives/TAR`, `Installers/Linux`, `Installers/Windows`, `Installers/Android`, `Code/Rust`, `Code/Python`, `Design/3D-CAD`, `Design/Diagrams`, `Fonts/Web`, `Security/Certificates`, `Web/Userscripts`, `Personal/Calendar-Contacts`, `Games/Packages`, `Torrents`, fallback `Miscellaneous`). Longest compound extensions (`pkg.tar.zst`, `tar.gz`, `user.js`) match first.
- **Safe, reversible operations** — `--dry-run`, `--json`, deterministic collision handling (`photo (1).jpg` or `skip`), cross-device `EXDEV` fallback (`copy + sync_all + atomic rename + remove`), lazy category `mkdir`, and append-only JSONL undo journal (`filesortify undo`).
- **Cross-platform: Linux & Windows** — XDG / `%APPDATA%` paths, case-insensitive collision option, `systemd --user` units (including 0 MB idle RAM one-shot timer) and Windows Task Scheduler integration (`filesortify service`).
- **Headless CLI-first Rust workspace** — zero `unsafe` code (`#![forbid(unsafe_code)]`), no async runtime bloat, pure `plan_sort()` decoupled from `Clock` and `FsAdapter` traits.

## Workspace Layout

```text
filesortify (workspace)
├── crates/core       # filesortify-core: pure rules, config, planner, journal, executor, traits
├── crates/watch      # filesortify-watch: bounded dirty queue, instance lock, hybrid/timer watchdog
├── crates/cli        # filesortify-cli: `filesortify` binary, service helpers, completions
├── crates/tui        # filesortify-tui: optional lightweight ratatui TUI (0 impact on daemon)
├── packaging/        # man page (filesortify.1), systemd --user units & Arch Linux AUR PKGBUILDs
├── npm/              # optionalDependencies wrapper & platform package manifests
└── assets/           # Soft 3D Clay icons (SVG, PNG, ICO) + design explorations
```

## Quick Start

### 1. Install

**Via Cargo (recommended — works on Linux & Windows):**

```bash
cargo install --git https://github.com/Keval144/FileSortify filesortify-cli

# Optional lightweight interactive TUI
cargo install --git https://github.com/Keval144/FileSortify filesortify-tui
```

**Or build from a local clone:**

```bash
git clone https://github.com/Keval144/FileSortify.git
cd FileSortify
cargo build --release -p filesortify-cli
# Binary: ./target/release/filesortify (or .exe on Windows)
```

### 2. Try Safely in 3 Steps

```bash
# 1. Generate starter config.toml (7m sweep, 3m quiet period, rich categories)
filesortify init

# 2. Preview every move without touching your files
filesortify run --dry-run

# 3. Sort once (or inspect how any filename will be categorized)
filesortify rules check backup.tar.gz
filesortify run
```

Changed your mind? Undo the latest batch anytime:

```bash
filesortify undo
```

### 3. Automate in the Background

```bash
# Recommended: 0 MiB idle RAM timer (systemd --user on Linux / Task Scheduler on Windows)
filesortify service install --mode timer --interval 7m

# Or run the calm resident watchdog daemon directly
filesortify watch --interval 7m --mode hybrid

# Optional interactive TUI (Preview / Rules Editor / Undo / Status)
filesortify-tui --dir ~/Downloads

# View man page locally (from repo clone)
man -l packaging/man/filesortify.1
```

## CLI Commands

| Command | Purpose |
| --- | --- |
| `filesortify init [--force]` | Write starter `config.toml` |
| `filesortify run [--dir <p>] [--dry-run] [--json] [--min-age <d>]` | Single deferred sweep (ideal for timers) |
| `filesortify watch [--interval <d>] [--mode hybrid\|timer] [--dry-run] [--json]` | Foreground headless watchdog daemon |
| `filesortify status [--json]` | Show config, watched dirs, rule/category counts, latest batch |
| `filesortify undo [--batch <id>] [--dry-run] [--json]` | Roll back the latest or specified batch |
| `filesortify rules list [--json]` | List rules grouped by category |
| `filesortify rules check <filename> [--json]` | Test rule/ignore classification without touching disk |
| `filesortify config check [--json]` | Validate `config.toml` |
| `filesortify service install\|uninstall\|status` | Manage `systemd --user` (Linux) or Task Scheduler (Windows) |
| `filesortify completions <shell>` | Generate bash, zsh, fish, PowerShell, or elvish completions |

## Measured Resource Usage & Performance

Measured on **Linux `7.3.9-arch1-1` x86_64** · **AMD Ryzen 5 5600H (12 threads)** · release build (`cargo build --release --workspace`, `lto = "thin"`, `strip = true`, `panic = "abort"`):

| Metric | Measured Value | Notes |
| --- | --- | --- |
| `filesortify` binary (CLI + daemon) | **2.9 MB** | Stripped native ELF binary |
| `filesortify-tui` binary (optional TUI) | **2.6 MB** | Separate crate; adds 0 bytes to daemon |
| Cold startup (`--version`) | **3.21 ms** median | `3.09–3.55 ms` across 10 runs |
| Cold startup (`rules check backup.tar.gz`) | **4.24 ms** median | `3.99–4.45 ms` across 10 runs |
| Idle daemon RSS (`timer` mode, `7m`) | **4.67 MiB** (`4780 kB`) | `0.0%` CPU, 2 threads |
| Idle daemon RSS (`hybrid` mode, `7m`) | **4.69 MiB** (`4800 kB`) | `0.0%` CPU, 3 threads (`notify` inotify) |
| Idle RAM (`systemd --user` timer) | **0 MiB** | One-shot `filesortify run`; no resident process |
| `plan_sort/100` (`criterion --quick`) | **191.04 µs** | `190.55–193.01 µs` (~523k files/s) |
| `plan_sort/1,000` (`criterion --quick`) | **1.948 ms** | `1.945–1.957 ms` (~513k files/s) |
| `plan_sort/10,000` (`criterion --quick`) | **19.250 ms** | `19.197–19.465 ms` (~519k files/s) |

### Known Performance Bottlenecks & Trade-Offs

- **Pure planning (~1.92 µs/file, linear `O(N)`):**
  - `DestIndex` clones its `HashSet<String>` and allocates normalized path keys (`to_string_lossy().replace('\\', "/")`) on collision checks.
  - `RuleSet::match_filename` allocates a small `Vec<usize>` and `to_ascii_lowercase()` `String` per dot candidate; a stack buffer (like `is_ignored_extension` already uses) would eliminate those allocations.
  - `plan_sort` clones `PathBuf`/`String` per entry for reporting and sorts entries for deterministic collision numbering.
- **Real-world I/O (dominates CPU on large/network folders):**
  - `probe_existing_destinations` executes 1 `symlink_metadata` syscall per candidate file (plus extra probes only on collisions); cold caches or SMB/NFS shares dominate wall time.
  - `check_file_locked` performs `open` + `flock`/`share_mode(0)` + `close` on every eligible aged file.
  - `hybrid` mode caps the dirty set at `10,000` unique entries; massive archive extractions fall back to one top-level `readdir` on the next tick.
  - Cross-device moves (`EXDEV`) copy + `sync_all` + atomic rename + remove, bounded by disk throughput rather than O(1) rename.
- **Binary size (`2.9 MB`):** Mostly `clap`/`clap_complete` and `globset` (pulls `regex-automata`); dropping those would shrink the binary further if sub-1 MB ever becomes a goal.

*(Windows RSS/startup and multi-platform release binaries have not been measured on Windows hardware yet.)*

## Pre-Publish Status

Manifests are ready in [`npm/`](npm/) and [`packaging/aur/`](packaging/aur/) (name availability checked against npm and AUR on 2026-12-28):

- **npm dry-run verified:** `npm pack --dry-run` in `npm/filesortify` succeeds cleanly (`772 B` tarball, `filesortify-0.2.0.tgz`).
- **AUR syntax verified:** Both `PKGBUILD`s pass `bash -n` and install the binary, MIT license, icon, `systemd --user` units, and `filesortify(1)` man page.
- **Not published to registries yet:** `npm` is not logged in locally and AUR packages aren't uploaded yet. Tag `v0.2.0` to trigger the GitHub Releases build workflow ([`.github/workflows/release.yml`](.github/workflows/release.yml)).

Planned install commands once published:

- **Arch Linux (AUR):** `filesortify-bin` / `filesortify`
- **npm / npx:** `filesortify` (with `@keval144/filesortify-{linux,win32}-{x64,arm64}` optional platform packages)
- **Windows / Linux binaries:** GitHub Releases workflow ([`.github/workflows/release.yml`](.github/workflows/release.yml))

## Documentation

| Document | Purpose |
| --- | --- |
| [`ROADMAP.md`](ROADMAP.md) | Phased progress tracker from v0 prototype to v2 Rust rewrite and optional UI |
| [`docs/WATCHDOG_ARCHITECTURE.md`](docs/WATCHDOG_ARCHITECTURE.md) | Watchdog design, 4-gate download safety, config schema, CLI vs GUI analysis |
| [`docs/TESTING.md`](docs/TESTING.md) | Trait-based testability design (`Clock`, `FsAdapter`, `proptest`, `criterion`) |
| [`docs/PACKAGING.md`](docs/PACKAGING.md) | Publishing blueprints for npm, Arch Linux / AUR, `systemd --user`, and Windows |
| [`AGENTS.md`](AGENTS.md) | Guide for coding agents contributing to this repository |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Contribution workflow and conventions |

## License

Licensed under the [MIT License](LICENSE) © 2026 Keval Kansagra.
