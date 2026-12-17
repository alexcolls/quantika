//! Ticks on disk: the quotes and trades a live feed received, one append-only file per
//! instrument and day, read zero-copy through a memory map like bars.
//!
//! A file is a 64-byte header, then 56-byte [`Tick`]s in the order they arrived, quotes and
//! trades together, as the engine saw them. Each holds when the venue says it happened and when
//! it reached us, so a replay can model the latency between. Days are by our clock, in UTC.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use memmap2::Mmap;
use quantika_core::time::{DAY, fmt_date};
use quantika_core::{Event, InstrumentId, Price, Qty, Quote, Trade, Ts};

use crate::note;

const MAGIC: &[u8; 8] = b"QKTICK01";
const VERSION: u32 = 1;
const HEADER: u64 = 64;
const RECORD: u64 = size_of::<Tick>() as u64;
/// How long a recorded tick may wait in memory before it's written to the file.
const FLUSH_EVERY: Duration = Duration::from_secs(1);

pub const QUOTE: i64 = 1;
pub const TRADE: i64 = 2;

/// A quote or a trade as it was received: 56 bytes on disk.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct Tick {
    /// When it reached us, by our clock.
    pub received: Ts,
    /// When the venue says it happened.
    pub ts: Ts,
    /// [`QUOTE`] or [`TRADE`].
    pub kind: i64,
    /// A quote's bid and its size, or a trade's price and size.
    pub price: Price,
    pub qty: Qty,
    /// A quote's ask and its size; zero for a trade.
    pub ask: Price,
    pub ask_qty: Qty,
}

impl Tick {
    /// The tick of a quote or trade event, received at `received`.
    pub fn of(event: &Event, received: Ts) -> Option<Tick> {
        Some(match *event {
            Event::Quote { quote, .. } => Tick {
                received,
                ts: quote.ts,
                kind: QUOTE,
                price: quote.bid,
                qty: quote.bid_qty,
                ask: quote.ask,
                ask_qty: quote.ask_qty,
            },
            Event::Trade { trade, .. } => Tick {
                received,
                ts: trade.ts,
                kind: TRADE,
                price: trade.price,
                qty: trade.qty,
                ..Tick::default()
            },
            _ => return None,
        })
    }

    /// The event this tick was, for instrument `id`.
    pub fn event(&self, id: InstrumentId) -> Option<Event> {
        match self.kind {
            QUOTE => Some(Event::Quote {
                id,
                quote: Quote {
                    ts: self.ts,
                    bid: self.price,
                    bid_qty: self.qty,
                    ask: self.ask,
                    ask_qty: self.ask_qty,
                },
            }),
            TRADE => Some(Event::Trade {
                id,
                trade: Trade {
                    ts: self.ts,
                    price: self.price,
                    qty: self.qty,
                },
            }),
            _ => None,
        }
    }
}

/// Where `symbol`'s ticks at `venue` are kept under `home`: a file a day.
pub fn dir(home: &Path, venue: &str, symbol: &str) -> PathBuf {
    home.join("ticks").join(venue).join(symbol)
}

/// The file of the day `ts` falls in.
pub fn path(home: &Path, venue: &str, symbol: &str, ts: Ts) -> PathBuf {
    dir(home, venue, symbol).join(format!("{}.bin", fmt_date(ts)))
}

/// The files of `symbol`'s recorded days at `venue`, oldest first.
pub fn days(home: &Path, venue: &str, symbol: &str) -> io::Result<Vec<PathBuf>> {
    let mut days: Vec<PathBuf> = match fs::read_dir(dir(home, venue, symbol)) {
        Ok(entries) => (entries.filter_map(|entry| Some(entry.ok()?.path())))
            .filter(|path| path.extension().is_some_and(|ext| ext == "bin"))
            .collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err),
    };
    days.sort(); // YYYY-MM-DD sorts by date.
    Ok(days)
}

/// `ticks` as the events of instrument `id` they were, each at the time it reached us: a
/// replay runs on our clock, as the live engine did.
pub fn events(ticks: &[Tick], id: InstrumentId) -> impl Iterator<Item = Event> + '_ {
    (ticks.iter()).filter_map(move |tick| {
        Tick {
            ts: tick.received,
            ..*tick
        }
        .event(id)
    })
}

