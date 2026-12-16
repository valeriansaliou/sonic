// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

pub mod client_helpers;
pub mod formatting;
pub mod itertools;
pub mod logging;
pub mod path_guard;
pub mod random;
pub mod spawn_guard;

#[macro_export]
macro_rules! timed {
    ($($block_lt:lifetime:)? {$($code:tt)+}) => {{
        let start = std::time::Instant::now();

        let res = $($block_lt:)? {
            $($code)+
        };

        let elapsed = start.elapsed();

        (res, elapsed)
    }};

    ($label:literal $code:block) => {{
        let start = std::time::Instant::now();

        let res = $code;

        let elapsed = start.elapsed();
        tracing::info!("{label} took {elapsed:.3?}", label = $label);

        (res, elapsed)
    }};
}
