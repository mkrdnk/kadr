use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn setup(limit: u64) -> (tempfile::TempDir, CacheManager) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("cache");
    let manager = CacheManager::open(root, limit).unwrap();
    (temp, manager)
}

fn put(manager: &CacheManager, key: &str, length: u64) -> PathBuf {
    let lease = manager.reserve(key, length).unwrap();
    let path = lease.path().to_owned();
    std::fs::write(path.join("payload"), vec![42; length as usize]).unwrap();
    drop(lease);
    path
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn darwin_system_aliases_produce_physical_leases_and_safe_save_parents() {
    for (alias, physical) in [("/tmp", "/private/tmp"), ("/var/tmp", "/private/var/tmp")] {
        // Intentionally do not canonicalize: exercise the standard OS spelling.
        let temp = tempfile::tempdir_in(alias).unwrap();
        let manager = CacheManager::open(temp.path().join("cache"), 8).unwrap();
        let lease = manager.reserve("torrent", 8).unwrap();
        assert!(lease.path().starts_with(physical));
        assert!(!lease.path().starts_with(alias));
        // A second no-follow walker (as in the torrent engine) can use the
        // physical lease path without depending on system-alias normalization.
        let mut dir =
            cap_std::fs::Dir::open_ambient_dir("/", cap_std::ambient_authority()).unwrap();
        for component in lease.path().components().skip(1) {
            dir = fs::open_dir(&dir, Path::new(component.as_os_str())).unwrap();
        }
        std::fs::write(lease.path().join("payload"), b"data").unwrap();
        manager.check_save_space(temp.path(), 4).unwrap();
        let source = Arc::new(
            kadr_media::LocalFile::open(lease.path().join("payload"))
                .await
                .unwrap(),
        );
        let destination = temp.path().join("saved");
        crate::save_source(
            source.clone(),
            destination.clone(),
            &tokio_util::sync::CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(destination).unwrap(), b"data");
        std::fs::create_dir(temp.path().join("real")).unwrap();
        let linked = temp.path().join("linked");
        symlink(temp.path().join("real"), &linked).unwrap();
        assert_eq!(
            CacheManager::open(linked.join("cache"), 8).unwrap_err(),
            Error::UnsafePath
        );
        assert_eq!(manager.check_save_space(&linked, 4), Err(Error::UnsafePath));
        assert_eq!(
            crate::save_source(
                source,
                linked.join("saved"),
                &tokio_util::sync::CancellationToken::new(),
                |_| {},
            )
            .await,
            Err(Error::UnsafePath)
        );
    }
}

#[test]
fn lru_touch_evicts_only_inactive_whole_torrents() {
    let (_temp, manager) = setup(30);
    let a = put(&manager, "a", 10);
    let b = put(&manager, "b", 10);
    let pinned = manager.reserve("pinned", 10).unwrap();
    std::fs::create_dir(pinned.path().join("otherfiles")).unwrap();
    std::fs::write(pinned.path().join("otherfiles/sharedpiece"), [1, 2]).unwrap();
    manager.touch("a").unwrap();
    let next = manager.reserve("next", 10).unwrap();
    assert!(a.exists());
    assert!(!b.exists());
    assert!(pinned.path().join("otherfiles/sharedpiece").exists());
    let usage = manager.clear_inactive().unwrap();
    assert_eq!(usage.reserved_bytes, 20);
    assert_eq!(usage.active_entries, 2);
    assert!(!a.exists());
    assert!(next.path().exists());
    drop(next);
    drop(pinned);
    assert_eq!(manager.clear_inactive().unwrap().reserved_bytes, 0);
}

#[test]
fn multiple_leases_protect_whole_entry_and_retain_process_lock() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<CacheManager>();
    send_sync::<CacheLease>();
    let (_temp, manager) = setup(10);
    let root = manager.path.clone();
    let one = manager.reserve("shared", 10).unwrap();
    let two = manager.reserve("shared", 10).unwrap();
    assert_ne!(one.token(), two.token());
    assert_eq!(manager.usage().unwrap().active_leases, 2);
    assert_eq!(manager.usage().unwrap().reserved_bytes, 10);
    assert_eq!(
        manager.reserve("other", 1).unwrap_err(),
        Error::QuotaExceeded
    );
    drop(one);
    assert_eq!(manager.clear_inactive().unwrap().active_leases, 1);
    assert_eq!(
        CacheManager::open(root.clone(), 10).unwrap_err(),
        Error::Busy
    );
    drop(manager);
    assert_eq!(
        CacheManager::open(root.clone(), 10).unwrap_err(),
        Error::Busy
    );
    drop(two);
    let reopened = CacheManager::open(root, 10).unwrap();
    assert_eq!(reopened.usage().unwrap().active_leases, 0);
    reopened.clear_inactive().unwrap();
}

