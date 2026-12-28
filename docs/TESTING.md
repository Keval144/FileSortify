# Testing Blueprint

**FileSortify v2** is designed so writing fast, deterministic, cross-platform tests is effortless — with **zero** `sleep(300)` calls in test suites.

---

## 1. Core Architectural Seams

Keep side effects pushed to the outer edges:

```text
filesortify-core
├── rules.rs       # Pure extension/glob matching (no I/O)
├── planner.rs     # Pure plan_sort(entries, rules, config, now) -> SortPlan (no I/O)
├── config.rs      # Pure TOML parsing + duration validation (no I/O)
├── traits.rs      # Clock trait & FsAdapter trait
└── executor.rs    # Executes SortPlan using FsAdapter + writes undo journal
```

### Key Traits

```rust
pub trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

pub trait FsAdapter: Send + Sync {
    fn list_dir(&self, dir: &Path) -> io::Result<Vec<DirEntryMeta>>;
    fn stat(&self, path: &Path) -> io::Result<DirEntryMeta>;
    fn is_locked(&self, path: &Path) -> bool;
    fn create_dir_all(&self, dir: &Path) -> io::Result<()>;
    fn rename(&self, src: &Path, dst: &Path) -> io::Result<()>;
    fn copy_and_remove(&self, src: &Path, dst: &Path) -> io::Result<()>;
    fn exists(&self, path: &Path) -> bool;
}
```

With `FakeClock` and `InMemoryFs` (or `tempfile::TempDir` for real OS semantics), you can simulate:
- A download starting at `t = 0`, finishing at `t = 60s`, tick at `t = 180s` (deferred!), tick at `t = 420s` (moved!).
- A slow download whose size grows across two ticks (deferred!).
- A Windows sharing-lock error returning `is_locked() == true` (deferred!).
- A cross-device move returning `EXDEV` (fallback copy + remove verified!).

---

## 2. Test Layers to Write Later

| Layer | Location | What It Covers | Tooling |
| --- | --- | --- | --- |
| **Unit tests** | inline `#[cfg(test)]` in `core` | Extension parsing (`.JPG`, `.tar.gz`, `.gitignore`, no ext, spaces, Unicode), ignore globs, duration parser (`90s`, `5m`, `7m`, `1h`, invalid), collision renaming (`file (1).ext`), Windows reserved names | Built-in `cargo test` |
| **Scheduler / gate tests** | `crates/watch/tests/` | Dual-gate timing with `FakeClock`, dirty-set cap overflowing to `needs_full_rescan`, debouncing bursts, shutdown signal handling | `cargo test` + `FakeClock` |
| **Filesystem integration tests** | `crates/cli/tests/` | Real temp dirs: dry-run makes 0 mutations, undo journal restores exact tree, idempotency on second run, CLI exit codes & `--json` schema | `tempfile` + `assert_cmd` |
| **Property-based tests** | `crates/core/tests/props.rs` | No filename ever causes panics, path traversal (`..`), overwrites, or duplicate destination paths in a single `SortPlan` | `proptest` |
| **Benchmarks** | `crates/core/benches/` | `plan_sort` on 100 / 1,000 / 10,000 entries, rule lookup speed, dirty-set flush vs full scan | `criterion` |

---

## 3. Must-Have Regression Scenarios

These directly protect every requirement in the project brief:

1. **No immediate sort after download:** `.crdownload`, `.part`, `.aria2`, `.tmp`, and freshly modified `.zip` files remain untouched.
2. **Default 5–10m interval + custom interval:** `config.toml` defaults to `7m`; rejects `0s` or malformed durations with a clear error; accepts custom durations (`30s`, `5m`, `10m`, `15m`, `1h`).
3. **Collision safety:** moving `photo.jpg` when `Images/Photos/photo.jpg` already exists creates `photo (1).jpg` (or skips under `conflict_strategy = "skip"`).
4. **Cross-platform paths:** forward/back slashes, Windows case-insensitive collisions (`A.jpg` vs `a.JPG`), reserved names (`CON.txt`, `NUL.pdf`).
5. **Legacy bug fixes:** `"Miscellaneous"` folder created properly when needed; `.JPG` matches `jpg`; dotfiles like `.env` are untouched; no overwrite.
6. **Undo round-trip:** `run` followed by `undo` leaves the directory identical to before `run`.
7. **Idempotency:** running `run` twice with unchanged files moves `0` files on the second call.
8. **Zero file-content reads:** verify executor never opens file contents for read when classifying purely by extension/name.

---

## 4. CI Matrix

Run on both Linux and Windows before every release:

- `ubuntu-latest`: `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test --workspace`
- `windows-latest`: `cargo test --workspace` (catches case-insensitivity, path separators, sharing-lock semantics)
- Optional nightly/scheduled job: `criterion` benchmark regression check + Linux RSS measurement under idle daemon.
