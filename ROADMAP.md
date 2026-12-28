# FileSortify Roadmap

Goal: Evolve **FileSortify** from its legacy Python prototype into a **calm, ultra-lightweight, cross-platform Rust daemon + CLI** (Linux & Windows) with delayed post-download sorting, rich 2-level categories, deterministic tests, and ready-to-publish **npm** and **Arch Linux (AUR)** packaging.

---

## Guiding Decisions

| Decision | Choice | Why |
| --- | --- | --- |
| **Language** | **Rust** (workspace, `unsafe_code = "forbid"`) | Small native binary, low idle RSS target, fast startup, fearless cross-platform builds |
| **Interface** | **Headless daemon + CLI first** (optional TUI/Tray/GUI later) | Most resource-efficient and scriptable; easiest to test and package for npm & AUR |
| **Watchdog model** | **Hybrid lazy watcher + coarse timer** (with `timer`-only mode) | Zero busy polling, immune to download event storms, wakes only every 7 min by default |
| **Download safety** | **4-gate check** (ignore list + interval + `min_age` + stability + lock check) | Guarantees files are **never** sorted immediately after finishing a download |
| **Categories** | **Balanced 2-level taxonomy** (`Category/Subcategory`) | Specific enough to locate files quickly later without empty single-file clutter |
| **License & Names** | **MIT License** · npm: `filesortify` (+ `@keeval/filesortify-*`) · AUR: `filesortify` / `filesortify-bin` | Checked available on npm & AUR on 2026-12-28 |

---

## Phase 0 — Repository Foundations ✅

- [x] Audit legacy Python prototype and remove `FileOrganizer.py` & `FileSortify.py` (history preserved in git).
- [x] Add Soft 3D Clay primary icon suite (`assets/icon.svg`, `icon.png`, `icon-96.png`, `icon.ico`).
- [x] Add `README.md`, `AGENTS.md`, `ROADMAP.md`, `CONTRIBUTING.md`, `docs/*`, `.gitignore` (scoped `/src/` & `/pkg/`), `.editorconfig`, `.github/` templates.
- [x] Commit MIT `LICENSE` (Copyright 2026 Keval Kansagra).
- [x] Verify package name availability (`filesortify` & `@keval144/filesortify` on npm; `filesortify` & `filesortify-bin` on AUR).

---

## Phase 1 — Rust Core Engine (`filesortify-core`) ✅

- [x] Cargo workspace (`crates/core`, `crates/watch`, `crates/cli`) with strict Clippy pedantic lints and `unsafe_code = "forbid"`.
- [x] TOML config schema (`directories` crate for XDG / `%APPDATA%`):
  - `watch`: watched roots (default `~/Downloads`, non-recursive)
  - `interval`: default `7m` (accepts `s`, `m`, `h`, `d` durations)
  - `min_age`: default `3m` quiet period
  - `ignore.extensions` & `ignore.globs` (partial downloads, temp files, dotfiles, symlinks)
  - `rules`: rich 2-level category mappings + longest-first compound extensions (`pkg.tar.zst`, `tar.gz`, `user.js`, etc.)
  - `fallback_dir`: `"Miscellaneous"`
  - `conflict_strategy`: `rename` (`file (1).ext`) or `skip`
- [x] Pure planner: `plan_sort(...) -> SortPlan` with zero FS/clock I/O.
- [x] `Clock` and `FsAdapter` traits + `FakeClock` / `InMemoryFs` (`test-util` feature).
- [x] Safe executor: same-FS atomic `rename`, cross-device fallback (`EXDEV` -> copy + `sync_all` + atomic rename + remove), lazy `create_dir_all`, append-only rotating JSONL undo journal.
- [x] Cross-platform specifics: Windows reserved device names, case-insensitive collision option, non-blocking lock probes (`share_mode(0)` on Windows / `File::try_lock` on Unix).
- [x] Unit tests, `proptest` invariants, and `criterion` benchmark harness.

---

