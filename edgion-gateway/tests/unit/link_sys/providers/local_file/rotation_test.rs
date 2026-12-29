use super::*;

#[test]
fn local_archive_names_use_the_same_calendar_fields_as_rotation_keys() {
    let base = Path::new("access.log");
    for (strategy, width) in [(RotationStrategy::Daily, 10), (RotationStrategy::Hourly, 13)] {
        let before = get_rotation_key(&strategy);
        let path = get_rotated_path(base, &strategy);
        let after = get_rotation_key(&strategy);
        let suffix = archive_suffix(path.to_str().unwrap(), "access", "log").unwrap();
        assert_eq!(suffix.len(), width);
        assert!(is_time_suffix(suffix));
        assert!(suffix == before || suffix == after);
    }
}

#[test]
fn retention_only_counts_generated_archive_names() {
    for name in ["fallback", "fallback.log"] {
        for (older, newer) in [
            ("1", "2"),
            ("2024-02-29", "2024-03-01"),
            ("2024-02-29-23", "2024-03-01-00"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().join(name);
            let old = dir.path().join(format!("fallback.{older}.log"));
            let new = dir.path().join(format!("fallback.{newer}.log"));
            for (path, seconds) in [(&old, 60), (&new, 120)] {
                fs::write(path, "archive").unwrap();
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                    .unwrap();
            }
            let protected = [
                name,
                "fallback.audit.log",
                "fallback.audit.1.log",
                "fallback.1.log.bak",
                "fallback.0.log",
                "fallback.+5.log",
                "fallback.007.log",
                "fallback.4294967296.log",
                "fallback.2023-02-29.log",
                "fallback.2024-2-29.log",
                "fallback.2024-02-29-24.log",
                "fallback.2024-02-29-1.log",
                "fallback.2024-02-29-+1.log",
            ];
            for file in protected {
                fs::write(dir.path().join(file), "protected").unwrap();
            }
            cleanup_old_files(&base, &new, 0);
            assert!(old.exists() && new.exists());
            assert_eq!(find_next_size_index(&base), Some(if older == "1" { 3 } else { 1 }));
            cleanup_old_files(&base, &new, 1);
            assert!(!old.exists());
            assert_eq!(fs::read_to_string(new).unwrap(), "archive");
            for file in protected {
                assert_eq!(fs::read_to_string(dir.path().join(file)).unwrap(), "protected");
            }
        }
    }
}

#[test]
fn tied_archives_keep_current_then_numeric_or_calendar_order() {
    for (old, recent, current) in [
        ("9", "10", "1"),
        ("2025-12-31", "2026-01-01", "2026-01-02"),
        ("2025-12-31-23", "2026-01-01-00", "2026-01-01-01"),
        ("9", "10", "2026-01-01"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("access");
        let [old, recent, current] = [old, recent, current].map(|suffix| {
            let path = dir.path().join(format!("access.{suffix}.log"));
            fs::File::create(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
            path
        });
        cleanup_old_files(&base, &current, 2);
        assert!(!old.exists());
        assert!(recent.exists() && current.exists());
        cleanup_old_files(&base, &current, 1);
        assert!(current.exists() && !recent.exists());
    }
}

#[test]
fn mixed_strategies_share_one_budget_ordered_by_modification_time() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("access.log");
    let [old, recent, newest] =
        ["100", "2026-01-01-01", "2025-12-31"].map(|suffix| dir.path().join(format!("access.{suffix}.log")));
    for (path, seconds) in [(&old, 60), (&recent, 120), (&newest, 180)] {
        fs::File::create(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }
    cleanup_old_files(&base, &old, 1);
    assert!(newest.exists() && !recent.exists() && !old.exists());
}

#[test]
fn find_next_size_index_ignores_overlapping_base_name() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("a.a");
    fs::write(&base, "active").unwrap();
    fs::write(dir.path().join("a.2.a"), "archive").unwrap();

    assert_eq!(find_next_size_index(&base), Some(3));
}
