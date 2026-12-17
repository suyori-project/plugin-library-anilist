//! ConnectRPC `PluginLifecycle` and `LibraryPluginService` implementation for AniList.

use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Struct;
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::{MediaDomain, PageResponse, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, DeleteRemoteEntriesResponse, ExchangeTrackerOAuthRequest,
    ExchangeTrackerOAuthResponse, GetActivityWatermarkRequest, GetActivityWatermarkResponse,
    GetLibraryCapabilitiesRequest, GetLibraryCapabilitiesResponse, LibraryCapabilities,
    LibraryPluginService, ListRemoteDeltaRequest, ListRemoteDeltaResponse,
    ListRemoteEntriesRequest, ListRemoteEntriesResponse, PluginCategory, PluginManifest,
    RateLimitBucket, RefreshTrackerOAuthRequest, RefreshTrackerOAuthResponse,
    StartTrackerOAuthRequest, StartTrackerOAuthResponse, TrackerAuthContext,
    UpsertRemoteEntriesRequest, UpsertRemoteEntriesResponse,
};
use suyori_plugin_sdk::handler::now_timestamp;
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::anilist::{self, AniListError, RateLimitSnapshot};
use crate::config::AniListLibraryConfig;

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

    fn http_client(&self) -> Result<&reqwest::Client, ConnectError> {
        self.inner
            .http
            .as_ref()
            .map_err(|msg| ConnectError::internal(msg.clone()))
    }
}

