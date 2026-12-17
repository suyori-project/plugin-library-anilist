//! Configuration loading for `suyori-plugin-library-anilist`.

use std::env;
use std::time::Duration;

use suyori_plugin_sdk::{SecretString, read_secret_file};
use thiserror::Error;
use url::Url;

/// Default AniList GraphQL endpoint.
pub const DEFAULT_GRAPHQL_URL: &str = "https://graphql.anilist.co";
/// Default AniList OAuth 2.0 authorization URL.
pub const DEFAULT_OAUTH_AUTHORIZE_URL: &str = "https://anilist.co/api/v2/oauth/authorize";
/// Default AniList OAuth 2.0 token exchange URL.
pub const DEFAULT_OAUTH_TOKEN_URL: &str = "https://anilist.co/api/v2/oauth/token";
/// Default outbound HTTP timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;

/// Environment variable overriding the AniList GraphQL endpoint URL.
pub const ENV_ANILIST_GRAPHQL_URL: &str = "ANILIST_GRAPHQL_URL";
/// Environment variable overriding the AniList OAuth authorization URL.
pub const ENV_ANILIST_OAUTH_AUTHORIZE_URL: &str = "ANILIST_OAUTH_AUTHORIZE_URL";
/// Environment variable overriding the AniList OAuth token URL.
pub const ENV_ANILIST_OAUTH_TOKEN_URL: &str = "ANILIST_OAUTH_TOKEN_URL";
/// Environment variable configuring the AniList OAuth client ID.
pub const ENV_ANILIST_CLIENT_ID: &str = "ANILIST_CLIENT_ID";
/// Environment variable specifying the `file://` path to the AniList OAuth client secret.
pub const ENV_ANILIST_CLIENT_SECRET_FILE: &str = "ANILIST_CLIENT_SECRET_FILE";
/// Environment variable configuring outbound HTTP timeout in milliseconds.
pub const ENV_ANILIST_TIMEOUT_MS: &str = "ANILIST_TIMEOUT_MS";

/// Errors raised while loading or validating [`AniListLibraryConfig`].
#[derive(Debug, Error)]
pub enum AniListLibraryConfigError {
    /// Configured URL is invalid or uses an unsupported scheme.
    #[error("invalid URL for `{field}`: {reason}")]
    InvalidUrl {
        /// Configuration field name.
        field: &'static str,
        /// Safe diagnostic description.
        reason: String,
    },

    /// Failed to read a secret file via `suyori_plugin_sdk::read_secret_file`.
    #[error("secret load failure for `{field}`: {source}")]
    SecretRead {
        /// Configuration field name.
        field: &'static str,
        /// Underlying SDK error (redacted).
        #[source]
        source: suyori_plugin_sdk::SdkError,
    },

    /// Integer environment variable could not be parsed.
    #[error("invalid integer for `{field}`: {reason}")]
    InvalidInteger {
        /// Configuration field name.
        field: &'static str,
        /// Parse failure reason.
        reason: String,
    },
}

/// Runtime configuration for `suyori-plugin-library-anilist`.
#[derive(Debug, Clone)]
pub struct AniListLibraryConfig {
    /// AniList GraphQL endpoint URL.
    pub graphql_url: String,
    /// AniList OAuth 2.0 authorization URL.
    pub oauth_authorize_url: String,
    /// AniList OAuth 2.0 token URL.
    pub oauth_token_url: String,
    /// Optional AniList OAuth client ID.
    pub oauth_client_id: Option<String>,
    /// Optional AniList OAuth client secret loaded from a secret file.
    pub oauth_client_secret: Option<SecretString>,
    /// Outbound HTTP timeout.
    pub request_timeout: Duration,
}

