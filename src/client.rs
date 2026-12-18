//! High-level AniList GraphQL library operations (watermark, chunked collection, upsert, delete).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use suyori_contracts::suyori::common::v1::ExternalId;
use suyori_contracts::suyori::plugin::v1::RemoteLibraryEntry;

use crate::graphql::{
    AniListEntryNode, AniListError, CollectionQueryData, DeleteEntryMutationData, GraphQlContext,
    LatestListQueryData, LookupEntryQueryData, SaveEntryMutationData, ViewerQueryData,
    execute_graphql,
};
use crate::mapper::{build_save_entry_variables, extract_custom_lists, map_entry_to_proto};

/// AniList maximum entries per `MediaListCollection` chunk.
pub const COLLECTION_PER_CHUNK: u32 = 500;
/// Upper safety bound on `MediaListCollection` chunk iterations (50,000 entries).
pub const MAX_COLLECTION_CHUNKS: u32 = 100;

/// Lightweight health ping verifying GraphQL endpoint reachability.
pub async fn ping_graphql(ctx: &GraphQlContext<'_>) -> Result<(), AniListError> {
    let _data: Value = execute_graphql(ctx, "query HealthPing { __typename }", json!({})).await?;
    Ok(())
}

/// Fetch the authenticated viewer's numeric ID, username, and last `updatedAt` timestamp.
pub async fn fetch_viewer(
    ctx: &GraphQlContext<'_>,
) -> Result<(i64, Option<String>, Option<i64>), AniListError> {
    if ctx
        .access_token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .is_none()
    {
        return Err(AniListError::Unauthenticated(
            "access_token is required for Viewer query".into(),
        ));
    }

    const QUERY: &str = "query ViewerInfo { Viewer { id name updatedAt } }";
    let data: ViewerQueryData = execute_graphql(ctx, QUERY, json!({})).await?;

    let viewer = data.viewer.ok_or_else(|| {
        AniListError::Unauthenticated("AniList Viewer query returned no authenticated user".into())
    })?;
    Ok((viewer.id, viewer.name, viewer.updated_at))
}

