//! Integration tests for `suyori-plugin-library-anilist` against loopback mock AniList servers.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::post;
use axum::{Json, Router as AxumRouter};
use http::Uri;
use serde_json::{Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::Timestamp;
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, ErrorCode, Protocol};
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, ExchangeTrackerOAuthRequest, GetActivityWatermarkRequest,
    GetLibraryCapabilitiesRequest, GetRateLimitStatusRequest, LibraryPluginServiceClient,
    ListRemoteDeltaRequest, ListRemoteEntriesRequest, PluginServiceClient, RemoteLibraryEntry,
    StartTrackerOAuthRequest, TrackerAuthContext, UpsertRemoteEntriesRequest,
};
use suyori_plugin_library_anilist::{AniListLibraryConfig, build_axum_router, build_router};
use suyori_plugin_sdk::bind_axum;
use suyori_plugin_sdk::conformance::{assert_plugin_conformance, assert_plugin_conformance_tcp};
use time::{Date, Month};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone)]
struct MockAniListState {
    expected_client_secret: String,
    saved_mutations: Arc<Mutex<Vec<Value>>>,
    deleted_ids: Arc<Mutex<Vec<i64>>>,
    collection_requests: Arc<Mutex<Vec<(u64, u64)>>>,
    large_collection: bool,
    force_429_retry_after: Arc<Mutex<Option<u64>>>,
}

async fn spawn_mock_anilist(
    expected_client_secret: &str,
    large_collection: bool,
) -> (String, MockAniListState, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock AniList");
    let addr = listener.local_addr().expect("read local addr");
    let base_url = format!("http://{addr}");

    let state = MockAniListState {
        expected_client_secret: expected_client_secret.to_owned(),
        saved_mutations: Arc::new(Mutex::new(Vec::new())),
        deleted_ids: Arc::new(Mutex::new(Vec::new())),
        collection_requests: Arc::new(Mutex::new(Vec::new())),
        large_collection,
        force_429_retry_after: Arc::new(Mutex::new(None)),
    };

    let app = AxumRouter::new()
        .route("/graphql", post(mock_graphql))
        .route("/oauth/token", post(mock_oauth_token))
        .with_state(state.clone());

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (base_url, state, handle)
}