impl PluginLifecycle for AniListLibraryPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let Ok(client) = self.http_client() else {
            return HealthReport::unhealthy("HTTP client initialization failed");
        };

        match anilist::ping_graphql(
            client,
            &self.inner.config.graphql_url,
            &self.inner.rate_limit,
        )
        .await
        {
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

impl LibraryPluginService for AniListLibraryPlugin {
    async fn get_library_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetLibraryCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetLibraryCapabilitiesResponse> + Send + use<'a>> {
        let capabilities = LibraryCapabilities {
            supported_domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
            supported_statuses: vec![
                EnumValue::from(WatchStatus::WATCH_STATUS_WATCHING),
                EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING),
                EnumValue::from(WatchStatus::WATCH_STATUS_PAUSED),
                EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
                EnumValue::from(WatchStatus::WATCH_STATUS_PLAN_TO_WATCH),
                EnumValue::from(WatchStatus::WATCH_STATUS_DROPPED),
            ],
            supports_pull: true,
            supports_push: true,
            supports_delete: true,
            supports_delta_cursor: true,
            supports_activity_watermark: true,
            supports_episode_granularity: false,
            supports_rewatch_count: true,
            supports_notes: true,
            supports_custom_lists: true,
            supports_private_flag: true,
            supports_oauth_linking: true,
            score_max: 100,
            score_step: 1.0,
            ..Default::default()
        };

        Ok(Response::new(GetLibraryCapabilitiesResponse {
            capabilities: MessageField::some(capabilities),
            ..Default::default()
        }))
    }

    async fn get_activity_watermark<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, GetActivityWatermarkRequest>,
    ) -> ServiceResult<impl Encodable<GetActivityWatermarkResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let auth = req
            .auth
            .into_option()
            .ok_or_else(|| ConnectError::unauthenticated("TrackerAuthContext is required"))?;

        let client = self.http_client()?;
        let watermark = anilist::fetch_activity_watermark(
            client,
            &self.inner.config.graphql_url,
            &auth.account_handle,
            &auth.access_token,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        Ok(Response::new(GetActivityWatermarkResponse {
            watermark: watermark.to_string(),
            checked_at: MessageField::some(now_timestamp()),
            ..Default::default()
        }))
    }

    async fn list_remote_entries<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListRemoteEntriesRequest>,
    ) -> ServiceResult<impl Encodable<ListRemoteEntriesResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        ensure_anime_domain(req.domain)?;

        let auth = req
            .auth
            .into_option()
            .ok_or_else(|| ConnectError::unauthenticated("TrackerAuthContext is required"))?;

        let client = self.http_client()?;
        let (all_entries, watermark) = anilist::fetch_media_list_collection(
            client,
            &self.inner.config.graphql_url,
            &auth.account_handle,
            &auth.access_token,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        let total_size = u64::try_from(all_entries.len()).unwrap_or(u64::MAX);
        let (offset, limit) = parse_page_request(req.page.as_option())?;

        let paged: Vec<_> = all_entries.into_iter().skip(offset).take(limit).collect();
        let next_offset = offset.saturating_add(paged.len());
        let next_page_token = if u64::try_from(next_offset).unwrap_or(u64::MAX) < total_size {
            next_offset.to_string()
        } else {
            String::new()
        };

        Ok(Response::new(ListRemoteEntriesResponse {
            entries: paged,
            page: MessageField::some(PageResponse {
                next_page_token,
                total_size: Some(total_size),
                ..Default::default()
            }),
            watermark: watermark.to_string(),
            ..Default::default()
        }))
    }

    async fn list_remote_delta<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ListRemoteDeltaRequest>,
    ) -> ServiceResult<impl Encodable<ListRemoteDeltaResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        ensure_anime_domain(req.domain)?;

        let auth = req
            .auth
            .into_option()
            .ok_or_else(|| ConnectError::unauthenticated("TrackerAuthContext is required"))?;

        let since_ts: i64 = if req.since_cursor.trim().is_empty() {
            0
        } else {
            req.since_cursor.trim().parse().map_err(|_| {
                ConnectError::invalid_argument(format!(
                    "invalid since_cursor `{}`: expected Unix timestamp seconds",
                    req.since_cursor
                ))
            })?
        };

        let client = self.http_client()?;
        let (all_entries, watermark) = anilist::fetch_media_list_collection(
            client,
            &self.inner.config.graphql_url,
            &auth.account_handle,
            &auth.access_token,
            &self.inner.rate_limit,
        )
        .await
        .map_err(map_anilist_error)?;

        let upserted: Vec<_> = all_entries
            .into_iter()
            .filter(|entry| {
                entry
                    .updated_at
                    .as_option()
                    .is_some_and(|ts| ts.seconds > since_ts)
            })
            .collect();

        let next_cursor = watermark.max(since_ts).to_string();

        Ok(Response::new(ListRemoteDeltaResponse {
            upserted,
            deleted: Vec::new(),
            next_cursor,
            ..Default::default()
        }))
    }

    async fn upsert_remote_entries<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, UpsertRemoteEntriesRequest>,
    ) -> ServiceResult<impl Encodable<UpsertRemoteEntriesResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let auth = req
            .auth
            .into_option()
            .ok_or_else(|| ConnectError::unauthenticated("TrackerAuthContext is required"))?;
        if auth.access_token.trim().is_empty() {
            return Err(ConnectError::unauthenticated(
                "access_token is required to push entries to AniList",
            ));
        }

        let client = self.http_client()?;
        let mut saved = Vec::new();
        let mut failed_external_ids = Vec::new();

        for entry in &req.entries {
            match anilist::save_media_list_entry(
                client,
                &self.inner.config.graphql_url,
                &auth.access_token,
                entry,
                &self.inner.rate_limit,
            )
            .await
            {
                Ok(saved_entry) => saved.push(saved_entry),
                Err(AniListError::Unauthenticated(msg)) => {
                    return Err(ConnectError::unauthenticated(msg));
                }
                Err(AniListError::RateLimited(msg)) => {
                    return Err(ConnectError::resource_exhausted(msg));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to save AniList media list entry");
                    let ext_val = entry
                        .external_id
                        .as_option()
                        .map(|e| e.value.clone())
                        .unwrap_or_default();
                    failed_external_ids.push(ext_val);
                }
            }
        }

        Ok(Response::new(UpsertRemoteEntriesResponse {
            saved,
            failed_external_ids,
            ..Default::default()
        }))
    }

    async fn delete_remote_entries<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, DeleteRemoteEntriesRequest>,
    ) -> ServiceResult<impl Encodable<DeleteRemoteEntriesResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let auth = req
            .auth
            .into_option()
            .ok_or_else(|| ConnectError::unauthenticated("TrackerAuthContext is required"))?;
        if auth.access_token.trim().is_empty() {
            return Err(ConnectError::unauthenticated(
                "access_token is required to delete entries from AniList",
            ));
        }

        let client = self.http_client()?;
        let mut cached_viewer_id: Option<i64> = None;
        let mut deleted_external_ids = Vec::new();

        for external_id in &req.external_ids {
            if !external_id.provider.eq_ignore_ascii_case("anilist_entry")
                && cached_viewer_id.is_none()
            {
                let (uid, _, _) = anilist::fetch_viewer(
                    client,
                    &self.inner.config.graphql_url,
                    &auth.access_token,
                    &self.inner.rate_limit,
                )
                .await
                .map_err(map_anilist_error)?;
                cached_viewer_id = Some(uid);
            }

            let deleted = anilist::delete_media_list_entry(
                client,
                &self.inner.config.graphql_url,
                &auth.access_token,
                cached_viewer_id,
                external_id,
                &self.inner.rate_limit,
            )
            .await
            .map_err(map_anilist_error)?;

            if deleted {
                deleted_external_ids.push(external_id.value.clone());
            }
        }

        Ok(Response::new(DeleteRemoteEntriesResponse {
            deleted_external_ids,
            ..Default::default()
        }))
    }

    async fn start_tracker_o_auth<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, StartTrackerOAuthRequest>,
    ) -> ServiceResult<impl Encodable<StartTrackerOAuthResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let authorization_url =
            anilist::build_oauth_authorize_url(&self.inner.config, &req.redirect_uri, &req.state)
                .map_err(map_anilist_error)?;

        Ok(Response::new(StartTrackerOAuthResponse {
            authorization_url,
            ..Default::default()
        }))
    }

    async fn exchange_tracker_o_auth<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ExchangeTrackerOAuthRequest>,
    ) -> ServiceResult<impl Encodable<ExchangeTrackerOAuthResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let client = self.http_client()?;

        let token =
            anilist::exchange_oauth_code(client, &self.inner.config, &req.code, &req.redirect_uri)
                .await
                .map_err(map_anilist_error)?;

        let account_handle = match anilist::fetch_viewer(
            client,
            &self.inner.config.graphql_url,
            &token.access_token,
            &self.inner.rate_limit,
        )
        .await
        {
            Ok((_id, Some(name), _)) if !name.trim().is_empty() => name,
            Ok((id, _, _)) => id.to_string(),
            Err(_) => String::new(),
        };

        let expires_at = anilist::expires_at_from_delta(token.expires_in)
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none);

        Ok(Response::new(ExchangeTrackerOAuthResponse {
            auth: MessageField::some(TrackerAuthContext {
                account_handle,
                access_token: token.access_token,
                refresh_token: token.refresh_token.unwrap_or_default(),
                expires_at,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    async fn refresh_tracker_o_auth<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, RefreshTrackerOAuthRequest>,
    ) -> ServiceResult<impl Encodable<RefreshTrackerOAuthResponse> + Send + use<'a>> {
        Err::<Response<RefreshTrackerOAuthResponse>, _>(ConnectError::unimplemented(
            "AniList OAuth 2.0 issues long-lived access tokens and does not support refresh_token grants",
        ))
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

fn ensure_anime_domain(domain: EnumValue<MediaDomain>) -> Result<(), ConnectError> {
    match domain {
        EnumValue::Known(
            MediaDomain::MEDIA_DOMAIN_ANIME | MediaDomain::MEDIA_DOMAIN_UNSPECIFIED,
        ) => Ok(()),
        _ => Err(ConnectError::invalid_argument(
            "library_anilist only supports MEDIA_DOMAIN_ANIME",
        )),
    }
}

fn parse_page_request(
    page: Option<&suyori_contracts::suyori::common::v1::PageRequest>,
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

fn map_anilist_error(err: AniListError) -> ConnectError {
    match err {
        AniListError::InvalidArgument(msg) => ConnectError::invalid_argument(msg),
        AniListError::Unauthenticated(msg) => ConnectError::unauthenticated(msg),
        AniListError::FailedPrecondition(msg) => ConnectError::failed_precondition(msg),
        AniListError::RateLimited(msg) => ConnectError::resource_exhausted(msg),
        AniListError::Upstream(msg) => ConnectError::unavailable(msg),
    }
}
