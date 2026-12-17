//! AniList GraphQL & OAuth 2.0 protocol client with live rate-limit header tracking.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{RateLimitBucket, RemoteLibraryEntry};
use thiserror::Error;
use time::{Date, Month, OffsetDateTime};
use tokio::sync::RwLock;
use url::Url;

use crate::config::AniListLibraryConfig;
use crate::service::PLUGIN_ID;

/// Rate-limit bucket identifier reported in `GetRateLimitStatus`.
pub const RATE_LIMIT_BUCKET_NAME: &str = "anilist_graphql";
/// Provider namespace identifier used in `ExternalId.provider`.
pub const ANILIST_PROVIDER: &str = "anilist";

/// Live AniList HTTP rate-limit snapshot parsed from `X-RateLimit-*` response headers.
#[derive(Debug, Clone)]
pub struct RateLimitSnapshot {
    /// Request quota per window (`X-RateLimit-Limit`).
    pub limit: u32,
    /// Remaining requests in the current window (`X-RateLimit-Remaining`).
    pub remaining: u32,
    /// Optional reset timestamp (`X-RateLimit-Reset` or `Retry-After`).
    pub reset_at: Option<Timestamp>,
}

impl RateLimitSnapshot {
    /// Convert to Suyori's Protobuf [`RateLimitBucket`].
    pub fn to_proto(&self) -> RateLimitBucket {
        RateLimitBucket {
            bucket_name: RATE_LIMIT_BUCKET_NAME.to_owned(),
            limit: self.limit,
            remaining: self.remaining,
            reset_at: self
                .reset_at
                .clone()
                .map(MessageField::some)
                .unwrap_or_else(MessageField::none),
            ..Default::default()
        }
    }
}

/// Errors raised while communicating with AniList GraphQL or OAuth endpoints.
#[derive(Debug, Error)]
pub enum AniListError {
    /// Caller supplied invalid input.
    #[error("invalid AniList request parameter: {0}")]
    InvalidArgument(String),

    /// Missing or invalid authentication context.
    #[error("AniList authentication required or rejected: {0}")]
    Unauthenticated(String),

    /// Required plugin configuration is missing (e.g., OAuth client ID/secret).
    #[error("AniList plugin precondition not met: {0}")]
    FailedPrecondition(String),

    /// Upstream AniList rate limit exceeded (HTTP 429).
    #[error("AniList rate limit exceeded: {0}")]
    RateLimited(String),

    /// Upstream HTTP or GraphQL execution error.
    #[error("AniList upstream error: {0}")]
    Upstream(String),
}

#[derive(Debug, Serialize)]
struct GraphQlRequest<'a> {
    query: &'a str,
    variables: Value,
}

#[derive(Debug, Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlErrorEntry>,
}

