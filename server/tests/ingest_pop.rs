// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod common;

use crate::common::prelude::*;

#[test]
fn pop() {
    let ctx = start_empty(|command| command);

    let multiplexer = SonicMultiplexer::new().unwrap();

    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let control =
        SonicChannelControlBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let search =
        SonicChannelSearchBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();

    ingest
        .push("collection", "bucket", "object", "foo bar baz")
        .unwrap();

    control.trigger_consolidate().unwrap();

    let terms = search.list("collection", "bucket").unwrap();
    assert_eq!(
        terms.as_slice(),
        &[Box::from("bar"), Box::from("baz"), Box::from("foo")]
    );

    let res = ingest
        .pop("collection", "bucket", "object", "foo bar")
        .unwrap();
    assert_eq!(res, 2);

    control.trigger_consolidate().unwrap();

    let terms = search.list("collection", "bucket").unwrap();
    assert_eq!(terms.as_slice(), &[Box::from("baz")]);
}

/// Popping every term of an object also removes them from the word graph.
#[test]
fn pop_all_terms() {
    let ctx = start_empty(|command| command);

    let multiplexer = SonicMultiplexer::new().unwrap();

    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let control =
        SonicChannelControlBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let search =
        SonicChannelSearchBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();

    ingest
        .push("collection", "bucket", "object:1", "foo bar baz")
        .unwrap();
    ingest
        .push("collection", "bucket", "object:2", "foo")
        .unwrap();

    control.trigger_consolidate().unwrap();

    let res = ingest
        .pop("collection", "bucket", "object:1", "foo bar baz")
        .unwrap();
    assert_eq!(res, 3);

    control.trigger_consolidate().unwrap();

    // “foo” is still used by “object:2”.
    let terms = search.list("collection", "bucket").unwrap();
    assert_eq!(terms.as_slice(), &[Box::from("foo")]);
    let suggestions = search.suggest("collection", "bucket", "ba").unwrap();
    assert!(suggestions.is_empty(), "{suggestions:?}");

    let res = ingest
        .pop("collection", "bucket", "object:2", "foo")
        .unwrap();
    assert_eq!(res, 1);

    control.trigger_consolidate().unwrap();

    let terms = search.list("collection", "bucket").unwrap();
    assert!(terms.is_empty(), "{terms:?}");
}

/// Updating an object (`POP` then `PUSH`) keeps the terms it still uses.
#[test]
fn pop_all_terms_then_push() {
    let ctx = start_empty(|command| command);

    let multiplexer = SonicMultiplexer::new().unwrap();

    let ingest =
        SonicChannelIngestBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let control =
        SonicChannelControlBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();
    let search =
        SonicChannelSearchBlocking::connect(ctx.addr, "SecretPassword", &multiplexer).unwrap();

    ingest
        .push("collection", "bucket", "object", "foo bar")
        .unwrap();

    control.trigger_consolidate().unwrap();

    let res = ingest
        .pop("collection", "bucket", "object", "foo bar")
        .unwrap();
    assert_eq!(res, 2);

    ingest
        .push("collection", "bucket", "object", "foo baz")
        .unwrap();

    control.trigger_consolidate().unwrap();

    let terms = search.list("collection", "bucket").unwrap();
    assert_eq!(terms.as_slice(), &[Box::from("baz"), Box::from("foo")]);
}