/// Saves `ticks` as `symbol`'s day `day` at `venue`, whole, unless the day has a file, as a day
/// recorded live does: returns whether it did. It's written aside first, so a day there is whole.
pub fn save_day(
    home: &Path,
    venue: &str,
    symbol: &str,
    day: Ts,
    ticks: &[Tick],
) -> io::Result<bool> {
    let path = path(home, venue, symbol, day);
    if path.exists() {
        return Ok(false);
    }
    fs::create_dir_all(dir(home, venue, symbol))?;
    let part = path.with_extension("part");
    let mut file = File::create(&part)?;
    file.write_all(&header())?;
    file.write_all(bytemuck::cast_slice(ticks))?;
    file.sync_all()?;
    fs::rename(&part, &path)?;
    Ok(true)
}

fn header() -> [u8; HEADER as usize] {
    let mut header = [0; HEADER as usize];
    header[..8].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&VERSION.to_le_bytes());
    header[12..16].copy_from_slice(&(RECORD as u32).to_le_bytes());
    header
}

fn check_header(bytes: &[u8], path: &Path) -> io::Result<()> {
    if bytes.len() < HEADER as usize || bytes[..HEADER as usize] != header() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} isn't a quantika tick file", path.display()),
        ));
    }
    Ok(())
}

/// A day's ticks, mapped into memory.
pub struct Ticks {
    map: Option<Mmap>,
}

impl Ticks {
    /// The ticks at `path`. A missing file has none, and a torn last record is left out.
    pub fn open(path: &Path) -> io::Result<Ticks> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Ticks { map: None }),
            Err(err) => return Err(err),
        };
        // SAFETY: the map is read-only, and a recorder only appends, so the ticks it maps
        // don't change.
        let map = unsafe { Mmap::map(&file)? };
        check_header(&map, path)?;
        Ok(Ticks { map: Some(map) })
    }

    pub fn ticks(&self) -> &[Tick] {
        let Some(map) = &self.map else { return &[] };
        let records = &map[HEADER as usize..];
        let whole = records.len() - records.len() % RECORD as usize;
        // The map is page-aligned and the header is 64 bytes, so the ticks are 8-byte aligned.
        bytemuck::cast_slice(&records[..whole])
    }
}

/// Opens the file at `path` to append ticks to, making it if need be, and cutting off a torn
/// last record so the next one lands where it should.
fn open_for_append(path: &Path) -> io::Result<File> {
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
        file.write_all(&header())?;
        return Ok(file);
    }
    let mut head = [0; HEADER as usize];
    file.read_exact(&mut head)?;
    check_header(&head, path)?;
    let whole = HEADER + (len - HEADER) / RECORD * RECORD;
    if whole != len {
        file.set_len(whole)?;
    }
    file.seek(SeekFrom::Start(whole))?;
    Ok(file)
}

/// A file being recorded to: the day it's for, and its writer.
type Open = (Ts, BufWriter<File>);

/// Records a feed's quotes and trades, on the feed's thread, so the engine's never waits on
/// the disk. Writes are buffered and reach the file within `FLUSH_EVERY`; a crash loses
/// those still in memory. The first error stops the recording, with a note, and never the feed.
///
/// ponytail: Binance's BTCUSDT book ticker alone is about 175 ticks a second, near 1 GB a day,
/// and nothing prunes old days. Add retention, or record trades only, if disks fill.
pub struct Recorder {
    home: PathBuf,
    venue: String,
    /// Each instrument's symbol, and its open file.
    files: Vec<(InstrumentId, String, Option<Open>)>,
    flushed: Instant,
    stopped: bool,
}

impl Recorder {
    pub fn new(home: &Path, venue: &str, symbols: &[(String, InstrumentId)]) -> Recorder {
        Recorder {
            home: home.to_owned(),
            venue: venue.to_owned(),
            files: (symbols.iter())
                .map(|(symbol, id)| (*id, symbol.clone(), None))
                .collect(),
            flushed: Instant::now(),
            stopped: false,
        }
    }

    /// Records `event`, received at `received`, if it's a quote or a trade.
    pub fn record(&mut self, event: &Event, received: Ts) {
        if self.stopped {
            return;
        }
        let (Some(tick), Some(id)) = (Tick::of(event, received), event_id(event)) else {
            return;
        };
        if let Err(err) = self.write(id, &tick) {
            self.stopped = true;
            note(format!("tick recording stopped: {err}"));
        }
    }

