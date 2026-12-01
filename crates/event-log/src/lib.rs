//! Venue-neutral market-data event files for deterministic replay.
//!
//! One file holds one market. It is JSON Lines: a header line, then one record per
//! line, in non-decreasing local receive time. The full format is in
//! `docs/EVENT-FORMAT.md`.
//!
//! ```text
//! {"v":1,"venue":"example","symbol":"BTC-USD","tick":"0.01","lot":"0.00001"}
//! {"t":1000,"et":990,"k":"snap","seq":10,"b":[[9900,5]],"a":[[10100,3]]}
//! {"t":2000,"k":"delta","s0":11,"s1":11,"c":[["b",10000,2]]}
//! {"t":3000,"et":2950,"k":"trade","px":10100,"qty":1,"taker":"b"}
//! ```

use std::fmt;
use std::io::{BufRead, Write};

use book_feed::{Change, Event, Side};
use serde::{Deserialize, Serialize};

/// Format version written and accepted by this crate.
pub const VERSION: u32 = 1;

/// The first line of a file: which market, and how to read its integers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// Format version.
    pub v: u32,
    /// Venue name.
    pub venue: String,
    /// The venue's symbol for the market.
    pub symbol: String,
    /// Price of one tick, as a decimal string (prices in records are in ticks).
    pub tick: String,
    /// Size of one lot, as a decimal string (quantities in records are in lots).
    pub lot: String,
}

/// One event with its timestamps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Local receive time, ns since the Unix epoch. This is the replay clock.
    pub recv_ns: u64,
    /// The venue's own timestamp, ns since the Unix epoch, if it gives one.
    pub exch_ns: Option<u64>,
    /// The event.
    pub event: Event,
}

