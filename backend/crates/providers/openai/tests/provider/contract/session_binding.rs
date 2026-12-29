//! 验证会话主账号偏好、严格绑定、最终请求身份与轮次关联

use super::*;
use gateway_core::engine::policy::AccountScheduleRole;

#[tokio::test]
async fn session_affinity_storage_tolerates_delays_but_rejects_expired_requests_before_sending() {
    for (delay_ms, should_succeed) in [(250, true), (750, false)] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let affinity = Arc::new(MemorySessionAffinity::with_operation_delay(
            Duration::from_millis(delay_ms),
        ));
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/codex/responses"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(
                    format!("event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_scope_capture\",\"status\":\"in_progress\"}}}}\n\n{CAPTURE_COMPLETED_SSE}"),
                    "text/event-stream",
                ),
            )
            .expect(if should_succeed { 1 } else { 0 })
            .mount(&server)
            .await;
        let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());

        // 只推进存储等待的虚拟时间，网络交付恢复真实时钟，避免依赖宿主调度速度
        tokio::time::pause();
        let result = provider
            .execute(
                planned_request("openai", turn_request("delayed-session", "delayed-turn")),
                context("req_affinity_delay", CancellationToken::new()),
            )
            .await;
        tokio::time::resume();

        if should_succeed {
            let mut stream = result.expect("delayed binding and turn association must succeed");
            assert_eq!(
                stream.metadata().provider_account_id().as_str(),
                "acct_subagent_a"
            );
            assert_eq!(affinity.binding_count(), 1);
            assert_eq!(affinity.alias_ttls().len(), 1);
            let mut completed = false;
            while let Some(event) = stream.next().await {
                completed |= event
                    .unwrap()
                    .canonical_facts()
                    .iter()
                    .any(|event| matches!(event, GatewayEvent::Completed(_)));
            }
            assert!(completed, "admitted request must complete through upstream");
        } else {
            let error = result
                .err()
                .expect("expired storage wait must reject the request");
            assert_eq!(
                error.kind(),
                ProviderErrorKind::ProviderInfrastructureUnavailable
            );
            assert_eq!(error.send_state(), UpstreamSendState::NotSent);
            assert!(error.retry_is_prohibited());
            assert_eq!(affinity.binding_count(), 0);
        }
        server.verify().await;
    }
}

