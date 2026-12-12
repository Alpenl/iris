//! One isolated sample for scripts/performance.py. Keep this example usable
//! against both historical tags, without widening any application interfaces.
use anyhow::{Result, anyhow, ensure};
use iris_app::{CatalogController, PluginController};
use iris_core::bookmarks::LocationStore;
use iris_core::catalog::{LocalDirectory, PlayQueue, SidebarMode};
use iris_core::library::{self, SortBy, SortOrder};
use iris_core::store::{MAX_QUEUE_ITEMS, QueueStore, Store};
use iris_core::vault::CredentialVault;
use iris_plugin_host::PluginHost;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

const COUNT: usize = 10_000;

fn timed<T>(op: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let result = op();
    (result, start.elapsed().as_secs_f64() * 1000.0)
}

// Fresh, empty plugin directory through observation of both installed packages.
// Disable both so discovery does not deliberately schedule a JIT or callback.
fn discovery(root: &Path) -> Result<f64> {
    let disabled = ["iris.guides".to_owned(), "iris.webdav".to_owned()];
    let vault = CredentialVault::in_memory();
    let start = Instant::now();
    let host = PluginHost::open_in(root, vault, &disabled, true).map_err(|e| anyhow!("{e:?}"))?;
    let (mut window, _wake) = host.open_window(&disabled, "graphite");
    loop {
        window.poll();
        if disabled.iter().all(|id| {
            window
                .list()
                .iter()
                .any(|plugin| plugin.id == *id && !plugin.enabled && plugin.installed.is_some())
        }) {
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            window.shutdown();
            return Ok(elapsed);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "discovery timed out"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn sample(root: &Path) -> Result<Value> {
    // Placeholder files exercise scan, search and order only. Decode/display
    // are separate devtools probes using real media.
    let folder = root.join("media");
    fs::create_dir(&folder)?;
    for i in 0..COUNT {
        let ext = if i % 4 == 0 { "png" } else { "mp4" };
        fs::File::create_new(folder.join(format!("take-{:02}-{i}.{ext}", i % 100)))?;
    }
    let host = PluginHost::open_in(root, CredentialVault::in_memory(), &[], false)
        .map_err(|e| anyhow!("{e:?}"))?;
    let now = Instant::now();
    let (plugins, _wake) = PluginController::open_window(host, &[], "graphite", vec![], now);
    let mut catalog = CatalogController::with_stores(
        LocationStore::default(),
        Store::load_from_dir(root),
        SidebarMode::Browse,
        SortBy::Name,
        SortOrder::Asc,
        now,
    );
    let (scan, scan_ms) = timed(|| library::scan_local_or_share(&folder));
    ensure!(scan.entries.len() == COUNT);
    let directory = LocalDirectory {
        folder: Some(folder),
        entries: scan.entries,
        subfolders: scan.subfolders,
    };
    let (_, install_ms) = timed(|| catalog.set_local_directory(directory, &plugins, None, None));
    ensure!(catalog.items().len() == COUNT);
    let (_, search_ms) = timed(|| catalog.set_search_query("TAKE-42-", None));
    ensure!(catalog.items().len() == 100);
    ensure!(
        catalog
            .items()
            .iter()
            .all(|item| item.name.starts_with("take-42-"))
    );
    catalog.clear_search_query(None);
    let (_, sort_ms) =
        timed(|| catalog.set_sort(SortBy::Name, SortOrder::Desc, &plugins, None, None));
    ensure!(catalog.items().len() == COUNT);
    ensure!(catalog.items()[0].name == "take-99-9999.mp4");
    ensure!(catalog.items()[COUNT - 1].name == "take-00-0.png");

    let (added, add_ms) = timed(|| catalog.extend_queue_from_catalog());
    ensure!(added == COUNT);
    let (ordered, lookup_ms) = timed(|| {
        catalog
            .items()
            .iter()
            .enumerate()
            .all(|(i, item)| catalog.queue().position_of(&item.uri) == Some(i))
    });
    ensure!(ordered);

    // v0.0.34 silently truncates to 2,000 items. Verify actual contents on
    // disk, and report a separate complete 2,000-item workload on both tags.
    let (changed, save_ms) = timed(|| catalog.save_queue());
    ensure!(changed?);
    let path = root.join("queue.json");
    let (disk, reload_ms) = timed(|| QueueStore::load_from(&path));
    let persisted = disk.items().len();
    ensure!(persisted == COUNT.min(MAX_QUEUE_ITEMS));
    ensure!(disk.items() == &catalog.queue().items()[..persisted]);
    let (moved, move_ms) = timed(|| catalog.move_queue_item(0, COUNT - 1));
    ensure!(moved);
    let (changed, update_ms) = timed(|| catalog.save_queue());
    ensure!(changed?);
    ensure!(QueueStore::load_from(&path).items() == &catalog.queue().items()[..persisted]);

    let path = root.join("small.json");
    let mut small = PlayQueue::new();
    ensure!(small.extend(catalog.queue().items()[..2000].iter().cloned()) == 2000);
    let mut store = QueueStore::load_from(&path);
    let (changed, small_ms) = timed(|| store.sync_from_queue(&small));
    ensure!(changed?);
    ensure!(QueueStore::load_from(&path).items() == small.items());

    let mut source = String::new();
    for byte in digest(&SHA256, include_bytes!("performance.rs")).as_ref() {
        write!(source, "{byte:02x}")?;
    }
    let discovery_ms = discovery(&root.join("discovery"));
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "commit": option_env!("IRIS_BENCH_COMMIT"),
        "debug": cfg!(debug_assertions),
        "source_sha256": source,
        "fixture": "take-v1-7500-mp4-2500-png-empty",
        "added": added, "persisted": persisted,
        "partial_save_ms": (persisted != COUNT).then_some(save_ms),
        "discovery_error": discovery_ms.as_ref().err().map(ToString::to_string),
        "samples": {
            "folder.scan_ms": scan_ms, "folder.install_ms": install_ms,
            "catalog.search_ms": search_ms, "catalog.sort_ms": sort_ms,
            "queue.add_ms": add_ms, "queue.lookup_all_ms": lookup_ms, "queue.move_ms": move_ms,
            "queue.save_2k_ms": small_ms, "queue.save_10k_ms": (persisted == COUNT).then_some(save_ms),
            "queue.reload_10k_ms": (persisted == COUNT).then_some(reload_ms),
            "queue.update_10k_ms": (persisted == COUNT).then_some(update_ms),
            "plugin.discovery_ms": discovery_ms.ok(),
        }
    }))
}

fn main() -> Result<()> {
    let root = std::env::temp_dir().join(format!("iris-perf-{}", std::process::id()));
    fs::create_dir(&root)?;
    let result = sample(&root);
    fs::remove_dir_all(root)?;
    println!("{}", result?);
    Ok(())
}
