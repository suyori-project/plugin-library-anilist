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

/// Build GraphQL variables for `SaveMediaListEntry`, honoring explicit clear flags.
pub(crate) fn build_save_entry_variables(
    entry: &RemoteLibraryEntry,
) -> Result<Map<String, Value>, AniListError> {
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
) -> RemoteLibraryEntry {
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

pub(crate) fn extract_custom_lists(raw: Option<&Value>) -> Vec<String> {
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
