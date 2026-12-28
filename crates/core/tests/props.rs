//! Property-based invariants for `filesortify-core`.

use std::collections::HashSet;
use std::path::{Component, Path};
use std::time::{Duration, SystemTime};

use filesortify_core::{plan_sort, Config, DestIndex, DirEntryMeta, RuleSet};
use proptest::prelude::*;

proptest! {
    #[test]
    fn no_filename_causes_panic_traversal_or_duplicate_destinations(
        names in prop::collection::vec("[a-zA-Z0-9._\\- ]{1,32}", 0..40)
    ) {
        let root = Path::new("/downloads");
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000);
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut config = Config::default();
        config.general.stability_check = false;
        let rules = RuleSet::compile(&config.rules, &config.ignore).unwrap();
        let dests = DestIndex::new(true);

        // Deduplicate input names (real directories cannot contain two identical names).
        let mut seen_inputs = HashSet::new();
        let mut entries = Vec::new();
        for name in names {
            if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
                continue;
            }
            if seen_inputs.insert(name.clone()) {
                entries.push(DirEntryMeta {
                    path: root.join(&name),
                    file_name: name,
                    is_file: true,
                    is_dir: false,
                    is_symlink: false,
                    size: 100,
                    mtime,
                });
            }
        }

        let plan = plan_sort(root, &entries, &dests, &rules, &config, now, |_| false, |_| true);

        let mut dst_keys = HashSet::new();
        for mv in &plan.moves {
            prop_assert!(mv.dst.starts_with(root), "destination escaped root: {:?}", mv.dst);
            let rel = mv.dst.strip_prefix(root).unwrap();
            for comp in rel.components() {
                prop_assert!(
                    matches!(comp, Component::Normal(_)),
                    "unsafe path component in {:?}", mv.dst
                );
            }
            let key = mv.dst.to_string_lossy().to_ascii_lowercase();
            prop_assert!(dst_keys.insert(key), "duplicate destination in plan: {:?}", mv.dst);
        }
    }
}
