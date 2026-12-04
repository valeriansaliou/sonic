// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::sync::OnceLock;

use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::{prelude::*, reload};

static LOG_LEVEL_RELOAD_HANDLE: OnceLock<reload::Handle<EnvFilter, tracing_subscriber::Registry>> =
    OnceLock::new();

pub struct LoggerConfig;

#[cfg(not(feature = "telemetry"))]
pub type InitGuard = ();
#[cfg(feature = "telemetry")]
// pub type InitGuard = init_tracing_opentelemetry::Guard;
pub type InitGuard = init_tracing_opentelemetry::opentelemetry_sdk::trace::SdkTracerProvider;

impl LoggerConfig {
    /// Initialize the global tracing subscriber (usually with a more verbose
    /// level until the config is loaded).
    #[cfg_attr(feature = "telemetry", must_use = "Otel guard must be stored")]
    pub fn init(level: EnvFilter) -> Result<InitGuard, sonic::Error> {
        let (filter, handle) = reload::Layer::new(level);

        // NOTE: We need a custom formatter because the default one adds ANSI
        //   codes which are escaped by the logger.
        let fields = tracing_subscriber::fmt::format::debug_fn(|w, field, value| {
            write!(w, "{}={:?}", field.name(), value)
        })
        .delimited(", ");

        //         // #[cfg(feature = "telemetry")]
        //         // use init_tracing_opentelemetry::opentelemetry::trace::TracerProvider as _;
        //         // #[cfg(feature = "telemetry")]
        //         // use init_tracing_opentelemetry::opentelemetry_sdk::{
        //         //     Resource,
        //         //     trace::{SdkTracerProvider, SpanExporter},
        //         // };
        //
        //         let update_subscriber = |subscriber: tracing_subscriber::Registry| {
        //             subscriber
        //                 .with(
        //                     tracing_subscriber::fmt::layer()
        //                         .compact()
        //                         // .map_fmt_fields(tracing_subscriber::field::MakeExt::debug_alt)
        //                         .with_level(true)
        //                         .with_target(false)
        //                         // .with_thread_ids(true)
        //                         .with_span_events(FmtSpan::NONE)
        //                         .with_filter(filter),
        //                 )
        //                 .with(sonic::tracing_error::ErrorLayer::new(fields))
        //         };
        //
        //         //         #[cfg(feature = "telemetry")]
        //         //         let exporter = SpanExporter::builder()
        //         //             .with_http()
        //         //             .build()
        //         //             .expect("failed to build OTLP exporter");
        //         //
        //         //         #[cfg(feature = "telemetry")]
        //         //         let provider = SdkTracerProvider::builder()
        //         //             .with_batch_exporter(exporter)
        //         //             .with_resource(
        //         //                 init_tracing_opentelemetry::opentelemetry_sdk::Resource::builder()
        //         //                     .with_service_name("sonic")
        //         //                     .build(),
        //         //             )
        //         //             .build();
        //         //
        //         //         #[cfg(feature = "telemetry")]
        //         //         let tracer = provider.tracer("sonic");
        //
        //         #[cfg(not(feature = "telemetry"))]
        //         update_subscriber(tracing_subscriber::registry()).init();
        //
        //         // init_tracing_opentelemetry::opentelemetry_sdk
        //         // init_tracing_opentelemetry::tracing_opentelemetry::layer().
        //         // let fixme = "unwrap";
        //         #[cfg(feature = "telemetry")]
        //         // update_subscriber(tracing_subscriber::registry())
        //         //     .with(init_tracing_opentelemetry::tracing_opentelemetry::layer().with_tracer(tracer))
        //         //     .init();
        //         let otel_guard = init_tracing_opentelemetry::TracingConfig::production()
        //             // .with_format(LogFormat)
        //             .with_logs(false)
        //             .with_writer(init_tracing_opentelemetry::WriterConfig::File(
        //                 "/dev/null".into(),
        //             ))
        //             .with_log_directives("trace")
        //             .with_otel_trace_level(tracing::level_filters::LevelFilter::OFF)
        //             .with_span_events(FmtSpan::FULL)
        //             .init_subscriber_ext(update_subscriber)?;

        let subscriber = tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .compact()
                    // .map_fmt_fields(tracing_subscriber::field::MakeExt::debug_alt)
                    .with_level(true)
                    .with_target(false)
                    // .with_thread_ids(true)
                    .with_span_events(FmtSpan::NONE)
                    .with_filter(filter),
            )
            .with(sonic::tracing_error::ErrorLayer::new(fields));

        #[cfg(feature = "telemetry")]
        let (subscriber, otel_guard) = {
            use init_tracing_opentelemetry::opentelemetry::trace::TracerProvider;
            use init_tracing_opentelemetry::{
                TracingConfig, init_propagator, opentelemetry, otlp, tracing_opentelemetry,
            };
            use tracing_subscriber::filter::filter_fn;

            if rustls::crypto::CryptoProvider::get_default().is_none() {
                // Reqwest needs an installed provider; preserve one installed concurrently.
                let _ = rustls::crypto::ring::default_provider().install_default();
            }

            let fixme = "unwraps";
            let otel_tracing_config = TracingConfig::production()
                .with_logs(false)
                .with_log_directives("trace")
                .with_otel_trace_level(tracing::level_filters::LevelFilter::OFF)
                .with_span_events(FmtSpan::NEW | FmtSpan::EXIT);

            // let layer = otel_tracing_config.build_layer()?;
            let filter_layer = otel_tracing_config.build_filter_layer()?;

            let otel_rsrc = otel_tracing_config
                .otel_config
                .resource_config
                .clone()
                .unwrap_or_default()
                .build();

            let tracer_provider =
                otlp::traces::init_tracerprovider(otel_rsrc, otlp::traces::identity)?;
            init_propagator()?;
            let trace_layer = tracing_opentelemetry::layer()
                .with_error_records_to_exceptions(true)
                .with_tracer(tracer_provider.tracer(otel_tracing_config.tracer_name.clone()));
            opentelemetry::global::set_tracer_provider(tracer_provider.clone());

            let subscriber =
                subscriber.with(trace_layer.with_filter(filter_fn(|meta| meta.is_span())));

            (
                subscriber
                    // .with(layer)
                    .with(filter_layer),
                tracer_provider,
            )
        };

        subscriber.init();

        LOG_LEVEL_RELOAD_HANDLE.set(handle).expect(
            "Logger should be initialized once. \
            `Registry::init` would panic before anyway.",
        );

        #[cfg(feature = "telemetry")]
        return Ok(otel_guard);

        #[cfg(not(feature = "telemetry"))]
        Ok(())
    }

    /// Update the global tracing subscriber level (e.g. after loading the
    /// configuration).
    pub fn update(level: EnvFilter) {
        let handle = LOG_LEVEL_RELOAD_HANDLE
            .get()
            .expect("Logging must be initialized before.");

        handle.modify(|f| *f = level).unwrap();
    }
}