## Phase 2 — Calm Deferred Watchdog (`filesortify-watch`) ✅

- [x] `timer` mode: zero watch descriptors, single `Condvar` sleep per interval, one top-level `readdir` pass.
- [x] `hybrid` mode: non-recursive `notify` watcher inserting into bounded O(1) `DirtyQueue` (cap `10_000`, overflowing to `needs_full_rescan = true`); falls back cleanly to `timer` mode if watcher fails.
- [x] Cooldown & stability tracking (`StabilityTracker` with `(size, mtime)` snapshots + pending map).
- [x] Graceful shutdown (`SIGINT` / `SIGTERM` / Windows Ctrl-C) + `SIGHUP` config reload on Unix.
- [x] Single-instance `InstanceLock` in OS runtime dir.
- [x] Sleep-free dual-gate & `EXDEV` tests using `FakeClock` + `InMemoryFs`.

---

## Phase 3 — CLI, Undo & OS Service Integration (`filesortify-cli`) ✅

- [x] Commands: `init`, `run`, `watch`, `status`, `undo`, `rules list|check`, `config check`, `service install|uninstall|status`, `completions`.
- [x] `--dry-run` and `--json` support across operational commands.
- [x] Windows `assets/icon.ico` embedding via `build.rs` (`winresource`).
- [x] End-to-end CLI integration tests (`assert_cmd` + `tempfile`): dry-run, sort, idempotency, undo round-trip, compound & ignored extension checks.
- [x] Run real idle RSS/PSS/CPU profiling on Linux and record verified `criterion` numbers in `README.md` (`1.3 MB` CLI, `1.2 MB` TUI, `~1.42 MiB` PSS / `~3.34 MiB` RSS incl. shared glibc, `336 kB` heap, `0.0%` CPU).
- [ ] Measure idle RSS/startup on Windows hardware.
- [x] Add polished `filesortify(1)` man page ([`packaging/man/filesortify.1`](packaging/man/filesortify.1)) and install it in both AUR `PKGBUILD`s.

---

## Phase 4 — CI, Releases, npm & Arch Linux (AUR) (Templates Ready, Unpublished)

- [x] GitHub Actions CI matrix ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) for `ubuntu-latest` and `windows-latest`.
- [x] Tag-triggered release workflow ([`.github/workflows/release.yml`](.github/workflows/release.yml)) for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` + `SHA256SUMS.txt`.
- [x] Arch Linux packaging templates ([`packaging/aur/filesortify-bin/PKGBUILD`](packaging/aur/filesortify-bin/PKGBUILD), [`packaging/aur/filesortify/PKGBUILD`](packaging/aur/filesortify/PKGBUILD)) + `systemd --user` units ([`packaging/systemd/`](packaging/systemd/)).
- [x] npm `optionalDependencies` wrapper & platform manifests ([`npm/`](npm/), with `"type": "module"`).
- [ ] Cut `v0.2.0` tag, generate release checksums + `.SRCINFO`, and publish to GitHub Releases, AUR, and npm.

---

## Phase 5 — Optional Lightweight UI ✅

Keep the core daemon completely headless so UI users pay the UI cost and CLI/daemon users pay zero.

- [x] **Option A — TUI (`ratatui`, `crates/tui` -> `filesortify-tui`):** live dry-run preview table, searchable rules browser & editor (add/edit/delete/save `config.toml`), undo batch browser & rollback, status view. Separate `1.2 MB` binary with **0 bytes** added to `filesortify`.
- [x] **Option B — System tray (`tray-icon`, `crates/tray` -> `filesortify-tray`):** pause/resume background sweeps, "Sort Now", open config, embedded `assets/icon-96.png` tray icon. Separate crate with **0 bytes** added to `filesortify`.
- [x] **Option C — Native lightweight GUI (`eframe`/`egui`, `crates/gui` -> `filesortify-gui`):** Preview / Rules / Undo / Status tabs reusing `assets/icon.png` as window & header icon. Zero Electron, separate crate with **0 bytes** added to `filesortify`.
