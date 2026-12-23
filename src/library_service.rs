//! ConnectRPC `LibraryPluginService` RPC handlers for [`AniListLibraryPlugin`].

use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::{MediaDomain, PageResponse, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, DeleteRemoteEntriesResponse, ExchangeTrackerOAuthRequest,
    ExchangeTrackerOAuthResponse, GetActivityWatermarkRequest, GetActivityWatermarkResponse,
    GetLibraryCapabilitiesRequest, GetLibraryCapabilitiesResponse, LibraryCapabilities,
    LibraryPluginService, ListRemoteDeltaRequest, ListRemoteDeltaResponse,
    ListRemoteEntriesRequest, ListRemoteEntriesResponse, RefreshTrackerOAuthRequest,
    RefreshTrackerOAuthResponse, StartTrackerOAuthRequest, StartTrackerOAuthResponse,
    TrackerAuthContext, UpsertRemoteEntriesRequest, UpsertRemoteEntriesResponse,
};
use suyori_plugin_sdk::handler::now_timestamp;

use crate::client;
use crate::graphql::{ANILIST_PROVIDER, AniListError};
use crate::mapper::expires_at_from_delta;
use crate::oauth;
use crate::service::{
    AniListLibraryPlugin, ensure_anime_domain, map_anilist_error, parse_page_request,
};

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
            native_id_provider: ANILIST_PROVIDER.to_owned(),
            supported_id_providers: vec![ANILIST_PROVIDER.to_owned()],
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

        let ctx = self.graphql_ctx(Some(&auth.access_token))?;
        let watermark = client::fetch_activity_watermark(&ctx, &auth.account_handle)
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

        let ctx = self.graphql_ctx(Some(&auth.access_token))?;
        let (all_entries, watermark) =
            client::fetch_media_list_collection(&ctx, &auth.account_handle)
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

        if !req.page_token.is_empty() {
            return Err(ConnectError::invalid_argument(
                "AniList snapshots do not use delta page tokens",
            ));
        }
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

        let ctx = self.graphql_ctx(Some(&auth.access_token))?;
        let (all_entries, watermark) =
            client::fetch_media_list_collection(&ctx, &auth.account_handle)
                .await
                .map_err(map_anilist_error)?;

        let next_cursor = watermark.max(since_ts).to_string();

        // AniList has no deletion tombstone API: return the complete active snapshot with
        // `is_full_snapshot = true` so core accurately diffs remote deletions against prior state.
        Ok(Response::new(ListRemoteDeltaResponse {
            upserted: all_entries,
            deleted: Vec::new(),
            next_cursor,
            is_full_snapshot: true,
            next_page_token: String::new(),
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

        let ctx = self.graphql_ctx(Some(&auth.access_token))?;
        let mut saved = Vec::new();
        let mut failed_external_ids = Vec::new();

        for entry in &req.entries {
            match client::save_media_list_entry(&ctx, entry).await {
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

        let ctx = self.graphql_ctx(Some(&auth.access_token))?;
        let mut cached_viewer_id: Option<i64> = None;
        let mut deleted_external_ids = Vec::new();

        // Reject the whole request before any writes if a caller mixed providers.
        for external_id in &req.external_ids {
            crate::mapper::anilist_id(external_id, true).map_err(map_anilist_error)?;
        }
        for external_id in &req.external_ids {
            if !external_id.provider.eq_ignore_ascii_case("anilist_entry")
                && cached_viewer_id.is_none()
            {
                let (uid, _, _) = client::fetch_viewer(&ctx)
                    .await
                    .map_err(map_anilist_error)?;
                cached_viewer_id = Some(uid);
            }

            let deleted = client::delete_media_list_entry(&ctx, cached_viewer_id, external_id)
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
            oauth::build_oauth_authorize_url(self.config(), &req.redirect_uri, &req.state)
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
        let http = self.http_client()?;

        let token = oauth::exchange_oauth_code(http, self.config(), &req.code, &req.redirect_uri)
            .await
            .map_err(map_anilist_error)?;

        let ctx = self.graphql_ctx(Some(&token.access_token))?;
        let (id, name, _) = client::fetch_viewer(&ctx)
            .await
            .map_err(map_anilist_error)?;
        let account_handle = name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.to_string());

        let expires_at = expires_at_from_delta(token.expires_in)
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
