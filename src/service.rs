//! ConnectRPC `PluginLifecycle` state, manifest assembly, and shared service helpers.

use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::EnumValue;
use suyori_contracts::buffa_types::google::protobuf::Struct;
use suyori_contracts::connectrpc::ConnectError;
use suyori_contracts::suyori::common::v1::{MediaDomain, PageRequest};
use suyori_contracts::suyori::plugin::v1::{PluginCategory, PluginManifest, RateLimitBucket};
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::client;
use crate::config::AniListLibraryConfig;
use crate::graphql::{AniListError, GraphQlContext};
use crate::rate_limit::RateLimitSnapshot;

/// Plugin manifest identifier registered with Suyori Core.
pub const PLUGIN_ID: &str = "library_anilist";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "AniList Library Sync";
/// SPDX license identifier matching the repository `LICENSE`.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// Suyori Library plugin synchronizing Anime watch lists with AniList.
#[derive(Clone)]
pub struct AniListLibraryPlugin {
    inner: Arc<AniListLibraryInner>,
}

struct AniListLibraryInner {
    manifest: PluginManifest,
    config: AniListLibraryConfig,
    http: Result<reqwest::Client, String>,
    rate_limit: RwLock<Option<RateLimitSnapshot>>,
}

impl AniListLibraryPlugin {
    /// Construct a new [`AniListLibraryPlugin`] from declarative configuration.
    pub fn new(config: AniListLibraryConfig) -> Self {
        let manifest = build_manifest(&config);
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(config.request_timeout)
            .user_agent(format!(
                "suyori-plugin-library-anilist/{}",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|err| format!("failed to construct HTTP client: {err}"));

        Self {
            inner: Arc::new(AniListLibraryInner {
                manifest,
                config,
                http,
                rate_limit: RwLock::new(None),
            }),
        }
    }

    pub(crate) fn config(&self) -> &AniListLibraryConfig {
        &self.inner.config
    }

    pub(crate) fn http_client(&self) -> Result<&reqwest::Client, ConnectError> {
        self.inner
            .http
            .as_ref()
            .map_err(|msg| ConnectError::internal(msg.clone()))
    }

    pub(crate) fn graphql_ctx<'a>(
        &'a self,
        access_token: Option<&'a str>,
    ) -> Result<GraphQlContext<'a>, ConnectError> {
        Ok(GraphQlContext {
            client: self.http_client()?,
            graphql_url: &self.inner.config.graphql_url,
            access_token: access_token.map(str::trim).filter(|t| !t.is_empty()),
            rate_limit: &self.inner.rate_limit,
        })
    }
}

impl PluginLifecycle for AniListLibraryPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let Ok(ctx) = self.graphql_ctx(None) else {
            return HealthReport::unhealthy("HTTP client initialization failed");
        };

        match client::ping_graphql(&ctx).await {
            Ok(()) => HealthReport::healthy("AniList GraphQL API reachable")
                .with_detail("graphql_url", self.inner.config.graphql_url.clone())
                .with_detail(
                    "oauth_configured",
                    (self.inner.config.oauth_client_id.is_some()
                        && self.inner.config.oauth_client_secret.is_some())
                    .to_string(),
                ),
            Err(AniListError::RateLimited(msg)) => HealthReport::degraded(msg),
            Err(err) => HealthReport::unhealthy(format!("AniList GraphQL unreachable: {err}")),
        }
    }

    async fn validate_config(&self, _config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();
        if let Err(err) = self.inner.config.validate_urls() {
            validation = validation.with_error(err.to_string());
        }
        if self.inner.config.oauth_client_id.is_none()
            || self.inner.config.oauth_client_secret.is_none()
        {
            validation = validation.with_warning(
                "ANILIST_CLIENT_ID and/or ANILIST_CLIENT_SECRET_FILE not set; OAuth linking RPCs will return failed_precondition",
            );
        }
        validation
    }

    async fn rate_limits(&self) -> Vec<RateLimitBucket> {
        let guard = self.inner.rate_limit.read().await;
        match guard.as_ref() {
            Some(snapshot) => vec![snapshot.to_proto()],
            None => Vec::new(),
        }
    }
}

fn build_manifest(config: &AniListLibraryConfig) -> PluginManifest {
    let mut builder = ManifestBuilder::new(
        PLUGIN_ID,
        PLUGIN_NAME,
        env!("CARGO_PKG_VERSION"),
        PLUGIN_LICENSE_SPDX,
    )
    .category(PluginCategory::PLUGIN_CATEGORY_LIBRARY)
    .domain(MediaDomain::MEDIA_DOMAIN_ANIME)
    .supports_batching(true);

    for host in config.egress_hosts() {
        builder = builder.egress_host(host);
    }

    builder.build().unwrap_or_else(|_| PluginManifest {
        id: PLUGIN_ID.to_owned(),
        name: PLUGIN_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        contract_version: CONTRACT_VERSION.to_owned(),
        license_spdx: PLUGIN_LICENSE_SPDX.to_owned(),
        categories: vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_LIBRARY)],
        supported_domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
        supports_batching: true,
        ..Default::default()
    })
}

pub(crate) fn ensure_anime_domain(domain: EnumValue<MediaDomain>) -> Result<(), ConnectError> {
    match domain {
        EnumValue::Known(
            MediaDomain::MEDIA_DOMAIN_ANIME | MediaDomain::MEDIA_DOMAIN_UNSPECIFIED,
        ) => Ok(()),
        _ => Err(ConnectError::invalid_argument(
            "library_anilist only supports MEDIA_DOMAIN_ANIME",
        )),
    }
}

pub(crate) fn parse_page_request(
    page: Option<&PageRequest>,
) -> Result<(usize, usize), ConnectError> {
    let Some(req) = page else {
        return Ok((0, usize::MAX));
    };
    let offset = if req.page_token.trim().is_empty() {
        0
    } else {
        req.page_token.trim().parse::<usize>().map_err(|_| {
            ConnectError::invalid_argument(format!("invalid page_token `{}`", req.page_token))
        })?
    };
    let limit = if req.page_size == 0 {
        usize::MAX
    } else {
        usize::try_from(req.page_size).unwrap_or(usize::MAX)
    };
    Ok((offset, limit))
}

pub(crate) fn map_anilist_error(err: AniListError) -> ConnectError {
    match err {
        AniListError::InvalidArgument(msg) => ConnectError::invalid_argument(msg),
        AniListError::Unauthenticated(msg) => ConnectError::unauthenticated(msg),
        AniListError::NotFound(msg) => ConnectError::not_found(msg),
        AniListError::FailedPrecondition(msg) => ConnectError::failed_precondition(msg),
        AniListError::RateLimited(msg) => ConnectError::resource_exhausted(msg),
        AniListError::Upstream(msg) => ConnectError::unavailable(msg),
    }
}
