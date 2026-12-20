//! Multi-chunk collections, including entries grouped into more than one list.
use super::*;
pub(super) fn default_collection_chunk(chunk: u64) -> Value {
    if chunk == 1 {
        json!({
            "data": {
                "MediaListCollection": {
                    "hasNextChunk": true,
                    "lists": [
                        {
                            "name": "Watching",
                            "isCustomList": false,
                            "entries": [
                                {
                                    "id": 9001,
                                    "mediaId": 154587,
                                    "status": "PAUSED",
                                    "progress": 12,
                                    "repeat": 0,
                                    "score": 92.0,
                                    "notes": "Taking a short break",
                                    "private": true,
                                    "updatedAt": 1700000500,
                                    "startedAt": { "year": 2024, "month": 1, "day": 15 },
                                    "completedAt": { "year": null, "month": null, "day": null },
                                    "customLists": [{ "name": "Favorites", "enabled": true }]
                                },
                                {
                                    "id": 9002,
                                    "mediaId": 5114,
                                    "status": "REPEATING",
                                    "progress": 20,
                                    "repeat": 2,
                                    "score": 96.0,
                                    "notes": "Third watch",
                                    "private": false,
                                    "updatedAt": 1700000900,
                                    "startedAt": { "year": 2023, "month": 5, "day": 1 },
                                    "completedAt": { "year": 2023, "month": 6, "day": 20 },
                                    "customLists": []
                                }
                            ]
                        }
                    ]
                }
            }
        })
    } else {
        json!({
            "data": {
                "MediaListCollection": {
                    "hasNextChunk": false,
                    "lists": [
                        {
                            "name": "Planning",
                            "isCustomList": false,
                            "entries": [
                                {
                                    "id": 9003,
                                    "mediaId": 16498,
                                    "status": "PLANNING",
                                    "progress": 0,
                                    "repeat": 0,
                                    "score": 0.0,
                                    "notes": null,
                                    "private": false,
                                    "updatedAt": 1700000200,
                                    "startedAt": null,
                                    "completedAt": null,
                                    "customLists": []
                                }
                            ]
                        },
                        {
                            "name": "Archival Picks",
                            "isCustomList": true,
                            "entries": [
                                {
                                    "id": 9002,
                                    "mediaId": 5114,
                                    "status": "REPEATING",
                                    "progress": 20,
                                    "repeat": 2,
                                    "score": 96.0,
                                    "notes": "Third watch",
                                    "private": false,
                                    "updatedAt": 1700000900,
                                    "startedAt": { "year": 2023, "month": 5, "day": 1 },
                                    "completedAt": { "year": 2023, "month": 6, "day": 20 },
                                    "customLists": []
                                }
                            ]
                        }
                    ]
                }
            }
        })
    }
}

pub(super) fn large_collection_chunk(chunk: u64) -> Value {
    let (start, count, has_next) = match chunk {
        1 => (1_i64, 500_i64, true),
        2 => (501_i64, 25_i64, false),
        _ => (0, 0, false),
    };
    let entries: Vec<Value> = (start..start + count)
        .map(|i| {
            json!({
                "id": 10_000 + i,
                "mediaId": i,
                "status": "COMPLETED",
                "progress": 12,
                "repeat": 0,
                "score": 80.0,
                "notes": null,
                "private": false,
                "updatedAt": 1_700_000_000 + i,
                "startedAt": null,
                "completedAt": null,
                "customLists": []
            })
        })
        .collect();

    json!({
        "data": {
            "MediaListCollection": {
                "hasNextChunk": has_next,
                "lists": [
                    {
                        "name": "Completed",
                        "isCustomList": false,
                        "entries": entries
                    }
                ]
            }
        }
    })
}