impl Default for AniListLibraryConfig {
    fn default() -> Self {
        Self {
            graphql_url: DEFAULT_GRAPHQL_URL.to_owned(),
            oauth_authorize_url: DEFAULT_OAUTH_AUTHORIZE_URL.to_owned(),
            oauth_token_url: DEFAULT_OAUTH_TOKEN_URL.to_owned(),
            oauth_client_id: None,
            oauth_client_secret: None,
            request_timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl AniListLibraryConfig {
    /// Construct a configuration pointing at a custom GraphQL endpoint (useful for tests).
    pub fn with_graphql_url(mut self, url: impl Into<String>) -> Self {
        self.graphql_url = url.into();
        self
    }

    /// Override OAuth authorize and token endpoints.
    pub fn with_oauth_endpoints(
        mut self,
        authorize_url: impl Into<String>,
        token_url: impl Into<String>,
    ) -> Self {
        self.oauth_authorize_url = authorize_url.into();
        self.oauth_token_url = token_url.into();
        self
    }

    /// Set the AniList OAuth client ID.
    pub fn with_oauth_client_id(mut self, client_id: impl Into<String>) -> Self {
        self.oauth_client_id = Some(client_id.into());
        self
    }

    /// Load the AniList OAuth client secret from a `file://` URI or local path.
    pub fn with_oauth_client_secret_file(
        mut self,
        uri_or_path: &str,
    ) -> Result<Self, AniListLibraryConfigError> {
        let secret = read_secret_file(uri_or_path).map_err(|source| {
            AniListLibraryConfigError::SecretRead {
                field: ENV_ANILIST_CLIENT_SECRET_FILE,
                source,
            }
        })?;
        self.oauth_client_secret = Some(secret);
        Ok(self)
    }

    /// Load configuration from environment variables and `file://` secret paths.
    pub fn from_env() -> Result<Self, AniListLibraryConfigError> {
        let mut cfg = Self::default();

        if let Some(url) = non_empty_env(ENV_ANILIST_GRAPHQL_URL) {
            cfg.graphql_url = url;
        }
        if let Some(url) = non_empty_env(ENV_ANILIST_OAUTH_AUTHORIZE_URL) {
            cfg.oauth_authorize_url = url;
        }
        if let Some(url) = non_empty_env(ENV_ANILIST_OAUTH_TOKEN_URL) {
            cfg.oauth_token_url = url;
        }
        if let Some(client_id) = non_empty_env(ENV_ANILIST_CLIENT_ID) {
            cfg.oauth_client_id = Some(client_id);
        }
        if let Some(secret_path) = non_empty_env(ENV_ANILIST_CLIENT_SECRET_FILE) {
            cfg = cfg.with_oauth_client_secret_file(&secret_path)?;
        }
        if let Some(raw_timeout) = non_empty_env(ENV_ANILIST_TIMEOUT_MS) {
            let ms: u64 =
                raw_timeout
                    .parse()
                    .map_err(|err| AniListLibraryConfigError::InvalidInteger {
                        field: ENV_ANILIST_TIMEOUT_MS,
                        reason: format!("{err}"),
                    })?;
            if ms == 0 {
                return Err(AniListLibraryConfigError::InvalidInteger {
                    field: ENV_ANILIST_TIMEOUT_MS,
                    reason: "must be greater than zero".into(),
                });
            }
            cfg.request_timeout = Duration::from_millis(ms);
        }

        cfg.validate_urls()?;
        Ok(cfg)
    }

    /// Validate all configured endpoint URLs.
    pub fn validate_urls(&self) -> Result<(), AniListLibraryConfigError> {
        validate_http_url(ENV_ANILIST_GRAPHQL_URL, &self.graphql_url)?;
        validate_http_url(ENV_ANILIST_OAUTH_AUTHORIZE_URL, &self.oauth_authorize_url)?;
        validate_http_url(ENV_ANILIST_OAUTH_TOKEN_URL, &self.oauth_token_url)?;
        Ok(())
    }

    /// Extract unique egress host hints for the plugin manifest.
    pub fn egress_hosts(&self) -> Vec<String> {
        let mut hosts = Vec::new();
        for raw in [
            &self.graphql_url,
            &self.oauth_authorize_url,
            &self.oauth_token_url,
        ] {
            if let Ok(parsed) = Url::parse(raw)
                && let Some(host) = parsed.host_str()
                && !hosts.iter().any(|existing| existing == host)
            {
                hosts.push(host.to_owned());
            }
        }
        hosts
    }
}

fn validate_http_url(field: &'static str, raw: &str) -> Result<Url, AniListLibraryConfigError> {
    let parsed = Url::parse(raw).map_err(|err| AniListLibraryConfigError::InvalidUrl {
        field,
        reason: err.to_string(),
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(AniListLibraryConfigError::InvalidUrl {
                field,
                reason: format!("unsupported scheme `{other}`"),
            });
        }
    }
    if parsed.host_str().is_none() {
        return Err(AniListLibraryConfigError::InvalidUrl {
            field,
            reason: "URL must include a host".into(),
        });
    }
    Ok(parsed)
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}
