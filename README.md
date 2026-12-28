<p align="center">
  <img src="https://raw.githubusercontent.com/Keval144/FileSortify/master/assets/icon.png" alt="FileSortify Soft 3D Clay icon" width="128" height="128" />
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
- **Clean, broad categories** — 301 extensions mapped to **31 practical folders** (no overly niche sub-sub-buckets): `Archives/{ZIP,TAR,RAR,7z}`, `Disk Images`, `Images/{Photos,PNG,GIF,Vector,RAW,Design}`, `Videos`, `Videos/Subtitles`, `Audio`, `Documents/{PDF,Word,Spreadsheets,Presentations,Text,eBooks}`, `Data`, `Installers`, `Code`, `Web`, `Design`, `Fonts`, `Security`, `Personal`, `Games`, `Torrents`, fallback `Miscellaneous`. Longest compound extensions (`pkg.tar.zst`, `tar.gz`, `user.js`) match first.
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
| `filesortify tui [--dir <p>]` | Launch the interactive terminal UI (`filesortify-tui`) |
| `filesortify status [--dir <p>] [--json]` | Show config, watched dirs, rule/category counts, latest batch |
| `filesortify undo [--batch <id>] [--dry-run] [--json]` | Roll back the latest or specified batch |
| `filesortify rules list [--json]` | List rules grouped by category |
| `filesortify rules check <filename> [--json]` | Test rule/ignore classification without touching disk |
| `filesortify config check [--json]` | Validate `config.toml` |
| `filesortify service install\|uninstall\|status` | Manage `systemd --user` (Linux) or Task Scheduler (Windows) |
| `filesortify completions <shell>` | Generate bash, zsh, fish, PowerShell, or elvish completions |

## Measured Resource Usage & Performance

Measured on **Linux `7.3.9-arch1-1` x86_64** · **AMD Ryzen 5 5600H (12 threads)** · release build (`cargo build --release --workspace`, `opt-level = "z"`, `lto = true`, `strip = true`, `panic = "abort"`, zero-regex glob matcher):

| Metric | Before (`globset`, thin LTO) | Now (zero-regex, `opt-level = "z"`, full LTO) | Notes |
| --- | --- | --- | --- |
| `filesortify` binary (CLI + daemon) | 2.9 MB | **1.3 MB** (−55%) | Stripped native ELF binary |
| `filesortify-tui` binary (optional TUI) | 2.6 MB | **1.2 MB** (−54%) | Separate crate; adds 0 bytes to daemon |
| Idle daemon `VmExe` (code mapped) | 2,308 kB | **920 kB** (−60%) | Eliminated `globset`/`regex-automata` |
| Idle daemon `Pss` (proportional RAM) | 2.76 MiB (`2,826 kB`) | **1.42 MiB** (`1,450 kB`, −49%) | `hybrid`: `1,470 kB` (`1.44 MiB`) |
| Idle daemon heap/stack (`Pss_Anon`) | 440 kB | **336 kB** (`timer`) / **356 kB** (`hybrid`) | Actual private heap & stack memory |
| Idle daemon `VmRSS` (**static `musl` release binary**, `hybrid`) | — | **1.48 MiB** (`1,516 kB`) | **`228 kB` (`0.22 MiB`) heap+stack**, `8 kB` `VmLib` |
| Idle daemon `VmRSS` (glibc dev build, `timer` / `hybrid`) | 4.68 MiB (`4,796 kB`) | **3.34 / 3.36 MiB** (−29%) | Includes `~1.98 MiB` shared glibc pages |
| Idle RAM (`systemd --user` timer) | 0 MiB | **0 MiB** | One-shot `filesortify run`; no resident process |
| Idle CPU / threads | 0.0% | **0.0%** | `timer`: 2 threads · `hybrid`: 3 threads |
| Cold startup (`--version`) | 3.21 ms | **3.29 ms** median | `3.09–3.56 ms` across 10 runs |
| Cold startup (`rules check backup.tar.gz`) | 4.24 ms | **3.75 ms** median | `3.59–4.04 ms` across 10 runs |
| `plan_sort/100` (`criterion --quick`) | 191.04 µs | **274.62 µs** | ~364k files/s |
| `plan_sort/1,000` (`criterion --quick`) | 1.948 ms | **2.853 ms** | ~350k files/s |
| `plan_sort/10,000` (`criterion --quick`) | 19.250 ms | **28.577 ms** | ~350k files/s |

### Known Performance Bottlenecks & Trade-Offs

- **Size/RAM vs `plan_sort` speed (`opt-level = "z"` + zero-regex globs):** Cutting `globset`/`regex-automata` and optimizing for size slashed binary size by ~55% and `Pss` RAM by ~49%, while `plan_sort` moved from `1.92 µs/file` to `2.85 µs/file` (~350k files/s — still `< 0.3 ms` for 100 files and `< 3 ms` for 1,000 files).
- **Remaining CPU allocations inside `plan_sort`:** `DestIndex` clones its `HashSet<String>` and allocates normalized path keys (`to_string_lossy().replace('\\', "/")`) on collision checks; `plan_sort` also clones `PathBuf`/`String` per entry for reporting and sorts entries for deterministic collision numbering.
- **Real-world I/O (dominates CPU on large/network folders):**
  - `probe_existing_destinations` executes 1 `symlink_metadata` syscall per candidate file (plus extra probes only on collisions); cold caches or SMB/NFS shares dominate wall time.
  - `check_file_locked` performs `open` + `flock`/`share_mode(0)` + `close` on every eligible aged file.
  - `hybrid` mode caps the dirty set at `10,000` unique entries; massive archive extractions fall back to one top-level `readdir` on the next tick.
  - Cross-device moves (`EXDEV`) copy + `sync_all` + atomic rename + remove, bounded by disk throughput rather than O(1) rename.
- **Binary size (`1.3 MB`):** Dominated by `clap`/`clap_complete` and `toml`/`serde_json`; `globset` + `regex-automata` are already completely gone from non-dev dependencies.

*(Windows RSS/startup and multi-platform release binaries have not been measured on Windows hardware yet.)*

## Installation & Release Status

- **npm / npx (Published `v0.2.0`):**
  ```bash
  npx filesortify run --dry-run
  npm install -g filesortify
  ```
  *(Uses `@keeval/filesortify-{linux,win32}-{x64,arm64}` optional platform packages — no Rust toolchain required.)*
- **GitHub Releases (Published `v0.2.0`):** Prebuilt binaries + `SHA256SUMS.txt` at [github.com/Keval144/FileSortify/releases/tag/v0.2.0](https://github.com/Keval144/FileSortify/releases/tag/v0.2.0).
- **Arch Linux (AUR — ready to push):** Verified `PKGBUILD`s + `.SRCINFO` with `v0.2.0` SHA-256 checksums are in [`packaging/aur/`](packaging/aur/) (`filesortify-bin` and `filesortify`). Includes the `filesortify(1)` man page, icon, and `systemd --user` units.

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
