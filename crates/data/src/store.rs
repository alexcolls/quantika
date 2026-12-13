//! Bars on disk: one append-only file per instrument and interval, read zero-copy through a
//! memory map.
//!
//! A file is a 64-byte header, then 48-byte [`Bar`]s sorted by time with no duplicates. The
//! header is checked on every open: files are input like any other.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use memmap2::Mmap;
use quantika_core::{Bar, Interval, Ts};

const MAGIC: &[u8; 8] = b"QKBARS01";
const VERSION: u32 = 1;
const HEADER: u64 = 64;
const RECORD: u64 = size_of::<Bar>() as u64;

/// Where an instrument's bars of one interval are kept under `home`.
pub fn path(home: &Path, interval: Interval, id: i64) -> PathBuf {
    home.join("bars")
        .join(interval.name())
        .join(format!("{id}.bin"))
}

fn header(interval: Interval) -> [u8; HEADER as usize] {
    let mut header = [0; HEADER as usize];
    header[..8].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(RECORD as u32).to_le_bytes());
    header[16..24].copy_from_slice(&interval.nanos().to_le_bytes());
    header
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn check_header(bytes: &[u8], interval: Interval, path: &Path) -> io::Result<()> {
    if bytes.len() < HEADER as usize || bytes[..HEADER as usize] != header(interval) {
        return Err(invalid(format!(
            "{} isn't a quantika {} bar file",
            path.display(),
            interval.name()
        )));
    }
    Ok(())
}

/// A file's bars, mapped into memory.
pub struct Series {
    map: Option<Mmap>,
}

impl Series {
    /// The bars at `path`, which must hold bars of `interval`. A missing file has none. A torn
    /// last record, from a crash mid-append, is left out.
    pub fn open(path: &Path, interval: Interval) -> io::Result<Series> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Series { map: None }),
            Err(err) => return Err(err),
        };
        // SAFETY: the map is read-only. [`replace`] swaps in a new file, which leaves this map
        // on the old one. [`append`] only adds bars, or rewrites the last when a refetch
        // replaces it: a reader mapped meanwhile sees the old last bar or the new one.
        // ponytail: or that one bar half-written, if an intraday fetch and a backtest overlap.
        let map = unsafe { Mmap::map(&file)? };
        check_header(&map, interval, path)?;
        Ok(Series { map: Some(map) })
    }

    pub fn bars(&self) -> &[Bar] {
        let Some(map) = &self.map else { return &[] };
        let records = &map[HEADER as usize..];
        let whole = records.len() - records.len() % RECORD as usize;
        // The map is page-aligned and the header is 64 bytes, so the bars are 8-byte aligned.
        bytemuck::cast_slice(&records[..whole])
    }
}

fn check_sorted(bars: &[Bar]) -> io::Result<()> {
    if bars.windows(2).any(|pair| pair[0].ts >= pair[1].ts) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bars must be sorted by time, with no duplicates",
        ));
    }
    Ok(())
}

/// Makes the file at `path` hold `bars`, sorted by time, and nothing else. A new file is
/// renamed over the old one, so readers never see it half-written.
pub fn replace(path: &Path, interval: Interval, bars: &[Bar]) -> io::Result<u64> {
    check_sorted(bars)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("tmp");
    let mut file = File::create(&temp)?;
    file.write_all(&header(interval))?;
    file.write_all(bytemuck::cast_slice(bars))?;
    file.sync_data()?;
    fs::rename(&temp, path)?;
    Ok(bars.len() as u64)
}

/// Appends `bars`, sorted by time, to the file at `path`, making it if need be. Bars older than
/// the file's last are skipped; one at the same time replaces it, as a refetch of a bar that was
/// still forming would. Returns the bars the file holds now.
pub fn append(path: &Path, interval: Interval, bars: &[Bar]) -> io::Result<u64> {
    check_sorted(bars)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        file.write_all(&header(interval))?;
    } else {
        let mut head = [0; HEADER as usize];
        file.read_exact(&mut head)
            .map_err(|_| invalid(format!("{} is too short", path.display())))?;
        check_header(&head, interval, path)?;
    }
    let mut count = len.saturating_sub(HEADER) / RECORD;
    if len > HEADER && len != HEADER + count * RECORD {
        file.set_len(HEADER + count * RECORD)?; // A torn last record.
    }
    let last: Option<Ts> = match count {
        0 => None,
        _ => {
            let mut record = [0; RECORD as usize];
            file.seek(SeekFrom::Start(HEADER + (count - 1) * RECORD))?;
            file.read_exact(&mut record)?;
            Some(bytemuck::pod_read_unaligned::<Bar>(&record).ts)
        }
    };
    let start = match last {
        Some(last) => bars.partition_point(|bar| bar.ts < last),
        None => 0,
    };
    let new = &bars[start..];
    if new.is_empty() {
        return Ok(count);
    }
    if Some(new[0].ts) == last {
        count -= 1; // Rewritten in place.
    }
    file.seek(SeekFrom::Start(HEADER + count * RECORD))?;
    file.write_all(bytemuck::cast_slice(new))?;
    file.sync_data()?;
    Ok(count + new.len() as u64)
}

