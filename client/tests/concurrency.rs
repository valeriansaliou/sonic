// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod common;

use std::time::Duration;

use sonic_client::SonicMultiplexer;
use sonic_client::ingest::SonicChannelIngestBlocking;
use sonic_client::search::SonicChannelSearchBlocking;

use crate::common::{PASS, start_sonic};

const COLLECTION: &str = "collection";
const BUCKET: &str = "bucket";
const OBJECTS: [(&str, &str); 3] = [
    ("object:1", "apple"),
    ("object:2", "banana"),
    ("object:3", "cherry"),
];

/// Checks that a channel can be shared by threads running queries at the same
/// time.
///
/// This is a non-regression test. When a result arrived while another query was
/// still waiting for its `PENDING`, the event loop used to get stuck forever.
#[test]
fn test_concurrent_queries() {
    let (_guard, addr) = start_sonic();

    let multiplexer = SonicMultiplexer::new().unwrap();

    let ingest = SonicChannelIngestBlocking::connect(addr, PASS, &multiplexer).unwrap();
    for (object, text) in OBJECTS {
        ingest.push(COLLECTION, BUCKET, object, text).unwrap();
    }

    let search = SonicChannelSearchBlocking::connect(addr, PASS, &multiplexer).unwrap();
    search.set_recv_timeout(Duration::from_secs(5));

    std::thread::scope(|scope| {
        for (object, text) in OBJECTS {
            let search = &search;
            scope.spawn(move || {
                for _ in 0..100 {
                    let results = search.query(COLLECTION, BUCKET, text).unwrap();
                    assert_eq!(results, [Box::from(object)]);
                }
            });
        }
    });
}
