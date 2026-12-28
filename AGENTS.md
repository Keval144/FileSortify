# AGENTS.md

Instructions for AI coding agents working in **FileSortify**.

## Current State

- **Implemented code (`v0.2.0` Rust workspace):**
  - `crates/core` (`filesortify-core`): pure rules engine, TOML config & duration parser, pure `plan_sort()`, `Clock` / `FsAdapter` traits, safe executor with `EXDEV` fallback, append-only JSONL undo journal, and `FakeClock` / `InMemoryFs` under `test-util`.
  - `crates/watch` (`filesortify-watch`): bounded O(1) `DirtyQueue`, `InstanceLock`, `SweepEngine`, and zero-busy-poll `hybrid` / `timer` watchdog loop.
  - `crates/cli` (`filesortify-cli`): headless `filesortify` binary (`init`, `run`, `watch`, `status`, `undo`, `rules`, `config`, `service`, `completions`).
  - `crates/tui` (`filesortify-tui`): optional lightweight `ratatui` TUI (adds zero dependencies/bytes to `filesortify`).
  - `crates/tray` (`filesortify-tray`): optional lightweight `tray-icon` system tray (pause/resume, Sort Now, open config; adds zero dependencies/bytes to `filesortify`).
  - `crates/gui` (`filesortify-gui`): optional lightweight native `eframe`/`egui` GUI reusing `assets/icon.png` (adds zero dependencies/bytes to `filesortify`).
- **Man page:** `packaging/man/filesortify.1` (`groff -ww` clean, installed by AUR `PKGBUILD`s).
- **Legacy Python removed:** `FileOrganizer.py` and `FileSortify.py` were removed at user request; old commits remain in git history.
- **Packaging templates checked in (not yet published to registries):** `.github/workflows/`, `packaging/systemd/`, `packaging/aur/`, `packaging/man/`, and `npm/`.
- **Optional UI (Phase 5):** Option A (`filesortify-tui`), Option B (`filesortify-tray`), and Option C (`filesortify-gui`) are all implemented as separate optional workspace crates.

## Hard Product Invariants (Never Violate)

1. **Do NOT sort immediately after download.**
   - Default sweep interval must stay in the **5–10 minute range** (default: `7m` / `420s`).
   - Users can configure custom intervals (e.g. `90s`, `5m`, `10m`, `30m`, `1h`).
   - Always apply a **quiet period (`min_age`, default `3m`)** and always skip active download artifacts (`.crdownload`, `.part`, `.partial`, `.tmp`, `.temp`, `.download`, `.downloading`, `.opdownload`, `.aria2`, `.filepart`, `.!qb`, `.unfinished`).
2. **Low idle resource usage.**
   - Never use tight polling loops (`sleep(1)` scanning whole directories).
   - Never pull async runtimes (`tokio`) into the daemon unless proven necessary; sleep on kernel `Condvar::wait_timeout`.
   - Never read or hash file contents for default classification.
3. **Cross-platform: Linux and Windows.**
   - Use `std::path::Path` / `PathBuf` and OS-appropriate directories (`directories` crate).
   - Handle case-insensitive collisions (NTFS), reserved Windows filenames (`CON`, `PRN`, `AUX`, `NUL`, `COM1–9`, `LPT1–9`), file-sharing locks (`ERROR_SHARING_VIOLATION` / `File::try_lock`), and cross-device rename failures (`EXDEV` -> copy + `sync_all` + atomic rename + remove).
   - Never shell out to platform-specific file commands (`mv`, `find`, `robocopy`) in core logic. (`crates/cli/src/service.rs` may invoke `systemctl --user` / `schtasks` solely for service registration.)
4. **Testability & safety first.**
   - `#![forbid(unsafe_code)]` across the workspace.
   - Keep `filesortify-core::plan_sort(...) -> SortPlan` pure with no direct filesystem or wall-clock calls.
   - Inject `Clock` and `FsAdapter` traits into watcher/executor code so tests run instantaneously with no `thread::sleep`.
   - Support `--dry-run` in every command that moves files, never overwrite silently, never recurse into FileSortify category directories by default, never move symlinks by default, and journal executed moves for undo.
5. **CLI-first, zero-bloat daemon.**
   - Do NOT pull Electron or heavy webview dependencies into the core, watch, or cli crates.
6. **Distribution friendliness.**
   - Keep binary dependencies minimal and cross-compile clean for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, and `aarch64-pc-windows-msvc`.
   - Keep `packaging/` and `npm/` manifests aligned with workspace version (`0.2.0`).

## Documentation & Accuracy Rules

- Clearly distinguish **implemented** features from **planned** / unpublished items.
- Do not fabricate benchmark numbers. Label performance targets as estimates/goals until measured.
- Keep `README.md`, `ROADMAP.md`, and `docs/*.md` aligned when architecture decisions change.
- Icons live in `assets/` (`icon.svg`, `icon.png`, `icon-96.png`, `icon.ico`). Maintain crisp pixel-art edges (`shape-rendering="crispEdges"`, nearest-neighbor scaling).

## Required Verification

- `cargo fmt --check`
- `cargo clippy --all-targets --all-features -- -D warnings`
- `cargo test --workspace --all-features`
- For watcher/planner performance changes: run `cargo bench -p filesortify-core --bench planner` and check idle RSS/CPU.