/// A read or write error, with the 1-based line number where it applies.
#[derive(Debug)]
pub enum Error {
    /// I/O failure.
    Io(std::io::Error),
    /// A line that isn't valid for the format.
    Parse {
        /// Line number.
        line: usize,
        /// What was wrong.
        msg: String,
    },
    /// A file with no header line.
    MissingHeader,
    /// A header with a version this crate doesn't read.
    Version(u32),
    /// A record whose receive time is earlier than the previous record's.
    OutOfOrder {
        /// Line number.
        line: usize,
        /// Previous receive time.
        prev: u64,
        /// This record's receive time.
        got: u64,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "i/o: {e}"),
            Error::Parse { line, msg } => write!(f, "line {line}: {msg}"),
            Error::MissingHeader => write!(f, "missing header line"),
            Error::Version(v) => write!(f, "unsupported format version {v} (want {VERSION})"),
            Error::OutOfOrder { line, prev, got } => {
                write!(f, "line {line}: receive time {got} < previous {prev}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy)]
enum WireSide {
    #[serde(rename = "b")]
    Bid,
    #[serde(rename = "a")]
    Ask,
}

impl From<Side> for WireSide {
    fn from(s: Side) -> Self {
        match s {
            Side::Bid => WireSide::Bid,
            Side::Ask => WireSide::Ask,
        }
    }
}

impl From<WireSide> for Side {
    fn from(s: WireSide) -> Self {
        match s {
            WireSide::Bid => Side::Bid,
            WireSide::Ask => Side::Ask,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase", deny_unknown_fields)]
enum WireEvent {
    Snap {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u32>,
        b: Vec<(i64, u64)>,
        a: Vec<(i64, u64)>,
    },
    Delta {
        s0: u64,
        s1: u64,
        c: Vec<(WireSide, i64, u64)>,
    },
    Trade {
        px: i64,
        qty: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        taker: Option<WireSide>,
    },
}

#[derive(Serialize, Deserialize)]
struct WireRecord {
    t: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    et: Option<u64>,
    #[serde(flatten)]
    ev: WireEvent,
}

impl From<&Record> for WireRecord {
    fn from(r: &Record) -> Self {
        let ev = match &r.event {
            Event::Snapshot {
                seq,
                depth,
                bids,
                asks,
            } => WireEvent::Snap {
                seq: *seq,
                depth: *depth,
                b: bids.clone(),
                a: asks.clone(),
            },
            Event::Delta {
                first,
                last,
                changes,
            } => WireEvent::Delta {
                s0: *first,
                s1: *last,
                c: changes
                    .iter()
                    .map(|c| (c.side.into(), c.px, c.qty))
                    .collect(),
            },
            Event::Trade { px, qty, taker } => WireEvent::Trade {
                px: *px,
                qty: *qty,
                taker: taker.map(Into::into),
            },
        };
        WireRecord {
            t: r.recv_ns,
            et: r.exch_ns,
            ev,
        }
    }
}

impl WireRecord {
    fn into_record(self, line: usize) -> Result<Record, Error> {
        let event = match self.ev {
            WireEvent::Snap { seq, depth, b, a } => Event::Snapshot {
                seq,
                depth,
                bids: b,
                asks: a,
            },
            WireEvent::Delta { s0, s1, c } => {
                if s0 > s1 {
                    return Err(Error::Parse {
                        line,
                        msg: format!("delta s0 {s0} > s1 {s1}"),
                    });
                }
                Event::Delta {
                    first: s0,
                    last: s1,
                    changes: c
                        .into_iter()
                        .map(|(side, px, qty)| Change {
                            side: side.into(),
                            px,
                            qty,
                        })
                        .collect(),
                }
            }
            WireEvent::Trade { px, qty, taker } => Event::Trade {
                px,
                qty,
                taker: taker.map(Into::into),
            },
        };
        Ok(Record {
            recv_ns: self.t,
            exch_ns: self.et,
            event,
        })
    }
}

/// Reads one event file: the header first, then records in order.
pub struct Reader<R> {
    lines: std::io::Lines<R>,
    header: Header,
    line: usize,
    prev_t: u64,
}

impl<R: BufRead> Reader<R> {
    /// Open a file and read its header.
    pub fn new(input: R) -> Result<Self, Error> {
        let mut lines = input.lines();
        let first = lines.next().ok_or(Error::MissingHeader)??;
        let header: Header = serde_json::from_str(&first).map_err(|e| Error::Parse {
            line: 1,
            msg: format!("header: {e}"),
        })?;
        if header.v != VERSION {
            return Err(Error::Version(header.v));
        }
        Ok(Self {
            lines,
            header,
            line: 1,
            prev_t: 0,
        })
    }

    /// The file's header.
    pub fn header(&self) -> &Header {
        &self.header
    }
}

impl<R: BufRead> Iterator for Reader<R> {
    type Item = Result<Record, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let text = match self.lines.next()? {
                Ok(t) => t,
                Err(e) => return Some(Err(e.into())),
            };
            self.line += 1;
            if text.trim().is_empty() {
                continue;
            }
            let line = self.line;
            let rec = serde_json::from_str::<WireRecord>(&text)
                .map_err(|e| Error::Parse {
                    line,
                    msg: e.to_string(),
                })
                .and_then(|w| w.into_record(line));
            return Some(rec.and_then(|r| {
                if r.recv_ns < self.prev_t {
                    return Err(Error::OutOfOrder {
                        line,
                        prev: self.prev_t,
                        got: r.recv_ns,
                    });
                }
                self.prev_t = r.recv_ns;
                Ok(r)
            }));
        }
    }
}

/// Writes one event file. Records must come in non-decreasing receive time.
pub struct Writer<W> {
    out: W,
    line: usize,
    prev_t: u64,
}

impl<W: Write> Writer<W> {
    /// Start a file by writing its header.
    pub fn new(mut out: W, header: &Header) -> Result<Self, Error> {
        let text = serde_json::to_string(header).map_err(|e| Error::Parse {
            line: 1,
            msg: e.to_string(),
        })?;
        writeln!(out, "{text}")?;
        Ok(Self {
            out,
            line: 1,
            prev_t: 0,
        })
    }

    /// Append one record.
    pub fn write(&mut self, rec: &Record) -> Result<(), Error> {
        self.line += 1;
        if rec.recv_ns < self.prev_t {
            return Err(Error::OutOfOrder {
                line: self.line,
                prev: self.prev_t,
                got: rec.recv_ns,
            });
        }
        self.prev_t = rec.recv_ns;
        let text = serde_json::to_string(&WireRecord::from(rec)).map_err(|e| Error::Parse {
            line: self.line,
            msg: e.to_string(),
        })?;
        writeln!(self.out, "{text}")?;
        Ok(())
    }

    /// Flush and return the underlying writer.
    pub fn finish(mut self) -> Result<W, Error> {
        self.out.flush()?;
        Ok(self.out)
    }
}