#[test]
fn reopen_reuses_bytes_and_persisted_lru() {
    let (_temp, manager) = setup(20);
    let root = manager.path.clone();
    let a = put(&manager, "aa11", 10);
    let b = put(&manager, "bb22", 10);
    manager.touch("aa11").unwrap();
    drop(manager);
    let manager = CacheManager::open(root, 20).unwrap();
    let again = manager.reserve("aa11", 10).unwrap();
    assert_eq!(again.path(), a);
    assert_eq!(std::fs::read(a.join("payload")).unwrap(), vec![42; 10]);
    let _next = manager.reserve("next", 10).unwrap();
    assert!(!b.exists());
    assert_eq!(manager.usage().unwrap().actual_bytes, 10);
}

#[test]
fn lower_limit_refuses_impossible_request_without_eviction() {
    let (_temp, manager) = setup(30);
    let a = put(&manager, "a", 10);
    let b = put(&manager, "b", 10);
    let active = manager.reserve("active", 10).unwrap();
    assert_eq!(manager.set_limit(9), Err(Error::QuotaExceeded));
    assert_eq!(manager.usage().unwrap().limit_bytes, 30);
    assert!(a.exists() && b.exists());
    manager.set_limit(10).unwrap();
    assert!(!a.exists() && !b.exists());
    assert!(active.path().exists());
    drop(active);
    manager.set_limit(0).unwrap();
    assert_eq!(manager.usage().unwrap().reserved_bytes, 0);
}

#[test]
fn quota_uses_reservations_and_overruns_fail_closed() {
    let (_temp, manager) = setup(10);
    assert_eq!(
        manager.reserve("large", 11).unwrap_err(),
        Error::QuotaExceeded
    );
    let active = manager.reserve("a", 10).unwrap();
    assert_eq!(manager.usage().unwrap().actual_bytes, 0);
    assert_eq!(manager.reserve("b", 1).unwrap_err(), Error::QuotaExceeded);
    assert_eq!(manager.reserve("a", 9).unwrap_err(), Error::InvalidInput);
    std::fs::write(active.path().join("badwriter"), vec![0; 11]).unwrap();
    assert_eq!(manager.usage().unwrap().actual_bytes, 11);
    assert_eq!(
        manager.reserve("empty", 0).unwrap_err(),
        Error::ReservationExceeded
    );
    assert_eq!(
        manager.reserve("a", 10).unwrap_err(),
        Error::ReservationExceeded
    );
    drop(active);
    manager.clear_inactive().unwrap();
    manager.reserve("safe", 10).unwrap();
}

#[test]
fn physical_space_accounts_for_all_outstanding_and_sparse_bytes() {
    let (_temp, manager) = setup(1024 * 1024);
    manager.state.lock().unwrap().free_override = Some(5);
    assert_eq!(manager.reserve("a", 10).unwrap_err(), Error::OutOfSpace);
    assert_eq!(manager.usage().unwrap().reserved_bytes, 0);
    manager.state.lock().unwrap().free_override = Some(20);
    let a = manager.reserve("a", 10).unwrap();
    assert_eq!(manager.reserve("b", 11).unwrap_err(), Error::OutOfSpace);
    let sparse = File::create(a.path().join("sparse")).unwrap();
    sparse.set_len(10).unwrap();
    manager.state.lock().unwrap().free_override = Some(9);
    assert_eq!(manager.reserve("a", 10).unwrap_err(), Error::OutOfSpace);
    assert_eq!(manager.usage().unwrap().active_leases, 1);
}

