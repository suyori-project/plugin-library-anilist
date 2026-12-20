//! Official Suyori AniList library synchronization plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
mod collection;
pub mod config;
pub mod graphql;
mod library_service;
pub mod mapper;
pub mod oauth;
pub mod rate_limit;
pub mod service;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::LibraryPluginServiceExt;
use suyori_plugin_sdk::PluginServer;

pub use config::{AniListLibraryConfig, AniListLibraryConfigError};
pub use service::{AniListLibraryPlugin, PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME};

fn build_server(config: AniListLibraryConfig) -> PluginServer {
    let plugin = AniListLibraryPlugin::new(config);
    PluginServer::with_lifecycle(plugin.clone())
        .register(|router| Arc::new(plugin).register(router))
}

/// Assemble a ConnectRPC [`Router`] exposing `PluginService` and `LibraryPluginService`.
///
/// Suitable for in-memory conformance testing.
pub fn build_router(config: AniListLibraryConfig) -> Router {
    build_server(config).into_router()
}

/// Assemble an [`suyori_plugin_sdk::axum::Router`] serving `GET /healthz` and all registered
/// ConnectRPC procedures for standalone serving or mounting inside `plugin-runner`.
pub fn build_axum_router(config: AniListLibraryConfig) -> suyori_plugin_sdk::axum::Router {
    build_server(config).into_axum_router()
}
