// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::net::TcpListener;
use std::process;
use std::sync::{Arc, RwLock};
use std::thread;

use sonic::executor::DynamicConfigStore;
use sonic::store::fst::FstStorePool;
use sonic::store::kv::KvStorePool;
use sonic::store::object::ObjectStorePool;

use super::handle::ChannelHandle;
use crate::THREAD_NAME_CHANNEL_CLIENT;

#[derive(Clone)]
pub struct ChannelListenBuilder {
    pub app_conf: Arc<crate::Config>,
    pub kv_pool: Arc<KvStorePool>,
    pub fst_pool: Arc<FstStorePool>,
    pub object_store_pool: Arc<ObjectStorePool>,
    pub dynamic_conf_store: Arc<DynamicConfigStore>,
}

pub struct ChannelListen {
    app_conf: Arc<crate::Config>,
    kv_pool: Arc<KvStorePool>,
    fst_pool: Arc<FstStorePool>,
    object_store_pool: Arc<ObjectStorePool>,
    dynamic_conf_store: Arc<DynamicConfigStore>,
}

pub static CHANNEL_AVAILABLE: RwLock<bool> = RwLock::new(true);

impl ChannelListenBuilder {
    pub fn build(&self) -> ChannelListen {
        ChannelListen {
            app_conf: Arc::clone(&self.app_conf),
            kv_pool: Arc::clone(&self.kv_pool),
            fst_pool: Arc::clone(&self.fst_pool),
            object_store_pool: Arc::clone(&self.object_store_pool),
            dynamic_conf_store: Arc::clone(&self.dynamic_conf_store),
        }
    }
}

impl ChannelListen {
    pub fn run(&self) {
        match TcpListener::bind(self.app_conf.channel.inet) {
            Ok(listener) => {
                tracing::info!("Listening on tcp://{}", self.app_conf.channel.inet);

                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            let app_conf = Arc::clone(&self.app_conf);
                            let kv_pool = Arc::clone(&self.kv_pool);
                            let fst_pool = self.fst_pool.clone();
                            let object_store_pool = Arc::clone(&self.object_store_pool);
                            let dynamic_conf_store = Arc::clone(&self.dynamic_conf_store);

                            thread::Builder::new()
                                .name(THREAD_NAME_CHANNEL_CLIENT.to_string())
                                .spawn(move || {
                                    let mut handle = ChannelHandle {
                                        app_conf: &app_conf,
                                        executor: sonic::Executor::new(
                                            &app_conf.sonic,
                                            &kv_pool,
                                            &fst_pool,
                                            &object_store_pool,
                                            &dynamic_conf_store,
                                        ),
                                    };

                                    if let Ok(peer_addr) = stream.peer_addr() {
                                        tracing::debug!("channel client connecting: {}", peer_addr);
                                    }

                                    // Create client
                                    handle.client(stream);
                                })
                                .ok();
                        }
                        Err(err) => {
                            tracing::warn!("Error handling stream: {err}");
                        }
                    }
                }
            }
            Err(err) => {
                tracing::error!("Error binding channel listener: {err}");

                // Exit Sonic
                process::exit(1);
            }
        }
    }

    pub fn teardown() {
        // Channel cannot be used anymore
        *CHANNEL_AVAILABLE.write().unwrap() = false;
    }
}