#[test]
fn allocation_padding_never_credits_unrelated_sparse_bytes() {
    let (_temp, manager) = setup(8192);
    let lease = manager.reserve("mixed", 8192).unwrap();
    std::fs::write(lease.path().join("tiny"), [1]).unwrap();
    File::create(lease.path().join("sparse"))
        .unwrap()
        .set_len(8191)
        .unwrap();
    manager.state.lock().unwrap().free_override = Some(4096);
    assert_eq!(
        manager.reserve("mixed", 8192).unwrap_err(),
        Error::OutOfSpace
    );
}

#[test]
fn save_preflight_keeps_space_for_all_outstanding_torrents_and_sparse_files() {
    let (temp, manager) = setup(16_384);
    let parent = temp.path().canonicalize().unwrap();
    let one = manager.reserve("one", 8192).unwrap();
    let two = manager.reserve("two", 8192).unwrap();
    File::create(one.path().join("sparse"))
        .unwrap()
        .set_len(8192)
        .unwrap();
    std::fs::write(two.path().join("tiny"), [1]).unwrap();
    File::create(two.path().join("sparse"))
        .unwrap()
        .set_len(8191)
        .unwrap();
    // Only one logical byte is backed by credited physical allocation. The
    // tiny file's block padding cannot reduce demand for either sparse file.
    manager.state.lock().unwrap().free_override = Some(16_383);
    assert_eq!(manager.check_save_space(&parent, 1), Err(Error::OutOfSpace));
    manager.state.lock().unwrap().free_override = Some(16_384);
    assert_eq!(manager.check_save_space(&parent, 1), Ok(()));
    assert_eq!(manager.usage().unwrap().active_leases, 2);
    assert_eq!(manager.usage().unwrap().reserved_bytes, 16_384);
}

#[test]
fn save_preflight_credits_fully_allocated_bytes_and_checks_overflow() {
    let (temp, manager) = setup(8192);
    let parent = temp.path().canonicalize().unwrap();
    let lease = manager.reserve("one", 8192).unwrap();
    let mut payload = File::create(lease.path().join("allocated")).unwrap();
    payload.write_all(&[1; 8192]).unwrap();
    payload.sync_all().unwrap();
    manager.state.lock().unwrap().free_override = Some(8192);
    assert_eq!(manager.check_save_space(&parent, 8192), Ok(()));
    assert_eq!(
        manager.check_save_space(&parent, 8193),
        Err(Error::OutOfSpace)
    );
    payload.set_len(0).unwrap();
    manager.state.lock().unwrap().free_override = Some(u64::MAX);
    assert_eq!(
        manager.check_save_space(&parent, u64::MAX),
        Err(Error::OutOfSpace)
    );
}

#[test]
fn other_filesystem_save_budget_does_not_charge_cache_reservations() {
    let (_temp, manager) = setup(8192);
    let _lease = manager.reserve("pending", 8192).unwrap();
    let state = manager.state.lock().unwrap();
    // Exercise the different-device branch without relying on a second mounted
    // filesystem in CI or filling a real disk.
    assert_eq!(state.save_needed(false, 10), Ok(10));
    assert_eq!(state.save_needed(true, 10), Ok(8202));
}

#[test]
fn save_preflight_rejects_symlink_parents_and_existing_cache_overruns() {
    let (temp, manager) = setup(10);
    let parent = temp.path().canonicalize().unwrap();
    symlink(&parent, parent.join("linked")).unwrap();
    assert_eq!(
        manager.check_save_space(&parent.join("linked"), 0),
        Err(Error::UnsafePath)
    );
    let lease = manager.reserve("badwriter", 10).unwrap();
    std::fs::write(lease.path().join("oversized"), [0; 11]).unwrap();
    assert_eq!(
        manager.check_save_space(&parent, 0),
        Err(Error::ReservationExceeded)
    );
}

#[test]
fn case_aliases_share_one_reservation_and_active_pin_on_every_platform() {
    let (_temp, manager) = setup(10);
    let one = manager.reserve("FOO", 10).unwrap();
    let two = manager.reserve("foo", 10).unwrap();
    assert_eq!(one.path(), two.path());
    assert_eq!(manager.usage().unwrap().reserved_bytes, 10);
    drop(one);
    manager.touch("FoO").unwrap();
    assert_eq!(manager.clear_inactive().unwrap().active_leases, 1);
    assert!(two.path().exists());
    drop(two);
    assert_eq!(manager.clear_inactive().unwrap().reserved_bytes, 0);
}