#[tokio::test]
async fn cyber_policy_session_exclusion_has_actionable_non_retryable_error() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": {"code":"cyber_policy","type":"invalid_request_error","message":"synthetic policy rejection"}
        })))
        .mount(&server).await;
    let provider = provider_with_affinity_and_base_url(
        &store,
        Arc::new(MemorySessionAffinity::default()),
        server.uri(),
    );
    let request = || planned_request("openai", turn_request("policy-session", "policy-turn"));
    let mut stream = provider
        .clone()
        .execute(
            request(),
            context("req_policy_first", CancellationToken::new()),
        )
        .await
        .unwrap();
    let first_error = loop {
        match stream.next().await {
            Some(Err(error)) => break error,
            Some(Ok(_)) => {}
            None => panic!("upstream rejection must surface"),
        }
    };
    assert_eq!(first_error.upstream_status(), Some(400));
    assert_eq!(
        first_error
            .client_visible_upstream_error()
            .unwrap()
            .message(),
        "synthetic policy rejection"
    );
    assert!(
        first_error
            .error_details()
            .unwrap()
            .contains("synthetic policy rejection")
    );
    let error = provider
        .clone()
        .execute(
            request(),
            context("req_policy_retry", CancellationToken::new()),
        )
        .await
        .err()
        .expect("excluded session must fail before upstream");
    assert_eq!(error.kind(), ProviderErrorKind::SessionPolicyRestricted);
    assert!(error.retry_is_prohibited());
    let visible = error
        .client_visible_upstream_error()
        .expect("actionable client message");
    assert_eq!(visible.code(), Some("cyber_policy"));
    assert_eq!(
        visible.message(),
        "The gateway found no eligible account for this session after an upstream cyber policy rejection."
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    // 可见但不属于固定账号范围的候选不能掩盖会话限制
    create_account(&store, "acct_subagent_b").await;
    let pinned = AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_policy_pinned").unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        )
        .with_request_location(Some(global_request_location())),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        account_policy(),
        AccountAttemptContext::new(
            BTreeSet::new(),
            Some(ProviderAccountId::new("acct_subagent_a").unwrap()),
            None,
        )
        .with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    );
    let error = provider
        .clone()
        .execute(request(), pinned)
        .await
        .err()
        .unwrap();
    assert_eq!(error.kind(), ProviderErrorKind::SessionPolicyRestricted);
    assert!(error.retry_is_prohibited());
    assert_eq!(
        error.client_visible_upstream_error().unwrap().code(),
        Some("cyber_policy")
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    // 其他账号仍可用于该会话时，不能误报全部账号受限
    let available = provider
        .clone()
        .execute(
            request(),
            context("req_policy_available", CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(
        available.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    drop(available);
    // 会话限制不能影响同一密钥的其他会话
    store
        .set_enabled(&ProviderAccountId::new("acct_subagent_b").unwrap(), false)
        .await
        .unwrap();
    drop(
        provider
            .execute(
                planned_request("openai", turn_request("unrelated-session", "other-turn")),
                context("req_other_session", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn chat_session_follows_the_bound_account_and_only_the_root_migrates_on_model_denial() {
    use gateway_core::account::{AccountModelAccess, AccountModelAccessMode};
    use gateway_core::concurrency::ConcurrencyQueuePolicy;

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
        )
        .expect(3)
        .mount(&server)
        .await;
    let store = Arc::new(MemoryAccountStore::default());
    let mut accounts = BTreeMap::new();
    for (id, denied) in [
        ("acct_subagent_a", "model-b"),
        ("acct_subagent_b", "model-a"),
    ] {
        create_account(&store, id).await;
        let access =
            AccountModelAccess::new(AccountModelAccessMode::Denylist, vec![denied.to_owned()])
                .unwrap();
        accounts.insert(
            ProviderAccountId::new(id).unwrap(),
            RuntimeAccount::new(ProviderKind::new("openai").unwrap(), BTreeSet::new())
                .with_model_access(access),
        );
    }
    let scope = Arc::new(FrozenAccountScope::new(
        Arc::new(RuntimeAccountDirectory::new(accounts)),
        ClientRoutingScope::all_accounts(),
    ));
    let provider = provider_with_affinity_and_base_url(&store, Arc::default(), server.uri());
    let policy = account_policy().with_queue(ConcurrencyQueuePolicy {
        max_waiting: 1,
        timeout: Duration::from_millis(50),
    });
    for (thread, model, expected) in [
        ("root", "model-a", Some("acct_subagent_a")),
        ("child", "model-b", None),
        ("root", "model-b", Some("acct_subagent_b")),
        ("child", "shared-model", Some("acct_subagent_b")),
    ] {
        let metadata = json!({"session_id":"root","thread_id":thread}).to_string();
        let payload = ProtocolPayload::json_object(
            gateway_protocol::chat_completions::CHAT_PROTOCOL,
            json!({"model":model,"messages":[{"role":"user","content":"hello"}],"stream":true})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap()
        .with_context(Map::from_iter([("turn_metadata".into(), json!(metadata))]));
        let request = planned_request_for_model(
            "openai",
            Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            model,
        );
        let attempt = context_with_affinity_policy("req_chat_session", scope.clone(), policy)
            .with_transport(AttemptTransport::Fallback);
        let result = provider.clone().execute(request, attempt).await;
        if let Some(expected) = expected {
            let mut stream = result.unwrap();
            assert_eq!(stream.metadata().provider_account_id().as_str(), expected);
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        } else {
            let error = result
                .err()
                .expect("child must wait for the root to migrate");
            assert_eq!(error.kind(), ProviderErrorKind::ConcurrencyQueueTimeout);
            assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        }
    }
    server.verify().await;
}

#[derive(Debug)]
struct ChangeTurnMetadata(&'static [u8]);

impl MiddlewarePlan for ChangeTurnMetadata {
    fn handle(
        &self,
        _context: MiddlewareContext,
        request: MiddlewareRequest,
        next: MiddlewareNext,
    ) -> BoxFuture<'static, Result<MiddlewareResponse, MiddlewareError>> {
        let metadata = self.0;
        Box::pin(async move {
            let protocol = request.protocol().to_owned();
            let mut headers = request.headers().to_vec();
            let body = request.body().clone();
            headers.push(MiddlewareHeader::new(
                "x-codex-turn-metadata",
                Bytes::from_static(metadata),
            ));
            next.run(request.replace_parts(protocol, headers, body, None)?)
                .await
        })
    }
}

#[tokio::test]
async fn final_middleware_session_header_cannot_use_another_sessions_account() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url(&store, affinity, server.uri());
    let request = |session| {
        planned_request(
            "openai",
            Operation::Generate(generate_with_session_context(session, None, None)),
        )
    };
    drop(
        provider
            .clone()
            .execute(
                request("session-a"),
                context("req_seed_a", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    store.set_scheduling("acct_subagent_b", None, AccountWeight::new(100).unwrap());
    drop(
        provider
            .clone()
            .execute(
                request("session-b"),
                context("req_seed_b", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    let error = provider
        .execute(
            request("session-a"),
            context_with_middleware(
                "req_final_identity",
                Arc::new(ChangeTurnMetadata(br#"{"session_id":"session-b"}"#)),
                FastMode::Default,
            ),
        )
        .await
        .err()
        .expect("mismatched owner must fail before send");
    assert!(error.retry_is_prohibited());
    assert!(server.received_requests().await.unwrap().is_empty());
}

pub(super) fn turn_request(session: &str, turn: &str) -> Operation {
    Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", json!({
            "model":"gpt-5.4", "input":"hello",
            "client_metadata":{"x-codex-turn-metadata":json!({"session_id":session,"thread_id":session,"turn_id":turn}).to_string()}
        }).as_object().unwrap().clone()).unwrap()
        .with_context(Map::from_iter([("use_websocket".into(), json!(false))])),
    ))
}

fn image_for_turn(kind: ImageRequestKind, turn: &str) -> Operation {
    Operation::GenerateImage(ImageRequest::from_raw_json(
        kind,
        RawJsonPayload::new(
            "openai",
            Bytes::from_static(br#"{"prompt":"a square","model":"gpt-image-1"}"#),
        )
        .unwrap()
        .with_context(Map::from_iter([("image_turn_id".into(), json!(turn))])),
    ))
}

#[tokio::test]
async fn independent_requests_claim_and_reuse_their_session_account() {
    for source in [
        None,
        Some("memory_consolidation"),
        Some("future_background_task"),
    ] {
        assert_independent_session_can_claim(source).await;
    }
}

async fn assert_independent_session_can_claim(source: Option<&str>) {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(
                format!("event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_scope_capture\",\"status\":\"in_progress\"}}}}\n\n{CAPTURE_COMPLETED_SSE}"),
                "text/event-stream",
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());

    // 独立后台任务无需另一根线程先发请求，预热与正式请求共用自身会话绑定
    for prewarm in [true, false] {
        let metadata = json!({
            "session_id": "independent-session",
            "thread_id": "independent-worker",
            "thread_source": source,
            "request_kind": if prewarm { "prewarm" } else { "turn" },
            "turn_id": "independent-turn"
        });
        let mut body = json!({
            "model": "gpt-5.4",
            "input": "run background task",
            "client_metadata": {
                "session_id": "independent-session",
                "thread_id": "independent-worker",
                "x-openai-subagent": source,
                "x-codex-turn-metadata": metadata.to_string()
            }
        });
        if prewarm {
            body["generate"] = json!(false);
        }
        let payload = ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(Map::from_iter([("use_websocket".into(), json!(prewarm))]));
        let mut stream = timeout(
            Duration::from_secs(1),
            provider.clone().execute(
                planned_request(
                    "openai",
                    Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
                ),
                context(
                    if prewarm {
                        "req_independent_prewarm"
                    } else {
                        "req_independent_turn"
                    },
                    CancellationToken::new(),
                ),
            ),
        )
        .await
        .expect("independent request must not wait for a nonexistent root")
        .expect("independent request obtains an account");
        assert_eq!(
            stream.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
        assert_eq!(affinity.binding_count(), 1);
        if prewarm {
            drop(stream);
            create_account(&store, "acct_subagent_b").await;
            store.set_scheduling("acct_subagent_b", None, AccountWeight::new(100).unwrap());
        } else {
            let mut completed = false;
            while let Some(event) = stream.next().await {
                completed |= event
                    .unwrap()
                    .canonical_facts()
                    .iter()
                    .any(|event| matches!(event, GatewayEvent::Completed(_)));
            }
            assert!(
                completed,
                "independent turn must reach the upstream and complete"
            );
        }
    }
}

#[tokio::test]
async fn concurrent_root_and_child_requests_claim_one_session_account() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    create_account(&store, "acct_subagent_b").await;
    let affinity = Arc::new(MemorySessionAffinity::with_initial_claim_barrier(2));
    let provider = provider_with_affinity(&store, affinity.clone());
    let select = |thread| {
        provider.clone().execute(
            planned_request(
                "openai",
                Operation::Generate(generate_with_session_context(
                    "req_root",
                    Some(thread),
                    Some(if thread == "req_root" {
                        "{}"
                    } else {
                        r#"{"subagent_kind":"thread_spawn"}"#
                    }),
                )),
            ),
            context(thread, CancellationToken::new()),
        )
    };
    let (first, second) = timeout(Duration::from_secs(2), async {
        tokio::join!(select("req_root"), select("req_child"))
    })
    .await
    .expect("concurrent claims settle without waiting for a parent");
    let first = first.unwrap();
    let second = second.unwrap();
    assert_eq!(
        first.metadata().provider_account_id(),
        second.metadata().provider_account_id()
    );
    assert_eq!(affinity.binding_count(), 1);
}

#[tokio::test]
async fn parent_metadata_without_a_session_does_not_invent_a_binding() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity(&store, affinity.clone());
    let generate = GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object(
            "openai",
            json!({
                "model":"gpt-5.4", "input":"hello",
                "client_metadata":{"x-codex-turn-metadata":json!({
                    "thread_id":"child", "parent_thread_id":"parent", "subagent_kind":"thread_spawn"
                }).to_string()}
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .unwrap(),
    );
    let stream = timeout(
        Duration::from_secs(1),
        provider.execute(
            planned_request("openai", Operation::Generate(generate)),
            context("req_no_session", CancellationToken::new()),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    assert_eq!(affinity.binding_count(), 0);
}

#[tokio::test]
async fn final_middleware_child_identity_can_claim_a_missing_binding() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let stream = provider.execute(
        planned_request("openai", generate_operation()),
        context_with_middleware(
            "req_final_child_claim",
            Arc::new(ChangeTurnMetadata(br#"{"session_id":"new-session","thread_id":"child","subagent_kind":"thread_spawn"}"#)),
            FastMode::Default,
        ),
    ).await.expect("final child identity can atomically claim its session");
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    drop(stream);
    // 初始正文的缓存偏好与中间件最终声明的会话分别准入；后续显式会话直接复用后者。
    let claimed = affinity.lookup_keys();
    assert_eq!(claimed.iter().collect::<BTreeSet<_>>().len(), 2);
    let follow = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri())
        .execute(
            planned_request("openai", turn_request("new-session", "next")),
            context("req_final_child_follow", CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(
        follow.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    assert_eq!(affinity.lookup_keys().last(), claimed.last());
    assert_eq!(affinity.binding_count(), 2);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn official_image_turn_uses_current_session_owner_even_after_migration() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "known-turn")),
                context("req_seed_turn", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    store.set_scheduling("acct_subagent_b", None, AccountWeight::new(100).unwrap());
    for expected in ["acct_subagent_a", "acct_subagent_b"] {
        if expected == "acct_subagent_b" {
            let current = store.account("acct_subagent_a").unwrap();
            store.set_enabled(current.id(), false).await.unwrap();
            drop(
                provider
                    .clone()
                    .execute(
                        planned_request("openai", turn_request("root", "next-turn")),
                        context("req_migrate_turn", CancellationToken::new()),
                    )
                    .await
                    .unwrap(),
            );
        }
        for kind in [ImageRequestKind::Generation, ImageRequestKind::Edit] {
            let stream = provider
                .clone()
                .execute(
                    planned_provider_endpoint_request("openai", image_for_turn(kind, "known-turn")),
                    context("req_known_image_turn", CancellationToken::new()),
                )
                .await
                .unwrap();
            assert_eq!(stream.metadata().provider_account_id().as_str(), expected);
        }
        assert_eq!(affinity.binding_count(), 1);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn unknown_image_turn_does_not_infer_a_conversation() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity(&store, affinity.clone());
    drop(
        provider
            .execute(
                planned_provider_endpoint_request(
                    "openai",
                    image_for_turn(ImageRequestKind::Generation, "unknown-turn"),
                ),
                context("req_unknown_image_turn", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    assert_eq!(affinity.binding_count(), 0);
}

#[tokio::test]
async fn child_claims_before_root_and_then_follows_the_bound_account() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    let child = || {
        planned_request(
            "openai",
            Operation::Generate(generate_with_session_context(
                "root",
                Some("child"),
                Some(r#"{"subagent_kind":"thread_spawn"}"#),
            )),
        )
    };
    let stream = timeout(
        Duration::from_secs(1),
        provider.clone().execute(
            child(),
            context("req_child_first", CancellationToken::new()),
        ),
    )
    .await
    .expect("child can claim before the root arrives")
    .unwrap();
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    drop(stream);
    assert_eq!(affinity.binding_count(), 1);
    create_account(&store, "acct_subagent_b").await;
    store.set_scheduling("acct_subagent_b", None, AccountWeight::new(100).unwrap());
    let root = provider
        .clone()
        .execute(
            planned_request("openai", turn_request("root", "root-turn")),
            context("req_root_after_child", CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(
        root.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    drop(root);

    // 子线程可首次认领，但已有绑定后不能因为主账号繁忙而自行迁移
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    let cancel = CancellationToken::new();
    let mut pending = Box::pin(
        provider
            .clone()
            .execute(child(), context("req_child_wait", cancel.clone())),
    );
    assert!(
        timeout(Duration::from_millis(150), pending.as_mut())
            .await
            .is_err()
    );
    cancel.cancel();
    let error = pending.await.err().expect("cancelled child");
    assert_eq!(error.kind(), ProviderErrorKind::Cancelled);
    assert!(error.retry_is_prohibited());
    let mut pending = Box::pin(provider.clone().execute(
        child(),
        context("req_child_wait_again", CancellationToken::new()),
    ));
    assert!(
        timeout(Duration::from_millis(150), pending.as_mut())
            .await
            .is_err()
    );
    let root = provider
        .clone()
        .execute(
            planned_request("openai", turn_request("root", "root-migrate")),
            context("req_root_migrate", CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(
        root.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    drop(root);
    let resumed = timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resumed.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    assert_eq!(affinity.binding_count(), 1);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn descendant_images_wait_for_the_owner_even_when_ordinary_queues_are_disabled() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "root-turn")),
                context("req_seed_root", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    let child_turn = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", json!({"model":"gpt-5.4","input":"child","client_metadata":{"session_id":"root","thread_id":"child","turn_id":"child-turn"}}).as_object().unwrap().clone()).unwrap()
    ));
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", child_turn),
                context("req_seed_child", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    for (kind, turn, explicit_child) in [
        (ImageRequestKind::Generation, "child-turn", false),
        (ImageRequestKind::Edit, "child-turn", false),
        (ImageRequestKind::Generation, "root-turn", true),
        (ImageRequestKind::Edit, "root-turn", true),
    ] {
        let image = if explicit_child {
            Operation::GenerateImage(ImageRequest::from_raw_json(
                kind,
                RawJsonPayload::new(
                    "openai",
                    Bytes::from_static(
                        br#"{"prompt":"a square","model":"gpt-image-1","session_id":"root"}"#,
                    ),
                )
                .unwrap()
                .with_context(Map::from_iter([
                    ("image_turn_id".into(), json!(turn)),
                    (
                        "turn_metadata".into(),
                        json!(json!({"session_id":"root","thread_id":"child"}).to_string()),
                    ),
                ])),
            ))
        } else {
            image_for_turn(kind, turn)
        };
        let mut pending = Box::pin(provider.clone().execute(
            planned_provider_endpoint_request("openai", image),
            context("req_child_image_wait", CancellationToken::new()),
        ));
        assert!(
            timeout(Duration::from_millis(150), pending.as_mut())
                .await
                .is_err()
        );
        assert!(
            leases
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|request| request.account_id().as_str() == "acct_subagent_a")
        );
        assert!(server.received_requests().await.unwrap().is_empty());
        leases.busy_accounts.lock().unwrap().clear();
        let stream = timeout(Duration::from_secs(2), pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stream.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
        drop(stream);
        leases
            .busy_accounts
            .lock()
            .unwrap()
            .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    }
}

#[tokio::test]
async fn strict_child_waits_for_quota_recovery_or_parent_migration() {
    use gateway_core::concurrency::ConcurrencyQueuePolicy;
    let store = Arc::new(MemoryAccountStore::default());
    let primary = "acct_subagent_a";
    let spare = "acct_subagent_b";
    create_account(&store, primary).await;
    store.set_quota_settings(
        primary,
        serde_json::from_value(json!({"codex:18000s": {"limitPercent": 95}})).unwrap(),
    );
    let server = MockServer::start().await;
    let leases = Arc::new(TestLeaseCoordinator::default());
    let (provider, quota) = provider_and_quota_with_affinity_and_base_url_and_leases(
        &store,
        Arc::new(MemorySessionAffinity::default()),
        server.uri(),
        leases.clone(),
        0,
    );
    let observe_usage = async |used: u8| {
        let headers = [
            ("x-codex-primary-used-percent".to_owned(), used.to_string()),
            (
                "x-codex-primary-window-minutes".to_owned(),
                "300".to_owned(),
            ),
        ];
        quota
            .synchronize_passive_rate_limits(
                &store.account(primary).unwrap(),
                &crate::support::quota_header_observations(&headers, SystemTime::now()),
            )
            .await
            .unwrap();
        assert_eq!(store.account(primary).unwrap().quota_paused(), used >= 95);
    };
    let root = |id| {
        provider.clone().execute(
            planned_request("openai", turn_request("root", id)),
            context(id, CancellationToken::new()),
        )
    };
    let child = async |id: &str, timeout| {
        provider
            .clone()
            .execute(
                planned_request(
                    "openai",
                    Operation::Generate(generate_with_session_context("root", Some("child"), None)),
                ),
                context_with_affinity_policy(
                    id,
                    contract_account_scope(),
                    account_policy().with_queue(ConcurrencyQueuePolicy {
                        max_waiting: 1,
                        timeout,
                    }),
                ),
            )
            .await
            .map(|stream| stream.metadata().provider_account_id().clone())
    };
    drop(root("req_seed").await.unwrap());
    create_account(&store, spare).await;
    observe_usage(96).await;
    let error = child("req_timeout", Duration::from_millis(120))
        .await
        .expect_err("the child cannot migrate to the idle account");
    assert_eq!(error.kind(), ProviderErrorKind::ConcurrencyQueueTimeout);
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    assert!(error.retry_is_prohibited());
    assert!(
        gateway_core::error::GatewayError::from_provider(&error)
            .client_message()
            .contains("quota")
    );
    assert_eq!(leases.requests.lock().unwrap().len(), 1);

    let mut waiting = std::pin::pin!(child("req_resume", Duration::from_secs(3)));
    assert!(futures::FutureExt::now_or_never(waiting.as_mut()).is_none());
    let full = child("req_full", Duration::from_secs(1)).await.unwrap_err();
    assert_eq!(full.kind(), ProviderErrorKind::ConcurrencyQueueFull);
    observe_usage(10).await;
    assert_eq!(waiting.await.unwrap().as_str(), primary);

    observe_usage(96).await;
    let mut waiting = std::pin::pin!(child("req_follow", Duration::from_secs(3)));
    assert!(futures::FutureExt::now_or_never(waiting.as_mut()).is_none());
    let migrated = root("req_migrate").await.unwrap();
    assert_eq!(migrated.metadata().provider_account_id().as_str(), spare);
    assert_eq!(waiting.await.unwrap().as_str(), spare);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn child_queue_timeout_does_not_rebind_or_allow_provider_fallback() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "root-turn")),
                context("req_timeout_seed_root", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    let attempt = AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_child_timeout").unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        ),
        NonZeroU32::new(1).unwrap(),
        SystemTime::now() + Duration::from_secs(5),
        account_policy().with_queue(gateway_core::concurrency::ConcurrencyQueuePolicy {
            max_waiting: 1,
            timeout: Duration::from_millis(120),
        }),
        AccountAttemptContext::new(BTreeSet::new(), None, None)
            .with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    );
    let error = provider
        .execute(
            planned_request(
                "openai",
                Operation::Generate(generate_with_session_context("root", Some("child"), None)),
            ),
            attempt,
        )
        .await
        .err()
        .expect("queue timeout");
    assert_eq!(error.kind(), ProviderErrorKind::ConcurrencyQueueTimeout);
    assert_eq!(
        gateway_core::error::GatewayError::from_provider(&error).client_message(),
        "Timed out waiting for available concurrency in the gateway."
    );
    assert!(error.retry_is_prohibited());
    assert_eq!(affinity.binding_count(), 1);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[derive(Debug)]
struct SessionScheduler {
    expected_owner: (bool, AccountScheduleRole),
    decision: gateway_core::engine::policy::AccountScheduleDecision,
}
impl gateway_core::engine::policy::RequestPolicyPlan for SessionScheduler {
    fn route_model(
        &self,
        _: gateway_core::engine::policy::ModelRouteInput,
    ) -> BoxFuture<
        'static,
        Result<
            gateway_core::engine::policy::ModelRouteDecision,
            gateway_core::engine::policy::RequestPolicyFault,
        >,
    > {
        Box::pin(async { Ok(gateway_core::engine::policy::ModelRouteDecision::Unhandled) })
    }
    fn schedule_account(
        &self,
        input: gateway_core::engine::policy::AccountScheduleInput,
    ) -> BoxFuture<
        'static,
        Result<
            gateway_core::engine::policy::AccountScheduleDecision,
            gateway_core::engine::policy::RequestPolicyFault,
        >,
    > {
        for (id, (bound, role)) in [
            ("acct_subagent_a", self.expected_owner),
            ("acct_subagent_b", (false, AccountScheduleRole::Ordinary)),
        ] {
            let candidate = input
                .candidates()
                .iter()
                .find(|candidate| candidate.account_id().as_str() == id)
                .unwrap();
            assert_eq!((candidate.session_bound(), candidate.role()), (bound, role));
        }
        let decision = self.decision.clone();
        Box::pin(async move { Ok(decision) })
    }
}
struct SessionExtensionLease;
impl gateway_core::routing::extensions::ExtensionSetLease for SessionExtensionLease {
    fn is_ready(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn scheduler_distinguishes_session_bindings_from_cache_preferences_and_keeps_native_selection()
 {
    use AccountScheduleRole::{FollowOnly, Ordinary, Preferred};
    use gateway_core::account::AccountAffinity;
    use gateway_core::engine::policy::RequestPolicyContext;
    use gateway_core::routing::extensions::{ExtensionSetId, ExtensionSetReference};
    for (choice, mode, expected_owner) in [
        ("delegate", AccountAffinity::Strict, (true, FollowOnly)),
        ("pick", AccountAffinity::Strict, (true, FollowOnly)),
        ("filter", AccountAffinity::Strict, (true, FollowOnly)),
        ("filter", AccountAffinity::Preferred, (true, Preferred)),
        ("cache", AccountAffinity::Preferred, (false, Preferred)),
        ("new", AccountAffinity::Preferred, (false, Ordinary)),
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let affinity = Arc::new(MemorySessionAffinity::default());
        let leases = Arc::new(TestLeaseCoordinator::default());
        let server = MockServer::start().await;
        let provider = provider_with_affinity_and_base_url_and_leases(
            &store,
            affinity,
            server.uri(),
            leases.clone(),
        );
        let cache_request = || {
            let payload = ProtocolPayload::json_object(
                "openai",
                json!({"prompt_cache_key": "shared", "input": "hello"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
            Operation::Generate(GenerateRequest::from_protocol_payload(payload))
        };
        let seed = if choice == "cache" {
            cache_request()
        } else {
            turn_request("root", "root-turn")
        };
        drop(
            provider
                .clone()
                .execute(
                    planned_request("openai", seed),
                    context("req_plugin_root", CancellationToken::new()),
                )
                .await
                .unwrap(),
        );
        create_account(&store, "acct_subagent_b").await;
        leases
            .busy_accounts
            .lock()
            .unwrap()
            .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
        let id = ModelRequestId::new("req_plugin_child").unwrap();
        let key = ClientApiKeyId::new("key_openai_contract").unwrap();
        let policy = RequestPolicyContext::new(
            Arc::new(SessionScheduler {
                expected_owner,
                decision: match choice {
                    "pick" => gateway_core::engine::policy::AccountScheduleDecision::Pick(
                        ProviderAccountId::new("acct_subagent_b").unwrap(),
                    ),
                    "filter" | "cache" | "new" => {
                        gateway_core::engine::policy::AccountScheduleDecision::DelegateFiltered(
                            BTreeSet::from([ProviderAccountId::new("acct_subagent_a").unwrap()]),
                        )
                    }
                    _ => gateway_core::engine::policy::AccountScheduleDecision::Delegate,
                },
            }),
            ExtensionSetReference::new(
                ExtensionSetId::new("session-choice".into()).unwrap(),
                Arc::new(SessionExtensionLease),
            ),
            id.clone(),
            key.clone(),
            vec![],
        );
        let attempt = AttemptContext::new(
            RequestAttemptContext::new(id, key).with_request_policy(Some(policy)),
            NonZeroU32::new(1).unwrap(),
            SystemTime::now() + Duration::from_secs(5),
            account_policy().with_account_affinity(mode),
            AccountAttemptContext::new(BTreeSet::new(), None, None)
                .with_account_scope(contract_account_scope()),
            None,
            CancellationToken::new(),
        );
        let mut pending = Box::pin(provider.clone().execute(
            planned_request(
                "openai",
                match choice {
                    "cache" => cache_request(),
                    "new" => turn_request("separate-session", "separate-turn"),
                    _ => Operation::Generate(generate_with_session_context(
                        "root",
                        Some("child"),
                        None,
                    )),
                },
            ),
            attempt,
        ));
        if choice == "filter" && mode == AccountAffinity::Strict {
            let error = timeout(Duration::from_secs(2), pending)
                .await
                .unwrap()
                .err()
                .expect("excluded child owner must be terminal");
            assert_eq!(error.kind(), ProviderErrorKind::RequestPolicyDenied);
            assert_eq!(
                error.send_state(),
                gateway_core::upstream::UpstreamSendState::NotSent
            );
        } else if choice != "delegate" {
            let stream = timeout(Duration::from_secs(2), pending)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stream.metadata().provider_account_id().as_str(),
                "acct_subagent_b"
            );
        } else {
            assert!(
                timeout(Duration::from_millis(150), pending.as_mut())
                    .await
                    .is_err()
            );
            leases.busy_accounts.lock().unwrap().clear();
            let stream = timeout(Duration::from_secs(2), pending)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stream.metadata().provider_account_id().as_str(),
                "acct_subagent_a"
            );
        }
    }
}

#[tokio::test]
async fn connection_local_replay_does_not_claim_or_migrate_a_session() {
    use gateway_core::engine::continuation::NativeContinuationScope;

    for existing_binding in [true, false] {
        for scope_from_state in [false, true] {
            for recovery in [
                ContinuationAttempt::ReplayOwner,
                ContinuationAttempt::ReplayAny,
            ] {
                let store = Arc::new(MemoryAccountStore::default());
                create_account(&store, "acct_subagent_a").await;
                let affinity = Arc::new(MemorySessionAffinity::default());
                let leases = Arc::new(TestLeaseCoordinator::default());
                let server = MockServer::start().await;
                let provider = provider_with_affinity_and_base_url_and_leases(
                    &store,
                    affinity.clone(),
                    server.uri(),
                    leases.clone(),
                );
                if existing_binding {
                    drop(
                        provider
                            .clone()
                            .execute(
                                planned_request("openai", turn_request("root", "seed-turn")),
                                context("req_seed_owner", CancellationToken::new()),
                            )
                            .await
                            .unwrap(),
                    );
                }
                create_account(&store, "acct_subagent_b").await;
                let renewals = affinity.renewal_ttls();
                let aliases = affinity.alias_ttls();
                leases.requests.lock().unwrap().clear();

                let provider_kind = ProviderKind::new("openai").unwrap();
                let account = ProviderAccountId::new("acct_subagent_a").unwrap();
                let client = ClientApiKeyId::new("key_openai_contract").unwrap();
                let owner = ProviderAccountStateOwner::new(provider_kind.clone(), account.clone());
                let pin = NativeContinuationPin::new(
                    PreviousResponseId::new("client-previous"),
                    PreviousResponseId::new("upstream-previous"),
                    client.clone(),
                    provider_kind,
                    account.clone(),
                )
                .with_scope(if scope_from_state {
                    NativeContinuationScope::Persisted
                } else {
                    NativeContinuationScope::ConnectionLocal
                });
                // 覆盖 Coordinator 排除旧 owner 后改走 ReplayAny 的入口
                let excluded = if recovery == ContinuationAttempt::ReplayAny {
                    BTreeSet::from([account])
                } else {
                    BTreeSet::new()
                };
                let attempt = AttemptContext::new(
                    RequestAttemptContext::new(
                        ModelRequestId::new("req_invalid_replay").unwrap(),
                        client,
                    ),
                    NonZeroU32::new(2).unwrap(),
                    SystemTime::now() + Duration::from_secs(5),
                    account_policy(),
                    AccountAttemptContext::new(excluded, None, Some(owner))
                        .with_account_scope(contract_account_scope()),
                    Some(ContinuationBinding::Pinned(pin)),
                    CancellationToken::new(),
                )
                .with_continuation_attempt(recovery);
                let mut generate = generate_with_session_context("root", Some("root"), None);
                if scope_from_state {
                    // Provider 保存的状态比通用 pin 更精确，不能只检查 pin 的作用域
                    generate = generate.with_provider_session_state(ProviderSessionState::new(
                        "openai", json!({
                            "account_id":"acct_subagent_a", "conversation_id":"conversation-root",
                            "continuation_scope":"connection_local"
                        }).as_object().unwrap().clone(),
                    ).unwrap());
                }
                let error = provider
                    .clone()
                    .execute(
                        planned_request("openai", Operation::Generate(generate)),
                        attempt,
                    )
                    .await
                    .err()
                    .expect("connection-local replay requires client recovery");
                assert_eq!(
                    error.kind(),
                    ProviderErrorKind::ContinuationRecoveryRequired
                );
                assert_eq!(error.send_state(), UpstreamSendState::NotSent);
                assert_eq!(
                    error.continuation_recovery_disposition(),
                    Some(ContinuationRecoveryDisposition::ClientReplayRequired)
                );
                assert_eq!(
                    affinity.renewal_ttls(),
                    renewals,
                    "rejected replay must not write a binding"
                );
                assert_eq!(affinity.alias_ttls(), aliases);
                assert_eq!(affinity.binding_count(), usize::from(existing_binding));
                assert!(
                    leases.requests.lock().unwrap().is_empty(),
                    "rejected replay must not acquire a lease"
                );
                if existing_binding {
                    let child = provider
                        .clone()
                        .execute(
                            planned_request(
                                "openai",
                                Operation::Generate(generate_with_session_context(
                                    "root",
                                    Some("child"),
                                    None,
                                )),
                            ),
                            context("req_child_after_rejected_replay", CancellationToken::new()),
                        )
                        .await
                        .unwrap();
                    assert_eq!(
                        child.metadata().provider_account_id().as_str(),
                        "acct_subagent_a"
                    );
                }
                assert!(server.received_requests().await.unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn old_native_continuation_cannot_restore_the_pre_migration_account() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity,
        server.uri(),
        leases.clone(),
    );
    let root = || planned_request("openai", turn_request("root", "native-root-turn"));
    drop(
        provider
            .clone()
            .execute(root(), context("req_native_root", CancellationToken::new()))
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    drop(
        provider
            .clone()
            .execute(
                root(),
                context("req_native_migration", CancellationToken::new()),
            )
            .await
            .unwrap(),
    );
    leases.busy_accounts.lock().unwrap().clear();
    let error = provider
        .clone()
        .execute(
            planned_request(
                "openai",
                Operation::Generate(generate_with_session_context("root", Some("child"), None)),
            ),
            pinned_continuation_context(
                "req_old_native_state",
                "acct_subagent_a",
                "resp_old",
                "resp_old",
                1,
                ContinuationAttempt::Native,
            ),
        )
        .await
        .err()
        .expect("old native state requires full replay");
    assert_eq!(
        error.kind(),
        ProviderErrorKind::ContinuationRecoveryRequired
    );
    let stream = provider
        .execute(
            root(),
            context("req_native_still_current", CancellationToken::new()),
        )
        .await
        .unwrap();
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

fn preferred_context(request_id: &str, scope: Arc<FrozenAccountScope>) -> AttemptContext {
    preferred_context_with_ttl(request_id, scope, Duration::from_secs(24 * 3600))
}

fn preferred_context_with_ttl(
    request_id: &str,
    scope: Arc<FrozenAccountScope>,
    ttl: Duration,
) -> AttemptContext {
    context_with_affinity_policy(
        request_id,
        scope,
        account_policy()
            .with_account_affinity(gateway_core::account::AccountAffinity::Preferred)
            .with_session_affinity_ttl(ttl),
    )
}

pub(super) fn context_with_affinity_policy(
    request_id: &str,
    scope: Arc<FrozenAccountScope>,
    policy: gateway_core::account::AccountSelectionPolicy,
) -> AttemptContext {
    affinity_attempt(request_id, scope, policy, None)
}

pub(super) fn affinity_attempt(
    request_id: &str,
    scope: Arc<FrozenAccountScope>,
    policy: gateway_core::account::AccountSelectionPolicy,
    required: Option<ProviderAccountId>,
) -> AttemptContext {
    AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new(request_id).unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        ),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        policy,
        AccountAttemptContext::new(BTreeSet::new(), required, None).with_account_scope(scope),
        None,
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn preferred_session_requests_return_to_primary_after_spillover() {
    use gateway_core::account::{AccountAffinity, SmartSchedulingConfig};
    use gateway_core::concurrency::ConcurrencyQueuePolicy;
    use gateway_core::operation::{
        ProviderHttpHeader, ProviderHttpMethod, ProviderHttpRequest, RawHttpPayload,
    };

    for (mode, max_waiting) in [
        (AccountAffinity::Preferred, 0),
        (AccountAffinity::Preferred, 10),
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let affinity = Arc::new(MemorySessionAffinity::default());
        let leases = Arc::new(TestLeaseCoordinator::default());
        let server = MockServer::start().await;
        let provider = provider_with_affinity_and_base_url_and_leases(
            &store,
            affinity.clone(),
            server.uri(),
            leases.clone(),
        );
        let policy = account_policy()
            .with_account_affinity(mode)
            .with_smart_scheduling(SmartSchedulingConfig::new([1.0; 6]).unwrap())
            .with_queue(ConcurrencyQueuePolicy {
                max_waiting,
                timeout: Duration::from_secs(1),
            });
        let select = |operation| {
            let request = if matches!(operation, Operation::Generate(_)) {
                planned_request("openai", operation)
            } else if matches!(operation, Operation::ProviderHttp(_)) {
                let provider_kind = ProviderKind::new("openai").unwrap();
                let snapshot = RuntimeSnapshot::new(
                    ConfigRevision::new(1).unwrap(),
                    SettingsValues::new(2, "smart", BTreeMap::new(), None, None),
                    vec![provider_kind.clone()],
                    Vec::new(),
                    Vec::new(),
                )
                .unwrap();
                let plan = snapshot
                    .plan_provider_endpoint(
                        &provider_kind,
                        Some(&UpstreamModelId::new("gpt-live-1-codex").unwrap()),
                        &operation,
                        contract_account_scope(),
                        &RoutingContext::default(),
                    )
                    .unwrap();
                ProviderRequest::new(operation, plan.candidates()[0].clone())
            } else {
                planned_provider_endpoint_request("openai", operation)
            };
            provider.clone().execute(
                request,
                context_with_affinity_policy(
                    "req_preferred_session",
                    contract_account_scope(),
                    policy,
                ),
            )
        };
        drop(select(turn_request("root", "shared-turn")).await.unwrap());
        create_account(&store, "acct_subagent_b").await;
        store.set_scheduling("acct_subagent_b", None, AccountWeight::new(100).unwrap());
        // 后备池中另有低权重账号，验证分流继续遵循配置的调度策略
        create_account(&store, "acct_provider_contract").await;
        for operation in [
            turn_request("root", "next-turn"),
            Operation::Generate(generate_with_session_context("root", Some("child"), None)),
            Operation::Generate(generate_with_session_context("root", Some("sibling"), None)),
            image_for_turn(ImageRequestKind::Generation, "shared-turn"),
            image_for_turn(ImageRequestKind::Edit, "shared-turn"),
            Operation::ProviderHttp(
                ProviderHttpRequest::new(
                    "realtime-calls",
                    ProviderHttpMethod::Post,
                    None,
                    vec![
                        ProviderHttpHeader::new("session-id", Bytes::from_static(b"root")),
                        ProviderHttpHeader::new("thread-id", Bytes::from_static(b"live-child")),
                    ],
                    RawHttpPayload::new(
                        "openai",
                        Bytes::from_static(
                            br#"{"sdp":"v=0","session":{"model":"gpt-live-1-codex"}}"#,
                        ),
                    )
                    .unwrap(),
                )
                .unwrap(),
            ),
            Operation::Search(StandaloneSearchRequest::from_raw_json(
                RawJsonPayload::new(
                    "openai",
                    Bytes::from_static(br#"{"id":"root","commands":{"search_query":[]}}"#),
                )
                .unwrap(),
            )),
        ] {
            for busy in [false, true, false] {
                if busy {
                    leases
                        .busy_accounts
                        .lock()
                        .unwrap()
                        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
                } else {
                    leases.busy_accounts.lock().unwrap().clear();
                }
                let stream =
                    tokio::time::timeout(Duration::from_millis(500), select(operation.clone()))
                        .await
                        .expect("an idle fallback must be admitted without waiting for the primary")
                        .unwrap();
                assert_eq!(
                    stream.metadata().provider_account_id().as_str(),
                    if busy {
                        "acct_subagent_b"
                    } else {
                        "acct_subagent_a"
                    }
                );
            }
        }
        assert_eq!(affinity.binding_count(), 1);
    }
}

#[tokio::test]
async fn child_model_mismatch_waits_for_the_parent_or_splits_by_affinity_mode() {
    use gateway_core::account::{AccountModelAccess, AccountModelAccessMode};
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity(&store, affinity.clone());
    let preferred = |scope| {
        context_with_affinity_policy(
            "req_preferred_model",
            scope,
            account_policy()
                .with_account_affinity(gateway_core::account::AccountAffinity::Preferred)
                .with_migrate_session_on_account_loss(false),
        )
    };
    let select = |thread, model: &'static str, attempt| {
        provider.clone().execute(
            planned_request_for_model(
                "openai",
                Operation::Generate(generate_with_session_context("root", Some(thread), None)),
                model,
            ),
            attempt,
        )
    };
    drop(
        select(
            "early-child",
            "gpt-5.4",
            preferred(contract_account_scope()),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        affinity.binding_count(),
        1,
        "the first session request claims the shared primary"
    );
    drop(
        select("root", "gpt-5.4", preferred(contract_account_scope()))
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    let directory = RuntimeAccountDirectory::new(
        [
            ("acct_subagent_a", "gpt-5.4"),
            ("acct_subagent_b", "gpt-5.5"),
        ]
        .into_iter()
        .map(|(id, model)| {
            (
                ProviderAccountId::new(id).unwrap(),
                RuntimeAccount::new(ProviderKind::new("openai").unwrap(), BTreeSet::new())
                    .with_model_access(
                        AccountModelAccess::new(
                            AccountModelAccessMode::Allowlist,
                            vec![model.to_owned()],
                        )
                        .unwrap(),
                    ),
            )
        })
        .collect(),
    );
    let scope = Arc::new(FrozenAccountScope::new(
        Arc::new(directory),
        ClientRoutingScope::all_accounts(),
    ));
    for (scope, reason) in [
        (
            scope.clone(),
            "主对话绑定的账号不支持所选模型，请改用该账号可用的模型。",
        ),
        (
            Arc::new(scope.excluding_account(ProviderAccountId::new("acct_subagent_a").unwrap())),
            "主对话绑定的账号当前不可用，请检查账号状态和密钥分组。",
        ),
    ] {
        let strict = context_with_affinity_policy(
            "req_strict_model",
            scope,
            account_policy()
                .with_migrate_session_on_account_loss(false)
                .with_queue(gateway_core::concurrency::ConcurrencyQueuePolicy {
                    max_waiting: 1,
                    timeout: Duration::from_millis(120),
                }),
        );
        let error = select("model-child", "gpt-5.5", strict)
            .await
            .err()
            .expect("strict child waits for the parent to switch accounts");
        assert_eq!(error.kind(), ProviderErrorKind::ConcurrencyQueueTimeout);
        assert!(error.retry_is_prohibited());
        let gateway = gateway_core::error::GatewayError::from_provider(&error);
        assert_eq!(
            gateway.client_message(),
            format!("{reason}等待切换已超时，请回到主对话处理后再重试。")
        );
        assert!(
            error
                .error_details()
                .unwrap()
                .contains(gateway.client_message())
        );
    }

    let child = select("model-child", "gpt-5.5", preferred(scope.clone()))
        .await
        .unwrap();
    assert_eq!(
        child.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    drop(child);
    assert_eq!(
        select("root", "gpt-5.4", preferred(scope))
            .await
            .unwrap()
            .metadata()
            .provider_account_id()
            .as_str(),
        "acct_subagent_a"
    );
    assert_eq!(affinity.binding_count(), 1);
}

#[tokio::test]
async fn preferred_image_turn_prefers_the_session_primary_and_accepts_matching_root_identity() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity,
        server.uri(),
        leases.clone(),
    );
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "root-turn")),
                preferred_context("req_preferred_root", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
    let child = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", json!({"model":"gpt-5.4","input":"child","client_metadata":{"session_id":"root","thread_id":"child","turn_id":"child-turn"}}).as_object().unwrap().clone()).unwrap()
    ));
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", child),
                preferred_context("req_preferred_child", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    leases.busy_accounts.lock().unwrap().clear();
    for session in [None, Some("root")] {
        let mut body = json!({"prompt":"a square", "model":"gpt-image-1"});
        if let Some(session) = session {
            body["session_id"] = json!(session);
        }
        let image = Operation::GenerateImage(ImageRequest::from_raw_json(
            ImageRequestKind::Generation,
            RawJsonPayload::new("openai", Bytes::from(serde_json::to_vec(&body).unwrap()))
                .unwrap()
                .with_context(Map::from_iter([(
                    "image_turn_id".into(),
                    json!("child-turn"),
                )])),
        ));
        let stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request("openai", image),
                preferred_context("req_preferred_image", contract_account_scope()),
            )
            .await
            .unwrap();
        assert_eq!(
            stream.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
    }
    // 轮次只关联会话身份，模式切换不能恢复一次临时分流的账号
    for strict in [true, false] {
        let attempt = if strict {
            context("req_strict_old_turn", CancellationToken::new())
        } else {
            preferred_context("req_preferred_old_turn", contract_account_scope())
        };
        let stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request(
                    "openai",
                    image_for_turn(ImageRequestKind::Generation, "child-turn"),
                ),
                attempt,
            )
            .await
            .unwrap();
        assert_eq!(
            stream.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
    }
}

#[tokio::test]
async fn configured_ttl_renews_binding_and_image_alias_only_at_successful_admission() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let week = Duration::from_secs(7 * 24 * 3600);
    let hour = Duration::from_secs(3600);
    for ttl in [week, hour] {
        let stream = provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "ttl-turn")),
                preferred_context_with_ttl("req_ttl_root", contract_account_scope(), ttl),
            )
            .await
            .unwrap();
        let before = affinity.renewal_ttls();
        assert_eq!(before.last(), Some(&ttl));
        assert_eq!(affinity.alias_ttls().last(), Some(&ttl));
        drop(stream);
        assert_eq!(
            affinity.renewal_ttls(),
            before,
            "dropping the response cannot renew the binding"
        );
    }
    drop(
        provider
            .execute(
                planned_provider_endpoint_request(
                    "openai",
                    image_for_turn(ImageRequestKind::Generation, "ttl-turn"),
                ),
                preferred_context_with_ttl("req_ttl_image", contract_account_scope(), week),
            )
            .await
            .unwrap(),
    );
    assert_eq!(affinity.renewal_ttls(), vec![week, hour, week]);
    assert_eq!(affinity.alias_ttls(), vec![week, hour, week]);
}

#[tokio::test]
async fn preferred_final_thread_rewrite_within_the_session_preserves_the_primary() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity,
        server.uri(),
        leases.clone(),
    );
    let request = |thread| {
        planned_request(
            "openai",
            Operation::Generate(generate_with_session_context("root", Some(thread), None)),
        )
    };
    drop(
        provider
            .clone()
            .execute(
                request("root"),
                preferred_context("req_seed_root", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    let a = store.account("acct_subagent_a").unwrap();
    leases.signals.lock().unwrap().insert(
        a.id().clone(),
        gateway_core::account::AccountRuntimeSignals {
            in_flight: 100,
            recent_requests: 0,
            last_started_at: None,
            quota_reset_at: None,
            shift_usage: None,
            quota_reset_windows: None,
            quota_remaining_rank: None,
            cooldown: None,
            failure_rate_basis_points: None,
            first_output_latency_ms: None,
        },
    );
    drop(
        provider
            .clone()
            .execute(
                request("child"),
                preferred_context("req_seed_child", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    leases.signals.lock().unwrap().clear();
    let plan = FrozenMiddlewarePlan::new(
        Arc::new(ChangeTurnMetadata(
            br#"{"session_id":"root","thread_id":"child"}"#,
        )),
        ExtensionSetReference::new(
            ExtensionSetId::new("rewrite-thread".into()).unwrap(),
            Arc::new(TestExtensionLease),
        ),
    );
    let attempt = AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_final_thread").unwrap(),
            ClientApiKeyId::new("key_openai_contract").unwrap(),
        )
        .with_middleware(
            Some(plan),
            Arc::from([]),
            "/v1/responses".into(),
            ClientTransport::HttpSse,
        ),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        account_policy().with_account_affinity(gateway_core::account::AccountAffinity::Preferred),
        AccountAttemptContext::new(BTreeSet::new(), None, None)
            .with_account_scope(contract_account_scope()),
        None,
        CancellationToken::new(),
    );
    let stream = provider.execute(request("root"), attempt).await.unwrap();
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn preferred_spillover_uses_selected_credentials_on_the_wire() {
    assert_spillover_on_wire(false).await;
}

#[tokio::test]
async fn content_preference_spills_over_in_preferred_mode_and_preserves_turn_state() {
    assert_spillover_on_wire(true).await;
}

async fn assert_spillover_on_wire(anonymous: bool) {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let leases = Arc::new(TestLeaseCoordinator::default());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(CAPTURE_COMPLETED_SSE),
        )
        .expect(3)
        .mount(&server)
        .await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    for (turn, busy) in [("first", false), ("spillover", true), ("recovered", false)] {
        if busy {
            create_account(&store, "acct_subagent_b").await;
            leases
                .busy_accounts
                .lock()
                .unwrap()
                .insert(ProviderAccountId::new("acct_subagent_a").unwrap());
        } else {
            leases.busy_accounts.lock().unwrap().clear();
        }
        let (operation, attempt) = if anonymous {
            let mut input = vec![
                json!({"role":"developer", "content":"review"}),
                json!({"role":"user","content":"check this patch"}),
            ];
            if turn != "first" {
                input.push(json!({"role":"assistant","content":"ready"}));
                input.push(json!({"role":"user","content":turn}));
            }
            let payload = ProtocolPayload::json_object(
                "openai",
                Map::from_iter([("input".into(), json!(input))]),
            )
            .unwrap()
            .with_context(Map::from_iter([
                ("use_websocket".to_owned(), json!(false)),
                ("turn_id".to_owned(), json!(turn)),
                ("turn_state".to_owned(), json!("unowned-turn-state")),
            ]));
            (
                Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
                preferred_context("req_preference_wire", contract_account_scope()),
            )
        } else {
            (
                turn_request("root", turn),
                preferred_context("req_preferred_wire", contract_account_scope()),
            )
        };
        let mut stream = provider
            .clone()
            .execute(planned_request("openai", operation), attempt)
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    }
    let sent = server.received_requests().await.unwrap();
    let accounts = sent
        .iter()
        .map(|request| request.headers["chatgpt-account-id"].to_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        accounts,
        [
            "chatgpt-acct_subagent_a",
            "chatgpt-acct_subagent_b",
            "chatgpt-acct_subagent_a"
        ]
    );
    assert_eq!(affinity.binding_count(), 1);
    if anonymous {
        assert!(affinity.alias_ttls().is_empty());
        for request in &sent {
            assert!(
                captured_request_body(request)
                    .get("prompt_cache_key")
                    .is_none()
            );
            assert!(!request.headers.contains_key("session-id"));
            assert!(!request.headers.contains_key("session_id"));
            assert_eq!(
                captured_header_values(request, "x-codex-turn-state"),
                vec![b"unowned-turn-state".to_vec()]
            );
        }
    }
    server.verify().await;
}

const ROUTE_KEY_A: &str = "key_0000000000000000000000000000000a";
const ROUTE_KEY_B: &str = "key_0000000000000000000000000000000b";

fn routed_context(
    key: &str,
    mode: gateway_core::settings::SessionRoutingMode,
    profile: Option<OpaqueProviderData>,
    middleware: Option<Arc<dyn MiddlewarePlan>>,
    scope: Arc<FrozenAccountScope>,
) -> AttemptContext {
    routed_context_with_smart(key, mode, profile, middleware, scope, None)
}

fn routed_context_with_smart(
    key: &str,
    mode: gateway_core::settings::SessionRoutingMode,
    profile: Option<OpaqueProviderData>,
    middleware: Option<Arc<dyn MiddlewarePlan>>,
    scope: Arc<FrozenAccountScope>,
    smart_session: Option<gateway_core::settings::SmartSessionSettings>,
) -> AttemptContext {
    use gateway_core::settings::{OpenAiRequestSettings, SessionRouting};
    let settings = OpenAiRequestSettings {
        session_routing: Some(SessionRouting {
            mode,
            client_key_ids: vec![ROUTE_KEY_A.into(), ROUTE_KEY_B.into()],
            creation_minutes: 10,
            renewal_minutes: 5,
            queue_minutes: 0,
            adopt_existing: false,
            smart_session,
            require_installation: true,
        }),
        ..Default::default()
    };
    AttemptContext::new(
        RequestAttemptContext::new(
            ModelRequestId::new("req_routed").unwrap(),
            ClientApiKeyId::new(key).unwrap(),
        )
        .with_request_profile(profile)
        .with_middleware(
            middleware.map(|m| {
                FrozenMiddlewarePlan::new(
                    m,
                    ExtensionSetReference::new(
                        ExtensionSetId::new("session-test".to_owned()).unwrap(),
                        Arc::new(TestExtensionLease),
                    ),
                )
            }),
            Arc::from([]),
            "/v1/responses".to_owned(),
            ClientTransport::HttpSse,
        )
        .with_openai_request_settings(settings),
        NonZeroU32::MIN,
        SystemTime::now() + Duration::from_secs(5),
        account_policy(),
        AccountAttemptContext::new(BTreeSet::new(), None, None).with_account_scope(scope),
        None,
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn sub2api_http_sse_uses_oauth_websocket_without_forwarding_relay_identity() {
    check_sub2api_websocket(false).await;
}

#[tokio::test]
async fn smart_sse_waits_for_slow_opening_to_keep_unstored_history() {
    check_sub2api_websocket(true).await;
}

async fn check_sub2api_websocket(smart: bool) {
    use gateway_core::settings::SessionRoutingMode::Sub2apiUser;
    use gateway_core::settings::{SmartSessionAdmission, SmartSessionSettings};
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        if smart {
            // 刻意超过普通请求的 800ms 快路径预算，不能另开 HTTP 请求丢失续接状态
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                _ = listener.accept() => panic!("unexpected HTTP fallback during smart session opening"),
            }
        }
        let mut socket =
            crate::transport::accept_codex_test_websocket_with(socket, |req, response| {
                assert!(!req.headers().contains_key("x-sub2api-user-id"));
                assert!(!req.headers().contains_key("x-sub2api-key-id"));
                response.headers_mut().insert(
                    "sec-websocket-extensions",
                    "permessage-deflate".parse().unwrap(),
                );
            })
            .await;
        let first = socket.next().await.unwrap().unwrap();
        let body: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
        assert_eq!(body["type"], "response.create");
        assert_eq!(body["store"], false);
        assert!(body.get("sub2api_user_id").is_none() && body.get("sub2api_key_id").is_none());
        for event in [
            json!({"type":"response.created","response":{"id":"resp_relay","status":"in_progress"}}),
            json!({"type":"response.completed","response":{"id":"resp_relay","status":"completed","model":"gpt-5.4","output":[],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}),
        ] {
            socket
                .send(Message::Text(event.to_string().into()))
                .await
                .unwrap();
        }
    });
    let request = ProtocolPayload::json_object(
        "openai",
        json!({"model":"gpt-5.4","input":"hello","stream":true,"store":false})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap()
    .with_context(Map::from_iter([
        ("sub2api_user_id".into(), json!(42)),
        ("sub2api_key_id".into(), json!(7)),
        ("session_id".into(), json!(uuid::Uuid::now_v7().to_string())),
    ]));
    let mut events = provider_with_base_url(&store, base_url)
        .execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(request)),
            ),
            routed_context_with_smart(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                contract_account_scope(),
                smart.then(|| SmartSessionSettings {
                    client_key_ids: vec![ROUTE_KEY_A.into()],
                    admission: SmartSessionAdmission::Open,
                    idle_hours: 720,
                    creation_minutes: 10,
                }),
            ),
        )
        .await
        .expect("relay admitted");
    let mut completed = 0;
    while let Some(event) = events.next().await {
        if let Some(wire) = event.unwrap().wire_event()
            && wire.data()["type"] == "response.completed"
        {
            completed += 1;
        }
    }
    server.await.unwrap();
    assert_eq!(completed, 1);
}

#[tokio::test]
async fn sub2api_lost_history_is_terminal_without_client_replay() {
    use gateway_core::settings::SessionRoutingMode::Sub2apiUser;
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"type\":\"response.failed\",\"status_code\":400,\"response\":{\"id\":\"resp_lost\",\"status\":\"failed\",\"error\":{\"code\":\"previous_response_not_found\",\"message\":\"Previous response was not found. Retrying the full request.\"}}}\n\n",
            "text/event-stream",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let execute = |body: Value| {
        let payload = ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(Map::from_iter([
                ("session_id".into(), json!("dialogue")),
                ("sub2api_user_id".into(), json!(42)),
                ("sub2api_key_id".into(), json!(7)),
                ("use_websocket".into(), json!(false)),
            ]));
        provider.clone().execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            ),
            routed_context(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                contract_account_scope(),
            ),
        )
    };
    let unknown =
        execute(json!({"model":"gpt-5.4","input":"delta","previous_response_id":"resp_unknown"}))
            .await
            .err()
            .unwrap();
    assert_eq!(unknown.send_state(), UpstreamSendState::NotSent);
    assert!(unknown.retry_is_prohibited());
    assert_eq!(
        unknown.client_visible_upstream_error().unwrap().code(),
        Some("session_history_unverified")
    );
    assert_eq!(affinity.binding_count(), 0);

    let mut stream = execute(json!({"model":"gpt-5.4","input":"hello"}))
        .await
        .unwrap();
    let mut error = loop {
        if let Err(error) = stream.next().await.expect("terminal failure") {
            break error;
        }
    };
    assert!(error.retry_is_prohibited());
    assert!(error.take_atomic_client_events().is_empty());
    let body: Value =
        serde_json::from_slice(error.client_visible_upstream_response().unwrap().body()).unwrap();
    assert_eq!(body["error"]["code"], "session_history_unavailable");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("新建空白对话")
    );
}

#[tokio::test]
async fn sub2api_desktop_first_turn_distinguishes_context_from_tool_results() {
    use gateway_core::settings::SessionRoutingMode::Sub2apiUser;
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(CAPTURE_COMPLETED_SSE, "text/event-stream"),
        )
        .mount(&server)
        .await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let execute = |user: i64, body: Value| {
        let session = uuid::Uuid::now_v7().to_string();
        let payload = ProtocolPayload::json_object("openai", body.as_object().unwrap().clone())
            .unwrap()
            .with_context(Map::from_iter([
                ("session_id".into(), json!(session)),
                ("thread_id".into(), json!(session)),
                ("sub2api_user_id".into(), json!(user)),
                ("sub2api_key_id".into(), json!(98)),
                ("use_websocket".into(), json!(false)),
            ]));
        provider.clone().execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            ),
            routed_context(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                contract_account_scope(),
            ),
        )
    };
    let message =
        json!({"role":"user","type":"message","content":[{"type":"input_text","text":"hello"}]});
    let context = json!({"type":"function_call_output","namespace":"agent","name":"ide_context","output":"workspace info"});
    for item in [
        json!({"type":"function_call_output","namespace":"agent","name":"ide_context","output":"result","call_id":"call_1"}),
        json!({"type":"function_call_output","namespace":"agent","name":"ide_context","output":"result","tool_call_id":"call_1"}),
        json!({"type":"function_call_output","name":"tool","output":"result"}),
        json!({"type":"item_reference","id":"item_1"}),
        json!({"type":"message","role":"assistant","content":"history"}),
        json!({"type":"compaction_trigger"}),
    ] {
        let failure = execute(
            70,
            json!({"model":"gpt-5.4","input":[context,item,message]}),
        )
        .await
        .err()
        .expect("history cannot open a binding");
        assert_eq!(failure.send_state(), UpstreamSendState::NotSent);
        assert!(failure.retry_is_prohibited());
    }
    assert_eq!(affinity.binding_count(), 0);
    for (user, body) in [
        (70, json!({"model":"gpt-5.4","input":[context,message]})),
        (
            71,
            json!({"model":"gpt-5.4","input":[{"type":"additional_tools","role":"developer","tools":[]},message,{"type":"configuration_update","reasoning":{"effort":"high"}}]}),
        ),
        (
            72,
            json!({"model":"gpt-5.4","input":[message],"previous_response_id":null}),
        ),
    ] {
        let mut stream = execute(user, body)
            .await
            .expect("independent Desktop first turn");
        while let Some(event) = stream.next().await {
            event.expect("upstream response");
        }
    }
    assert_eq!(affinity.binding_count(), 3);
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    let wire = captured_request_body(&requests[0]);
    assert_eq!(wire["input"][0], context);
}

#[tokio::test]
async fn sub2api_user_binding_preserves_owner_across_sessions_and_separates_users() {
    use gateway_core::settings::SessionRoutingMode::Sub2apiUser;
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_subagent_a", "acct_subagent_b"] {
        create_account(&store, id).await;
    }
    let server = MockServer::start().await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let scope = |account: &str| {
        let entry = RuntimeAccount::new(ProviderKind::new("openai").unwrap(), BTreeSet::new());
        Arc::new(FrozenAccountScope::new(
            Arc::new(RuntimeAccountDirectory::new(BTreeMap::from([(
                ProviderAccountId::new(account).unwrap(),
                entry,
            )]))),
            ClientRoutingScope::all_accounts(),
        ))
    };
    let send = |user: i64, key: i64, session: Option<&str>, owner: &str, input: Value| {
        let payload = ProtocolPayload::json_object(
            "openai",
            json!({
                "model":"gpt-5.4", "input":input
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .unwrap()
        .with_context(Map::from_iter([
            ("session_id".into(), json!(session)),
            ("sub2api_user_id".into(), json!(user)),
            ("sub2api_key_id".into(), json!(key)),
            ("use_websocket".into(), json!(false)),
        ]));
        provider.clone().execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            ),
            routed_context(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                if owner == "pool" {
                    contract_account_scope()
                } else {
                    scope(owner)
                },
            ),
        )
    };
    let execute = |user, key, session: Option<&str>, owner: &str| {
        send(user, key, session, owner, json!("hello"))
    };
    for (user, key, session, account) in [
        (42, 7, None, "acct_subagent_a"),
        (42, 7, Some("session-a"), "acct_subagent_a"),
        (42, 8, Some("session-b"), "acct_subagent_a"),
        (43, 9, Some("session-a"), "acct_subagent_b"),
        (43, 9, None, "acct_subagent_b"),
    ] {
        let response = execute(user, key, session, account).await.unwrap();
        assert_eq!(response.metadata().provider_account_id().as_str(), account);
    }
    assert_eq!(affinity.binding_count(), 2);
    let history =
        json!([{"role":"assistant","content":"past"},{"role":"user","content":"continue"}]);
    // 已验证的用户绑定可以继续，包括没有会话 ID 的普通聊天客户端
    for session in [Some("session-a"), None] {
        let same = send(42, 8, session, "pool", history.clone()).await.unwrap();
        assert_eq!(
            same.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
    }
    for (user, session, owner, input) in [
        (44, Some("lost"), "acct_subagent_a", history.clone()),
        (
            45,
            None,
            "acct_subagent_a",
            json!([{"type":"function_call_output","call_id":"c","output":"result"}]),
        ),
        (46, None, "pool", history.clone()),
        (
            47,
            None,
            "acct_subagent_a",
            json!([{"role":"assistant","content":[{"type":"input_image","image_url":"image"}]}]),
        ),
    ] {
        let error = send(user, 7, session, owner, input)
            .await
            .err()
            .expect("no reassignment for unverified history");
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert!(error.retry_is_prohibited());
        assert!(
            error
                .client_visible_upstream_error()
                .unwrap()
                .message()
                .contains("新建")
        );
    }
    assert_eq!(affinity.binding_count(), 2);
    for (user, owner) in [(0, "acct_subagent_a"), (42, "acct_subagent_b")] {
        let error = execute(user, 7, None, owner).await.err().unwrap();
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert!(error.retry_is_prohibited());
    }
    let child = ProtocolPayload::json_object(
        "openai",
        json!({"model":"gpt-5.4","input":"child"})
            .as_object()
            .unwrap()
            .clone(),
    )
    .unwrap()
    .with_context(Map::from_iter([
        ("parent_thread_id".into(), json!("parent")),
        ("sub2api_user_id".into(), json!(44)),
        ("sub2api_key_id".into(), json!(1)),
        ("use_websocket".into(), json!(false)),
    ]));
    let error = provider
        .clone()
        .execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(child)),
            ),
            routed_context(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                scope("acct_subagent_a"),
            ),
        )
        .await
        .err()
        .expect("a child cannot create a user binding");
    assert_eq!(
        error.client_visible_upstream_error().unwrap().code(),
        Some("session_route_missing")
    );
    assert!(
        error
            .client_visible_upstream_error()
            .unwrap()
            .message()
            .contains("主对话")
    );
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    assert!(error.retry_is_prohibited());
    let foreign = GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object(
            "openai",
            json!({"model":"gpt-5.4", "input":"continue"})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap()
        .with_context(Map::from_iter([
            ("session_id".into(), json!("session-a")),
            ("sub2api_user_id".into(), json!(42)),
            ("sub2api_key_id".into(), json!(7)),
        ])),
    )
    .with_provider_session_state(
        ProviderSessionState::new(
            "openai",
            json!({
                "account_id": "acct_subagent_a", "sub2api_user": 43,
                "continuation_scope": "persisted"
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .unwrap(),
    );
    let error = provider
        .clone()
        .execute(
            planned_request("openai", Operation::Generate(foreign)),
            routed_context(
                ROUTE_KEY_A,
                Sub2apiUser,
                None,
                None,
                scope("acct_subagent_a"),
            ),
        )
        .await
        .err()
        .expect("another user's state must not be reused");
    assert_eq!(error.send_state(), UpstreamSendState::NotSent);
    assert!(error.retry_is_prohibited());
    assert_eq!(affinity.binding_count(), 2);
    let only = send(46, 7, None, "acct_subagent_a", history).await.unwrap();
    assert_eq!(
        only.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    assert_eq!(affinity.binding_count(), 3);
}

#[tokio::test]
async fn routed_sessions_isolate_keys_and_prohibit_transfer_when_scope_or_identity_changes() {
    use gateway_core::settings::SessionRoutingMode::Locked;
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_subagent_a", "acct_subagent_b"] {
        create_account(&store, id).await;
    }
    let server = MockServer::start().await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let scope = |account: &str| {
        let entry = RuntimeAccount::new(ProviderKind::new("openai").unwrap(), BTreeSet::new());
        Arc::new(FrozenAccountScope::new(
            Arc::new(RuntimeAccountDirectory::new(BTreeMap::from([(
                ProviderAccountId::new(account).unwrap(),
                entry,
            )]))),
            ClientRoutingScope::all_accounts(),
        ))
    };
    let session = uuid::Uuid::now_v7().to_string();
    let execute = |key: &str, owner: &str, seed: &str, version: &str| {
        let configuration = OpaqueProviderData::new(
            json!({
                "client": "cli", "platform": "linux", "versionMode": "fixed",
                "codexVersion": version, "installationSeed": seed
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let profile = provider.resolve_request_profile(&configuration).unwrap();
        provider.clone().execute(
            planned_request(
                "openai",
                turn_request(&session, &uuid::Uuid::new_v4().to_string()),
            ),
            routed_context(key, Locked, Some(profile), None, scope(owner)),
        )
    };
    for (key, account, version) in [
        (ROUTE_KEY_A, "acct_subagent_a", "1.0.0"),
        (ROUTE_KEY_B, "acct_subagent_b", "1.0.0"),
        (ROUTE_KEY_A, "acct_subagent_a", "1.1.0"),
    ] {
        let response = execute(key, account, KEY_INSTALLATION_SEED, version)
            .await
            .unwrap();
        assert_eq!(response.metadata().provider_account_id().as_str(), account);
    }
    assert_eq!(affinity.binding_count(), 2);
    for (owner, seed, code) in [
        (
            "acct_subagent_b",
            KEY_INSTALLATION_SEED,
            "session_migration_blocked",
        ),
        (
            "acct_subagent_a",
            "5b11bc82-c666-417d-b9ff-2a34fd040385",
            "session_outbound_identity_mismatch",
        ),
    ] {
        let error = execute(ROUTE_KEY_A, owner, seed, "1.0.0")
            .await
            .err()
            .unwrap();
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert!(error.retry_is_prohibited());
        assert_eq!(
            error.client_visible_upstream_error().unwrap().code(),
            Some(code)
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn routed_sessions_block_identity_rewrite_before_http_or_websocket_dial() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let server = MockServer::start().await;
    let provider = provider_with_base_url(&store, server.uri());
    for websocket in [false, true] {
        let session = uuid::Uuid::now_v7().to_string();
        let operation = Operation::Generate(GenerateRequest::from_protocol_payload(
            ProtocolPayload::json_object(
                "openai",
                json!({"model":"gpt-5.4", "input":"hello"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap()
            .with_context(Map::from_iter([
                ("use_websocket".into(), json!(websocket)),
                ("session_id".into(), json!(session)),
            ])),
        ));
        let rewrite = super::outbound::OutboundMiddleware(Arc::new(move |request| {
            assert_eq!(
                matches!(
                    request.target,
                    gateway_core::engine::middleware::outbound::Target::WebSocket { .. }
                ),
                websocket
            );
            request
                .headers
                .retain(|h| !h.name().eq_ignore_ascii_case("x-codex-installation-id"));
            Ok(())
        }));
        let ctx = routed_context(
            ROUTE_KEY_A,
            gateway_core::settings::SessionRoutingMode::Locked,
            None,
            Some(Arc::new(rewrite)),
            contract_account_scope(),
        );
        let mut stream = provider
            .clone()
            .execute(planned_request("openai", operation), ctx)
            .await
            .unwrap();
        let mut rejected = false;
        while let Some(event) = stream.next().await {
            if let Err(error) = event {
                assert_eq!(error.send_state(), UpstreamSendState::NotSent);
                assert!(error.retry_is_prohibited());
                rejected = true;
                break;
            }
        }
        assert!(rejected);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn routed_sessions_reject_conflicts_and_only_adopt_an_authorized_native_binding() {
    use gateway_core::settings::{OpenAiRequestSettings, SessionRouting, SessionRoutingMode};
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let server = MockServer::start().await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let execute = |key: &str, enabled: bool, adopt: bool, op| {
        let request = RequestAttemptContext::new(
            ModelRequestId::new("req_adopt").unwrap(),
            ClientApiKeyId::new(key).unwrap(),
        )
        .with_openai_request_settings(OpenAiRequestSettings {
            session_routing: enabled.then(|| SessionRouting {
                mode: SessionRoutingMode::Locked,
                client_key_ids: vec![key.to_owned()],
                creation_minutes: 0,
                renewal_minutes: 0,
                queue_minutes: 0,
                adopt_existing: adopt,
                smart_session: None,
                require_installation: true,
            }),
            ..Default::default()
        });
        provider.clone().execute(
            planned_request("openai", op),
            context_for_request(request, CancellationToken::new()),
        )
    };
    let conflict = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object(
            "openai",
            json!({
                "model":"gpt-5.4","input":"hello","client_metadata":{"session_id":"other"}
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .unwrap()
        .with_context(Map::from_iter([("session_id".into(), json!("original"))])),
    ));
    let failure = execute(ROUTE_KEY_A, true, true, conflict)
        .await
        .err()
        .unwrap();
    assert_eq!(failure.kind(), ProviderErrorKind::InvalidRequest);
    assert!(failure.retry_is_prohibited());
    assert_eq!(affinity.binding_count(), 0);
    let op = || turn_request("original", &uuid::Uuid::new_v4().to_string());
    let original = execute(ROUTE_KEY_A, false, false, op())
        .await
        .unwrap()
        .metadata()
        .provider_account_id()
        .clone();
    for (key, adopt, code) in [
        (ROUTE_KEY_A, false, "session_adoption_required"),
        (ROUTE_KEY_B, true, "session_route_missing"),
    ] {
        let error = execute(key, true, adopt, op()).await.err().unwrap();
        assert_eq!(
            error.client_visible_upstream_error().unwrap().code(),
            Some(code)
        );
    }
    for adopt in [true, false] {
        if !adopt {
            drop(execute(ROUTE_KEY_A, false, false, op()).await.unwrap());
        }
        assert_eq!(
            execute(ROUTE_KEY_A, true, adopt, op())
                .await
                .unwrap()
                .metadata()
                .provider_account_id(),
            &original
        );
    }
    store.set_enabled(&original, false).await.unwrap();
    create_account(&store, "acct_subagent_b").await;
    let fail = execute(ROUTE_KEY_A, true, true, op()).await.err().unwrap();
    assert!(fail.retry_is_prohibited());
    assert_eq!(fail.send_state(), UpstreamSendState::NotSent);
    assert_eq!(affinity.binding_count(), 1);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn routed_sessions_key_and_session_preferences_have_distinct_ownership() {
    use gateway_core::settings::SessionRoutingMode::{Key, Locked, Session};
    for (mode, count) in [(Key, 1), (Session, 2), (Locked, 0)] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let affinity = Arc::new(MemorySessionAffinity::default());
        let server = MockServer::start().await;
        let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
        for session in ["old-session", "00000000-0000-7000-8000-000000000001"] {
            let result = provider
                .clone()
                .execute(
                    planned_request("openai", turn_request(session, session)),
                    routed_context(ROUTE_KEY_A, mode, None, None, contract_account_scope()),
                )
                .await;
            if mode == Locked {
                let error = result.err().unwrap();
                assert_eq!(
                    error.client_visible_upstream_error().unwrap().code(),
                    Some("session_route_missing")
                );
            } else {
                drop(result.unwrap());
            }
        }
        assert_eq!(affinity.binding_count(), count);
        let unscoped = provider
            .clone()
            .execute(
                planned_request("openai", turn_request("old-unscoped", "unscoped")),
                routed_context("key_other", mode, None, None, contract_account_scope()),
            )
            .await
            .unwrap();
        drop(unscoped);
        assert_eq!(affinity.binding_count(), count + 1);
    }
}

#[tokio::test]
async fn disabled_account_blocks_only_bound_sessions_until_reenabled() {
    use gateway_core::account::{AccountAffinity, AccountSelectionPolicy, RotationStrategy};

    for mode in [AccountAffinity::Strict, AccountAffinity::Preferred] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let server = MockServer::start().await;
        let provider = provider_with_affinity_and_base_url(
            &store,
            Arc::new(MemorySessionAffinity::default()),
            server.uri(),
        );
        let policy = AccountSelectionPolicy::new(RotationStrategy::Smart, NonZeroU32::MIN)
            .with_account_affinity(mode)
            .with_migrate_session_on_account_loss(false)
            .with_max_account_rotations(0);
        let select = |session, turn, required| {
            provider.clone().execute(
                planned_request("openai", turn_request(session, turn)),
                affinity_attempt(
                    "req_account_loss",
                    contract_account_scope(),
                    policy,
                    required,
                ),
            )
        };
        let primary = select("original", "first", None)
            .await
            .unwrap()
            .metadata()
            .provider_account_id()
            .clone();
        store.set_enabled(&primary, false).await.unwrap();
        create_account(&store, "acct_subagent_b").await;
        let spare = ProviderAccountId::new("acct_subagent_b").unwrap();
        for (turn, required) in [("next", None), ("pinned", Some(spare)), ("retry", None)] {
            let error = select("original", turn, required)
                .await
                .err()
                .expect("old session must stop");
            assert_eq!(error.kind(), ProviderErrorKind::SessionPolicyRestricted);
        }
        assert!(server.received_requests().await.unwrap().is_empty());
        let other = select("other", "new", None).await.unwrap();
        assert_ne!(other.metadata().provider_account_id(), &primary);
        drop(other);
        store.set_enabled(&primary, true).await.unwrap();
        let recovered = select("original", "recovered", None).await.unwrap();
        assert_eq!(recovered.metadata().provider_account_id(), &primary);
    }
}

#[tokio::test]
async fn preferred_session_migrates_when_the_primary_leaves_the_last_authorized_group() {
    use gateway_core::account::AccountAffinity;
    use gateway_core::routing::{AccountGroupId, RoutingGroupSnapshot};

    let store = Arc::new(MemoryAccountStore::default());
    let primary = ProviderAccountId::new("acct_subagent_a").unwrap();
    let fallback = ProviderAccountId::new("acct_subagent_b").unwrap();
    create_account(&store, primary.as_str()).await;
    let provider = provider_with_affinity(&store, Arc::default());
    let openai = ProviderKind::new("openai").unwrap();
    let first = AccountGroupId::new("grp_11111111111111111111111111111111").unwrap();
    let shared = AccountGroupId::new("grp_22222222222222222222222222222222").unwrap();
    let other = AccountGroupId::new("grp_33333333333333333333333333333333").unwrap();
    let key = ClientRoutingScope::restricted(
        vec![
            RoutingGroupSnapshot::new(first.clone(), "First".into()),
            RoutingGroupSnapshot::new(shared.clone(), "Shared".into()),
        ],
        [first.clone(), shared.clone()].into(),
        [openai.clone()].into(),
    )
    .unwrap();
    let scope = |group: &AccountGroupId| {
        FrozenAccountScope::new(
            Arc::new(RuntimeAccountDirectory::new(BTreeMap::from([
                (
                    primary.clone(),
                    RuntimeAccount::new(openai.clone(), [group.clone()].into()),
                ),
                (
                    fallback.clone(),
                    RuntimeAccount::new(openai.clone(), [first.clone()].into()),
                ),
            ]))),
            key.clone(),
        )
    };
    let policy = account_policy().with_account_affinity(AccountAffinity::Preferred);
    let select = async |scope, policy| {
        provider
            .clone()
            .execute(
                planned_request("openai", turn_request("root", "group-change")),
                context_with_affinity_policy("req_group_change", Arc::new(scope), policy),
            )
            .await
            .unwrap()
            .metadata()
            .provider_account_id()
            .clone()
    };
    assert_eq!(select(scope(&first), policy).await, primary);
    create_account(&store, fallback.as_str()).await;

    // 另一个启用组仍授权主账号，本次请求排除它只应临时分流
    assert_eq!(
        select(scope(&shared).excluding_account(primary.clone()), policy).await,
        fallback
    );
    assert_eq!(select(scope(&shared), policy).await, primary);

    // 禁止迁移时仍按当前权限选号，保留原绑定
    let protected = policy.with_migrate_session_on_account_loss(false);
    assert_eq!(select(scope(&other), protected).await, fallback);
    assert_eq!(select(scope(&first), policy).await, primary);

    assert_eq!(select(scope(&other), policy).await, fallback);
    assert_eq!(select(scope(&first), policy).await, fallback);
}

#[tokio::test]
async fn preferred_primary_migration_distinguishes_temporary_and_persistent_unavailability() {
    use gateway_core::account::{
        AccountAffinity, AccountRuntimeSignals, AccountSelectionPolicy, AccountStateChange,
        RotationStrategy,
    };
    use gateway_core::concurrency::ConcurrencyQueuePolicy;

    for (reason, migrated) in [
        ("concurrency", false),
        ("quota_soon", false),
        ("quota_just_reset", false),
        ("disabled", true),
        ("deleted", true),
        ("expired", true),
        ("invalid", true),
        ("banned", true),
        ("quota_unknown", true),
        ("quota_later", true),
        ("quota_stale", true),
    ] {
        let store = Arc::new(MemoryAccountStore::default());
        create_account(&store, "acct_subagent_a").await;
        let leases = Arc::new(TestLeaseCoordinator::default());
        let server = MockServer::start().await;
        let provider = provider_with_affinity_and_base_url_and_leases(
            &store,
            Arc::new(MemorySessionAffinity::default()),
            server.uri(),
            leases.clone(),
        );
        let policy =
            AccountSelectionPolicy::new(RotationStrategy::Smart, NonZeroU32::new(2).unwrap())
                .with_account_affinity(AccountAffinity::Preferred)
                .with_queue(ConcurrencyQueuePolicy {
                    max_waiting: 10,
                    timeout: Duration::from_secs(30),
                });
        let select = |policy| {
            provider.clone().execute(
                planned_request("openai", turn_request("root", "availability-turn")),
                context_with_affinity_policy(
                    "req_primary_availability",
                    contract_account_scope(),
                    policy,
                ),
            )
        };
        drop(select(policy).await.unwrap());
        create_account(&store, "acct_subagent_b").await;
        let primary = ProviderAccountId::new("acct_subagent_a").unwrap();
        let account = store.account(primary.as_str()).unwrap();
        let now = SystemTime::now();
        match reason {
            "concurrency" => {
                leases.signals.lock().unwrap().insert(
                    primary.clone(),
                    AccountRuntimeSignals {
                        in_flight: 2,
                        recent_requests: 0,
                        last_started_at: None,
                        quota_reset_at: None,
                        shift_usage: None,
                        quota_reset_windows: None,
                        quota_remaining_rank: None,
                        cooldown: None,
                        failure_rate_basis_points: None,
                        first_output_latency_ms: None,
                    },
                );
            }
            "disabled" => store.set_enabled(&primary, false).await.unwrap(),
            "deleted" => store.delete_account(&primary).await.unwrap(),
            "expired" | "invalid" | "banned" => {
                let state = CredentialState::parse(reason).unwrap();
                store
                    .apply_state_change(AccountStateChange {
                        account_id: primary.clone(),
                        expected_revision: account.revision(),
                        credential_state: state,
                        observed_at: now,
                        error_reason: state.error_reason(),
                        message: None,
                    })
                    .await
                    .unwrap();
            }
            _ => {
                let reset = match reason {
                    "quota_soon" => Some(now + Duration::from_secs(10)),
                    "quota_just_reset" => Some(now - Duration::from_secs(10)),
                    "quota_later" => Some(now + Duration::from_secs(3600)),
                    "quota_stale" => Some(now - Duration::from_secs(3600)),
                    _ => None,
                };
                store
                    .apply_quota_access(QuotaAccessChange {
                        account_id: primary.clone(),
                        expected_revision: account.revision(),
                        state: QuotaState::exhausted(QuotaEvidence::UsageLimitReached, now, reset),
                    })
                    .await
                    .unwrap();
            }
        }
        let protected = policy.with_migrate_session_on_account_loss(false);
        if matches!(
            reason,
            "disabled" | "deleted" | "expired" | "invalid" | "banned"
        ) {
            let error = select(protected)
                .await
                .err()
                .expect("session must remain on its original account");
            assert_eq!(
                error.kind(),
                ProviderErrorKind::SessionPolicyRestricted,
                "{reason}"
            );
            assert_eq!(error.send_state(), UpstreamSendState::NotSent);
            assert!(error.retry_is_prohibited());
            assert_eq!(
                error.client_visible_upstream_error().unwrap().code(),
                Some("session_migration_blocked")
            );
        } else {
            let stream = select(protected).await.unwrap();
            assert_eq!(
                stream.metadata().provider_account_id().as_str(),
                "acct_subagent_b",
                "{reason}"
            );
        }
        let fallback = tokio::time::timeout(Duration::from_millis(500), select(policy))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fallback.metadata().provider_account_id().as_str(),
            "acct_subagent_b",
            "{reason}"
        );
        drop(fallback);
        leases.signals.lock().unwrap().clear();
        if reason == "deleted" {
            create_account(&store, primary.as_str()).await;
        }
        store.set_enabled(&primary, true).await.unwrap();
        store
            .apply_state_change(AccountStateChange {
                account_id: primary.clone(),
                expected_revision: store.account(primary.as_str()).unwrap().revision(),
                credential_state: CredentialState::Ready,
                observed_at: SystemTime::now(),
                error_reason: None,
                message: None,
            })
            .await
            .unwrap();
        store
            .apply_quota_access(QuotaAccessChange {
                account_id: primary.clone(),
                expected_revision: store.account(primary.as_str()).unwrap().revision(),
                state: QuotaState::allowed(SystemTime::now()),
            })
            .await
            .unwrap();
        assert_eq!(
            select(policy)
                .await
                .unwrap()
                .metadata()
                .provider_account_id()
                .as_str(),
            if migrated {
                "acct_subagent_b"
            } else {
                "acct_subagent_a"
            },
            "{reason}",
        );
    }
}

#[tokio::test]
async fn preferred_spillover_stays_stable_and_concurrent_migration_claims_one_primary() {
    use gateway_core::account::AccountRuntimeSignals;

    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let leases = Arc::new(TestLeaseCoordinator::default());
    let affinity = Arc::new(MemorySessionAffinity::with_operation_delay(
        Duration::from_millis(5),
    ));
    let server = MockServer::start().await;
    let provider = provider_with_affinity_and_base_url_and_leases(
        &store,
        affinity.clone(),
        server.uri(),
        leases.clone(),
    );
    let select = || {
        provider.clone().execute(
            planned_request("openai", turn_request("root", "stable-spillover")),
            preferred_context("req_stable_spillover", contract_account_scope()),
        )
    };
    drop(select().await.unwrap());
    create_account(&store, "acct_subagent_b").await;
    create_account(&store, "acct_session_affinity").await;
    let primary = ProviderAccountId::new("acct_subagent_a").unwrap();
    leases.signals.lock().unwrap().insert(
        primary.clone(),
        AccountRuntimeSignals {
            in_flight: 100,
            recent_requests: 0,
            last_started_at: None,
            quota_reset_at: None,
            shift_usage: None,
            quota_reset_windows: None,
            quota_remaining_rank: None,
            cooldown: None,
            failure_rate_basis_points: None,
            first_output_latency_ms: None,
        },
    );
    let fallback = select()
        .await
        .unwrap()
        .metadata()
        .provider_account_id()
        .clone();
    assert_ne!(fallback, primary);
    for _ in 0..4 {
        assert_eq!(
            select().await.unwrap().metadata().provider_account_id(),
            &fallback
        );
    }
    leases
        .busy_accounts
        .lock()
        .unwrap()
        .insert(fallback.clone());
    let alternate = select()
        .await
        .unwrap()
        .metadata()
        .provider_account_id()
        .clone();
    assert_ne!(alternate, fallback);
    assert_ne!(alternate, primary);
    leases.busy_accounts.lock().unwrap().clear();
    assert_eq!(
        select().await.unwrap().metadata().provider_account_id(),
        &fallback
    );
    leases.signals.lock().unwrap().clear();
    assert_eq!(
        select().await.unwrap().metadata().provider_account_id(),
        &primary
    );

    store.set_enabled(&primary, false).await.unwrap();
    let (first, second) = tokio::join!(select(), select());
    let migrated = first.unwrap().metadata().provider_account_id().clone();
    assert_ne!(migrated, primary);
    assert_eq!(second.unwrap().metadata().provider_account_id(), &migrated);
    store.set_enabled(&primary, true).await.unwrap();
    assert_eq!(
        select().await.unwrap().metadata().provider_account_id(),
        &migrated
    );
    assert_eq!(affinity.binding_count(), 1);
}

#[tokio::test]
async fn preferred_native_continuation_keeps_its_actual_owner_without_rebinding_the_primary() {
    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let provider = provider_with_affinity(&store, Arc::new(MemorySessionAffinity::default()));
    let request = || planned_request("openai", turn_request("root", "continuation-turn"));
    drop(
        provider
            .clone()
            .execute(
                request(),
                preferred_context("req_primary", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    for continuation_attempt in [
        ContinuationAttempt::Native,
        ContinuationAttempt::ReplayOwner,
        ContinuationAttempt::ReplayAny,
    ] {
        let account = ProviderAccountId::new("acct_subagent_b").unwrap();
        let provider_kind = ProviderKind::new("openai").unwrap();
        let client = ClientApiKeyId::new("key_openai_contract").unwrap();
        let owner = ProviderAccountStateOwner::new(provider_kind.clone(), account.clone());
        let pin = NativeContinuationPin::new(
            PreviousResponseId::new("resp_spillover"),
            PreviousResponseId::new("resp_spillover"),
            client.clone(),
            provider_kind,
            account,
        )
        .with_scope(gateway_core::engine::continuation::NativeContinuationScope::Persisted);
        let attempt = AttemptContext::new(
            RequestAttemptContext::new(
                ModelRequestId::new("req_spillover_continuation").unwrap(),
                client,
            )
            .with_request_location(Some(global_request_location())),
            NonZeroU32::MIN,
            SystemTime::now() + Duration::from_secs(5),
            account_policy()
                .with_account_affinity(gateway_core::account::AccountAffinity::Preferred),
            AccountAttemptContext::new(BTreeSet::new(), None, Some(owner))
                .with_account_scope(contract_account_scope()),
            Some(ContinuationBinding::Pinned(pin)),
            CancellationToken::new(),
        )
        .with_continuation_attempt(continuation_attempt);
        let result = provider.clone().execute(request(), attempt).await;
        if continuation_attempt == ContinuationAttempt::ReplayAny {
            // 仍携带原生句柄的请求不能越过状态归属约束切回主账号
            assert_eq!(
                result.err().unwrap().kind(),
                ProviderErrorKind::ContinuationRecoveryRequired
            );
        } else {
            let stream = result.unwrap();
            assert_eq!(
                stream.metadata().provider_account_id().as_str(),
                "acct_subagent_b"
            );
        }
        assert_eq!(
            provider
                .clone()
                .execute(
                    request(),
                    preferred_context("req_after_continuation", contract_account_scope())
                )
                .await
                .unwrap()
                .metadata()
                .provider_account_id()
                .as_str(),
            "acct_subagent_a"
        );
    }
}

#[tokio::test]
async fn legacy_thread_turn_alias_resumes_on_the_session_primary_without_rewriting_identity() {
    use gateway_core::provider_ports::{
        ProviderSessionAffinityKey, ProviderSessionAffinityPort, ProviderSessionAlias,
    };
    use sha2::Digest;

    let store = Arc::new(MemoryAccountStore::default());
    create_account(&store, "acct_subagent_a").await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity(&store, affinity.clone());
    let client = ClientApiKeyId::new("key_openai_contract").unwrap();
    let provider_kind = ProviderKind::new("openai").unwrap();
    let root = turn_request("root", "root-turn");
    let root_key = ProviderSessionAffinityKey::try_new(
        provider
            .request_observation(&root, &client)
            .continuation
            .affinity_hash
            .unwrap(),
    )
    .unwrap();
    drop(
        provider
            .clone()
            .execute(
                planned_request("openai", root),
                preferred_context("req_legacy_root", contract_account_scope()),
            )
            .await
            .unwrap(),
    );
    create_account(&store, "acct_subagent_b").await;
    let child_key = ProviderSessionAffinityKey::try_new("legacy-child-binding").unwrap();
    affinity.seed_binding(
        &provider_kind,
        child_key.expose_to_store(),
        ProviderAccountId::new("acct_subagent_b").unwrap(),
    );
    // 持久化轮次键沿用既有哈希合同，模拟升级前的 child → root 关联
    let turn_key = ProviderSessionAffinityKey::try_new(hex::encode(sha2::Sha256::digest(
        b"codex-session-affinity-v1\0client-turn\0key_openai_contract\0legacy-turn",
    )))
    .unwrap();
    let legacy = ProviderSessionAlias {
        session_key: child_key,
        root_session_key: Some(root_key),
        follow_only: false,
    };
    affinity
        .bind_alias(
            &provider_kind,
            &turn_key,
            &legacy,
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
    let resume = Operation::Generate(GenerateRequest::from_protocol_payload(
        ProtocolPayload::json_object("openai", json!({"model":"gpt-5.4","input":"resume","client_metadata":{"session_id":"root","thread_id":"child","turn_id":"legacy-turn"}}).as_object().unwrap().clone()).unwrap(),
    ));
    let stream = provider
        .clone()
        .execute(
            planned_request("openai", resume),
            preferred_context("req_legacy_resume", contract_account_scope()),
        )
        .await
        .unwrap();
    assert_eq!(
        stream.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    drop(stream);
    for attempt in [
        preferred_context("req_legacy_image", contract_account_scope()),
        context("req_legacy_strict_image", CancellationToken::new()),
    ] {
        let stream = provider
            .clone()
            .execute(
                planned_provider_endpoint_request(
                    "openai",
                    image_for_turn(ImageRequestKind::Generation, "legacy-turn"),
                ),
                attempt,
            )
            .await
            .unwrap();
        assert_eq!(
            stream.metadata().provider_account_id().as_str(),
            "acct_subagent_a"
        );
    }
    assert_eq!(
        affinity
            .load_alias(&provider_kind, &turn_key)
            .await
            .unwrap(),
        Some(legacy)
    );
}

#[tokio::test]
async fn smart_dialogues_isolate_roots_and_only_accept_independent_fallback() {
    use gateway_core::settings::{SessionRoutingMode, SmartSessionAdmission, SmartSessionSettings};
    let store = Arc::new(MemoryAccountStore::default());
    for id in ["acct_subagent_a", "acct_subagent_b"] {
        create_account(&store, id).await;
    }
    let server = MockServer::start().await;
    let affinity = Arc::new(MemorySessionAffinity::default());
    let provider = provider_with_affinity_and_base_url(&store, affinity.clone(), server.uri());
    let execute = |session: Option<&str>, input: Value, key: i64, owner: &str, admission| {
        let scope = Arc::new(FrozenAccountScope::new(
            Arc::new(RuntimeAccountDirectory::new(BTreeMap::from([(
                ProviderAccountId::new(owner).unwrap(),
                RuntimeAccount::new(ProviderKind::new("openai").unwrap(), BTreeSet::new()),
            )]))),
            ClientRoutingScope::all_accounts(),
        ));
        let payload = ProtocolPayload::json_object(
            "openai",
            json!({"model":"gpt-5.4","input":input})
                .as_object()
                .unwrap()
                .clone(),
        )
        .unwrap()
        .with_context(Map::from_iter([
            ("session_id".into(), json!(session)),
            ("sub2api_user_id".into(), json!(42)),
            ("sub2api_key_id".into(), json!(key)),
            ("use_websocket".into(), json!(false)),
        ]));
        provider.clone().execute(
            planned_request(
                "openai",
                Operation::Generate(GenerateRequest::from_protocol_payload(payload)),
            ),
            routed_context_with_smart(
                ROUTE_KEY_A,
                SessionRoutingMode::Sub2apiUser,
                None,
                None,
                scope,
                Some(SmartSessionSettings {
                    client_key_ids: vec![ROUTE_KEY_A.into()],
                    admission,
                    idle_hours: 720,
                    creation_minutes: 10,
                }),
            ),
        )
    };
    let a = uuid::Uuid::now_v7().to_string();
    let b = uuid::Uuid::now_v7().to_string();
    use SmartSessionAdmission::{Drain, Open};
    let desktop = json!([{"type":"function_call_output","namespace":"agent","name":"ide_context","output":"workspace info"},{"role":"user","content":"hello"}]);
    let fresh = uuid::Uuid::now_v7().to_string();
    let first = execute(Some(&fresh), desktop.clone(), 7, "acct_subagent_a", Open)
        .await
        .expect("an explicit new smart root can include Desktop context");
    assert_eq!(
        first.metadata().provider_account_id().as_str(),
        "acct_subagent_a"
    );
    drop(first);
    for (session, key, owner, admission) in [
        (Some(a.as_str()), 7, "acct_subagent_a", Open),
        (Some(b.as_str()), 7, "acct_subagent_b", Open),
        (Some(a.as_str()), 8, "acct_subagent_a", Drain),
        (None, 7, "acct_subagent_b", Open),
        (None, 8, "acct_subagent_b", Open),
    ] {
        let response = execute(session, json!("hi"), key, owner, admission)
            .await
            .unwrap();
        assert_eq!(response.metadata().provider_account_id().as_str(), owner);
    }
    let text = json!([{"role":"assistant","content":[{"type":"output_text","text":"past"}]},{"role":"user","content":"continue"}]);
    let resumed = execute(None, text, 8, "acct_subagent_b", Open)
        .await
        .unwrap();
    assert_eq!(
        resumed.metadata().provider_account_id().as_str(),
        "acct_subagent_b"
    );
    drop(resumed);
    let tool_session = uuid::Uuid::now_v7().to_string();
    for (session, input, admission) in [
        (None, desktop.clone(), Open),
        (Some("old-dialogue"), desktop, Open),
        (
            Some(tool_session.as_str()),
            json!([{"type":"function_call_output","namespace":"agent","name":"ide_context","call_id":"call_1","output":"result"},{"role":"user","content":"continue"}]),
            Open,
        ),
        (
            None,
            json!([{"type":"function_call_output","call_id":"call","output":"result"}]),
            Open,
        ),
        (Some("old-dialogue"), json!("hello"), Open),
        (Some(a.as_str()), json!("wrong owner"), Open),
        (Some("new"), json!("hi"), Drain),
    ] {
        let error = execute(session, input, 8, "acct_subagent_b", admission)
            .await
            .err()
            .unwrap();
        assert_eq!(error.send_state(), UpstreamSendState::NotSent);
        assert!(error.retry_is_prohibited());
    }
    assert_eq!(affinity.binding_count(), 4);
}