#[cfg(test)]
mod tests {
    use quantika_core::Price;

    use super::*;

    fn bar(ts: Ts, close: f64) -> Bar {
        let price = Price::from_f64(close);
        Bar {
            ts,
            open: price,
            high: price,
            low: price,
            close: price,
            ..Bar::default()
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("quantika-store-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("bars.bin")
    }

    fn closes(path: &Path) -> Vec<(Ts, f64)> {
        let series = Series::open(path, Interval::D1).unwrap();
        (series.bars().iter())
            .map(|bar| (bar.ts, bar.close.to_f64()))
            .collect()
    }

    #[test]
    fn appends_skip_old_bars_and_replace_the_last() {
        let path = temp("append");
        assert!(closes(&path).is_empty(), "no file, no bars");
        assert_eq!(
            append(&path, Interval::D1, &[bar(1, 1.0), bar(2, 2.0)]).unwrap(),
            2
        );
        let refetch = [bar(1, 9.0), bar(2, 2.5), bar(3, 3.0)];
        assert_eq!(append(&path, Interval::D1, &refetch).unwrap(), 3);
        assert_eq!(closes(&path), [(1, 1.0), (2, 2.5), (3, 3.0)]);
        assert_eq!(append(&path, Interval::D1, &[]).unwrap(), 3);
        assert!(append(&path, Interval::D1, &[bar(5, 1.0), bar(4, 1.0)]).is_err());
        assert!(append(&path, Interval::D1, &[bar(5, 1.0), bar(5, 1.0)]).is_err());
    }

    #[test]
    fn a_torn_record_is_left_out_and_then_overwritten() {
        let path = temp("torn");
        append(&path, Interval::D1, &[bar(1, 1.0), bar(2, 2.0)]).unwrap();
        let file = OpenOptions::new().append(true).open(&path).unwrap();
        (&file).write_all(&[7; 20]).unwrap();
        assert_eq!(closes(&path), [(1, 1.0), (2, 2.0)]);
        assert_eq!(append(&path, Interval::D1, &[bar(3, 3.0)]).unwrap(), 3);
        assert_eq!(closes(&path), [(1, 1.0), (2, 2.0), (3, 3.0)]);
    }

    #[test]
    fn replacing_leaves_open_maps_on_the_old_bars() {
        let path = temp("replace");
        append(&path, Interval::D1, &[bar(1, 1.0), bar(2, 2.0)]).unwrap();
        let old = Series::open(&path, Interval::D1).unwrap();
        assert_eq!(
            replace(
                &path,
                Interval::D1,
                &[bar(1, 0.5), bar(2, 1.5), bar(3, 2.5)]
            )
            .unwrap(),
            3
        );
        assert_eq!(closes(&path), [(1, 0.5), (2, 1.5), (3, 2.5)]);
        assert_eq!(old.bars().len(), 2);
        assert_eq!(old.bars()[1].close.to_f64(), 2.0);
        assert!(replace(&path, Interval::D1, &[bar(2, 1.0), bar(1, 1.0)]).is_err());
    }

    #[test]
    fn foreign_files_are_refused() {
        let path = temp("foreign");
        append(&path, Interval::D1, &[bar(1, 1.0)]).unwrap();
        assert!(
            Series::open(&path, Interval::H1).is_err(),
            "another interval"
        );
        assert!(append(&path, Interval::H1, &[bar(2, 1.0)]).is_err());
        fs::write(&path, b"not bars at all").unwrap();
        assert!(Series::open(&path, Interval::D1).is_err());
        assert!(append(&path, Interval::D1, &[bar(2, 1.0)]).is_err());
    }
}