#[derive(Debug, Deserialize)]
struct GraphQlErrorEntry {
    message: String,
    #[serde(default)]
    status: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FuzzyDate {
    year: Option<i32>,
    month: Option<u8>,
    day: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct ViewerQueryData {
    #[serde(rename = "Viewer")]
    viewer: Option<ViewerNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewerNode {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct LatestListQueryData {
    #[serde(rename = "Viewer", default)]
    viewer: Option<ViewerNode>,
    #[serde(rename = "Page")]
    page: Option<MediaListPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaListPage {
    #[serde(default)]
    media_list: Vec<MediaListTimestampNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaListTimestampNode {
    updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct CollectionQueryData {
    #[serde(rename = "MediaListCollection")]
    collection: Option<MediaListCollectionNode>,
}

#[derive(Debug, Deserialize)]
struct MediaListCollectionNode {
    #[serde(default)]
    lists: Vec<MediaListGroupNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaListGroupNode {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    is_custom_list: bool,
    #[serde(default)]
    entries: Vec<AniListEntryNode>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AniListEntryNode {
    id: i64,
    media_id: i64,
    status: Option<String>,
    #[serde(default)]
    progress: Option<u32>,
    #[serde(default)]
    repeat: Option<u32>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    updated_at: Option<i64>,
    #[serde(default)]
    started_at: Option<FuzzyDate>,
    #[serde(default)]
    completed_at: Option<FuzzyDate>,
    #[serde(default)]
    custom_lists: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct SaveEntryMutationData {
    #[serde(rename = "SaveMediaListEntry")]
    saved: Option<AniListEntryNode>,
}

#[derive(Debug, Deserialize)]
struct LookupEntryQueryData {
    #[serde(rename = "MediaList")]
    entry: Option<EntryIdNode>,
}

#[derive(Debug, Deserialize)]
struct EntryIdNode {
    id: i64,
}

#[derive(Debug, Deserialize)]
struct DeleteEntryMutationData {
    #[serde(rename = "DeleteMediaListEntry")]
    deleted: Option<DeletedResult>,
}

#[derive(Debug, Deserialize)]
struct DeletedResult {
    deleted: bool,
}

/// AniList OAuth token response payload.
#[derive(Debug, Deserialize)]
pub struct AniListOAuthTokenResponse {
    /// Bearer access token issued by AniList.
    pub access_token: String,
    /// Optional refresh token.
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Optional lifetime in seconds.
    #[serde(default)]
    pub expires_in: Option<u64>,
}

/// Execute an AniList GraphQL request, updating the shared rate-limit snapshot from response headers.
pub async fn execute_graphql<T: for<'de> Deserialize<'de>>(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: Option<&str>,
    query: &str,
    variables: Value,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<T, AniListError> {
    let mut req = client
        .post(graphql_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&GraphQlRequest { query, variables });

    if let Some(token) = access_token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }

    let response = req
        .send()
        .await
        .map_err(|err| AniListError::Upstream(format!("GraphQL request failed: {err}")))?;

    if let Some(snapshot) = parse_rate_limit_headers(response.headers()) {
        let mut guard = rate_limit.write().await;
        *guard = Some(snapshot);
    }

    let status = response.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(AniListError::Unauthenticated(format!(
            "AniList rejected credentials (HTTP {})",
            status.as_u16()
        )));
    }
    if status.as_u16() == 429 {
        return Err(AniListError::RateLimited(
            "AniList GraphQL API returned HTTP 429 Too Many Requests".into(),
        ));
    }
    if !status.is_success() {
        return Err(AniListError::Upstream(format!(
            "AniList GraphQL returned HTTP {}",
            status.as_u16()
        )));
    }

    let envelope: GraphQlEnvelope<T> = response
        .json()
        .await
        .map_err(|err| AniListError::Upstream(format!("invalid AniList GraphQL JSON: {err}")))?;

    if !envelope.errors.is_empty() {
        if envelope
            .errors
            .iter()
            .any(|e| matches!(e.status, Some(401 | 403)))
        {
            return Err(AniListError::Unauthenticated(
                envelope.errors[0].message.clone(),
            ));
        }
        let messages: Vec<String> = envelope.errors.into_iter().map(|e| e.message).collect();
        return Err(AniListError::Upstream(messages.join("; ")));
    }

    envelope.data.ok_or_else(|| {
        AniListError::Upstream("AniList GraphQL response contained null data".into())
    })
}

/// Lightweight health ping verifying GraphQL endpoint reachability.
pub async fn ping_graphql(
    client: &reqwest::Client,
    graphql_url: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(), AniListError> {
    let _data: Value = execute_graphql(
        client,
        graphql_url,
        None,
        "query HealthPing { __typename }",
        json!({}),
        rate_limit,
    )
    .await?;
    Ok(())
}

/// Fetch the authenticated viewer's numeric ID, username, and last `updatedAt` timestamp.
pub async fn fetch_viewer(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(i64, Option<String>, Option<i64>), AniListError> {
    const QUERY: &str = "query ViewerInfo { Viewer { id name updatedAt } }";
    let data: ViewerQueryData = execute_graphql(
        client,
        graphql_url,
        Some(access_token),
        QUERY,
        json!({}),
        rate_limit,
    )
    .await?;

    let viewer = data.viewer.ok_or_else(|| {
        AniListError::Unauthenticated("AniList Viewer query returned no authenticated user".into())
    })?;
    Ok((viewer.id, viewer.name, viewer.updated_at))
}

/// Query AniList `Viewer { updatedAt }` and latest `MediaList` `updatedAt` for activity watermarking.
pub async fn fetch_activity_watermark(
    client: &reqwest::Client,
    graphql_url: &str,
    account_handle: &str,
    access_token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<i64, AniListError> {
    let token_opt = (!access_token.trim().is_empty()).then_some(access_token);
    let handle = account_handle.trim();

    let (user_id_opt, user_name_opt, viewer_updated_at) = if handle.is_empty() {
        let token = token_opt.ok_or_else(|| {
            AniListError::Unauthenticated(
                "either access_token or account_handle is required".into(),
            )
        })?;
        let (id, _, updated_at) = fetch_viewer(client, graphql_url, token, rate_limit).await?;
        (Some(id), None, updated_at)
    } else if let Ok(numeric_id) = handle.parse::<i64>() {
        (Some(numeric_id), None, None)
    } else {
        (None, Some(handle.to_owned()), None)
    };

    let query = if token_opt.is_some() && viewer_updated_at.is_none() {
        r#"query ActivityWatermark($userId: Int, $userName: String) {
            Viewer { id updatedAt }
            Page(page: 1, perPage: 1) {
                mediaList(userId: $userId, userName: $userName, type: ANIME, sort: UPDATED_TIME_DESC) {
                    updatedAt
                }
            }
        }"#
    } else {
        r#"query ActivityWatermark($userId: Int, $userName: String) {
            Page(page: 1, perPage: 1) {
                mediaList(userId: $userId, userName: $userName, type: ANIME, sort: UPDATED_TIME_DESC) {
                    updatedAt
                }
            }
        }"#
    };

    let mut vars = serde_json::Map::new();
    if let Some(uid) = user_id_opt {
        vars.insert("userId".to_owned(), json!(uid));
    }
    if let Some(uname) = user_name_opt {
        vars.insert("userName".to_owned(), json!(uname));
    }

    let data: LatestListQueryData = execute_graphql(
        client,
        graphql_url,
        token_opt,
        query,
        Value::Object(vars),
        rate_limit,
    )
    .await?;

    let mut watermark = viewer_updated_at.unwrap_or(0);
    if let Some(v_ts) = data.viewer.and_then(|v| v.updated_at) {
        watermark = watermark.max(v_ts);
    }
    if let Some(page) = data.page {
        for item in page.media_list {
            if let Some(ts) = item.updated_at {
                watermark = watermark.max(ts);
            }
        }
    }

    Ok(watermark)
}

/// Fetch all Anime `MediaListCollection` entries for an AniList user and map to [`RemoteLibraryEntry`].
pub async fn fetch_media_list_collection(
    client: &reqwest::Client,
    graphql_url: &str,
    account_handle: &str,
    access_token: &str,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<(Vec<RemoteLibraryEntry>, i64), AniListError> {
    let token_opt = (!access_token.trim().is_empty()).then_some(access_token);
    let handle = account_handle.trim();

    let mut vars = serde_json::Map::new();
    if handle.is_empty() {
        let token = token_opt.ok_or_else(|| {
            AniListError::Unauthenticated(
                "either access_token or account_handle is required".into(),
            )
        })?;
        let (uid, _, _) = fetch_viewer(client, graphql_url, token, rate_limit).await?;
        vars.insert("userId".to_owned(), json!(uid));
    } else if let Ok(uid) = handle.parse::<i64>() {
        vars.insert("userId".to_owned(), json!(uid));
    } else {
        vars.insert("userName".to_owned(), json!(handle));
    }

    const QUERY: &str = r#"query AnimeLibrary($userId: Int, $userName: String) {
        MediaListCollection(userId: $userId, userName: $userName, type: ANIME, forceSingleCompletedList: false) {
            lists {
                name
                isCustomList
                entries {
                    id
                    mediaId
                    status
                    progress
                    repeat
                    score(format: POINT_100)
                    notes
                    private
                    updatedAt
                    startedAt { year month day }
                    completedAt { year month day }
                    customLists(asArray: true)
                }
            }
        }
    }"#;

    let data: CollectionQueryData = execute_graphql(
        client,
        graphql_url,
        token_opt,
        QUERY,
        Value::Object(vars),
        rate_limit,
    )
    .await?;

    let Some(collection) = data.collection else {
        return Ok((Vec::new(), 0));
    };

    let mut merged_by_media: BTreeMap<i64, (AniListEntryNode, BTreeSet<String>)> = BTreeMap::new();
    let mut max_updated_at: i64 = 0;

    for list in collection.lists {
        let list_custom_name = if list.is_custom_list {
            list.name.filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        for entry in list.entries {
            if let Some(ts) = entry.updated_at {
                max_updated_at = max_updated_at.max(ts);
            }
            let entry_custom = extract_custom_lists(entry.custom_lists.as_ref());

            let (_, custom_set) = merged_by_media
                .entry(entry.media_id)
                .or_insert_with(|| (entry.clone(), BTreeSet::new()));

            if let Some(ref name) = list_custom_name {
                custom_set.insert(name.clone());
            }
            for name in entry_custom {
                custom_set.insert(name);
            }
        }
    }

    let entries = merged_by_media
        .into_values()
        .map(|(node, custom_lists)| map_entry_to_proto(&node, custom_lists.into_iter().collect()))
        .collect();

    Ok((entries, max_updated_at))
}

/// Upsert a single library entry using AniList's `SaveMediaListEntry` GraphQL mutation.
pub async fn save_media_list_entry(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
    entry: &RemoteLibraryEntry,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<RemoteLibraryEntry, AniListError> {
    if access_token.trim().is_empty() {
        return Err(AniListError::Unauthenticated(
            "access_token is required for UpsertRemoteEntries".into(),
        ));
    }

    let ext = entry.external_id.as_option().ok_or_else(|| {
        AniListError::InvalidArgument("RemoteLibraryEntry missing external_id".into())
    })?;
    let media_id: i64 = ext.value.trim().parse().map_err(|_| {
        AniListError::InvalidArgument(format!("non-numeric AniList media_id `{}`", ext.value))
    })?;

    let status_enum = match entry.status {
        EnumValue::Known(s) => s,
        EnumValue::Unknown(_) => {
            return Err(AniListError::InvalidArgument(
                "unknown watch status enum".into(),
            ));
        }
    };
    let anilist_status = watch_status_to_anilist(status_enum).ok_or_else(|| {
        AniListError::InvalidArgument("watch status must not be UNSPECIFIED".into())
    })?;

    let mut vars = serde_json::Map::new();
    vars.insert("mediaId".to_owned(), json!(media_id));
    vars.insert("status".to_owned(), json!(anilist_status));
    vars.insert("progress".to_owned(), json!(entry.progress_count));
    vars.insert("repeat".to_owned(), json!(entry.rewatch_count));
    vars.insert("private".to_owned(), json!(entry.is_private));
    if !entry.notes.is_empty() {
        vars.insert("notes".to_owned(), json!(entry.notes));
    }
    if let Some(score) = entry.score_normalized {
        vars.insert("scoreRaw".to_owned(), json!(score.min(100)));
    }
    if !entry.custom_lists.is_empty() {
        vars.insert("customLists".to_owned(), json!(entry.custom_lists));
    }
    if let Some(started) = entry
        .started_at
        .as_option()
        .and_then(timestamp_to_fuzzy_date)
    {
        vars.insert("startedAt".to_owned(), json!(started));
    }
    if let Some(completed) = entry
        .completed_at
        .as_option()
        .and_then(timestamp_to_fuzzy_date)
    {
        vars.insert("completedAt".to_owned(), json!(completed));
    }

    const MUTATION: &str = r#"mutation SaveEntry(
        $mediaId: Int,
        $status: MediaListStatus,
        $scoreRaw: Int,
        $progress: Int,
        $repeat: Int,
        $private: Boolean,
        $notes: String,
        $customLists: [String],
        $startedAt: FuzzyDateInput,
        $completedAt: FuzzyDateInput
    ) {
        SaveMediaListEntry(
            mediaId: $mediaId,
            status: $status,
            scoreRaw: $scoreRaw,
            progress: $progress,
            repeat: $repeat,
            private: $private,
            notes: $notes,
            customLists: $customLists,
            startedAt: $startedAt,
            completedAt: $completedAt
        ) {
            id
            mediaId
            status
            progress
            repeat
            score(format: POINT_100)
            notes
            private
            updatedAt
            startedAt { year month day }
            completedAt { year month day }
            customLists(asArray: true)
        }
    }"#;

    let data: SaveEntryMutationData = execute_graphql(
        client,
        graphql_url,
        Some(access_token),
        MUTATION,
        Value::Object(vars),
        rate_limit,
    )
    .await?;

    let saved = data.saved.ok_or_else(|| {
        AniListError::Upstream("SaveMediaListEntry mutation returned empty entry".into())
    })?;
    let custom_lists = extract_custom_lists(saved.custom_lists.as_ref());
    Ok(map_entry_to_proto(&saved, custom_lists))
}

/// Delete a remote AniList library entry by `ExternalId` (resolving `MediaList.id` when given a media ID).
pub async fn delete_media_list_entry(
    client: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
    viewer_id: Option<i64>,
    external_id: &ExternalId,
    rate_limit: &RwLock<Option<RateLimitSnapshot>>,
) -> Result<bool, AniListError> {
    if access_token.trim().is_empty() {
        return Err(AniListError::Unauthenticated(
            "access_token is required for DeleteRemoteEntries".into(),
        ));
    }

    let numeric_val: i64 = external_id.value.trim().parse().map_err(|_| {
        AniListError::InvalidArgument(format!("non-numeric AniList ID `{}`", external_id.value))
    })?;

    let entry_id = if external_id.provider.eq_ignore_ascii_case("anilist_entry") {
        numeric_val
    } else {
        let uid = match viewer_id {
            Some(id) => id,
            None => {
                fetch_viewer(client, graphql_url, access_token, rate_limit)
                    .await?
                    .0
            }
        };
        const LOOKUP: &str = r#"query LookupEntry($userId: Int, $mediaId: Int) {
            MediaList(userId: $userId, mediaId: $mediaId) { id }
        }"#;
        let data: LookupEntryQueryData = execute_graphql(
            client,
            graphql_url,
            Some(access_token),
            LOOKUP,
            json!({ "userId": uid, "mediaId": numeric_val }),
            rate_limit,
        )
        .await?;
        let Some(node) = data.entry else {
            return Ok(false);
        };
        node.id
    };

    const MUTATION: &str = r#"mutation DeleteEntry($id: Int) {
        DeleteMediaListEntry(id: $id) { deleted }
    }"#;
    let data: DeleteEntryMutationData = execute_graphql(
        client,
        graphql_url,
        Some(access_token),
        MUTATION,
        json!({ "id": entry_id }),
        rate_limit,
    )
    .await?;

    Ok(data.deleted.is_some_and(|d| d.deleted))
}

/// Build an AniList OAuth 2.0 authorization URL.
pub fn build_oauth_authorize_url(
    config: &AniListLibraryConfig,
    redirect_uri: &str,
    state: &str,
) -> Result<String, AniListError> {
    let client_id = config
        .oauth_client_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            AniListError::FailedPrecondition(
                "ANILIST_CLIENT_ID must be configured for OAuth linking".into(),
            )
        })?;
    if redirect_uri.trim().is_empty() {
        return Err(AniListError::InvalidArgument(
            "redirect_uri must not be empty".into(),
        ));
    }

    let mut url = Url::parse(&config.oauth_authorize_url).map_err(|err| {
        AniListError::FailedPrecondition(format!("invalid oauth_authorize_url: {err}"))
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("response_type", "code");
        if !state.trim().is_empty() {
            pairs.append_pair("state", state);
        }
    }
    Ok(url.into())
}

/// Exchange an AniList OAuth 2.0 authorization code for an access token.
pub async fn exchange_oauth_code(
    client: &reqwest::Client,
    config: &AniListLibraryConfig,
    code: &str,
    redirect_uri: &str,
) -> Result<AniListOAuthTokenResponse, AniListError> {
    let client_id = config
        .oauth_client_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            AniListError::FailedPrecondition(
                "ANILIST_CLIENT_ID must be configured for OAuth token exchange".into(),
            )
        })?;
    let client_secret = config.oauth_client_secret.as_ref().ok_or_else(|| {
        AniListError::FailedPrecondition(
            "ANILIST_CLIENT_SECRET_FILE must be configured for OAuth token exchange".into(),
        )
    })?;
    if code.trim().is_empty() {
        return Err(AniListError::InvalidArgument(
            "code must not be empty".into(),
        ));
    }
    if redirect_uri.trim().is_empty() {
        return Err(AniListError::InvalidArgument(
            "redirect_uri must not be empty".into(),
        ));
    }

    let response = client
        .post(&config.oauth_token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&json!({
            "grant_type": "authorization_code",
            "client_id": client_id,
            "client_secret": client_secret.expose(),
            "redirect_uri": redirect_uri,
            "code": code,
        }))
        .send()
        .await
        .map_err(|err| {
            AniListError::Upstream(format!("AniList OAuth token exchange failed: {err}"))
        })?;

    let status = response.status();
    if status.as_u16() == 400 || status.as_u16() == 401 {
        return Err(AniListError::Unauthenticated(format!(
            "AniList OAuth token exchange rejected (HTTP {})",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(AniListError::Upstream(format!(
            "AniList OAuth token endpoint returned HTTP {}",
            status.as_u16()
        )));
    }

    response
        .json::<AniListOAuthTokenResponse>()
        .await
        .map_err(|err| AniListError::Upstream(format!("invalid AniList OAuth token JSON: {err}")))
}

/// Map an AniList `MediaListStatus` string into Suyori's canonical [`WatchStatus`].
pub fn anilist_status_to_watch_status(status: Option<&str>) -> WatchStatus {
    match status.unwrap_or_default() {
        "CURRENT" => WatchStatus::WATCH_STATUS_WATCHING,
        "REPEATING" => WatchStatus::WATCH_STATUS_REWATCHING,
        "PAUSED" => WatchStatus::WATCH_STATUS_PAUSED,
        "COMPLETED" => WatchStatus::WATCH_STATUS_COMPLETED,
        "PLANNING" => WatchStatus::WATCH_STATUS_PLAN_TO_WATCH,
        "DROPPED" => WatchStatus::WATCH_STATUS_DROPPED,
        _ => WatchStatus::WATCH_STATUS_UNSPECIFIED,
    }
}

/// Map Suyori's canonical [`WatchStatus`] into AniList's `MediaListStatus` string.
pub fn watch_status_to_anilist(status: WatchStatus) -> Option<&'static str> {
    match status {
        WatchStatus::WATCH_STATUS_WATCHING => Some("CURRENT"),
        WatchStatus::WATCH_STATUS_REWATCHING => Some("REPEATING"),
        WatchStatus::WATCH_STATUS_PAUSED => Some("PAUSED"),
        WatchStatus::WATCH_STATUS_COMPLETED => Some("COMPLETED"),
        WatchStatus::WATCH_STATUS_PLAN_TO_WATCH => Some("PLANNING"),
        WatchStatus::WATCH_STATUS_DROPPED => Some("DROPPED"),
        WatchStatus::WATCH_STATUS_UNSPECIFIED => None,
    }
}

/// Convert an optional `expires_in` delta into a UTC Protobuf `Timestamp`.
pub fn expires_at_from_delta(expires_in: Option<u64>) -> Option<Timestamp> {
    let delta = expires_in?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Some(Timestamp {
        seconds: i64::try_from(now.saturating_add(delta)).unwrap_or(i64::MAX),
        nanos: 0,
        ..Default::default()
    })
}

fn map_entry_to_proto(node: &AniListEntryNode, custom_lists: Vec<String>) -> RemoteLibraryEntry {
    let score_normalized = node.score.and_then(|raw| {
        if raw > 0.0 {
            let rounded = raw.round();
            if (0.0..=100.0).contains(&rounded) {
                Some(rounded as u32)
            } else {
                Some(100)
            }
        } else {
            None
        }
    });

    let started_at = node.started_at.as_ref().and_then(fuzzy_date_to_timestamp);
    let completed_at = node.completed_at.as_ref().and_then(fuzzy_date_to_timestamp);
    let updated_at = node
        .updated_at
        .filter(|&ts| ts > 0)
        .map(|seconds| Timestamp {
            seconds,
            nanos: 0,
            ..Default::default()
        });

    RemoteLibraryEntry {
        external_id: MessageField::some(ExternalId {
            provider: ANILIST_PROVIDER.to_owned(),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            value: node.media_id.to_string(),
            confidence: 1.0,
            source_plugin_id: PLUGIN_ID.to_owned(),
            ..Default::default()
        }),
        status: EnumValue::from(anilist_status_to_watch_status(node.status.as_deref())),
        progress_count: node.progress.unwrap_or(0),
        watched_episodes: Vec::new(),
        rewatch_count: node.repeat.unwrap_or(0),
        score_normalized,
        started_at: started_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        completed_at: completed_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        updated_at: updated_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        notes: node.notes.clone().unwrap_or_default(),
        is_private: node.private.unwrap_or(false),
        custom_lists,
        remote_entry_id: node.id.to_string(),
        ..Default::default()
    }
}

fn extract_custom_lists(raw: Option<&Value>) -> Vec<String> {
    let mut names = Vec::new();
    match raw {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(obj) = item.as_object()
                    && obj.get("enabled").and_then(Value::as_bool).unwrap_or(false)
                    && let Some(name) = obj.get("name").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    names.push(name.to_owned());
                } else if let Some(name) = item.as_str()
                    && !name.trim().is_empty()
                {
                    names.push(name.to_owned());
                }
            }
        }
        Some(Value::Object(map)) => {
            for (name, enabled) in map {
                if enabled.as_bool().unwrap_or(false) && !name.trim().is_empty() {
                    names.push(name.clone());
                }
            }
        }
        _ => {}
    }
    names
}

fn fuzzy_date_to_timestamp(fuzzy: &FuzzyDate) -> Option<Timestamp> {
    let year = fuzzy.year?;
    let month_num = fuzzy.month.unwrap_or(1);
    let day = fuzzy.day.unwrap_or(1);
    let month = Month::try_from(month_num).ok()?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let dt = date.midnight().assume_utc();
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: 0,
        ..Default::default()
    })
}

fn timestamp_to_fuzzy_date(ts: &Timestamp) -> Option<FuzzyDate> {
    let dt = OffsetDateTime::from_unix_timestamp(ts.seconds).ok()?;
    Some(FuzzyDate {
        year: Some(dt.year()),
        month: Some(u8::from(dt.month())),
        day: Some(dt.day()),
    })
}

fn parse_rate_limit_headers(headers: &reqwest::header::HeaderMap) -> Option<RateLimitSnapshot> {
    let limit = header_u32(headers, "x-ratelimit-limit")?;
    let remaining = header_u32(headers, "x-ratelimit-remaining").unwrap_or(0);

    let reset_at = if let Some(epoch_secs) = header_i64(headers, "x-ratelimit-reset") {
        Some(Timestamp {
            seconds: epoch_secs,
            nanos: 0,
            ..Default::default()
        })
    } else if let Some(retry_after) = header_u64(headers, "retry-after") {
        expires_at_from_delta(Some(retry_after))
    } else {
        None
    };

    Some(RateLimitSnapshot {
        limit,
        remaining,
        reset_at,
    })
}

fn header_u32(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u32> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn header_u64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn header_i64(headers: &reqwest::header::HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}
