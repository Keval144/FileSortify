//! Instant, sleep-free dual-gate tests for `filesortify-watch` using `FakeClock` and `InMemoryFs`.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use filesortify_core::testing::{FakeClock, InMemoryFs};
use filesortify_core::{Config, FsAdapter};
use filesortify_watch::SweepEngine;

#[test]
fn download_lifecycle_respects_quiet_period_stability_and_locks() {
    let root = PathBuf::from("/downloads");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(100_000);
    let clock = FakeClock::new(t0);
    let fs = InMemoryFs::new();
    let cfg = Config::default(); // interval = 7m, min_age = 3m, stability_check = true
    let mut engine = SweepEngine::new(cfg).unwrap();

    // t = 0: active browser download
    let partial = root.join("report.pdf.crdownload");
    fs.add_file(&partial, 512, t0);
    let s0 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s0[0].report.moved.len(), 0);
    assert!(fs.exists(&partial));

    // t = 60s: download finishes and renames to report.pdf
    clock.advance(Duration::from_secs(60));
    let report = root.join("report.pdf");
    let _ = fs.rename(&partial, &report);
    engine.record_dirty(report.clone());

    // t = 180s (age = 120s < min_age 180s): MUST defer
    clock.set(t0 + Duration::from_secs(180));
    let s1 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s1[0].report.moved.len(), 0);
    assert!(
        !s1[0].used_full_scan,
        "hybrid mode should only inspect dirty/pending set"
    );
    assert_eq!(s1[0].inspected, 1);

    // t = 420s: file grew since last observation -> MUST defer (unstable)
    clock.set(t0 + Duration::from_secs(420));
    fs.add_file(&report, 1024, t0 + Duration::from_secs(60));
    let s2 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s2[0].report.moved.len(), 0);

    // t = 840s: size stable, age >= min_age, BUT locked -> MUST defer
    clock.set(t0 + Duration::from_secs(840));
    fs.set_locked(&report, true);
    let s3 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s3[0].report.moved.len(), 0);

    // t = 1260s: unlocked, stable, aged -> MOVED cleanly!
    clock.set(t0 + Duration::from_secs(1260));
    fs.set_locked(&report, false);
    let s4 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s4[0].report.moved.len(), 1);
    assert!(!fs.exists(&report));
    assert!(fs.exists(&root.join("Documents/PDF/report.pdf")));

    // Next tick with no new events performs 0 stats (dirty & pending both empty)
    let s5 = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, false)
        .unwrap();
    assert_eq!(s5[0].inspected, 0);
    assert_eq!(s5[0].report.moved.len(), 0);
}

#[test]
fn cross_device_rename_falls_back_to_copy_and_remove() {
    let root = PathBuf::from("/downloads");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(50_000);
    let clock = FakeClock::new(t0 + Duration::from_secs(600));
    let fs = InMemoryFs::new();
    let mut cfg = Config::default();
    cfg.general.stability_check = false;
    let mut engine = SweepEngine::new(cfg).unwrap();

    let file = root.join("archive.tar.gz");
    fs.add_file(&file, 4096, t0);
    fs.set_cross_device(&file);

    let s = engine
        .sweep_once(std::slice::from_ref(&root), &fs, &clock, false, None, true)
        .unwrap();
    assert_eq!(s[0].report.moved.len(), 1);
    assert!(s[0].report.moved[0].used_cross_device_fallback);
    assert_eq!(fs.copy_fallback_count(), 1);
    assert!(fs.exists(&root.join("Archives/TAR/archive.tar.gz")));
}
