// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::sync::Arc;

use sonic::{
    executor::DynamicConfigStore,
    store::{fst::FstStorePool, kv::KvStorePool, object::ObjectStorePool},
};

use crate::common::LOG_LEVEL;

use super::config::*;

/// A guard that prints the executor state when the test fails for easier
/// debugging.
pub struct ExecutorGuard<'a> {
    pub id: String,
    pub executor: sonic::Executor<'a>,
}

impl<'a> ExecutorGuard<'a> {
    fn id(&self) -> String {
        if self.id.is_empty() {
            "Executor".to_owned()
        } else {
            format!("Executor#{}", self.id)
        }
    }

    pub fn log(&self, line: impl std::fmt::Display) {
        if *LOG_LEVEL >= tracing::Level::INFO {
            eprintln!("{}: {line}", self.id());
        }
    }
}

impl<'a> Drop for ExecutorGuard<'a> {
    fn drop(&mut self) {
        let test_failed = std::thread::panicking();

        // Print executor state on test failures for easier debugging.
        if test_failed {
            if *LOG_LEVEL > tracing::Level::INFO {
                self.log(format!("\nexecutor={:#?}", self.executor));
            }
        } else {
            self.log("[Drop]\n");
        }

        // TODO: Cleanup data directory on success.
    }
}

macro_rules! make_test_executor {
    (
        $executor:ident
        $(, id = $id:expr)?
        $(, |$app_conf:ident| $update_app_conf:block)?
        $(, updates(
            $(kv_pool = $kv_pool:ident $(,)?)?
            $(fst_pool = $fst_pool:ident $(,)?)?
            $(object_store_pool = $object_store_pool:ident $(,)?)?
        ) $updates:block)?
    ) => {
        crate::common::init_logging();

        #[allow(unused_mut)]
        let mut app_conf =
            crate::common::config::make_config(&crate::common::config::defaults_toml());
        $((|#[allow(unused)] $app_conf: &mut sonic::Config| $update_app_conf)(&mut app_conf);)?

        // Create connection pools (does not open any connection yet)
        #[allow(unused_mut)]
        let mut kv_pool = sonic::store::kv::KvStorePool::new(std::sync::Arc::clone(&app_conf.store.kv));
        #[allow(unused_mut)]
        let mut fst_pool = sonic::store::fst::FstStorePool::new(
            std::sync::Arc::clone(&app_conf.store.fst),
            Default::default(),
        );
        #[allow(unused_mut)]
        let mut object_store_pool = sonic::store::object::ObjectStorePool::new(std::sync::Arc::clone(
            &app_conf.store.object,
        ));

        $(#[allow(unused_variables)] {
            $(let $kv_pool = &mut kv_pool;)?
            $(let $fst_pool = &mut fst_pool;)?
            $(let $object_store_pool = &mut object_store_pool;)?
            $updates
        })?

        let dynamic_conf_store = sonic::executor::DynamicConfigStore::default();

        #[allow(unused_mut, unused_assignments)]
        let mut id = String::new();
        $(id = $id.to_string();)?

        #[allow(unused_mut)]
        let mut $executor = ExecutorGuard {
            id,
            executor: sonic::Executor::new(
                &app_conf,
                &kv_pool,
                &fst_pool,
                &object_store_pool,
                &dynamic_conf_store,
            ),
        };
    };
}
pub(crate) use make_test_executor;

// MARK: - Boilerplate

impl<'a> std::ops::Deref for ExecutorGuard<'a> {
    type Target = sonic::Executor<'a>;

    fn deref(&self) -> &Self::Target {
        &self.executor
    }
}

impl<'a> std::ops::DerefMut for ExecutorGuard<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.executor
    }
}