#[test]
fn keys_and_symlinks_never_escape_or_delete_saved_data() {
    let (temp, manager) = setup(100);
    for key in ["", ".", "..", "../outside", "/absolute", "a/b", "a_b", "🌻"] {
        assert_eq!(manager.reserve(key, 1).unwrap_err(), Error::InvalidInput);
    }
    let external = temp.path().join("saved");
    std::fs::create_dir(&external).unwrap();
    std::fs::write(external.join("keep"), b"saved").unwrap();
    let lease = manager.reserve("a", 10).unwrap();
    symlink(&external, lease.path().join("escape")).unwrap();
    assert_eq!(manager.usage(), Err(Error::UnsafePath));
    drop(lease);
    manager.clear_inactive().unwrap(); // unlinks the link, never its target
    assert_eq!(std::fs::read(external.join("keep")).unwrap(), b"saved");
    symlink(&external, manager.path.join("data/unknown")).unwrap();
    assert_eq!(manager.reserve("new", 1).unwrap_err(), Error::CorruptIndex);
    assert!(external.join("keep").exists());
}

#[test]
fn linked_root_data_index_and_ancestors_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let outside = base.join("outside");
    std::fs::create_dir(&outside).unwrap();
    symlink(&outside, base.join("link")).unwrap();
    assert_eq!(
        CacheManager::open(base.join("link/cache"), 10).unwrap_err(),
        Error::UnsafePath
    );
    let root = base.join("root");
    let manager = CacheManager::open(root.clone(), 10).unwrap();
    drop(manager);
    std::fs::remove_dir(root.join("data")).unwrap();
    symlink(&outside, root.join("data")).unwrap();
    assert_eq!(
        CacheManager::open(root.clone(), 10).unwrap_err(),
        Error::UnsafePath
    );
    std::fs::remove_file(root.join("data")).unwrap();
    std::fs::create_dir(root.join("data")).unwrap();
    std::fs::remove_file(root.join(INDEX)).unwrap();
    symlink(outside.join("private"), root.join(INDEX)).unwrap();
    assert!(CacheManager::open(root, 10).is_err());
    assert!(!outside.join("private").exists());
}

#[test]
fn restart_recovers_pending_index_and_missing_managed_directory() {
    let (_temp, manager) = setup(20);
    let root = manager.path.clone();
    let a = put(&manager, "a", 10);
    drop(manager);
    // Simulate interruption after durable reservation but before mkdir, or
    // deletion before its durable index update.
    std::fs::remove_dir_all(&a).unwrap();
    std::fs::write(root.join(PENDING), b"incomplete index bytes").unwrap();
    let reopened = CacheManager::open(root.clone(), 20).unwrap();
    assert!(!root.join(PENDING).exists());
    assert_eq!(reopened.usage().unwrap().reserved_bytes, 10);
    assert_eq!(reopened.usage().unwrap().actual_bytes, 0);
    let recovered = reopened.reserve("a", 10).unwrap();
    assert!(recovered.path().is_dir());
}

