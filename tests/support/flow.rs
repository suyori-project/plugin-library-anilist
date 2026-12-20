//! End-to-end library service contract against the loopback provider.
use super::*;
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
    let planning = delta
        .upserted
        .iter()
        .find(|e| e.remote_entry_id == "9003")
        .unwrap();
    assert!(planning.clear_notes && planning.clear_score && planning.clear_custom_lists);
    assert!(!repeating.clear_custom_lists && !repeating.clear_notes && !repeating.clear_score);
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
    let cleared = &upsert_resp.saved[1];
    assert!(cleared.clear_score && cleared.clear_custom_lists && cleared.clear_notes);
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
