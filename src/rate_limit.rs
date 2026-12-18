//! Live AniList HTTP rate-limit header tracking (`X-RateLimit-*` and `Retry-After`).

use suyori_contracts::buffa::MessageField;
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::plugin::v1::RateLimitBucket;

use crate::mapper::expires_at_from_delta;

/// Rate-limit bucket identifier reported in `GetRateLimitStatus`.
pub const RATE_LIMIT_BUCKET_NAME: &str = "anilist_graphql";

/// Live AniList HTTP rate-limit snapshot parsed from `X-RateLimit-*` and `Retry-After` headers.
#[derive(Debug, Clone)]
pub struct RateLimitSnapshot {
    /// Request quota per window (`X-RateLimit-Limit`), or `0` when unknown.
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

/// Parse `X-RateLimit-*` and `Retry-After` headers into a [`RateLimitSnapshot`].
///
/// Handles `Retry-After`-only responses (such as HTTP 429 responses without `X-RateLimit-Limit`)
/// by recording `remaining: 0`, preserving any previously known `limit` (or `0`), and computing
/// `reset_at` from `Retry-After` delta seconds.
pub fn parse_rate_limit_headers(
    headers: &reqwest::header::HeaderMap,
    is_rate_limited: bool,
    previous: Option<&RateLimitSnapshot>,
) -> Option<RateLimitSnapshot> {
    let limit_hdr = header_u32(headers, "x-ratelimit-limit");
    let remaining_hdr = header_u32(headers, "x-ratelimit-remaining");
    let reset_hdr = header_i64(headers, "x-ratelimit-reset");
    let retry_after_hdr = header_u64(headers, "retry-after");

    if !is_rate_limited
        && limit_hdr.is_none()
        && remaining_hdr.is_none()
        && reset_hdr.is_none()
        && retry_after_hdr.is_none()
    {
        return None;
    }

    let limit = limit_hdr
        .or_else(|| previous.map(|prev| prev.limit))
        .unwrap_or(0);
    let raw_remaining = if is_rate_limited {
        0
    } else {
        remaining_hdr.unwrap_or(0)
    };
    let remaining = if limit > 0 {
        raw_remaining.min(limit)
    } else {
        raw_remaining
    };

    let reset_at = if let Some(retry_after) =
        retry_after_hdr.filter(|_| is_rate_limited || reset_hdr.is_none())
    {
        expires_at_from_delta(Some(retry_after))
    } else {
        reset_hdr.map(|epoch_secs| Timestamp {
            seconds: epoch_secs,
            nanos: 0,
            ..Default::default()
        })
    };

    Some(RateLimitSnapshot {
        limit,
        remaining,
        reset_at,
    })
}

/// Parse an integer `Retry-After` delta in seconds if present.
pub(crate) fn header_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    header_u64(headers, "retry-after")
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