#[test]
fn corrupt_or_future_index_is_not_reset_and_permissions_are_private() {
    let (_temp, manager) = setup(10);
    let root = manager.path.clone();
    assert_eq!(
        std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(root.join(INDEX))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let lease = manager.reserve("privatekey", 1).unwrap();
    assert!(!format!("{manager:?}{lease:?}").contains("privatekey"));
    assert!(!format!("{manager:?}{lease:?}").contains(&root.to_string_lossy().to_string()));
    drop(lease);
    drop(manager);
    for bytes in [
        b"broken".as_slice(),
        br#"{"version":3,"clock":0,"entries":{}}"#,
    ] {
        std::fs::write(root.join(INDEX), bytes).unwrap();
        assert_eq!(
            CacheManager::open(root.clone(), 10).unwrap_err(),
            Error::CorruptIndex
        );
        assert_eq!(std::fs::read(root.join(INDEX)).unwrap(), bytes);
    }
}

fn file(path: &str, length: u64, range: std::ops::Range<u64>) -> FileCoverage {
    FileCoverage {
        path: path.into(),
        length,
        ranges: std::iter::once(range).collect(),
    }
}

fn override_free(manager: &CacheManager, free: u64) {
    manager.state.lock().unwrap().free_override = Some(free);
}

#[test]
fn auto_uses_volume_headroom_and_all_outstanding_writes() {
    let (temp, manager) = setup(0);
    manager.set_policy(CachePolicy::Auto).unwrap();
    let block = manager.state.lock().unwrap().block_size;
    // Auto has no fixed quota, even when the previous manual quota was zero.
    let bytes = 48 * 1024 * 1024 * 1024;
    override_free(&manager, AUTO_HEADROOM_BYTES + bytes);
    let first = manager
        .reserve_files("first", &[file("episode", bytes, 0..bytes)])
        .unwrap();
    assert_eq!(
        manager.check_files("second", &[file("episode", 1, 0..1)]),
        Err(Error::DiskCapacity {
            needed: AUTO_HEADROOM_BYTES + bytes + block,
            available: AUTO_HEADROOM_BYTES + bytes,
        })
    );

    let usage = manager.usage().unwrap();
    assert_eq!(usage.policy, CachePolicy::Auto);
    assert_eq!(usage.reserved_bytes, bytes);
    assert_eq!(usage.outstanding_bytes, bytes);
    assert_eq!(usage.occupied_bytes, 0);
    assert_eq!(usage.available_bytes, AUTO_HEADROOM_BYTES + bytes);
    let parent = temp.path().canonicalize().unwrap();
    override_free(&manager, bytes);
    assert_eq!(
        manager.check_save_capacity(&parent, 1),
        Err(Error::DiskCapacity {
            needed: bytes + 1,
            available: bytes,
        })
    );
    override_free(&manager, bytes + 1);
    assert_eq!(manager.check_save_capacity(&parent, 1), Ok(()));
    drop(first);
}

#[test]
fn permanent_save_fits_below_auto_cache_headroom() {
    let (temp, manager) = setup(0);
    manager.set_policy(CachePolicy::Auto).unwrap();
    let available = AUTO_HEADROOM_BYTES / 2;
    override_free(&manager, available);
    let parent = temp.path().canonicalize().unwrap();
    assert_eq!(manager.check_save_capacity(&parent, available), Ok(()));
    assert_eq!(
        manager.check_save_capacity(&parent, available + 1),
        Err(Error::DiskCapacity {
            needed: available + 1,
            available,
        })
    );
}

#[test]
fn auto_retains_inactive_entries_until_needed_and_preflights_eviction() {
    let (temp, manager) = setup(64 * 1024);
    manager.set_policy(CachePolicy::Auto).unwrap();
    let block = manager.state.lock().unwrap().block_size;
    override_free(&manager, AUTO_HEADROOM_BYTES + block * 10);
    let saved = temp.path().join("permanent.mp4");
    std::fs::write(&saved, b"saved").unwrap();
    let older = put(&manager, "older", block);
    let newer = put(&manager, "newer", block);
    let active = manager.reserve("active", block).unwrap();

    let root = manager.path.clone();
    drop(active);
    drop(manager);
    let manager = CacheManager::open_with_policy(root, CachePolicy::Auto).unwrap();
    assert!(older.exists() && newer.exists());
    override_free(&manager, AUTO_HEADROOM_BYTES + block);
    let active = manager.reserve("active", block).unwrap();
    let occupied = manager.usage().unwrap().occupied_bytes;
    assert_eq!(occupied, 2 * block);
    assert_eq!(
        manager
            .reserve_files("impossible", &[file("episode", 3 * block, 0..3 * block)])
            .unwrap_err(),
        Error::DiskCapacity {
            needed: AUTO_HEADROOM_BYTES + 4 * block,
            available: AUTO_HEADROOM_BYTES + 3 * block,
        }
    );
    assert!(older.exists() && newer.exists());

    let request = [file("episode", block, 0..block)];
    assert!(matches!(
        manager.try_reserve_files("next", &request),
        Err(Error::DiskCapacity { .. })
    ));
    assert!(older.exists() && newer.exists());
    let next = manager.reserve_files("next", &request).unwrap();
    assert!(!older.exists());
    assert!(newer.exists() && active.path().exists() && next.path().exists());
    assert_eq!(std::fs::read(saved).unwrap(), b"saved");
}

#[test]
fn fixed_quota_stays_byte_exact_and_does_not_replace_physical_preflight() {
    let (_temp, manager) = setup(19);
    let block = manager.state.lock().unwrap().block_size;
    override_free(&manager, block * 2 - 1);
    let active = manager
        .reserve_files("first", &[file("episode", 7, 0..7)])
        .unwrap();
    let second = [file("episode", 12, 0..12)];
    assert_eq!(
        manager.reserve_files("second", &second).unwrap_err(),
        Error::DiskCapacity {
            needed: block * 2,
            available: block * 2 - 1,
        }
    );
    override_free(&manager, block * 3);
    let second = manager.reserve_files("second", &second).unwrap();
    assert_eq!(manager.usage().unwrap().reserved_bytes, 19);
    assert_eq!(
        manager
            .reserve_files("third", &[file("episode", 1, 0..1)])
            .unwrap_err(),
        Error::QuotaCapacity {
            needed: 20,
            available: 19,
        }
    );
    assert_eq!(
        manager.set_policy(CachePolicy::Fixed(18)),
        Err(Error::QuotaCapacity {
            needed: 19,
            available: 18,
        })
    );
    assert!(active.path().exists() && second.path().exists());
}

#[test]
fn sparse_piece_boundaries_charge_written_ranges_and_persist_growth() {
    use std::os::unix::fs::{FileExt, MetadataExt};

    let (_temp, manager) = setup(10_000);
    let block = manager.state.lock().unwrap().block_size;
    let length = 2 * 1024 * 1024 * 1024;
    let prefix = file("payload/next", length, 0..13);
    let suffix = file("payload/previous", length, length - 17..length);
    let lease = manager
        .reserve_files("series", &[prefix.clone(), suffix.clone()])
        .unwrap();
    let payload = lease.path().join("payload");
    std::fs::create_dir(&payload).unwrap();
    // The writer is allowed to create placeholders or establish a sparse EOF.
    File::create(payload.join("placeholder")).unwrap();
    let early = File::create(payload.join("next")).unwrap();
    early.set_len(length).unwrap();
    early.write_all_at(&[9; 13], 0).unwrap();
    early.sync_all().unwrap();
    let late = File::create(payload.join("previous")).unwrap();
    late.write_all_at(&[8; 17], length - 17).unwrap();
    late.sync_all().unwrap();
    let usage = manager.usage().unwrap();
    let occupied = (early.metadata().unwrap().blocks() + late.metadata().unwrap().blocks()) * 512;
    assert_eq!(usage.actual_bytes, length * 2);
    assert_eq!(usage.occupied_bytes, occupied);
    assert!((1..=block * 2).contains(&occupied));
    assert_eq!(usage.reserved_bytes, 30);
    assert_eq!(usage.outstanding_bytes, 2 * block - occupied);
    assert_eq!(
        manager.check_files("series", &[prefix.clone(), suffix]),
        Ok(())
    );

    let second = manager
        .reserve_files("series", &[file("payload/next", length, 7..23)])
        .unwrap();
    second
        .grow(&[file("payload/next", length, block..block + 1536)])
        .unwrap();
    assert_eq!(manager.usage().unwrap().reserved_bytes, 1576);
    assert_eq!(
        manager.usage().unwrap().outstanding_bytes,
        3 * block - occupied
    );
    manager.clear_inactive().unwrap();
    assert!(payload.exists());
    let root = manager.path.clone();
    drop(second);
    drop(lease);
    drop(manager);

    let reopened = CacheManager::open_with_policy(root, CachePolicy::Fixed(10_000)).unwrap();
    let lease = reopened.reserve_files("series", &[prefix]).unwrap();
    assert_eq!(reopened.usage().unwrap().reserved_bytes, 1576);
    let mut tail = [0; 17];
    File::open(lease.path().join("payload/previous"))
        .unwrap()
        .read_exact_at(&mut tail, length - 17)
        .unwrap();
    assert_eq!(tail, [8; 17]);
}

#[test]
fn payload_beyond_physical_or_logical_coverage_fails_closed() {
    use std::os::unix::fs::FileExt;

    let (_temp, manager) = setup(u64::MAX);
    let block = manager.state.lock().unwrap().block_size;
    let lease = manager
        .reserve_files("series", &[file("payload", 4 * block, 0..block)])
        .unwrap();
    let payload = File::create(lease.path().join("payload")).unwrap();
    payload.write_all_at(&[1], 0).unwrap();
    payload.write_all_at(&[1], 2 * block).unwrap();
    payload.sync_all().unwrap();
    assert_eq!(
        manager.check_files("series", &[file("payload", 4 * block, 0..block)]),
        Err(Error::ReservationExceeded)
    );
    payload.set_len(5 * block).unwrap();
    assert_eq!(
        lease.grow(&[file("new", 1, 0..1)]),
        Err(Error::ReservationExceeded)
    );
    assert!(payload.metadata().is_ok());
}

#[test]
fn legacy_partial_payload_is_reconciled_without_truncating_or_evicting_it() {
    let (temp, manager) = setup(80 * 1024 * 1024);
    let block = manager.state.lock().unwrap().block_size;
    let original = manager.reserve("season", 80 * 1024 * 1024).unwrap();
    let path = original.path().to_owned();
    let selected = file("selected", 50 * 1024 * 1024, 0..block);
    assert_eq!(
        manager
            .reserve_files("season", std::slice::from_ref(&selected))
            .unwrap_err(),
        Error::Busy
    );
    let first = vec![3; block as usize];
    let other = vec![6; block as usize];
    std::fs::write(path.join("selected"), &first).unwrap();
    std::fs::write(path.join("different"), &other).unwrap();
    drop(original);
    drop(manager);

    let root = temp.path().canonicalize().unwrap().join("cache");
    let manager =
        CacheManager::open_with_policy(root.clone(), CachePolicy::Fixed(2 * block)).unwrap();
    assert!(path.exists());
    let lease = manager.reserve_files("season", &[selected]).unwrap();
    assert_eq!(manager.usage().unwrap().occupied_bytes, 2 * block);
    assert_eq!(manager.usage().unwrap().reserved_bytes, block);
    assert_eq!(manager.usage().unwrap().outstanding_bytes, 0);
    assert_eq!(
        lease.grow(&[file("selected", 50 * 1024 * 1024, block..block + 1)]),
        Err(Error::QuotaCapacity {
            needed: 2 * block + 1,
            available: 2 * block,
        })
    );
    assert_eq!(std::fs::read(path.join("selected")).unwrap(), first);
    assert_eq!(std::fs::read(path.join("different")).unwrap(), other);
    drop(lease);
    drop(manager);

    let reopened = CacheManager::open_with_policy(root, CachePolicy::Fixed(2 * block)).unwrap();
    let lease = reopened
        .reserve_files("season", &[file("different", 30 * 1024 * 1024, 0..block)])
        .unwrap();
    assert_eq!(reopened.usage().unwrap().reserved_bytes, 2 * block);
    assert_eq!(
        std::fs::read(lease.path().join("different")).unwrap(),
        other
    );
}

#[test]
fn simultaneous_growth_cannot_overcommit_the_same_free_space() {
    let (_temp, manager) = setup(30_000);
    let block = manager.state.lock().unwrap().block_size;
    let length = 2 * block;
    let a = manager
        .reserve_files("a", &[file("a", length, 0..1)])
        .unwrap();
    let b = manager
        .reserve_files("b", &[file("b", length, 0..1)])
        .unwrap();
    override_free(&manager, 3 * block);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| a.grow(&[file("a", length, block..block + 1)]));
        let second = scope.spawn(|| b.grow(&[file("b", length, block..block + 1)]));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(results.contains(&Err(Error::DiskCapacity {
        needed: 4 * block,
        available: 3 * block,
    })));

    let locked = manager.state.lock().unwrap();
    assert_eq!(
        manager.check_files("c", &[file("c", 1, 0..1)]),
        Err(Error::Busy)
    );
    drop(locked);
}
