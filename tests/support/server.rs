//! HTTP fixture for the GraphQL queries and OAuth exchange.
use super::*;
#[derive(Clone)]
pub(super) struct MockAniListState {
    expected_client_secret: String,
    pub(super) saved_mutations: Arc<Mutex<Vec<Value>>>,
    pub(super) deleted_ids: Arc<Mutex<Vec<i64>>>,
    pub(super) collection_requests: Arc<Mutex<Vec<(u64, u64)>>>,
    large_collection: bool,
    pub(super) force_429_retry_after: Arc<Mutex<Option<u64>>>,
}

pub(super) async fn spawn_mock_anilist(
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
