# Contributing to FileSortify

Thanks for helping improve **FileSortify**!

## Current Focus

We have moved from the legacy Python prototype (removed; preserved in git history) to a cross-platform **Rust** workspace (`v0.2.0`) focused on:
- Calm, delayed sorting (**5–10 min default**, customizable; **never** moves active downloads).
- Near-zero idle CPU/RAM on **Linux** and **Windows**.
- Pure, easily testable core logic (`Clock` & `FsAdapter` traits).
- Clean distribution to **npm** and **Arch Linux (AUR)**.

Start by reading [`AGENTS.md`](AGENTS.md), [`ROADMAP.md`](ROADMAP.md), and [`docs/WATCHDOG_ARCHITECTURE.md`](docs/WATCHDOG_ARCHITECTURE.md).

## Workflow

1. Fork and create a focused branch (`feat/...`, `fix/...`, `docs/...`).
2. Keep changes small and aligned with the invariants in `AGENTS.md`.
3. Add deterministic unit/integration tests for any behavior change (no real sleeps!).
4. Make sure both Linux and Windows path semantics are considered.
5. Open a pull request describing what changed and how you verified it.

## Style & Tooling

- Follow [`.editorconfig`](.editorconfig).
- Run before opening a PR:
  - `cargo fmt --check`
  - `cargo clippy --all-targets --all-features -- -D warnings`
  - `cargo test --workspace --all-features`
- Keep docs concise and accurate — never claim planned features are already implemented.