    fn write(&mut self, id: InstrumentId, tick: &Tick) -> io::Result<()> {
        let Some((_, symbol, open)) = self.files.iter_mut().find(|(i, ..)| *i == id) else {
            return Ok(());
        };
        let day = tick.received - tick.received.rem_euclid(DAY);
        if open.as_ref().is_none_or(|(on, _)| *on != day) {
            if let Some((_, mut done)) = open.take() {
                done.flush()?;
            }
            let path = path(&self.home, &self.venue, symbol, day);
            let file = open_for_append(&path)?;
            *open = Some((day, BufWriter::with_capacity(1 << 16, file)));
        }
        if let Some((_, writer)) = open {
            writer.write_all(bytemuck::bytes_of(tick))?;
        }
        if self.flushed.elapsed() >= FLUSH_EVERY {
            self.flushed = Instant::now();
            for (.., open) in &mut self.files {
                if let Some((_, writer)) = open {
                    writer.flush()?;
                }
            }
        }
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        for (.., open) in &mut self.files {
            if let Some((_, writer)) = open {
                let _ = writer.flush();
            }
        }
    }
}

fn event_id(event: &Event) -> Option<InstrumentId> {
    match *event {
        Event::Quote { id, .. } | Event::Trade { id, .. } => Some(id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(ts: Ts, bid: f64) -> Event {
        Event::Quote {
            id: InstrumentId(0),
            quote: Quote {
                ts,
                bid: Price::from_f64(bid),
                bid_qty: Qty::from_f64(1.5),
                ask: Price::from_f64(bid + 0.01),
                ask_qty: Qty::from_f64(2.0),
            },
        }
    }

    fn trade(ts: Ts, price: f64) -> Event {
        Event::Trade {
            id: InstrumentId(0),
            trade: Trade {
                ts,
                price: Price::from_f64(price),
                qty: Qty::from_f64(0.25),
            },
        }
    }

    #[test]
    fn a_saved_day_is_read_back_and_never_written_over() {
        let home = std::env::temp_dir().join(format!("quantika-saved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let ticks = [
            Tick::of(&trade(5, 100.0), 5).unwrap(),
            Tick::of(&trade(9, 101.0), 9).unwrap(),
        ];
        assert!(save_day(&home, "binance", "BTCUSDT", 0, &ticks).unwrap());
        assert!(
            !save_day(&home, "binance", "BTCUSDT", 0, &ticks[..1]).unwrap(),
            "kept"
        );
        let days = days(&home, "binance", "BTCUSDT").unwrap();
        assert_eq!(days.len(), 1, "no part file is listed");
        assert_eq!(Ticks::open(&days[0]).unwrap().ticks(), ticks);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn ticks_are_kept_a_file_a_day_in_the_order_they_came() {
        let home = std::env::temp_dir().join(format!("quantika-ticks-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let symbols = [("BTCUSDT".to_owned(), InstrumentId(0))];
        let day = 20_000 * DAY;
        let first = [quote(day + 5, 100.0), trade(day + 6, 100.01)];
        let mut recorder = Recorder::new(&home, "binance", &symbols);
        for (at, event) in first.iter().enumerate() {
            recorder.record(event, day + 10 + at as Ts);
        }
        recorder.record(
            &Event::Closed {
                order: Default::default(),
                ts: day,
            },
            day + 20,
        );
        recorder.record(&quote(day + DAY, 101.0), day + DAY + 1); // The next day.
        drop(recorder);

        let today = Ticks::open(&path(&home, "binance", "BTCUSDT", day)).unwrap();
        let got: Vec<Event> = (today.ticks().iter())
            .map(|tick| tick.event(InstrumentId(0)).unwrap())
            .collect();
        assert_eq!(got, first);
        assert_eq!(today.ticks()[1].received, day + 11);
        let tomorrow = Ticks::open(&path(&home, "binance", "BTCUSDT", day + DAY)).unwrap();
        assert_eq!(tomorrow.ticks().len(), 1);

        // A torn record from a crash is cut off, and a later run appends after the last whole one.
        let file = path(&home, "binance", "BTCUSDT", day);
        let mut torn = OpenOptions::new().append(true).open(&file).unwrap();
        torn.write_all(&[7; 20]).unwrap();
        assert_eq!(Ticks::open(&file).unwrap().ticks().len(), 2);
        let mut recorder = Recorder::new(&home, "binance", &symbols);
        recorder.record(&trade(day + 30, 99.0), day + 31);
        drop(recorder);
        let ticks = Ticks::open(&file).unwrap();
        assert_eq!(ticks.ticks().len(), 3);
        assert_eq!(
            ticks.ticks()[2].event(InstrumentId(0)),
            Some(trade(day + 30, 99.0))
        );

        fs::write(&file, b"not ticks").unwrap();
        assert!(Ticks::open(&file).is_err());
        assert!(
            Ticks::open(&home.join("none.bin"))
                .unwrap()
                .ticks()
                .is_empty()
        );
    }
}
