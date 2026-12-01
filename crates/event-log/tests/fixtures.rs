//! Replays the fixtures through the reader, the writer and the feed.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use book_feed::{Anomaly, Applied, Feed, Side, SyncState};
use event_log::{Error, Reader, Writer};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

#[test]
fn synthetic_gap_replays_through_the_feed() {
    let r = Reader::new(BufReader::new(
        File::open(fixture("synthetic-gap.jsonl")).unwrap(),
    ))
    .unwrap();
    assert_eq!(r.header().symbol, "TEST-USD");
    let mut feed = Feed::new();
    let results: Vec<Applied> = r.map(|rec| feed.apply(&rec.unwrap().event)).collect();
    assert_eq!(
        results,
        vec![
            Applied::Updated,   // snap 10
            Applied::Updated,   // delta 8..=11 straddles the snapshot
            Applied::Unchanged, // trade
            Applied::Updated,   // delta 12
            Applied::Gap {
                expected: Some(13),
                got: 14
            },
            Applied::Unchanged, // delta 15 while unsynced
            Applied::Updated,   // snap 20
            Applied::Updated,   // delta 21
            Applied::Unchanged, // trade without a taker side
            Applied::Updated,   // unsequenced top-of-book snapshot
        ]
    );
    assert_eq!(feed.gaps(), 1);
    assert_eq!(feed.state(), SyncState::Synced { applied: None });
    let book = feed.book().unwrap();
    assert_eq!(book.depth(), Some(1));
    assert_eq!(book.best_bid(), Some((10000, 10)));
    assert_eq!(book.qty_at(Side::Ask, 10002), 90);
}

#[test]
fn write_then_read_round_trips_byte_for_byte() {
    for name in ["synthetic-gap.jsonl", "synthetic-l3.jsonl"] {
        round_trip(name);
    }
}

fn round_trip(name: &str) {
    let text = std::fs::read_to_string(fixture(name)).unwrap();
    let r = Reader::new(text.as_bytes()).unwrap();
    let header = r.header().clone();
    let records: Vec<_> = r.map(Result::unwrap).collect();
    let mut w = Writer::new(Vec::new(), &header).unwrap();
    for rec in &records {
        w.write(rec).unwrap();
    }
    let out = String::from_utf8(w.finish().unwrap()).unwrap();
    let expected: String = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| format!("{l}\n"))
        .collect();
    assert_eq!(out, expected);
}

#[test]
fn rejects_out_of_order_and_bad_lines() {
    let h = r#"{"v":1,"venue":"x","symbol":"y","tick":"1","lot":"1"}"#;
    let ooo = format!("{h}\n{{\"t\":5,\"k\":\"trade\",\"px\":1,\"qty\":1}}\n{{\"t\":4,\"k\":\"trade\",\"px\":1,\"qty\":1}}\n");
    let errs: Vec<_> = Reader::new(ooo.as_bytes()).unwrap().collect();
    assert!(matches!(
        errs[1],
        Err(Error::OutOfOrder {
            line: 3,
            prev: 5,
            got: 4
        })
    ));

    let bad = format!("{h}\n{{\"t\":1,\"k\":\"delta\",\"s0\":3,\"s1\":2,\"c\":[]}}\n");
    let errs: Vec<_> = Reader::new(bad.as_bytes()).unwrap().collect();
    assert!(matches!(errs[0], Err(Error::Parse { line: 2, .. })));

    let unknown = format!("{h}\n{{\"t\":1,\"k\":\"quote\"}}\n");
    let errs: Vec<_> = Reader::new(unknown.as_bytes()).unwrap().collect();
    assert!(matches!(errs[0], Err(Error::Parse { line: 2, .. })));

    let v3 = r#"{"v":3,"venue":"x","symbol":"y","tick":"1","lot":"1"}"#;
    assert!(matches!(Reader::new(v3.as_bytes()), Err(Error::Version(3))));

    let extra = format!("{h}\n{{\"t\":1,\"k\":\"del\",\"id\":1,\"x\":2}}\n");
    let errs: Vec<_> = Reader::new(extra.as_bytes()).unwrap().collect();
    assert!(matches!(errs[0], Err(Error::Parse { line: 2, .. })));
    assert!(matches!(Reader::new(&b""[..]), Err(Error::MissingHeader)));
}

