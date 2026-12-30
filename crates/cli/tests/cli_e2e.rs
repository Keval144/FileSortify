//! End-to-end integration tests for the `filesortify` CLI binary.

use std::fs;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

fn cli() -> Command {
    Command::cargo_bin("filesortify").expect("binary should build")
}

#[test]
fn init_and_config_check_work() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");

    cli()
        .args(["--config", cfg.to_str().unwrap(), "init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("interval=7m"));

    cli()
        .args(["--config", cfg.to_str().unwrap(), "config", "check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Config OK"));
}

#[test]
fn dry_run_run_idempotency_and_undo_round_trip() {
    let tmp = TempDir::new().unwrap();
    let dl = tmp.path().join("Downloads");
    let cfg = tmp.path().join("config.toml");
    let jnl = tmp.path().join("journal.jsonl");
    fs::create_dir_all(&dl).unwrap();

    fs::write(dl.join("PHOTO.JPG"), b"jpg").unwrap();
    fs::write(dl.join("backup.tar.gz"), b"tar").unwrap();
    fs::write(dl.join("unknown.xyz123"), b"misc").unwrap();
    fs::write(dl.join("downloading.mp4.crdownload"), b"part").unwrap();
    fs::write(dl.join(".env"), b"secret").unwrap();

    // 1. Dry-run makes zero mutations
    cli()
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--journal",
            jnl.to_str().unwrap(),
            "run",
            "--dir",
            dl.to_str().unwrap(),
            "--min-age",
            "0s",
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"dry_run\": true"));

    assert!(dl.join("PHOTO.JPG").exists());
    assert!(!dl.join("Images/Photos/PHOTO.JPG").exists());

    // 2. Real run sorts eligible files and creates Miscellaneous properly
    cli()
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--journal",
            jnl.to_str().unwrap(),
            "run",
            "--dir",
            dl.to_str().unwrap(),
            "--min-age",
            "0s",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Moved 3 file(s)"));

    assert!(dl.join("Images/Photos/PHOTO.JPG").exists());
    assert!(dl.join("Archives/TAR/backup.tar.gz").exists());
    assert!(dl.join("Miscellaneous/unknown.xyz123").exists());
    assert!(dl.join("downloading.mp4.crdownload").exists());
    assert!(dl.join(".env").exists());

    // 3. Second run is strictly idempotent (0 moves)
    cli()
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--journal",
            jnl.to_str().unwrap(),
            "run",
            "--dir",
            dl.to_str().unwrap(),
            "--min-age",
            "0s",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Moved 0 file(s)"));

    // 4. Undo restores exact original files
    cli()
        .args([
            "--config",
            cfg.to_str().unwrap(),
            "--journal",
            jnl.to_str().unwrap(),
            "undo",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("Restored 3 file(s)"));

    assert!(dl.join("PHOTO.JPG").exists());
    assert!(dl.join("backup.tar.gz").exists());
    assert!(dl.join("unknown.xyz123").exists());
    assert!(!dl.join("Images/Photos/PHOTO.JPG").exists());
}

