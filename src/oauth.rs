//! AniList OAuth 2.0 authorization URL construction and token exchange.

use serde::Deserialize;
use serde_json::json;
use url::Url;

use crate::config::AniListLibraryConfig;
use crate::graphql::AniListError;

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
