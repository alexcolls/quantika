//! Unit tests for `src/usage.rs`. Compiled as its `tests` module through the `#[path]` there, so
//! they reach private items.

use super::*;

#[test]
fn the_data_tab_sizes_the_catalog_bars_and_ticks_per_venue() {
    let home = std::env::temp_dir().join(format!("quantika-stats-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let today = format!("{}.bin", fmt_date(now()));
    for (path, bytes) in [
        ("catalog.db", 2048),
        ("bars/1.bin", 1000),
        ("bars/2.bin", 500),
        ("ticks/binance/BTCUSDT/2026-01-01.bin", 3000),
        (&format!("ticks/binance/BTCUSDT/{today}"), 1024),
        (&format!("ticks/binance/ETHUSDT/{today}"), 100),
    ] {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; bytes]).unwrap();
    }
    let rows = collect(&home);
    fs::remove_dir_all(&home).unwrap();
    for wanted in [
        row("Catalog", "2.0K"),
        row("Bars", "1.5K in 2 files"),
        row("Ticks", "4.0K, never pruned"),
        row("  binance", "4.0K · 2 symbols · 2 days · today 1.1K"),
    ] {
        assert!(rows.contains(&wanted), "{wanted} in {rows:#?}");
    }
    assert_eq!(counted(1, "day"), "1 day");
    let empty = collect(&std::env::temp_dir().join("quantika-stats-none"));
    assert!(empty.contains(&row("Ticks", "none recorded")));
}

#[test]
fn sizes_fit_in_four_columns() {
    for (bytes, shown) in [
        (0, "0B"),
        (999, "999B"),
        (1000, "1.0K"),
        (1536, "1.5K"),
        (420 * 1024 * 1024, "420M"),
        (16 * 1024 * 1024 * 1024, "16G"),
    ] {
        assert_eq!(size(bytes), shown);
    }
    assert_eq!(cut("rust-analyzer", 8), "rust-an…");
}

#[test]
fn reads_nvidia_smi_lines() {
    let mib = 1024 * 1024;
    assert_eq!(
        nvidia_line("23, 512, 4096"),
        Some(Gpu::Busy {
            percent: 23,
            used: 512 * mib,
            total: 4096 * mib
        })
    );
    assert_eq!(nvidia_line("[N/A], 512, 4096"), None);
}

#[test]
fn samples_this_process_and_the_machine() {
    let mut sampler = Sampler::new(false);
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    let usage = sampler.sample(QUANTIKA);
    let titles = |tiles: &[Tile]| tiles.iter().map(|tile| tile.title).collect::<Vec<_>>();
    assert_eq!(
        titles(&usage.machine),
        ["CPU", "RAM", "GPU", "Disk", "Download", "Upload"]
    );
    assert_eq!(
        titles(&usage.quantika),
        [
            "CPU",
            "RAM",
            "Disk",
            "Processes",
            "Project tabs",
            "Programs"
        ]
    );
    assert_eq!(usage.machine[2].value, "n/a", "the GPU only on its tab");
    assert!(usage.quantika[3].value.parse::<usize>().unwrap() >= 1);
    assert!(
        !usage.quantika[5].lines.is_empty(),
        "this test is a program"
    );
    assert_eq!(usage.machine[0].history.len(), 1);
    assert_eq!(sampler.sample(QUANTIKA).machine[0].history.len(), 2);
}
