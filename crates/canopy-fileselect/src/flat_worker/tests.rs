use std::{
    fs,
    path::Path,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use tempfile::tempdir;

use super::*;

fn options(root: &Path) -> Options {
    Options {
        root: root.to_path_buf(),
        dotfiles: false,
        gitignore: false,
        metadata: Detail::Plain,
        order: Order::Alphabetic,
        direction: SortDirection::Ascending,
        random_seed: 0,
        rules: 0,
        changes: None,
        leading_text: None,
    }
}

fn names(page: &Page) -> Vec<&str> {
    page.entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect()
}

#[test]
fn names_merge_directories_with_files_and_case_variants() -> anyhow::Result<()> {
    let root = tempdir()?;
    let paths = ["a.txt", "a/file", "a/z", "A/B", "A/aaa", "a0", "a-", "z"];
    for name in paths {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, "")?;
    }
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    // Derive the fixture's spelling on case-insensitive filesystems, where A/
    // and a/ refer to the same directory. Case-sensitive hosts test both
    // cursors.
    let mut expected = Vec::new();
    for item in fs::read_dir(root.path())? {
        let item = item?;
        if item.file_type()?.is_dir() {
            for child in fs::read_dir(item.path())? {
                expected.push(
                    child?
                        .path()
                        .strip_prefix(root.path())?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        } else {
            expected.push(item.file_name().to_string_lossy().into_owned());
        }
    }
    expected.sort_by_key(|name| (name.to_ascii_lowercase(), name.clone()));
    let mut options = options(root.path());
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), expected);
    assert!(!page.before && !page.after);
    options.direction = SortDirection::Descending;
    expected.reverse();
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), expected);
    Ok(())
}

#[test]
fn pages_are_bounded_and_keyset_navigation_works_both_ways() -> anyhow::Result<()> {
    let root = tempdir()?;
    let fixture_options = options(root.path());
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    cache
        .seed_files(&fixture_options, PAGE_SIZE * 3 + 17, &token)
        .map_err(anyhow::Error::msg)?;
    for direction in [SortDirection::Ascending, SortDirection::Descending] {
        let mut options = options(root.path());
        options.direction = direction;
        let first = cache
            .page(&options, &Seek::First, &token)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert!(!first.before && first.after);
        let next = cache
            .page(
                &options,
                &Seek::After(first.entries.last().unwrap().path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(next.entries.len(), PAGE_SIZE);
        assert!(next.before && next.after);
        let back = cache
            .page(
                &options,
                &Seek::Before(next.entries[0].path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(names(&first), names(&back));
        let last = cache
            .page(&options, &Seek::Last, &token)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(last.entries.len(), PAGE_SIZE);
        assert!(last.before && !last.after);
    }
    Ok(())
}

#[test]
fn around_late_anchor_does_not_index_earlier_subtrees() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir_all(root.path().join("aaa/deep"))?;
    fs::write(root.path().join("aaa/deep/earlier"), "")?;
    fs::create_dir(root.path().join("zzz"))?;
    for index in 0..PAGE_SIZE * 2 {
        fs::write(root.path().join(format!("zzz/{index:04}")), "")?;
    }
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let anchor = root.path().join("zzz/0400");
    let page = cache
        .page(&options(root.path()), &Seek::Around(anchor.clone()), &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(page.entries.len(), PAGE_SIZE);
    assert!(page.entries.iter().any(|entry| entry.path == anchor));
    assert!(!cache.is_cached(&root.path().join("aaa")));
    let absent = cache
        .page(
            &options(root.path()),
            &Seek::Around(root.path().join("zzz/0400a")),
            &token,
        )
        .map_err(anyhow::Error::msg)?;
    assert_eq!(absent.entries.len(), PAGE_SIZE);
    assert!(!cache.is_cached(&root.path().join("aaa")));
    Ok(())
}

#[test]
fn the_gitignore_option_leaves_out_what_git_ignores() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir(root.path().join(".git"))?;
    fs::write(root.path().join(".gitignore"), "target/\n*.log\n")?;
    for name in ["src/main.rs", "target/out", "a.log", "b.txt"] {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, "")?;
    }
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        names(&page),
        ["a.log", "b.txt", "src/main.rs", "target/out"]
    );
    // The option needs no new scan: the rows carry their verdict.
    options.gitignore = true;
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), ["b.txt", "src/main.rs"]);
    Ok(())
}

