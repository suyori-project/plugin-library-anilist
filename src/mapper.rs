//! Protobuf <-> AniList data mappers for library entries, watch statuses, and fuzzy dates.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain, WatchStatus};
use suyori_contracts::suyori::plugin::v1::RemoteLibraryEntry;
use time::{Date, Month, OffsetDateTime};

use crate::graphql::{ANILIST_PROVIDER, AniListEntryNode, AniListError, FuzzyDate};
use crate::service::PLUGIN_ID;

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

/// Convert an optional duration delta in seconds into a UTC Protobuf [`Timestamp`].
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

pub(crate) fn anilist_id(ext: &ExternalId, allow_entry: bool) -> Result<i64, AniListError> {
    if ext.domain != EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)
        || !(ext.provider.eq_ignore_ascii_case(ANILIST_PROVIDER)
            || allow_entry && ext.provider.eq_ignore_ascii_case("anilist_entry"))
    {
        return Err(AniListError::InvalidArgument(
            "expected an AniList anime ID".into(),
        ));
    }
    ext.value
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|v| *v > 0)
        .map(i64::from)
        .ok_or_else(|| AniListError::InvalidArgument("expected a positive AniList ID".into()))
}

/// Build GraphQL variables for `SaveMediaListEntry`, honoring explicit clear flags.
pub(crate) fn build_save_entry_variables(
    entry: &RemoteLibraryEntry,
) -> Result<Map<String, Value>, AniListError> {
    let ext = entry.external_id.as_option().ok_or_else(|| {
        AniListError::InvalidArgument("RemoteLibraryEntry missing external_id".into())
    })?;
    let media_id = anilist_id(ext, false)?;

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

    let mut vars = Map::new();
    vars.insert("mediaId".to_owned(), json!(media_id));
    vars.insert("status".to_owned(), json!(anilist_status));
    vars.insert("progress".to_owned(), json!(entry.progress_count));
    vars.insert("repeat".to_owned(), json!(entry.rewatch_count));
    vars.insert("private".to_owned(), json!(entry.is_private));

    if entry.clear_score {
        vars.insert("scoreRaw".to_owned(), json!(0));
    } else if let Some(score) = entry.score_normalized {
        vars.insert("scoreRaw".to_owned(), json!(score.min(100)));
    }

    if entry.clear_notes {
        vars.insert("notes".to_owned(), json!(""));
    } else if !entry.notes.is_empty() {
        vars.insert("notes".to_owned(), json!(entry.notes));
    }

    if entry.clear_custom_lists {
        vars.insert("customLists".to_owned(), json!([]));
    } else if !entry.custom_lists.is_empty() {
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

    Ok(vars)
}

pub(crate) fn map_entry_to_proto(
    node: &AniListEntryNode,
    custom_lists: Vec<String>,
) -> Result<RemoteLibraryEntry, AniListError> {
    let status = anilist_status_to_watch_status(node.status.as_deref());
    if node.id <= 0
        || node.media_id <= 0
        || status == WatchStatus::WATCH_STATUS_UNSPECIFIED
        || node.updated_at <= 0
    {
        return Err(AniListError::Upstream("incomplete AniList entry".into()));
    }
    if node.score.is_some_and(|v| !(0.0..=100.0).contains(&v)) {
        return Err(AniListError::Upstream("invalid AniList score".into()));
    }
    let score_normalized = node
        .score
        .filter(|v| *v > 0.0)
        .map(|v| v.round().max(1.0) as u32);

    let started_at = node.started_at.as_ref().and_then(fuzzy_date_to_timestamp);
    let completed_at = node.completed_at.as_ref().and_then(fuzzy_date_to_timestamp);
    Ok(RemoteLibraryEntry {
        external_id: MessageField::some(ExternalId {
            provider: ANILIST_PROVIDER.to_owned(),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            value: node.media_id.to_string(),
            confidence: 1.0,
            source_plugin_id: PLUGIN_ID.to_owned(),
            ..Default::default()
        }),
        status: EnumValue::from(status),
        progress_count: node.progress,
        watched_episodes: Vec::new(),
        rewatch_count: node.repeat,
        score_normalized,
        clear_score: node.score == Some(0.0),
        clear_notes: node.notes.as_ref().is_some_and(String::is_empty),
        clear_custom_lists: node.custom_lists.is_some() && custom_lists.is_empty(),
        started_at: started_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        completed_at: completed_at
            .map(MessageField::some)
            .unwrap_or_else(MessageField::none),
        updated_at: MessageField::some(Timestamp {
            seconds: node.updated_at,
            ..Default::default()
        }),
        notes: node.notes.clone().unwrap_or_default(),
        is_private: node.private,
        custom_lists,
        remote_entry_id: node.id.to_string(),
        ..Default::default()
    })
}

pub(crate) fn extract_custom_lists(raw: Option<&Value>) -> Result<Vec<String>, AniListError> {
    let invalid = || AniListError::Upstream("invalid AniList custom lists".into());
    let mut names = std::collections::BTreeSet::new();
    let mut add = |name: &str, enabled: bool| -> Result<(), AniListError> {
        if name.trim().is_empty() || name.len() > 256 {
            return Err(invalid());
        }
        if enabled {
            names.insert(name.to_owned());
        }
        Ok(())
    };
    match raw {
        Some(Value::Array(items)) => {
            for item in items {
                match item {
                    Value::String(name) => add(name, true)?,
                    Value::Object(obj) => add(
                        obj.get("name")
                            .and_then(Value::as_str)
                            .ok_or_else(invalid)?,
                        obj.get("enabled")
                            .and_then(Value::as_bool)
                            .ok_or_else(invalid)?,
                    )?,
                    _ => return Err(invalid()),
                }
            }
        }
        Some(Value::Object(map)) => {
            for (name, enabled) in map {
                add(name, enabled.as_bool().ok_or_else(invalid)?)?;
            }
        }
        None => {}
        _ => return Err(invalid()),
    }
    Ok(names.into_iter().collect())
}

pub(crate) fn fuzzy_date_to_timestamp(fuzzy: &FuzzyDate) -> Option<Timestamp> {
    let year = fuzzy.year.filter(|&y| y > 0)?;
    let month_num = fuzzy.month.filter(|&m| m > 0).unwrap_or(1);
    let day = fuzzy.day.filter(|&d| d > 0).unwrap_or(1);
    let month = Month::try_from(month_num).ok()?;
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let dt = date.midnight().assume_utc();
    Some(Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: 0,
        ..Default::default()
    })
}

pub(crate) fn timestamp_to_fuzzy_date(ts: &Timestamp) -> Option<FuzzyDate> {
    let dt = OffsetDateTime::from_unix_timestamp(ts.seconds).ok()?;
    Some(FuzzyDate {
        year: Some(dt.year()),
        month: Some(u8::from(dt.month())),
        day: Some(dt.day()),
    })
}
