// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

mod common;

use crate::common::*;

#[test]
fn test_wip() {
    init_logging();

    let mut executor = make_test_executor(|_app_conf| {});

    let mut langs = ["eng", "fra", "none"].iter().cycle();

    for user_id in 1..=2usize {
        let bucket = &format!("user:{user_id}");

        for chat_id in 1..=3usize {
            let oid = &format!("chat:{chat_id}");

            if !chat_id.is_multiple_of(2) {
                let chat_text = &format!("chat {chat_id}");
                let lang = *langs.next().unwrap();
                exec!(executor -> PUSH "messages" bucket oid chat_text LANG(lang));
            }

            for message_id in 1..=2usize {
                let fid = &format!("frag:{message_id}");

                if !chat_id.is_multiple_of(3) {
                    let message_text = &format!("{oid}: frag {message_id}");
                    let lang = *langs.next().unwrap();
                    exec!(executor -> PUSH "messages" bucket oid fid message_text LANG(lang));
                }
            }
        }
    }

    let reindexed_count = exec!(executor -> REINDEX "messages");
    assert_eq!(reindexed_count, 2);
}