#[test]
fn hidden_ignored_and_deleted_changed_paths() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir(root.path().join(".hidden"))?;
    fs::write(root.path().join(".hidden/file"), "")?;
    fs::write(root.path().join(".gitignore"), "ignored\n")?;
    fs::write(root.path().join("ignored"), "")?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), ["ignored"]);
    options.dotfiles = true;
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), [".gitignore", ".hidden/file", "ignored"]);
    options.changes = Some(Arc::new(BTreeMap::from([
        (root.path().join("deleted"), ChangeLabel::default()),
        (root.path().join(".hidden"), ChangeLabel::files(1)),
        (root.path().join(".hidden/file"), ChangeLabel::default()),
    ])));
    options.dotfiles = false;
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        names(&page),
        [".hidden/file", "deleted"],
        "a change lists its hidden file whatever the dotfiles option"
    );
    Ok(())
}

#[test]
fn a_removed_file_lists_where_a_directory_replaced_it() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir(root.path().join("a"))?;
    fs::write(root.path().join("a/b"), "")?;
    fs::create_dir(root.path().join("dir"))?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    let removed = ChangeLabel {
        kind: Some(crate::ChangeKind::Removed),
        ..ChangeLabel::default()
    };
    options.changes = Some(Arc::new(BTreeMap::from([
        (root.path().join("a"), removed),
        (root.path().join("a/b"), ChangeLabel::default()),
        (root.path().join("dir"), ChangeLabel::default()),
    ])));
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(
        names(&page),
        ["a", "a/b"],
        "the removed file shows, and another directory does not"
    );
    Ok(())
}

#[test]
#[cfg(unix)]
fn native_names_survive_and_directory_symlinks_are_not_traversed() -> anyhow::Result<()> {
    use std::{
        ffi::OsString,
        os::unix::{ffi::OsStringExt as _, fs::symlink},
    };
    let root = tempdir()?;
    fs::create_dir(root.path().join("dir"))?;
    fs::write(root.path().join("dir/file"), "")?;
    symlink("dir", root.path().join("link-dir"))?;
    symlink("dir/file", root.path().join("link-file"))?;
    let native = root
        .path()
        .join(OsString::from_vec(b"native-\xff".to_vec()));
    let native_supported = match fs::write(&native, "") {
        Ok(()) => true,
        // APFS rejects invalid UTF-8 names. Encoding is still tested directly
        // on every Unix host in cache::tests::native_path_encoding_is_lossless.
        Err(error) if cfg!(target_os = "macos") && error.raw_os_error() == Some(92) => false,
        Err(error) => return Err(error.into()),
    };
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let page = cache
        .page(&options(root.path()), &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(page.entries.len(), if native_supported { 3 } else { 2 });
    if native_supported {
        assert!(page.entries.iter().any(|entry| entry.path == native));
    }
    assert!(
        page.entries
            .iter()
            .all(|entry| !entry.name.starts_with("link-dir"))
    );
    Ok(())
}

#[test]
fn revisiting_cached_directory_refreshes_its_stamp() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir(root.path().join("dir"))?;
    fs::write(root.path().join("dir/first"), "")?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    cache
        .page(&options(root.path()), &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    fs::write(root.path().join("dir/second"), "")?;
    let page = cache
        .page(&options(root.path()), &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), ["dir/first", "dir/second"]);
    Ok(())
}

#[test]
#[cfg(unix)]
fn each_page_counts_an_unreadable_directory_once() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempdir()?;
    let locked = root.path().join("a-locked");
    fs::create_dir(&locked)?;
    fs::write(root.path().join("b.txt"), "")?;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    let mut skipped = Vec::new();
    // The second page by size comes from the index that the first one built.
    for order in [Order::Alphabetic, Order::Size, Order::Size] {
        options.order = order;
        skipped.push(
            cache
                .page(&options, &Seek::First, &token)
                .map(|page| page.skipped),
        );
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
    assert_eq!(skipped, [Ok(1), Ok(1), Ok(1)]);
    Ok(())
}

#[test]
fn metadata_sort_is_global_and_deleted_values_trail() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::create_dir(root.path().join("dir"))?;
    fs::write(root.path().join("a"), "123")?;
    fs::write(root.path().join("dir/b"), "1")?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    options.order = Order::Size;
    options.changes = Some(Arc::new(BTreeMap::from([
        (root.path().join("a"), ChangeLabel::default()),
        (root.path().join("dir/b"), ChangeLabel::default()),
        (root.path().join("missing"), ChangeLabel::default()),
    ])));
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), ["dir/b", "a", "missing"]);
    options.direction = SortDirection::Descending;
    let page = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&page), ["a", "dir/b", "missing"]);
    Ok(())
}