#[test]
fn synthetic_l3_replays_with_exact_queues() {
    let r = event_log::open(fixture("synthetic-l3.jsonl")).unwrap();
    let mut feed = Feed::new();
    let mut out = Vec::new();
    for rec in r {
        out.push(feed.apply(&rec.unwrap().event));
        if out.len() == 2 {
            // order 6 joined behind 1 and 2 at 9999
            assert_eq!(feed.book().unwrap().qty_ahead(6), Some(800));
        }
        if out.len() == 5 {
            // 1 partly filled (keeps its place), 2 cancelled
            let b = feed.book().unwrap();
            assert_eq!(b.queue(Side::Bid, 9999), vec![(1, 300), (6, 100)]);
            assert_eq!(b.qty_ahead(6), Some(300));
        }
    }
    assert_eq!(
        out,
        vec![
            Applied::Updated,
            Applied::Updated,
            Applied::Unchanged, // trade
            Applied::Updated,
            Applied::Updated,
            Applied::Reset,
            Applied::Unchanged, // del while unsynced
            Applied::Updated,   // resync
            Applied::Anomaly(Anomaly::UnknownOrder),
        ]
    );
    assert_eq!((feed.resets(), feed.anomalies()), (1, 1));
}

#[test]
fn opens_gzip_files() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("event-log-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("l3.jsonl.gz");
    let mut gz =
        flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::fast());
    gz.write_all(&std::fs::read(fixture("synthetic-l3.jsonl")).unwrap())
        .unwrap();
    gz.finish().unwrap();
    let n = event_log::open(&path).unwrap().map(Result::unwrap).count();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(n, 9);
}

#[test]
fn venue_clock_reorders_within_the_window() {
    let h = r#"{"v":2,"venue":"x","symbol":"y","tick":"1","lot":"1"}"#;
    let lines = [
        r#"{"t":100,"k":"osnap","b":[],"a":[]}"#, // before any venue time: gets 50
        r#"{"t":110,"et":50,"k":"add","id":1,"sd":"b","px":9,"qty":1}"#,
        r#"{"t":120,"et":60,"k":"add","id":2,"sd":"b","px":9,"qty":1}"#,
        r#"{"t":125,"et":55,"k":"trade","px":9,"qty":1}"#, // re-sorted before the add at 60
        r#"{"t":130,"k":"reset"}"#,                        // barrier at 60
        r#"{"t":140,"et":58,"k":"del","id":1}"#,           // after the barrier: 60
        r#"{"t":500,"et":400,"k":"del","id":2}"#,
        r#"{"t":700,"et":600,"k":"del","id":4}"#, // 400 is yielded now
        r#"{"t":710,"et":200,"k":"del","id":3}"#, // later than the window: clamped to 400
    ];
    let text = format!("{h}\n{}\n", lines.join("\n"));
    let mut vc = event_log::VenueClock::new(Reader::new(text.as_bytes()).unwrap(), 100);
    let got: Vec<(u64, String)> = vc
        .by_ref()
        .map(|x| {
            let (k, r) = x.unwrap();
            (
                k,
                format!("{:?}", r.event)
                    .split([' ', '(', '{'])
                    .next()
                    .unwrap()
                    .to_string(),
            )
        })
        .collect();
    let keys: Vec<u64> = got.iter().map(|g| g.0).collect();
    assert_eq!(keys, vec![50, 50, 55, 60, 60, 60, 400, 400, 600]);
    let kinds: Vec<&str> = got.iter().map(|g| g.1.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            "OrderSnapshot",
            "Order",
            "Trade",
            "Order",
            "Reset",
            "Order",
            "Order",
            "Order",
            "Order"
        ]
    );
    assert_eq!(vc.late(), 1);
}
