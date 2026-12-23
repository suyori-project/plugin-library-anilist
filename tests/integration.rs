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

#[path = "support/flow.rs"]
mod flow;
#[path = "support/pages.rs"]
mod pages;
#[path = "support/server.rs"]
mod server;
use pages::{default_collection_chunk, large_collection_chunk};
use server::spawn_mock_anilist;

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

    let base_uri: Uri = format!("http://{addr}").parse().expect("valid URI");
    let lib_client = LibraryPluginServiceClient::new(
        ServiceTransport::new(ConnectRpcService::new(build_router(
            AniListLibraryConfig::default().with_graphql_url(format!("{base_url}/graphql")),
        ))),
        ClientConfig::new(base_uri).with_protocol(Protocol::Connect),
    );
    let caps = lib_client
        .get_library_capabilities(GetLibraryCapabilitiesRequest::default())
        .await
        .expect("capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("capabilities present");
    assert_eq!(caps.native_id_provider, "anilist");
    assert_eq!(caps.supported_id_providers, vec!["anilist".to_owned()]);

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