async fn mock_graphql(
    State(state): State<MockAniListState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    if let Some(retry_after) = *state.force_429_retry_after.lock().await {
        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(
            "retry-after",
            HeaderValue::from_str(&retry_after.to_string()).expect("valid retry-after"),
        );
        return (
            StatusCode::TOO_MANY_REQUESTS,
            resp_headers,
            Json(json!({ "errors": [{ "message": "Too Many Requests.", "status": 429 }] })),
        );
    }

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert("x-ratelimit-limit", HeaderValue::from_static("90"));
    resp_headers.insert("x-ratelimit-remaining", HeaderValue::from_static("73"));
    resp_headers.insert("x-ratelimit-reset", HeaderValue::from_static("1800000060"));

    let query = body
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let variables = body.get("variables").cloned().unwrap_or_else(|| json!({}));

    if query.contains("__typename") {
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({ "data": { "__typename": "Query" } })),
        );
    }

    if query.contains("ViewerInfo") {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if auth != "Bearer anilist-token-ok" {
            return (
                StatusCode::UNAUTHORIZED,
                resp_headers,
                Json(json!({ "errors": [{ "message": "Invalid token", "status": 401 }] })),
            );
        }
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Viewer": {
                        "id": 42,
                        "name": "suyori_tester",
                        "updatedAt": 1700000100
                    }
                }
            })),
        );
    }

    if query.contains("ActivityWatermark") {
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "Viewer": { "id": 42, "updatedAt": 1700000100 },
                    "Page": {
                        "mediaList": [{ "updatedAt": 1700000900 }]
                    }
                }
            })),
        );
    }

    if query.contains("MediaListCollection") {
        let chunk = variables.get("chunk").and_then(Value::as_u64).unwrap_or(1);
        let per_chunk = variables
            .get("perChunk")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        state
            .collection_requests
            .lock()
            .await
            .push((chunk, per_chunk));

        if state.large_collection {
            return (
                StatusCode::OK,
                resp_headers,
                Json(large_collection_chunk(chunk)),
            );
        }

        return (
            StatusCode::OK,
            resp_headers,
            Json(default_collection_chunk(chunk)),
        );
    }

    if query.contains("SaveMediaListEntry") {
        state.saved_mutations.lock().await.push(variables.clone());
        let custom_lists_resp = variables
            .get("customLists")
            .and_then(Value::as_array)
            .map(|arr| {
                Value::Array(
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|name| json!({ "name": name, "enabled": true }))
                        .collect(),
                )
            })
            .unwrap_or_else(|| json!([]));

        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "SaveMediaListEntry": {
                        "id": 9100,
                        "mediaId": variables["mediaId"],
                        "status": variables["status"],
                        "progress": variables["progress"],
                        "repeat": variables["repeat"],
                        "score": variables.get("scoreRaw").cloned().unwrap_or(json!(0)),
                        "notes": variables.get("notes").cloned().unwrap_or(json!("")),
                        "private": variables.get("private").cloned().unwrap_or(json!(false)),
                        "updatedAt": 1700001200,
                        "startedAt": variables.get("startedAt").cloned().unwrap_or(Value::Null),
                        "completedAt": variables.get("completedAt").cloned().unwrap_or(Value::Null),
                        "customLists": custom_lists_resp
                    }
                }
            })),
        );
    }

    if query.contains("LookupEntry") {
        let media_id = variables["mediaId"].as_i64().unwrap_or(0);
        if media_id == 404_001 {
            return (
                StatusCode::NOT_FOUND,
                resp_headers,
                Json(json!({ "errors": [{ "message": "Not Found.", "status": 404 }] })),
            );
        }
        let entry_id = if media_id == 154587 { 9001 } else { 9099 };
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "MediaList": { "id": entry_id }
                }
            })),
        );
    }

    if query.contains("DeleteMediaListEntry") {
        let id = variables["id"].as_i64().unwrap_or(0);
        if id == 404_002 {
            return (
                StatusCode::NOT_FOUND,
                resp_headers,
                Json(json!({ "errors": [{ "message": "Not Found.", "status": 404 }] })),
            );
        }
        if id == 404_003 {
            return (
                StatusCode::OK,
                resp_headers,
                Json(json!({
                    "data": { "DeleteMediaListEntry": null },
                    "errors": [{ "message": "Not Found", "status": 404 }]
                })),
            );
        }
        state.deleted_ids.lock().await.push(id);
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "DeleteMediaListEntry": { "deleted": true }
                }
            })),
        );
    }

    (
        StatusCode::BAD_REQUEST,
        resp_headers,
        Json(json!({ "errors": [{ "message": "Unhandled mock GraphQL query" }] })),
    )
}

fn default_collection_chunk(chunk: u64) -> Value {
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

fn large_collection_chunk(chunk: u64) -> Value {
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

async fn mock_oauth_token(
    State(state): State<MockAniListState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if body.get("client_secret").and_then(Value::as_str)
        != Some(state.expected_client_secret.as_str())
        || body.get("code").and_then(Value::as_str) != Some("anilist-code-ok")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_grant" })),
        );
    }

    (
        StatusCode::OK,
        Json(json!({
            "token_type": "Bearer",
            "expires_in": 31536000,
            "access_token": "anilist-token-ok"
        })),
    )
}