#[test]
fn global_dir_flag_works_with_and_without_subcommand() {
    let tmp = TempDir::new().unwrap();
    let dl = tmp.path().join("Downloads");
    fs::create_dir_all(&dl).unwrap();
    fs::write(dl.join("notes.pdf"), b"pdf").unwrap();

    // `filesortify --dir <dl>` prints safe status + hint without mutating files.
    cli()
        .args(["--dir", dl.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("Tip: run `filesortify run --dir"));
    assert!(dl.join("notes.pdf").exists());

    // `filesortify --dir <dl> status --json` works cleanly too.
    cli()
        .args(["--dir", dl.to_str().unwrap(), "status", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("notes.pdf").not())
        .stdout(predicate::str::contains("watch_dirs"));
}

#[test]
fn rules_check_handles_compound_and_ignored_extensions() {
    cli()
        .args(["rules", "check", "filesortify-0.2.0.pkg.tar.zst", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"Installers\""));

    cli()
        .args(["rules", "check", "video.mp4.part", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ignored_extension"));
}

#[test]
fn help_includes_examples_for_every_command() {
    let paths: &[&[&str]] = &[
        &["--help"],
        &["menu", "--help"],
        &["setup", "--help"],
        &["init", "--help"],
        &["run", "--help"],
        &["watch", "--help"],
        &["update", "--help"],
        &["tui", "--help"],
        &["status", "--help"],
        &["undo", "--help"],
        &["rules", "--help"],
        &["rules", "list", "--help"],
        &["rules", "check", "--help"],
        &["rules", "add", "--help"],
        &["rules", "remove", "--help"],
        &["rules", "preset", "--help"],
        &["rules", "reset", "--help"],
        &["folders", "--help"],
        &["folders", "list", "--help"],
        &["folders", "add", "--help"],
        &["folders", "remove", "--help"],
        &["ignore", "--help"],
        &["ignore", "list", "--help"],
        &["ignore", "add", "--help"],
        &["ignore", "remove", "--help"],
        &["config", "--help"],
        &["config", "check", "--help"],
        &["config", "show", "--help"],
        &["config", "path", "--help"],
        &["config", "get", "--help"],
        &["config", "set", "--help"],
        &["config", "edit", "--help"],
        &["service", "--help"],
        &["service", "install", "--help"],
        &["service", "uninstall", "--help"],
        &["service", "status", "--help"],
        &["completions", "--help"],
    ];

    for args in paths {
        cli()
            .args(*args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Examples:"));
    }
}

#[test]
fn cli_customization_commands_round_trip() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let cfg_s = cfg.to_str().unwrap();

    // config set / get / show / path
    cli()
        .args(["--config", cfg_s, "config", "set", "interval", "10m"])
        .assert()
        .success()
        .stdout(predicate::str::contains("interval = 10m"));
    cli()
        .args(["--config", cfg_s, "config", "get", "interval"])
        .assert()
        .success()
        .stdout(predicate::str::contains("10m"));
    cli()
        .args(["--config", cfg_s, "config", "set", "fallback_dir", "none"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fallback_dir = none"));
    cli()
        .args(["--config", cfg_s, "config", "show"])
        .assert()
        .success()
        .stdout(predicate::str::contains("interval"));
    cli()
        .args(["--config", cfg_s, "config", "path"])
        .assert()
        .success()
        .stdout(predicate::str::contains("config :"));

    // folders add / list / remove
    cli()
        .args(["--config", cfg_s, "folders", "add", "~/Desktop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added watched folder"));
    cli()
        .args(["--config", cfg_s, "folders", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("~/Desktop"));
    cli()
        .args(["--config", cfg_s, "folders", "remove", "~/Desktop"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed watched folder"));

    // rules add / list --filter / remove / preset / reset
    cli()
        .args(["--config", cfg_s, "rules", "add", ".custom", "MyFolder"])
        .assert()
        .success()
        .stdout(predicate::str::contains(".custom -> MyFolder"));
    cli()
        .args(["--config", cfg_s, "rules", "list", "--filter", "custom"])
        .assert()
        .success()
        .stdout(predicate::str::contains("MyFolder"));
    cli()
        .args(["--config", cfg_s, "rules", "remove", "custom"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed rule"));
    cli()
        .args(["--config", cfg_s, "rules", "preset", "simple"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Simple"));
    cli()
        .args(["--config", cfg_s, "rules", "reset"])
        .assert()
        .success()
        .stdout(predicate::str::contains("balanced"));

    // ignore add / list / remove (extension and glob)
    cli()
        .args(["--config", cfg_s, "ignore", "add", "bak"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added ignore extension"));
    cli()
        .args(["--config", cfg_s, "ignore", "add", "*.cache2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Added ignore glob"));
    cli()
        .args(["--config", cfg_s, "ignore", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("bak"))
        .stdout(predicate::str::contains("*.cache2"));
    cli()
        .args(["--config", cfg_s, "ignore", "remove", "bak"])
        .assert()
        .success();
    cli()
        .args(["--config", cfg_s, "ignore", "remove", "*.cache2"])
        .assert()
        .success();
}