#[test]
fn metadata_index_is_reused_until_explicit_refresh_while_page_stats_update() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::write(root.path().join("a"), "1")?;
    fs::write(root.path().join("b"), "123")?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    options.order = Order::Size;
    let first = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&first), ["a", "b"]);
    fs::write(root.path().join("a"), "12345")?;
    let retained = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&retained), ["a", "b"]);
    assert_eq!(retained.entries[0].metadata.unwrap().len, 5);
    cache.invalidate();
    let refreshed = cache
        .page(&options, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    assert_eq!(names(&refreshed), ["b", "a"]);
    Ok(())
}

#[test]
fn leading_text_is_a_distinct_first_row_through_paging() -> anyhow::Result<()> {
    let root = tempdir()?;
    let label = "Commit message";
    let same_name = root.path().join(label);
    let mut options = options(root.path());
    let changes = (0..PAGE_SIZE)
        .map(|index| {
            (
                root.path().join(format!("{index:04}.txt")),
                ChangeLabel::default(),
            )
        })
        .chain([(same_name.clone(), ChangeLabel::default())])
        .collect();
    options.changes = Some(Arc::new(changes));
    options.leading_text = Some(label);
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    for direction in [SortDirection::Ascending, SortDirection::Descending] {
        options.direction = direction;
        let first = cache
            .page(&options, &Seek::First, &token)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert!(first.entries[0].is_virtual());
        assert!(!first.before && first.after);
        let next = cache
            .page(
                &options,
                &Seek::After(first.entries.last().unwrap().path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(next.entries.len(), 2);
        assert!(next.before && !next.after);
        let back = cache
            .page(
                &options,
                &Seek::Before(next.entries[0].path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(names(&back), names(&first));
        let around_file = cache
            .page(&options, &Seek::Around(same_name.clone()), &token)
            .map_err(anyhow::Error::msg)?;
        assert!(
            around_file
                .entries
                .iter()
                .any(|entry| entry.path == same_name && !entry.is_virtual())
        );
        assert!(
            around_file
                .entries
                .iter()
                .skip(1)
                .all(|entry| !entry.is_virtual())
        );
    }
    Ok(())
}

#[test]
fn changed_paths_page_across_known_and_missing_metadata() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::write(root.path().join("known"), "123")?;
    let mut changes = BTreeMap::new();
    changes.insert(root.path().join("known"), ChangeLabel::default());
    for index in 0..PAGE_SIZE * 2 {
        changes.insert(
            root.path().join(format!("missing-{index:04}")),
            ChangeLabel::default(),
        );
    }
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut options = options(root.path());
    options.order = Order::Size;
    options.changes = Some(Arc::new(changes));
    for direction in [SortDirection::Ascending, SortDirection::Descending] {
        options.direction = direction;
        let first = cache
            .page(&options, &Seek::First, &token)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(first.entries.len(), PAGE_SIZE);
        assert_eq!(first.entries[0].name, "known");
        let second = cache
            .page(
                &options,
                &Seek::After(first.entries.last().unwrap().path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(second.entries.len(), PAGE_SIZE);
        let previous = cache
            .page(
                &options,
                &Seek::Before(second.entries[0].path.clone()),
                &token,
            )
            .map_err(anyhow::Error::msg)?;
        assert_eq!(names(&first), names(&previous));
        let last = cache
            .page(&options, &Seek::Last, &token)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(last.entries.len(), PAGE_SIZE);
        assert!(!last.after);
    }
    Ok(())
}

#[test]
fn worker_latest_request_wins_and_drop_does_not_join() -> anyhow::Result<()> {
    let root = tempdir()?;
    fs::write(root.path().join("latest"), "")?;
    let empty = tempdir()?;
    let mut worker = FlatWorker::new(crate::test_support::wake_handle())?;
    worker.request(options(empty.path()), Seek::First);
    worker.cancel();
    assert!(worker.poll().is_none());
    worker.request(options(root.path()), Seek::First);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = worker.poll() {
            assert_eq!(names(&result.map_err(anyhow::Error::msg)?), ["latest"]);
            break;
        }
        anyhow::ensure!(Instant::now() < deadline, "page worker timed out");
        thread::sleep(Duration::from_millis(2));
    }
    let started = Instant::now();
    drop(worker);
    assert!(started.elapsed() < Duration::from_secs(1));
    Ok(())
}

#[test]
fn a_worker_whose_thread_has_gone_fails_its_page() {
    let (requests, jobs) = canopy::runtime::request_slot();
    let (replies, results) = mpsc::channel();
    drop((jobs, replies));
    let mut worker = FlatWorker::with_worker(
        canopy::runtime::Worker::from_parts(requests, results),
        Arc::default(),
    );
    worker.request(options(Path::new("/")), Seek::First);
    assert_eq!(
        worker.poll().map(Result::err),
        Some(Some(STOPPED.to_owned())),
        "the page fails rather than loading for good"
    );
}

#[test]
fn cancellation_rejects_stale_generation() -> anyhow::Result<()> {
    let root = tempdir()?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    token.0.store(true, Ordering::Relaxed);
    assert!(
        cache
            .page(&options(root.path()), &Seek::First, &token)
            .is_err()
    );
    Ok(())
}

#[test]
fn random_order_shuffles_across_all_directories_and_pages_consistently() -> anyhow::Result<()> {
    let root = tempdir()?;
    let dirs = ["alpha", "beta", "gamma", "delta"];
    let mut expected = Vec::new();
    for dir in dirs {
        fs::create_dir_all(root.path().join(dir))?;
        for idx in 0..8 {
            let rel = format!("{dir}/file-{idx:02}.txt");
            fs::write(root.path().join(&rel), rel.as_bytes())?;
            expected.push(rel);
        }
    }
    expected.sort();

    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let mut opts = options(root.path());
    opts.order = Order::Random;
    opts.random_seed = 0x1234_5678_9abc_def0;

    let page1 = cache
        .page(&opts, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    let order1: Vec<String> = page1.entries.iter().map(|e| e.name.clone()).collect();
    let mut sorted1 = order1.clone();
    sorted1.sort();
    assert_eq!(
        sorted1, expected,
        "every file across every directory appears"
    );
    assert_ne!(
        order1, expected,
        "files are shuffled out of directory order"
    );

    // Verify directories are genuinely mixed (first 8 entries come from >1
    // dir).
    let first_eight_dirs: std::collections::BTreeSet<&str> = order1
        .iter()
        .take(8)
        .filter_map(|name| name.split('/').next())
        .collect();
    assert!(
        first_eight_dirs.len() >= 2,
        "random flat order mixes files across directories: {order1:?}"
    );

    // Seek::After / Seek::Before stay stable within the same seed.
    let mid = &page1.entries[10].path;
    let after = cache
        .page(&opts, &Seek::After(mid.clone()), &token)
        .map_err(anyhow::Error::msg)?;
    let after_names: Vec<String> = after.entries.iter().map(|e| e.name.clone()).collect();
    assert_eq!(
        after_names,
        order1[11..],
        "Seek::After continues the exact shuffle"
    );

    // Reversing direction reverses the shuffled sequence.
    let mut desc = options(root.path());
    desc.order = Order::Random;
    desc.direction = SortDirection::Descending;
    desc.random_seed = opts.random_seed;
    let desc_page = cache
        .page(&desc, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    let mut desc_names: Vec<String> = desc_page.entries.iter().map(|e| e.name.clone()).collect();
    desc_names.reverse();
    assert_eq!(desc_names, order1, "descending reverses the shuffled order");

    // A new seed produces a distinct shuffle.
    opts.random_seed = 0xfedc_ba98_7654_3210;
    let page2 = cache
        .page(&opts, &Seek::First, &token)
        .map_err(anyhow::Error::msg)?;
    let order2: Vec<String> = page2.entries.iter().map(|e| e.name.clone()).collect();
    assert_ne!(order2, order1, "a new seed reshuffles the listing");
    Ok(())
}

#[test]
#[ignore = "million-row disk-cache scalability probe"]
fn million_row_sqlite_cache_has_bounded_pages() -> anyhow::Result<()> {
    let root = tempdir()?;
    let token = Token::default();
    let mut cache = cache::Cache::new().map_err(anyhow::Error::msg)?;
    let options = options(root.path());
    cache
        .seed_files(&options, 1_000_000, &token)
        .map_err(anyhow::Error::msg)?;
    let started = Instant::now();
    let page = cache
        .page(
            &options,
            &Seek::Around(root.path().join("00999000.txt")),
            &token,
        )
        .map_err(anyhow::Error::msg)?;
    assert_eq!(page.entries.len(), PAGE_SIZE);
    assert!(page.before && page.after);
    eprintln!("million-row late page: {:?}", started.elapsed());
    Ok(())
}
