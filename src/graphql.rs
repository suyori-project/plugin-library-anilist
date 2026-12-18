//! AniList GraphQL transport, DTOs, and error mapping.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::RwLock;

use crate::rate_limit::{RateLimitSnapshot, header_retry_after, parse_rate_limit_headers};

/// Provider namespace identifier used in `ExternalId.provider`.
pub const ANILIST_PROVIDER: &str = "anilist";

/// Shared outbound GraphQL execution context.
pub struct GraphQlContext<'a> {
    /// Reusable `reqwest` HTTP client.
    pub client: &'a reqwest::Client,
    /// AniList GraphQL endpoint URL.
    pub graphql_url: &'a str,
    /// Optional AniList bearer access token.
    pub access_token: Option<&'a str>,
    /// Shared rate-limit snapshot updated from response headers.
    pub rate_limit: &'a RwLock<Option<RateLimitSnapshot>>,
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

    /// Requested AniList resource was not found (HTTP 404 or GraphQL Not Found).
    #[error("AniList resource not found: {0}")]
    NotFound(String),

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

/// AniList fuzzy calendar date (`year`/`month`/`day` each nullable).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct FuzzyDate {
    pub(crate) year: Option<i32>,
    pub(crate) month: Option<u8>,
    pub(crate) day: Option<u8>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct ViewerQueryData {
    #[serde(rename = "Viewer")]
    pub(crate) viewer: Option<ViewerNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewerNode {
    pub(crate) id: i64,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct LatestListQueryData {
    #[serde(rename = "Viewer", default)]
    pub(crate) viewer: Option<ViewerNode>,
    #[serde(rename = "Page")]
    pub(crate) page: Option<MediaListPage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaListPage {
    #[serde(default)]
    pub(crate) media_list: Vec<MediaListTimestampNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaListTimestampNode {
    pub(crate) updated_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CollectionQueryData {
    #[serde(rename = "MediaListCollection")]
    pub(crate) collection: Option<MediaListCollectionNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaListCollectionNode {
    #[serde(default)]
    pub(crate) has_next_chunk: bool,
    #[serde(default)]
    pub(crate) lists: Vec<MediaListGroupNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MediaListGroupNode {
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) is_custom_list: bool,
    #[serde(default)]
    pub(crate) entries: Vec<AniListEntryNode>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AniListEntryNode {
    pub(crate) id: i64,
    pub(crate) media_id: i64,
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) progress: Option<u32>,
    #[serde(default)]
    pub(crate) repeat: Option<u32>,
    #[serde(default)]
    pub(crate) score: Option<f64>,
    #[serde(default)]
    pub(crate) notes: Option<String>,
    #[serde(default)]
    pub(crate) private: Option<bool>,
    #[serde(default)]
    pub(crate) updated_at: Option<i64>,
    #[serde(default)]
    pub(crate) started_at: Option<FuzzyDate>,
    #[serde(default)]
    pub(crate) completed_at: Option<FuzzyDate>,
    #[serde(default)]
    pub(crate) custom_lists: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct SaveEntryMutationData {
    #[serde(rename = "SaveMediaListEntry")]
    pub(crate) saved: Option<AniListEntryNode>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct LookupEntryQueryData {
    #[serde(rename = "MediaList")]
    pub(crate) entry: Option<EntryIdNode>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EntryIdNode {
    pub(crate) id: i64,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DeleteEntryMutationData {
    #[serde(rename = "DeleteMediaListEntry")]
    pub(crate) deleted: Option<DeletedResult>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DeletedResult {
    pub(crate) deleted: bool,
}

/// Execute an AniList GraphQL request, updating the shared rate-limit snapshot from headers.
pub async fn execute_graphql<T: for<'de> Deserialize<'de>>(
    ctx: &GraphQlContext<'_>,
    query: &str,
    variables: Value,
) -> Result<T, AniListError> {
    let mut req = ctx
        .client
        .post(ctx.graphql_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&GraphQlRequest { query, variables });

    if let Some(token) = ctx.access_token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.bearer_auth(token);
    }

    let response = req
        .send()
        .await
        .map_err(|err| AniListError::Upstream(format!("GraphQL request failed: {err}")))?;

    let status = response.status();
    let is_rate_limited = status.as_u16() == 429;
    let retry_after = header_retry_after(response.headers());
    {
        let mut guard = ctx.rate_limit.write().await;
        if let Some(snapshot) =
            parse_rate_limit_headers(response.headers(), is_rate_limited, guard.as_ref())
        {
            *guard = Some(snapshot);
        }
    }

    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(AniListError::Unauthenticated(format!(
            "AniList rejected credentials (HTTP {})",
            status.as_u16()
        )));
    }
    if status.as_u16() == 404 {
        return Err(AniListError::NotFound(
            "AniList resource not found (HTTP 404)".into(),
        ));
    }
    if is_rate_limited {
        let detail = match retry_after {
            Some(secs) => format!(
                "AniList GraphQL API returned HTTP 429 Too Many Requests (retry after {secs}s)"
            ),
            None => "AniList GraphQL API returned HTTP 429 Too Many Requests".into(),
        };
        return Err(AniListError::RateLimited(detail));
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
        if let Some(err) = envelope
            .errors
            .iter()
            .find(|e| matches!(e.status, Some(401 | 403)))
        {
            return Err(AniListError::Unauthenticated(err.message.clone()));
        }
        if let Some(err) = envelope.errors.iter().find(|e| e.status == Some(429)) {
            return Err(AniListError::RateLimited(err.message.clone()));
        }
        if let Some(err) = envelope
            .errors
            .iter()
            .find(|e| e.status == Some(404) || e.message.to_ascii_lowercase().contains("not found"))
        {
            return Err(AniListError::NotFound(err.message.clone()));
        }
        let messages: Vec<String> = envelope.errors.into_iter().map(|e| e.message).collect();
        return Err(AniListError::Upstream(messages.join("; ")));
    }

    envelope.data.ok_or_else(|| {
        AniListError::Upstream("AniList GraphQL response contained null data".into())
    })
}
