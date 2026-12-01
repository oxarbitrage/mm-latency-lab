//! Replays the fixtures through the reader, the writer and the feed.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use book_feed::{Applied, Feed, Side, SyncState};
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
    let text = std::fs::read_to_string(fixture("synthetic-gap.jsonl")).unwrap();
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

    let v2 = r#"{"v":2,"venue":"x","symbol":"y","tick":"1","lot":"1"}"#;
    assert!(matches!(Reader::new(v2.as_bytes()), Err(Error::Version(2))));
    assert!(matches!(Reader::new(&b""[..]), Err(Error::MissingHeader)));
}
