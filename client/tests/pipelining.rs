// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod common;

use sonic_client::ingest::{PipelineSize, SonicChannelIngestBlocking};
use sonic_client::{SonicMultiplexer, ingest::PipeliningOptions};

use crate::common::*;

const COLLECTION: &str = "collection";
const BUCKET: &str = "bucket";

/// Checks that pipelining works.
///
/// Note that this test has passed in the presence of a bug that happened only
/// at a high scale (filling entire kernel buffers). It would be very costly to
/// test and the bug has been fixed so it’s better keeping this as just a basic
/// safety net.
#[test]
fn test_pipelining_works() {
    let (_guard, addr) = start_sonic();

    let multiplexer = SonicMultiplexer::new().unwrap();

    let mut ingest = SonicChannelIngestBlocking::connect(addr, PASS, &multiplexer).unwrap();

    let buffer_size = ingest.channel_info().buffer_size;

    let make_text = |len| {
        let str = "foo \"bar\" ";
        let mut text = str.repeat(buffer_size.div_ceil(str.len()));
        text.truncate(len);
        text
    };

    #[rustfmt::skip]
    let doc_sizes = [
        100, 200, 1000, 15000, 100,
        buffer_size, 2 * buffer_size,
        200, buffer_size,
        3 * buffer_size, 3 * buffer_size, 3 * buffer_size,
    ];

    for pipeline_size in [
        // Ensures pipelining works if pipeline size is lower than command count.
        PipelineSize::Commands(2),
        // Ensures pipelining works if pipeline size is higher than command count.
        PipelineSize::Commands(100),
        // Ensure pipelining works with a byte capacity lower than a single command.
        PipelineSize::Bytes(800),
    ] {
        let docs = doc_sizes.into_iter().map(make_text).enumerate();

        let mut finished = Vec::with_capacity(doc_sizes.len());

        ingest
            .pipeline(
                docs,
                PipeliningOptions {
                    pipeline_size,
                    ..Default::default()
                },
                |sonic, (i, doc)| (sonic.push(COLLECTION, BUCKET, "object", doc), i, ()),
                |id, res, ()| {
                    match res {
                        Ok(()) => {
                            eprintln!("Success: {id}");
                            finished.push(id);
                        }
                        Err(error) => panic!("Error: {id}: {error}"),
                    }
                    res.map_err(Box::from)
                },
            )
            .unwrap();

        assert_eq!(finished, (0..doc_sizes.len()).collect::<Vec<_>>());
    }
}
