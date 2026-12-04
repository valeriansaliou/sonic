// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

#![deny(
    clippy::all,
    dead_code,
    unstable_features,
    unused_imports,
    unused_qualifications
)]
#![warn(
    clippy::inline_always, // Do not use unless benchmarked (explicit allow).
)]
#![allow(
    clippy::collapsible_if, // Style preference.
    clippy::explicit_auto_deref, // Style preference.
    clippy::needless_as_bytes, // Style preference. Better make those things explicit.
    clippy::needless_borrow, // Style preference.
    clippy::needless_borrows_for_generic_args, // Style preference.
)]

#[cfg(all(feature = "telemetry", not(debug_assertions)))]
compile_error!("Telemetry is intended for development purposes only.");

mod channel;
mod logger;
mod tasker;

use std::str::FromStr;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use clap::{Arg, Command};

use channel::listen::{ChannelListen, ChannelListenBuilder};
use channel::statistics::ensure_states as ensure_states_channel_statistics;
use sonic::executor::DynamicConfigStore;
use sonic::store::fst::FstStorePool;
use sonic::store::kv::KvStorePool;
use sonic::store::object::ObjectStorePool;
use sonic_server::{config, util};
use tasker::runtime::TaskerBuilder;
use tasker::shutdown::ShutdownSignal;
use tracing_subscriber::EnvFilter;

use crate::config::{Config, read_config};
use crate::logger::LoggerConfig;

struct AppArgs {
    config: Option<String>,
}

#[cfg(unix)]
#[cfg(feature = "allocator-jemalloc")]
#[global_allocator]
static ALLOC: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

pub static LINE_FEED: &str = "\r\n";

pub static THREAD_NAME_CHANNEL_MASTER: &str = "sonic-channel-master";
pub static THREAD_NAME_CHANNEL_CLIENT: &str = "sonic-channel-client";
pub static THREAD_NAME_TASKER: &str = "sonic-tasker";

fn make_app_args() -> AppArgs {
    let matches = Command::new(clap::crate_name!())
        .version(clap::crate_version!())
        .author(clap::crate_authors!())
        .about(clap::crate_description!())
        .arg(
            Arg::new("config")
                .short('c')
                .long("config")
                .help("Path to configuration file"),
        )
        .get_matches();

    // Generate owned app arguments
    AppArgs {
        config: matches.get_one::<String>("config").cloned(),
    }
}

fn main() {
    #[allow(
        clippy::let_unit_value,
        reason = "It’s not unit when telemetry is enabled."
    )]
    let _tracing_guard = LoggerConfig::init(
        std::env::var("SONIC_SERVER__LOG_LEVEL")
            .and_then(|level| {
                if level.is_empty() {
                    Err(std::env::VarError::NotPresent)
                } else {
                    Ok(level)
                }
            })
            .map(|level| EnvFilter::from_str(&level).expect("invalid log level"))
            .unwrap_or(EnvFilter::new("warn")),
    )
    .expect("logger initialization should succeed");

    let app_args = make_app_args();

    let app_conf = read_config(app_args.config.as_deref());

    LoggerConfig::update(
        EnvFilter::from_str(&app_conf.server.log_level).expect("invalid log level"),
    );

    let shutdown_signal = ShutdownSignal::new();

    tracing::info!("Starting up…");

    // Ensure all states are bound
    ensure_states();

    // Create connection pools (does not open any connection yet)
    let kv_pool = Arc::new(KvStorePool::new(Arc::clone(&app_conf.sonic.store.kv)));
    let fst_pool = Arc::new(FstStorePool::new(
        Arc::clone(&app_conf.sonic.store.fst),
        Default::default(),
    ));
    let object_store_pool = Arc::new(ObjectStorePool::new(Arc::clone(
        &app_conf.sonic.store.object,
    )));

    let dynamic_config = Arc::default();

    // Spawn tasker (background thread)
    thread::spawn(spawn_tasker(
        kv_pool.clone(),
        fst_pool.clone(),
        object_store_pool.clone(),
        Arc::clone(&dynamic_config),
    ));

    // Spawn channel (foreground thread)
    thread::spawn(spawn_channel(
        kv_pool.clone(),
        fst_pool.clone(),
        object_store_pool.clone(),
        Arc::new(app_conf),
        dynamic_config,
    ));

    shutdown_signal.at_exit(move |signal| {
        tracing::info!("Stopping gracefully (got signal: {signal})");

        // Teardown Sonic Channel
        ChannelListen::teardown();

        // Perform an Object store flush (ensures all in-memory changes are synced on-disk before shutdown)
        object_store_pool.flush(true, |_| true);

        // Perform a KV flush (ensures all in-memory changes are synced on-disk before shutdown)
        kv_pool.flush(true, |_| true);

        // Perform a FST consolidation (ensures all in-memory items are synced on-disk before \
        //   shutdown; otherwise we would lose all non-consolidated FST changes)
        fst_pool.consolidate(true, |_| true);

        // Flush all remaining telemetry data.
        #[cfg(feature = "telemetry")]
        (_tracing_guard.shutdown())
            .unwrap_or_else(|error| panic!("Failed shutting down Otel tracer: {error}"));

        tracing::info!("Stopped");
    });
}

fn ensure_states() {
    // Ensure per-module states
    ensure_states_channel_statistics();
}

fn spawn_managed_thread<F, T>(name: &'static str, thread_name: &'static str, task: F)
where
    F: Fn() -> T + Clone,
    F: Send + 'static,
    T: Send + 'static,
{
    tracing::debug!("Spawning managed thread: {name}");

    let worker = thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(task.clone());

    // Block on worker thread (join it)
    let has_error = if let Ok(worker_thread) = worker {
        worker_thread.join().is_err()
    } else {
        true
    };

    if has_error {
        tracing::error!("Managed thread crashed ({name}), setting it up again");

        // Prevents thread start loop floods
        thread::sleep(Duration::from_secs(1));

        spawn_managed_thread(name, thread_name, task);
    }
}

fn spawn_channel(
    kv_pool: Arc<KvStorePool>,
    fst_pool: Arc<FstStorePool>,
    object_store_pool: Arc<ObjectStorePool>,
    app_conf: Arc<Config>,
    dynamic_conf_store: Arc<DynamicConfigStore>,
) -> impl FnOnce() {
    let builder = ChannelListenBuilder {
        app_conf,
        kv_pool,
        fst_pool,
        object_store_pool,
        dynamic_conf_store,
    };

    move || {
        spawn_managed_thread("channel", THREAD_NAME_CHANNEL_MASTER, move || {
            builder.build().run();
        })
    }
}

fn spawn_tasker(
    kv_pool: Arc<KvStorePool>,
    fst_pool: Arc<FstStorePool>,
    object_store_pool: Arc<ObjectStorePool>,
    dynamic_conf_store: Arc<DynamicConfigStore>,
) -> impl FnOnce() {
    let builder = TaskerBuilder {
        kv_pool,
        fst_pool,
        object_store_pool,
        dynamic_conf_store,
    };

    move || {
        spawn_managed_thread("tasker", THREAD_NAME_TASKER, move || {
            builder.build().run();
        })
    }
}