/// Query AniList `Viewer { updatedAt }` and latest `MediaList` `updatedAt` for watermarking.
pub async fn fetch_activity_watermark(
    ctx: &GraphQlContext<'_>,
    account_handle: &str,
) -> Result<i64, AniListError> {
    let has_token = ctx
        .access_token
        .map(str::trim)
        .is_some_and(|t| !t.is_empty());
    let (user_id_opt, user_name_opt, viewer_updated_at) =
        resolve_user_target(ctx, account_handle).await?;

    let query = if has_token && viewer_updated_at.is_none() {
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

    let mut vars = Map::new();
    if let Some(uid) = user_id_opt {
        vars.insert("userId".to_owned(), json!(uid));
    }
    if let Some(uname) = user_name_opt {
        vars.insert("userName".to_owned(), json!(uname));
    }

    let data: LatestListQueryData = execute_graphql(ctx, query, Value::Object(vars)).await?;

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

/// Fetch all Anime `MediaListCollection` chunks for an AniList user.
///
/// Paginates `chunk = 1, 2, ...` (`perChunk: 500`) until `hasNextChunk == false` so libraries
/// exceeding AniList's 500-entry chunk limit are returned completely without truncation.
pub async fn fetch_media_list_collection(
    ctx: &GraphQlContext<'_>,
    account_handle: &str,
) -> Result<(Vec<RemoteLibraryEntry>, i64), AniListError> {
    let (user_id_opt, user_name_opt, _) = resolve_user_target(ctx, account_handle).await?;

    const QUERY: &str = r#"query AnimeLibrary($userId: Int, $userName: String, $chunk: Int, $perChunk: Int) {
        MediaListCollection(
            userId: $userId,
            userName: $userName,
            type: ANIME,
            forceSingleCompletedList: false,
            perChunk: $perChunk,
            chunk: $chunk
        ) {
            hasNextChunk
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

    let mut merged_by_media: BTreeMap<i64, (AniListEntryNode, BTreeSet<String>)> = BTreeMap::new();
    let mut max_updated_at: i64 = 0;

    for chunk in 1..=MAX_COLLECTION_CHUNKS {
        let mut vars = Map::new();
        if let Some(uid) = user_id_opt {
            vars.insert("userId".to_owned(), json!(uid));
        }
        if let Some(ref uname) = user_name_opt {
            vars.insert("userName".to_owned(), json!(uname));
        }
        vars.insert("chunk".to_owned(), json!(chunk));
        vars.insert("perChunk".to_owned(), json!(COLLECTION_PER_CHUNK));

        let data: CollectionQueryData = execute_graphql(ctx, QUERY, Value::Object(vars)).await?;
        let Some(collection) = data.collection else {
            break;
        };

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

        if !collection.has_next_chunk {
            let entries = merged_by_media
                .into_values()
                .map(|(node, custom_lists)| {
                    map_entry_to_proto(&node, custom_lists.into_iter().collect())
                })
                .collect();
            return Ok((entries, max_updated_at));
        }
    }

    Err(AniListError::Upstream(format!(
        "AniList MediaListCollection exceeded maximum chunk limit ({MAX_COLLECTION_CHUNKS})"
    )))
}

/// Upsert a single library entry using AniList's `SaveMediaListEntry` GraphQL mutation.
pub async fn save_media_list_entry(
    ctx: &GraphQlContext<'_>,
    entry: &RemoteLibraryEntry,
) -> Result<RemoteLibraryEntry, AniListError> {
    if ctx
        .access_token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .is_none()
    {
        return Err(AniListError::Unauthenticated(
            "access_token is required for UpsertRemoteEntries".into(),
        ));
    }

    let vars = build_save_entry_variables(entry)?;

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

    let data: SaveEntryMutationData = execute_graphql(ctx, MUTATION, Value::Object(vars)).await?;

    let saved = data.saved.ok_or_else(|| {
        AniListError::Upstream("SaveMediaListEntry mutation returned empty entry".into())
    })?;
    let custom_lists = extract_custom_lists(saved.custom_lists.as_ref());
    Ok(map_entry_to_proto(&saved, custom_lists))
}

/// Delete a remote AniList library entry by `ExternalId`, treating HTTP 404 / GraphQL `"Not Found"`
/// as idempotently deleted.
pub async fn delete_media_list_entry(
    ctx: &GraphQlContext<'_>,
    viewer_id: Option<i64>,
    external_id: &ExternalId,
) -> Result<bool, AniListError> {
    if ctx
        .access_token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .is_none()
    {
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
            None => fetch_viewer(ctx).await?.0,
        };
        const LOOKUP: &str = r#"query LookupEntry($userId: Int, $mediaId: Int) {
            MediaList(userId: $userId, mediaId: $mediaId) { id }
        }"#;
        match execute_graphql::<LookupEntryQueryData>(
            ctx,
            LOOKUP,
            json!({ "userId": uid, "mediaId": numeric_val }),
        )
        .await
        {
            Ok(data) => match data.entry {
                Some(node) => node.id,
                None => return Ok(true),
            },
            Err(AniListError::NotFound(_)) => return Ok(true),
            Err(err) => return Err(err),
        }
    };

    const MUTATION: &str = r#"mutation DeleteEntry($id: Int) {
        DeleteMediaListEntry(id: $id) { deleted }
    }"#;
    match execute_graphql::<DeleteEntryMutationData>(ctx, MUTATION, json!({ "id": entry_id })).await
    {
        Ok(data) => Ok(data.deleted.is_some_and(|d| d.deleted)),
        Err(AniListError::NotFound(_)) => Ok(true),
        Err(err) => Err(err),
    }
}

async fn resolve_user_target(
    ctx: &GraphQlContext<'_>,
    account_handle: &str,
) -> Result<(Option<i64>, Option<String>, Option<i64>), AniListError> {
    let handle = account_handle.trim();
    if handle.is_empty() {
        if ctx
            .access_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .is_none()
        {
            return Err(AniListError::Unauthenticated(
                "either access_token or account_handle is required".into(),
            ));
        }
        let (id, _, updated_at) = fetch_viewer(ctx).await?;
        Ok((Some(id), None, updated_at))
    } else if let Ok(numeric_id) = handle.parse::<i64>() {
        Ok((Some(numeric_id), None, None))
    } else {
        Ok((None, Some(handle.to_owned()), None))
    }
}
