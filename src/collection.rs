//! Read an authenticated collection and validate it before authorizing deletion diffs.
use crate::client::{COLLECTION_PER_CHUNK, MAX_COLLECTION_CHUNKS, fetch_viewer};
use crate::graphql::{
    AniListEntryNode, AniListError, CollectionQueryData, GraphQlContext, MediaListCollectionNode,
    execute_graphql,
};
use crate::mapper::{extract_custom_lists, map_entry_to_proto};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use suyori_contracts::suyori::plugin::v1::RemoteLibraryEntry;

// At this boundary the API can silently omit older entries.
// https://docs.anilist.co/guide/graphql/queries/media-list
const COLLECTION_LIMIT: usize = 11_000;

/// Fetch all Anime list groups for the linked account, including custom-only entries.
/// An absent or inconsistent page cannot be interpreted as a successful empty snapshot.
pub async fn fetch_media_list_collection(
    ctx: &GraphQlContext<'_>,
    account_handle: &str,
) -> Result<(Vec<RemoteLibraryEntry>, i64), AniListError> {
    let (id, name, _) = fetch_viewer(ctx).await?;
    let target = account_handle.trim();
    if id <= 0
        || (!target.is_empty()
            && target != id.to_string()
            && !name
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case(target)))
    {
        return Err(AniListError::Unauthenticated(
            "AniList viewer does not match linked account".into(),
        ));
    }

    const QUERY: &str = r#"query AnimeLibrary($userId: Int!, $chunk: Int, $perChunk: Int) {
        MediaListCollection(
            userId: $userId,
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

    let mut snapshot = Snapshot::default();
    for chunk in 1..=MAX_COLLECTION_CHUNKS {
        let vars = json!({"userId": id, "chunk": chunk, "perChunk": COLLECTION_PER_CHUNK});
        let data: CollectionQueryData = execute_graphql(ctx, QUERY, vars).await?;
        let collection = data
            .collection
            .ok_or_else(|| invalid("missing collection"))?;
        let more = collection.has_next_chunk;
        snapshot.append(collection, chunk)?;
        if !more {
            return snapshot.finish();
        }
    }
    Err(invalid("too many chunks"))
}

fn invalid(reason: &str) -> AniListError {
    AniListError::Upstream(format!("incomplete AniList snapshot: {reason}"))
}

#[derive(Default)]
struct Snapshot {
    by_media: BTreeMap<i64, (AniListEntryNode, BTreeSet<String>)>,
    by_entry: BTreeMap<i64, i64>,
    groups: BTreeSet<(i64, Option<String>)>,
    watermark: i64,
}

impl Snapshot {
    fn append(
        &mut self,
        collection: MediaListCollectionNode,
        chunk: u32,
    ) -> Result<(), AniListError> {
        let initial_count = self.groups.len();
        for list in collection.lists {
            let group = if list.is_custom_list {
                Some(
                    list.name
                        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
                        .ok_or_else(|| invalid("unnamed custom list"))?,
                )
            } else {
                None
            };
            for entry in list.entries {
                if self
                    .by_entry
                    .insert(entry.id, entry.media_id)
                    .is_some_and(|prior| prior != entry.media_id)
                {
                    return Err(invalid("entry appears under multiple media IDs"));
                }
                if !self.groups.insert((entry.id, group.clone())) {
                    return Err(invalid("repeated list membership"));
                }
                self.watermark = self.watermark.max(entry.updated_at);
                let custom = extract_custom_lists(entry.custom_lists.as_ref())?;
                let names = match self.by_media.entry(entry.media_id) {
                    std::collections::btree_map::Entry::Occupied(slot) => {
                        if slot.get().0 != entry {
                            return Err(invalid("entry changed during collection read"));
                        }
                        &mut slot.into_mut().1
                    }
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        &mut slot.insert((entry, BTreeSet::new())).1
                    }
                };
                if let Some(name) = &group {
                    names.insert(name.clone());
                }
                names.extend(custom);
            }
        }
        if self.by_media.len() >= COLLECTION_LIMIT {
            return Err(AniListError::FailedPrecondition(
                "AniList collection reached its 11000-entry visibility limit".into(),
            ));
        }
        if initial_count == self.groups.len() && (chunk > 1 || collection.has_next_chunk) {
            return Err(invalid("chunk made no progress"));
        }
        Ok(())
    }

    fn finish(self) -> Result<(Vec<RemoteLibraryEntry>, i64), AniListError> {
        let entries = self
            .by_media
            .into_values()
            .map(|(node, lists)| map_entry_to_proto(&node, lists.into_iter().collect()))
            .collect::<Result<_, _>>()?;
        Ok((entries, self.watermark))
    }
}

#[cfg(test)]
mod tests;
