// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(i) = rest.find('\\') {
        // Bulk copy up to the backslash.
        out.push_str(&rest[..i]);
        rest = &rest[(i + 1)..];

        match rest.as_bytes().first() {
            // Unescape `\n`.
            Some(b'n') => {
                out.push('\n');
                rest = &rest[1..];
            }

            // Unescape `\"` and `\\`.
            Some(c @ b'"') | Some(c @ b'\\') => {
                out.push(*c as char);
                rest = &rest[1..];
            }

            // Dismiss `\r`.
            Some(b'r') => rest = &rest[1..],

            // Preserve unknown escape sequences verbatim.
            // NOTE: We mustn’t advance with `rest = &rest[1..]` here, as
            //   we have no guarantee `rest[1]` is a Unicode char boundary.
            //   The character will be copied in the next bulk pass.
            Some(_) => out.push('\\'),

            // Copy any trailing backslash.
            // This should never happen as escaped text is always surrounded by
            // `"`, and a trailing backslash here would mean we split on an
            // escaped quote (which shouldn’t happen).
            None => {
                tracing::error!(
                    ?text,
                    "Text has trailing backslash, this should not happen."
                );
                // Still add trailing backslash, for correctness.
                out.push('\\')
            }
        }
    }

    out.push_str(rest);

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_unescapes_command_text() {
        assert_eq!(unescape(r#"hello world!"#), r#"hello world!"#.to_string());
        assert_eq!(
            unescape(r#"i'm so good at this"#),
            r#"i'm so good at this"#.to_string()
        );
        assert_eq!(
            unescape(r#"look at \\\\"\\\" me i'm \\"\"trying to hack you\""#),
            r#"look at \\"\" me i'm \""trying to hack you""#.to_string()
        );

        // Regression: unknown escape sequences must pass through unchanged.
        assert_eq!(
            unescape(r"C:\Windows\System32"),
            r"C:\Windows\System32".to_string()
        );
        assert_eq!(unescape(r"trailing \"), r"trailing \".to_string());
    }
}

#[cfg(all(feature = "benchmark", test))]
mod benches {
    extern crate test;

    use super::*;
    use test::Bencher;

    #[bench]
    fn bench_unescape_command_text(b: &mut Bencher) {
        b.iter(|| unescape(r#"i'm \\"\"trying to hack you\""#));
    }
}
