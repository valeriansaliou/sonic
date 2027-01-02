// Sonic
//
// Fast, lightweight and schema-less search backend
// License: Mozilla Public License v2.0 (MPL v2.0)

mod common;

use crate::common::prelude::*;
use sonic_client::options;

#[test]
fn listo() {
    let ctx = start_empty(|command| command);
    let multiplexer = SonicMultiplexer::new().unwrap();
    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, SONIC_PASSWORD, &multiplexer).unwrap();

    let empty = ingest.listo("articles", "default").unwrap();
    assert_eq!(empty.next, None);
    assert!(empty.objects.is_empty());

    // Cross a byte boundary in the little-endian keys. Incrementing the IID
    // numerically instead of resuming in storage order would lose objects.
    let mut expected = Vec::new();
    for i in 0..260 {
        let id = format!("doc:{i}");
        ingest
            .push("articles", "default", &id, "banana mango")
            .unwrap();
        expected.push(id.into_boxed_str());
    }
    ingest.push("articles", "default", "doc:0", "pear").unwrap();
    ingest
        .push("articles", "other", "unrelated", "banana")
        .unwrap();
    ingest
        .push("other", "default", "unrelated", "banana")
        .unwrap();
    ingest.flusho("articles", "default", "doc:259").unwrap();
    expected.pop();

    let limit = Limit(7);
    let mut page = ingest
        .listo_with_options("articles", "default", options![limit])
        .unwrap();
    let mut objects = Vec::new();
    loop {
        assert_eq!(page.objects.len(), limit.0);
        objects.extend(page.objects);
        assert!(objects.len() <= expected.len());
        let Some(next) = page.next else { break };
        page = ingest
            .listo_with_options("articles", "default", options![next, limit])
            .unwrap();
    }
    expected.sort();
    objects.sort();
    assert_eq!(objects, expected);
    assert_eq!(
        ingest.listo("articles", "other").unwrap().objects,
        [Box::from("unrelated")]
    );
}

#[test]
fn listo_resumes_after_deletion() {
    let ctx = start_empty(|command| command);
    let multiplexer = SonicMultiplexer::new().unwrap();
    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, SONIC_PASSWORD, &multiplexer).unwrap();
    for id in ["a", "b", "c"] {
        ingest.push("articles", "default", id, "banana").unwrap();
    }

    let all = ingest.listo("articles", "default").unwrap();
    let first = ingest
        .listo_with_options("articles", "default", options![Limit(1)])
        .unwrap();
    assert_eq!(first.objects, all.objects[..1]);
    // Remove the first unread key. The seek should land on its successor.
    ingest
        .flusho("articles", "default", &all.objects[1])
        .unwrap();
    let last = ingest
        .listo_with_options("articles", "default", options![first.next.unwrap()])
        .unwrap();
    assert_eq!(last.next, None);
    assert_eq!(last.objects, all.objects[2..]);
}

#[test]
fn listo_rejects_invalid_limits() {
    let ctx = start_empty(|command| command);
    let multiplexer = SonicMultiplexer::new().unwrap();
    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, SONIC_PASSWORD, &multiplexer).unwrap();
    for limit in [0, 65535] {
        let err = ingest
            .listo_with_options("articles", "default", options![Limit(limit)])
            .unwrap_err();
        assert!(err.to_string().contains("policy_reject"), "{err}");
    }
}
