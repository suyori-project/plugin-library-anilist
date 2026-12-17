//! Integration tests for `suyori-plugin-library-anilist` against a loopback mock AniList server.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::routing::post;
use axum::{Json, Router as AxumRouter};
use http::Uri;
use serde_json::{Value, json};
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, Protocol};
use suyori_contracts::suyori::common::v1::{ExternalId, MediaDomain, WatchStatus};
use suyori_contracts::suyori::plugin::v1::{
    DeleteRemoteEntriesRequest, ExchangeTrackerOAuthRequest, GetActivityWatermarkRequest,
    GetLibraryCapabilitiesRequest, GetRateLimitStatusRequest, LibraryPluginServiceClient,
    ListRemoteDeltaRequest, ListRemoteEntriesRequest, PluginServiceClient, RemoteLibraryEntry,
    StartTrackerOAuthRequest, TrackerAuthContext, UpsertRemoteEntriesRequest,
};
use suyori_plugin_library_anilist::{AniListLibraryConfig, build_router};
use suyori_plugin_sdk::conformance::assert_plugin_conformance;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

#[derive(Clone)]
struct MockAniListState {
    expected_client_secret: String,
    saved_mutations: Arc<Mutex<Vec<Value>>>,
    deleted_ids: Arc<Mutex<Vec<i64>>>,
}

async fn spawn_mock_anilist(
    expected_client_secret: &str,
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
        return (
            StatusCode::OK,
            resp_headers,
            Json(json!({
                "data": {
                    "MediaListCollection": {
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
                                    },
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
            })),
        );
    }

    if query.contains("SaveMediaListEntry") {
        state.saved_mutations.lock().await.push(variables.clone());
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
                        "customLists": []
                    }
                }
            })),
        );
    }

    if query.contains("LookupEntry") {
        let media_id = variables["mediaId"].as_i64().unwrap_or(0);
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

#[tokio::test]
async fn plugin_conformance_passes_against_mock_anilist() {
    let (base_url, _state, handle) = spawn_mock_anilist("anilist-oauth-val").await;
    let config = AniListLibraryConfig::default().with_graphql_url(format!("{base_url}/graphql"));

    assert_plugin_conformance(build_router(config))
        .await
        .expect("plugin conformance must pass");

    handle.abort();
}

#[tokio::test]
async fn library_sync_capabilities_pull_delta_push_delete_oauth_and_ratelimits_work() {
    let (base_url, state, handle) = spawn_mock_anilist("anilist-oauth-val").await;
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
    assert!(
        caps.supported_statuses
            .contains(&EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING))
    );
    assert!(
        caps.supported_statuses
            .contains(&EnumValue::from(WatchStatus::WATCH_STATUS_PAUSED))
    );
    assert!(caps.supports_pull);
    assert!(caps.supports_push);
    assert!(caps.supports_delete);
    assert!(caps.supports_activity_watermark);
    assert!(caps.supports_rewatch_count);
    assert!(caps.supports_notes);
    assert!(caps.supports_custom_lists);
    assert!(caps.supports_private_flag);
    assert!(caps.supports_oauth_linking);
    assert_eq!(caps.score_max, 100);
    assert!((caps.score_step - 1.0).abs() < f32::EPSILON);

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

    // 3. ListRemoteEntries (including PAUSED, REPEATING -> REWATCHING, PLANNING -> PLAN_TO_WATCH)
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
    assert_eq!(
        paused.external_id.as_option().expect("ext id").provider,
        "anilist"
    );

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

    // 4. ListRemoteDelta filters strictly after since_cursor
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
    assert_eq!(delta.upserted.len(), 1);
    assert_eq!(
        delta.upserted[0]
            .external_id
            .as_option()
            .expect("ext")
            .value,
        "5114"
    );
    assert_eq!(delta.next_cursor, "1700000900");

    // 5. UpsertRemoteEntries
    let upsert_resp = lib_client
        .upsert_remote_entries(UpsertRemoteEntriesRequest {
            auth: MessageField::some(auth.clone()),
            entries: vec![RemoteLibraryEntry {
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
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .expect("upsert")
        .into_view()
        .to_owned_message();
    assert!(upsert_resp.failed_external_ids.is_empty());
    assert_eq!(upsert_resp.saved.len(), 1);
    assert_eq!(
        upsert_resp.saved[0].status,
        EnumValue::from(WatchStatus::WATCH_STATUS_REWATCHING)
    );
    assert_eq!(upsert_resp.saved[0].score_normalized, Some(95));
    let recorded = state.saved_mutations.lock().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["status"], "REPEATING");
    assert_eq!(recorded[0]["scoreRaw"], 95);
    drop(recorded);

    // 6. DeleteRemoteEntries
    let del_resp = lib_client
        .delete_remote_entries(DeleteRemoteEntriesRequest {
            auth: MessageField::some(auth),
            external_ids: vec![ExternalId {
                provider: "anilist".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                value: "154587".into(),
                confidence: 1.0,
                source_plugin_id: "library_anilist".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .await
        .expect("delete")
        .into_view()
        .to_owned_message();
    assert_eq!(del_resp.deleted_external_ids, vec!["154587".to_owned()]);
    assert_eq!(*state.deleted_ids.lock().await, vec![9001]);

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
    assert_eq!(
        query.get("state").map(String::as_str),
        Some("oauth-state-1")
    );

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