fn write_temp_secret(name: &str, value: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!(
        "suyori-lib-anilist-test-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("secret");
    std::fs::write(&path, format!("{value}\n")).expect("write temp secret");
    let uri = format!("file://{}", path.display());
    (dir, uri)
}

fn utc_date_ts(year: i32, month: Month, day: u8) -> Timestamp {
    let dt = Date::from_calendar_date(year, month, day)
        .expect("valid calendar date")
        .midnight()
        .assume_utc();
    Timestamp {
        seconds: dt.unix_timestamp(),
        nanos: 0,
        ..Default::default()
    }
}

#[tokio::test]
async fn plugin_conformance_passes_in_memory_and_over_axum_tcp() {
    let (base_url, _state, handle) = spawn_mock_anilist("anilist-oauth-val", false).await;
    let config = AniListLibraryConfig::default().with_graphql_url(format!("{base_url}/graphql"));

    assert_plugin_conformance(build_router(config.clone()))
        .await
        .expect("in-memory plugin conformance must pass");

    let bound = bind_axum(
        "127.0.0.1:0".parse().expect("loopback addr"),
        build_axum_router(config),
    )
    .await
    .expect("bind axum plugin server");
    let addr = bound.local_addr();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let srv_handle = tokio::spawn(async move {
        let _ = bound
            .serve_until(async move {
                let _ = rx.await;
            })
            .await;
    });

    assert_plugin_conformance_tcp(addr)
        .await
        .expect("axum TCP conformance must pass");

    let healthz = reqwest::get(format!("http://{addr}/healthz"))
        .await
        .expect("GET /healthz");
    assert_eq!(healthz.status(), reqwest::StatusCode::OK);
    let body: Value = healthz.json().await.expect("healthz json");
    assert_eq!(body["state"], "healthy");

    let _ = tx.send(());
    let _ = srv_handle.await;
    handle.abort();
}

#[tokio::test]
async fn library_sync_capabilities_pull_delta_push_delete_oauth_and_ratelimits_work() {
    let (base_url, state, handle) = spawn_mock_anilist("anilist-oauth-val", false).await;
    let (dir, secret_uri) = write_temp_secret("oauth", "anilist-oauth-val");

    let config = AniListLibraryConfig::default()
        .with_graphql_url(format!("{base_url}/graphql"))
        .with_oauth_endpoints(
            format!("{base_url}/oauth/authorize"),
            format!("{base_url}/oauth/token"),
        )
        .with_oauth_client_id("98765")
        .with_oauth_client_secret_file(&secret_uri)
        .expect("read oauth secret");

    assert!(!format!("{config:?}").contains("anilist-oauth-val"));

    let router = build_router(config);
    let svc = ConnectRpcService::new(router);
    let base_uri: Uri = "http://localhost".parse().expect("valid synthetic URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);

    let lib_client =
        LibraryPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let plugin_client = PluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

    // 1. Capabilities
    let caps = lib_client
        .get_library_capabilities(GetLibraryCapabilitiesRequest::default())
        .await
        .expect("capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("capabilities present");
    assert_eq!(
        caps.supported_domains,
        vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)]
    );
    assert_eq!(caps.supported_statuses.len(), 6);
    assert!(caps.supports_pull && caps.supports_push && caps.supports_delete);
    assert_eq!(caps.score_max, 100);

    let auth = TrackerAuthContext {
        account_handle: "suyori_tester".into(),
        access_token: "anilist-token-ok".into(),
        ..Default::default()
    };

    // 2. Activity watermark
    let wm = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(auth.clone()),
            domains: vec![EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME)],
            ..Default::default()
        })
        .await
        .expect("watermark")
        .into_view()
        .to_owned_message();
    assert_eq!(wm.watermark, "1700000900");
    assert!(wm.checked_at.is_set());

    // 3. ListRemoteEntries merges across multiple chunks (chunk 1 + chunk 2)
    let list_resp = lib_client
        .list_remote_entries(ListRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            ..Default::default()
        })
        .await
        .expect("list entries")
        .into_view()
        .to_owned_message();
    assert_eq!(list_resp.entries.len(), 3);
    assert_eq!(list_resp.watermark, "1700000900");
    assert_eq!(
        *state.collection_requests.lock().await,
        vec![(1, 500), (2, 500)]
    );

    let paused = list_resp
        .entries
        .iter()
        .find(|e| {
            e.external_id
                .as_option()
                .is_some_and(|id| id.value == "154587")
        })
        .expect("paused entry present");
    assert_eq!(
        paused.status,
        EnumValue::from(WatchStatus::WATCH_STATUS_PAUSED)
    );
    assert_eq!(paused.score_normalized, Some(92));
    assert!(paused.is_private);
    assert_eq!(paused.custom_lists, vec!["Favorites".to_owned()]);

    let repeating = list_resp
        .entries
        .iter()
        .find(|e| {
            e.external_id
                .as_option()
                .is_some_and(|id| id.value == "5114")
        })
        .expect("repeating entry present");
    assert_eq!(
        repeating.status,
        EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING)
    );
    assert_eq!(repeating.rewatch_count, 2);
    assert_eq!(repeating.custom_lists, vec!["Archival Picks".to_owned()]);

    // 4. ListRemoteDelta signals `is_full_snapshot = true` and returns ALL active entries
    //    (even those updated before `since_cursor`) so core computes remote deletions safely.
    let delta = lib_client
        .list_remote_delta(ListRemoteDeltaRequest {
            auth: MessageField::some(auth.clone()),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            since_cursor: "1700000500".into(),
            ..Default::default()
        })
        .await
        .expect("list delta")
        .into_view()
        .to_owned_message();
    assert!(delta.is_full_snapshot);
    assert!(delta.next_page_token.is_empty());
    assert!(delta.deleted.is_empty());
    assert_eq!(delta.upserted.len(), 3);
    assert_eq!(delta.next_cursor, "1700000900");

    // 5. UpsertRemoteEntries: normal update + explicit clear_score/clear_notes/clear_custom_lists + dates
    let started = utc_date_ts(2024, Month::March, 15);
    let completed = utc_date_ts(2024, Month::June, 20);
    let upsert_resp = lib_client
        .upsert_remote_entries(UpsertRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            entries: vec![
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "154587".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_anilist".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING),
                    progress_count: 14,
                    rewatch_count: 1,
                    score_normalized: Some(95),
                    notes: "Resumed".into(),
                    is_private: false,
                    started_at: MessageField::some(started.clone()),
                    completed_at: MessageField::some(completed.clone()),
                    ..Default::default()
                },
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "5114".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_anilist".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_COMPLETED),
                    progress_count: 64,
                    clear_score: true,
                    clear_notes: true,
                    clear_custom_lists: true,
                    ..Default::default()
                },
                RemoteLibraryEntry {
                    external_id: MessageField::some(ExternalId {
                        provider: "anilist".into(),
                        domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                        value: "16498".into(),
                        confidence: 1.0,
                        source_plugin_id: "library_anilist".into(),
                        ..Default::default()
                    }),
                    status: EnumValue::from(WatchStatus::WATCH_STATUS_WATCHING),
                    progress_count: 5,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("upsert")
        .into_view()
        .to_owned_message();
    assert!(upsert_resp.failed_external_ids.is_empty());
    assert_eq!(upsert_resp.saved.len(), 3);
    assert_eq!(upsert_resp.saved[0].score_normalized, Some(95));
    assert_eq!(
        upsert_resp.saved[0]
            .started_at
            .as_option()
            .map(|t| t.seconds),
        Some(started.seconds)
    );
    assert_eq!(
        upsert_resp.saved[0]
            .completed_at
            .as_option()
            .map(|t| t.seconds),
        Some(completed.seconds)
    );
    assert_eq!(upsert_resp.saved[1].score_normalized, None);
    assert!(upsert_resp.saved[1].notes.is_empty());
    assert!(upsert_resp.saved[1].custom_lists.is_empty());

    let recorded = state.saved_mutations.lock().await;
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0]["status"], "REPEATING");
    assert_eq!(recorded[0]["scoreRaw"], 95);
    assert_eq!(
        recorded[0]["startedAt"],
        json!({ "year": 2024, "month": 3, "day": 15 })
    );
    assert_eq!(
        recorded[0]["completedAt"],
        json!({ "year": 2024, "month": 6, "day": 20 })
    );
    assert_eq!(recorded[1]["scoreRaw"], 0);
    assert_eq!(recorded[1]["notes"], "");
    assert_eq!(recorded[1]["customLists"], json!([]));
    assert!(recorded[2].get("scoreRaw").is_none());
    assert!(recorded[2].get("notes").is_none());
    assert!(recorded[2].get("customLists").is_none());
    drop(recorded);

    // 6. DeleteRemoteEntries: idempotent HTTP 404 & GraphQL Not Found without aborting batch
    let del_resp = lib_client
        .delete_remote_entries(DeleteRemoteEntriesRequest {
            auth: MessageField::some(auth),
            external_ids: vec![
                ExternalId {
                    provider: "anilist".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "154587".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_anilist".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "anilist".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "404001".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_anilist".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "anilist_entry".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "404002".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_anilist".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "anilist_entry".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "404003".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_anilist".into(),
                    ..Default::default()
                },
                ExternalId {
                    provider: "anilist_entry".into(),
                    domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                    value: "9002".into(),
                    confidence: 1.0,
                    source_plugin_id: "library_anilist".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .await
        .expect("idempotent delete batch")
        .into_view()
        .to_owned_message();
    assert_eq!(
        del_resp.deleted_external_ids,
        vec!["154587", "404001", "404002", "404003", "9002"]
    );
    assert_eq!(*state.deleted_ids.lock().await, vec![9001, 9002]);

    // 7. OAuth Start & Exchange
    let start_oauth = lib_client
        .start_tracker_o_auth(StartTrackerOAuthRequest {
            redirect_uri: "https://suyori.example.invalid/oauth/anilist".into(),
            state: "oauth-state-1".into(),
            ..Default::default()
        })
        .await
        .expect("start oauth")
        .into_view()
        .to_owned_message();
    let oauth_url = Url::parse(&start_oauth.authorization_url).expect("valid oauth url");
    let query: HashMap<String, String> = oauth_url.query_pairs().into_owned().collect();
    assert_eq!(query.get("client_id").map(String::as_str), Some("98765"));
    assert_eq!(query.get("response_type").map(String::as_str), Some("code"));

    let exchange = lib_client
        .exchange_tracker_o_auth(ExchangeTrackerOAuthRequest {
            code: "anilist-code-ok".into(),
            redirect_uri: "https://suyori.example.invalid/oauth/anilist".into(),
            ..Default::default()
        })
        .await
        .expect("exchange oauth")
        .into_view()
        .to_owned_message();
    let exchanged_auth = exchange.auth.into_option().expect("auth context");
    assert_eq!(exchanged_auth.access_token, "anilist-token-ok");
    assert_eq!(exchanged_auth.account_handle, "suyori_tester");
    assert!(exchanged_auth.expires_at.is_set());

    // 8. Live X-RateLimit-* reporting via PluginService::GetRateLimitStatus
    let limits = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("get rate limits")
        .into_view()
        .to_owned_message();
    assert_eq!(limits.buckets.len(), 1);
    assert_eq!(limits.buckets[0].bucket_name, "anilist_graphql");
    assert_eq!(limits.buckets[0].limit, 90);
    assert_eq!(limits.buckets[0].remaining, 73);
    assert_eq!(
        limits.buckets[0]
            .reset_at
            .as_option()
            .expect("reset_at")
            .seconds,
        1_800_000_060
    );

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn media_list_collection_paginates_over_500_entries_without_truncation() {
    let (base_url, state, handle) = spawn_mock_anilist("unused", true).await;
    let config = AniListLibraryConfig::default().with_graphql_url(format!("{base_url}/graphql"));

    let svc = ConnectRpcService::new(build_router(config));
    let base_uri: Uri = "http://localhost".parse().expect("valid URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);
    let lib_client = LibraryPluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

    let auth = TrackerAuthContext {
        account_handle: "suyori_tester".into(),
        access_token: "anilist-token-ok".into(),
        ..Default::default()
    };

    let delta = lib_client
        .list_remote_delta(ListRemoteDeltaRequest {
            auth: MessageField::some(auth),
            domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            ..Default::default()
        })
        .await
        .expect("paginated delta")
        .into_view()
        .to_owned_message();

    assert!(delta.is_full_snapshot);
    assert_eq!(delta.upserted.len(), 525);
    assert_eq!(delta.next_cursor, "1700000525");
    assert_eq!(
        *state.collection_requests.lock().await,
        vec![(1, 500), (2, 500)]
    );

    handle.abort();
}

#[tokio::test]
async fn retry_after_only_429_updates_rate_limit_bucket_without_x_ratelimit_limit() {
    let (base_url, state, handle) = spawn_mock_anilist("unused", false).await;
    *state.force_429_retry_after.lock().await = Some(45);

    let config = AniListLibraryConfig::default().with_graphql_url(format!("{base_url}/graphql"));
    let svc = ConnectRpcService::new(build_router(config));
    let base_uri: Uri = "http://localhost".parse().expect("valid URI");
    let client_cfg = ClientConfig::new(base_uri).with_protocol(Protocol::Connect);
    let lib_client =
        LibraryPluginServiceClient::new(ServiceTransport::new(svc.clone()), client_cfg.clone());
    let plugin_client = PluginServiceClient::new(ServiceTransport::new(svc), client_cfg);

    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;

    let err = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(TrackerAuthContext {
                account_handle: "suyori_tester".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect_err("429 must fail with ResourceExhausted");
    assert_eq!(err.code, ErrorCode::ResourceExhausted);

    let limits = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("rate limit status")
        .into_view()
        .to_owned_message();
    assert_eq!(limits.buckets.len(), 1);
    assert_eq!(limits.buckets[0].bucket_name, "anilist_graphql");
    assert_eq!(limits.buckets[0].limit, 0);
    assert_eq!(limits.buckets[0].remaining, 0);
    let reset_secs = limits.buckets[0]
        .reset_at
        .as_option()
        .expect("reset_at populated from Retry-After")
        .seconds;
    assert!(
        reset_secs >= before + 44 && reset_secs <= before + 55,
        "unexpected reset_secs={reset_secs} vs before={before}"
    );

    // After a normal response establishes limit=90, a subsequent Retry-After-only 429
    // preserves limit=90 while recording remaining=0 and updating reset_at.
    *state.force_429_retry_after.lock().await = None;
    let _ = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(TrackerAuthContext {
                account_handle: "suyori_tester".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("normal watermark succeeds");

    *state.force_429_retry_after.lock().await = Some(60);
    let before_second = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let err2 = lib_client
        .get_activity_watermark(GetActivityWatermarkRequest {
            auth: MessageField::some(TrackerAuthContext {
                account_handle: "suyori_tester".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect_err("second 429 must fail with ResourceExhausted");
    assert_eq!(err2.code, ErrorCode::ResourceExhausted);

    let limits2 = plugin_client
        .get_rate_limit_status(GetRateLimitStatusRequest::default())
        .await
        .expect("rate limit status after warm 429")
        .into_view()
        .to_owned_message();
    assert_eq!(limits2.buckets[0].limit, 90);
    assert_eq!(limits2.buckets[0].remaining, 0);
    let reset_secs2 = limits2.buckets[0]
        .reset_at
        .as_option()
        .expect("reset_at populated on warm 429")
        .seconds;
    assert!(
        reset_secs2 >= before_second + 59 && reset_secs2 <= before_second + 70,
        "unexpected reset_secs2={reset_secs2} vs before_second={before_second}"
    );

    handle.abort();
}
