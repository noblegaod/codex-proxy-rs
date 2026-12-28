//! 验证 OpenAI 凭据删除、导入错误、授权重试与重新授权边界

use gateway_core::account::ProviderAccountId;

use gateway_admin::{
    model::provider_credentials::{
        AuthorizationMutationTarget, CompleteAuthorization, CredentialDeletion, ImportCredentials,
        StartAuthorization,
    },
    ports::provider::ProviderAdminErrorKind,
};

use super::super::accounts::{
    FakeAccountStore, FakeProviderAdmin, context, document, events, recorded, revision,
};
use super::service;

#[tokio::test]
async fn cooldown_stops_dispatch_and_inspection_and_survives_restart() {
    use gateway_admin::ports::store::AccountStore;
    let log = events();
    let store = FakeAccountStore::new("openai", log.clone());
    let provider = FakeProviderAdmin::new("openai", log.clone());
    let services = service(provider.clone(), store.clone()).await;
    let id = ProviderAccountId::new("acct_test").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ops = services.credential_ops();
    ops.restore(dir.path()).await.unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.configure_recovery(&id, true).await.unwrap();
    ops.cooldown(&context("cool"), &id).await.unwrap();
    assert!(
        !store
            .load_account_record(&id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    let row = &ops.states().await[id.as_str()];
    let since = row.cooldown.as_ref().unwrap().started_at.unwrap();
    assert!(row.next_at.is_none() && row.recovery.queued_revision.is_none());
    assert!(ops.cooldown(&context("again"), &id).await.is_err());
    assert_eq!(
        recorded(&log)
            .iter()
            .filter(|e| **e == "provider.logout_all")
            .count(),
        1
    );
    let restarted = service(provider, store).await;
    let ops = restarted.credential_ops();
    ops.restore(dir.path()).await.unwrap();
    ops.schedule(&id, "refreshed").await;
    ops.set_rules(ops.rules().await).await.unwrap();
    assert!(ops.inspect(&id, true).await.is_err());
    assert!(ops.remove(&id).await.is_err());
    let row = &ops.states().await[id.as_str()];
    assert_eq!(row.cooldown.as_ref().unwrap().started_at, Some(since));
    assert!(row.next_at.is_none());
    assert!(row.recovery.enabled && row.enabled);
}

#[tokio::test]
async fn relogin_requires_the_selected_proxy_and_a_fresh_successful_probe() {
    use gateway_admin::{
        model::proxies::AccountProxySelection,
        ports::{provider::CredentialProbe, store::AccountStore},
    };
    use gateway_core::account::OutboundProxy;
    let log = events();
    let mut account = super::account_record("openai");
    account.outbound_proxy_id = Some("proxy_a".into());
    account.outbound_proxy = Some(OutboundProxy::parse("socks5://127.0.0.1:9000").unwrap());
    let store = FakeAccountStore::with_account(account.clone(), log.clone());
    let provider = FakeProviderAdmin::new("openai", log);
    let services = service(provider.clone(), store.clone()).await;
    let ops = services.credential_ops();
    let id = ProviderAccountId::new("acct_test").unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.cooldown(&context("cool"), &id).await.unwrap();
    let start = |proxy| StartAuthorization {
        reauthorization: Some(id.clone()),
        name: "same".into(),
        context: context("start"),
        outbound_proxy: proxy,
    };
    assert!(
        ops.start_relogin(services.credentials(), start(None))
            .await
            .is_err()
    );
    let flow = ops
        .start_relogin(
            services.credentials(),
            start(Some(AccountProxySelection::Saved("proxy_a".into()))),
        )
        .await
        .unwrap();
    let pending = provider.pending().unwrap();
    assert_eq!(pending.outbound_proxy_id(), Some("proxy_a"));
    assert_eq!(pending.outbound_proxy(), account.effective_outbound_proxy());
    let complete = || CompleteAuthorization {
        context: context("finish"),
        flow_id: flow.flow_id.clone(),
        callback_url: "http://localhost/callback?code=test&state=test".into(),
        settings: None,
    };
    let mut wrong = complete();
    wrong.flow_id = "other-flow".into();
    assert!(
        ops.complete_relogin(services.credentials(), &id, wrong)
            .await
            .is_err()
    );
    account.enabled = false;
    account.outbound_proxy_enabled = false;
    store.set_accounts(vec![account.clone()]);
    assert!(
        ops.complete_relogin(services.credentials(), &id, complete())
            .await
            .is_err()
    );
    assert!(provider.pending().is_some());
    account.outbound_proxy_enabled = true;
    store.set_accounts(vec![account]);
    *provider.probe.lock().unwrap() = CredentialProbe::Unauthorized;
    let error = ops
        .complete_relogin(services.credentials(), &id, complete())
        .await
        .unwrap_err();
    assert!(error.message().contains("巡检"), "{error:?}");
    assert!(
        !store
            .load_account_record(&id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    assert!(ops.states().await[id.as_str()].cooldown.is_some());
    *provider.probe.lock().unwrap() = CredentialProbe::Models(3);
    ops.complete_relogin(services.credentials(), &id, complete())
        .await
        .unwrap();
    assert!(
        store
            .load_account_record(&id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    let row = &ops.states().await[id.as_str()];
    assert!(row.cooldown.is_none() && row.next_at.is_some());
    assert_eq!(row.history[0].models, 3);
    assert!(
        ops.complete_relogin(services.credentials(), &id, complete())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cooldown_does_not_claim_remote_logout_on_failure() {
    use gateway_admin::ports::store::AccountStore;
    let log = events();
    let mut account = super::account_record("openai");
    account.enabled = false;
    let store = FakeAccountStore::with_account(account, log.clone());
    let provider = FakeProviderAdmin::new("openai", log);
    let services = service(provider.clone(), store.clone()).await;
    let ops = services.credential_ops();
    let id = ProviderAccountId::new("acct_test").unwrap();
    provider.fail_next(ProviderAdminErrorKind::Unavailable);
    assert!(ops.cooldown(&context("cool"), &id).await.is_err());
    assert!(
        ops.states().await[id.as_str()]
            .cooldown
            .as_ref()
            .unwrap()
            .started_at
            .is_none()
    );
    assert!(
        !store
            .load_account_record(&id)
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
    ops.confirm_logout(&id).await.unwrap();
    assert!(
        ops.states().await[id.as_str()]
            .cooldown
            .as_ref()
            .unwrap()
            .started_at
            .is_some()
    );
    assert!(ops.confirm_logout(&id).await.is_err());
}

#[tokio::test]
async fn protected_renewal_rejects_identity_change_before_commit() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    let store = FakeAccountStore::new("openai", events.clone());
    let services = service(provider.clone(), store.clone()).await;
    let kind = gateway_core::routing::ProviderKind::new("openai").unwrap();
    *provider.new_identity.lock().unwrap() =
        Some(gateway_core::account::ProviderAccountIdentity::new(
            "other-user".into(),
            Some("other-workspace".into()),
        ));
    services
        .credentials()
        .for_provider(&kind)
        .unwrap()
        .start_authorization(StartAuthorization {
            context: context("start"),
            name: "existing".into(),
            outbound_proxy: None,
            reauthorization: Some(ProviderAccountId::new("acct_test").unwrap()),
        })
        .await
        .unwrap();
    let err = services
        .credentials()
        .complete_with_identity_policy(
            &kind,
            CompleteAuthorization {
                context: context("finish"),
                flow_id: "flow-test".into(),
                callback_url: "http://localhost/callback?code=test&state=test".into(),
                settings: None,
            },
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind(), gateway_admin::model::AdminErrorKind::Conflict);
    assert!(!recorded(&events).contains(&"store.commit_authorization"));
    assert!(store.audit_requests().is_empty());
}

#[tokio::test]
async fn inspections_persist_backoff_and_respect_pause() {
    let log = events();
    let store = FakeAccountStore::new("openai", log.clone());
    let services = service(FakeProviderAdmin::new("openai", log.clone()), store.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let id = ProviderAccountId::new("acct_test").unwrap();
    let ops = services.credential_ops();
    ops.restore(dir.path()).await.unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.inspect(&id, false).await.unwrap();
    let snapshot = ops.states().await;
    let row = &snapshot[id.as_str()];
    assert_eq!(row.history[0].result, "empty");
    assert_eq!(
        row.next_at.unwrap() - row.history[0].at,
        chrono::TimeDelta::minutes(5)
    );
    ops.inspect(&id, false).await.unwrap();
    ops.inspect(&id, true).await.unwrap();
    ops.configure(&id, false).await.unwrap();
    let restarted = service(FakeProviderAdmin::new("openai", log), store).await;
    let restored = restarted.credential_ops();
    restored.restore(dir.path()).await.unwrap();
    restored.inspect(&id, false).await.unwrap();
    let snapshot = restored.states().await;
    let row = &snapshot[id.as_str()];
    assert_eq!(row.history.len(), 2);
    assert_eq!(row.failures, 2);
    assert!(row.next_at.is_none());
    assert!(!row.enabled);
}

#[tokio::test]
async fn inspection_skips_do_not_count_as_failures_and_manual_checks_respect_proxy_state() {
    let log = events();
    let mut account = super::account_record("openai");
    account.enabled = false;
    let store = FakeAccountStore::with_account(account.clone(), log.clone());
    let services = service(FakeProviderAdmin::new("openai", log), store.clone()).await;
    let ops = services.credential_ops();
    let dir = tempfile::tempdir().unwrap();
    let id = ProviderAccountId::new("acct_test").unwrap();
    tokio::fs::write(
        dir.path().join("credential-inspections.json"),
        br#"{"acct_test":{"enabled":true,"failures":6,"history":[{"source":"scheduled","at":"2025-01-01T00:00:00Z","result":"disabled","models":0}]}}"#,
    )
    .await
    .unwrap();
    ops.restore(dir.path()).await.unwrap();
    assert_eq!(ops.states().await[id.as_str()].failures, 0);
    let mut rules = ops.rules().await;
    rules.interval_minutes = 45;
    rules.failure_threshold = 1;
    rules.cooldown_minutes = 60;
    ops.set_rules(rules).await.unwrap();
    ops.inspect(&id, false).await.unwrap();
    let row = &ops.states().await[id.as_str()];
    assert_eq!(row.history[0].result, "account_disabled");
    assert_eq!(row.failures, 0);
    assert_eq!(
        row.next_at.unwrap() - row.history[0].at,
        chrono::TimeDelta::minutes(45)
    );
    ops.inspect(&id, true).await.unwrap();
    let row = &ops.states().await[id.as_str()];
    assert_eq!(row.history[0].result, "empty");
    assert_eq!(
        row.next_at.unwrap() - row.history[0].at,
        chrono::TimeDelta::minutes(60)
    );
    account.outbound_proxy_enabled = false;
    store.set_accounts(vec![account]);
    ops.inspect(&id, true).await.unwrap();
    ops.restore(dir.path()).await.unwrap();
    let row = &ops.states().await[id.as_str()];
    assert_eq!(row.history[0].result, "proxy_disabled");
    assert_eq!(row.failures, 0);
    assert_eq!(ops.rules().await, rules);
    rules.interval_minutes = 0;
    assert!(ops.set_rules(rules).await.is_err());
}

#[tokio::test]
async fn inspection_recovery_survives_restart_and_stops_at_budget_without_enabling_a_paused_account()
 {
    use gateway_core::account::CredentialState;
    let log = events();
    let mut account = super::account_record("openai");
    account.credential_state = CredentialState::Expired;
    let store = FakeAccountStore::with_account(account.clone(), log.clone());
    let provider = FakeProviderAdmin::new("openai", log.clone());
    let services = service(provider.clone(), store.clone()).await;
    let ops = services.credential_ops();
    let dir = tempfile::tempdir().unwrap();
    let id = ProviderAccountId::new("acct_test").unwrap();
    ops.restore(dir.path()).await.unwrap();
    let mut rules = ops.rules().await;
    rules.refresh_limit = 1;
    ops.set_rules(rules).await.unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.configure_recovery(&id, true).await.unwrap();
    ops.inspect(&id, false).await.unwrap();
    assert!(
        ops.states().await[id.as_str()]
            .recovery
            .queued_revision
            .is_none()
    );
    ops.inspect(&id, true).await.unwrap();
    ops.restore(dir.path()).await.unwrap();
    assert_eq!(
        ops.states().await[id.as_str()].recovery.queued_revision,
        Some(1)
    );
    provider.fail_next(ProviderAdminErrorKind::Unavailable);
    ops.inspect(&id, false).await.unwrap();
    let row = &ops.states().await[id.as_str()];
    assert!(row.enabled && row.recovery.exhausted);
    assert_eq!(row.recovery.failures, 1);
    assert_eq!(row.recovery.history[0].result, "unavailable");
    ops.configure(&id, false).await.unwrap();
    ops.resume_budget(&id).await.unwrap();
    let row = &ops.states().await[id.as_str()];
    assert!(!row.enabled && !row.recovery.exhausted);
    assert!(row.recovery.cooldown_until.unwrap() > chrono::Utc::now());
    assert!(row.next_at.is_none());
    ops.remove(&id).await.unwrap();
    ops.restore(dir.path()).await.unwrap();
    assert!(ops.states().await.is_empty());
    assert!(!recorded(&log).contains(&"store.commit_refresh"));
}

#[tokio::test]
async fn inspection_rechecks_revision_and_never_renews_on_transient_failures() {
    use gateway_core::account::CredentialState;
    let log = events();
    let mut account = super::account_record("openai");
    let store = FakeAccountStore::with_account(account.clone(), log.clone());
    let services = service(FakeProviderAdmin::new("openai", log.clone()), store.clone()).await;
    let ops = services.credential_ops();
    let id = ProviderAccountId::new("acct_test").unwrap();
    let mut rules = ops.rules().await;
    rules.failure_threshold = 1;
    ops.set_rules(rules).await.unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.configure_recovery(&id, true).await.unwrap();
    ops.inspect(&id, false).await.unwrap();
    assert_eq!(ops.states().await[id.as_str()].recovery.auth_failures, 0);
    account.credential_state = CredentialState::Expired;
    store.set_accounts(vec![account.clone()]);
    ops.inspect(&id, true).await.unwrap();
    assert_eq!(
        ops.states().await[id.as_str()].recovery.queued_revision,
        Some(1)
    );
    account.credential_revision = revision(2);
    account.credential_state = CredentialState::Ready;
    store.set_accounts(vec![account]);
    ops.inspect(&id, false).await.unwrap();
    assert!(
        ops.states().await[id.as_str()]
            .recovery
            .queued_revision
            .is_none()
    );
    assert!(!recorded(&log).contains(&"provider.prepare_refresh"));
}

#[tokio::test]
async fn inspection_only_renews_after_consecutive_rejections_and_requires_fresh_verification() {
    use gateway_admin::ports::provider::CredentialProbe;
    let log = events();
    let store = FakeAccountStore::new("openai", log.clone());
    let provider = FakeProviderAdmin::new("openai", log.clone());
    let services = service(provider.clone(), store).await;
    let ops = services.credential_ops();
    let id = ProviderAccountId::new("acct_test").unwrap();
    ops.configure(&id, true).await.unwrap();
    ops.configure_recovery(&id, true).await.unwrap();
    for probe in [
        CredentialProbe::Unauthorized,
        CredentialProbe::RateLimited,
        CredentialProbe::Forbidden,
        CredentialProbe::Unauthorized,
    ] {
        *provider.probe.lock().unwrap() = probe;
        ops.inspect(&id, true).await.unwrap();
        assert!(
            ops.states().await[id.as_str()]
                .recovery
                .queued_revision
                .is_none()
        );
    }
    ops.inspect(&id, true).await.unwrap();
    ops.inspect(&id, false).await.unwrap();
    let state = &ops.states().await[id.as_str()];
    assert!(state.recovery.verifying);
    assert_eq!(state.pending.as_deref(), Some("refreshed"));
    assert!(recorded(&log).contains(&"store.commit_refresh"));
    *provider.probe.lock().unwrap() = CredentialProbe::Models(12);
    ops.inspect(&id, false).await.unwrap();
    let state = &ops.states().await[id.as_str()];
    assert!(!state.recovery.verifying);
    assert_eq!(state.history[0].models, 12);
    assert_eq!(state.recovery.history[0].result, "refreshed");
}

#[tokio::test]
async fn openai_delete_should_commit_then_release_provider_resources() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    let store = FakeAccountStore::new("openai", events.clone());
    let services = service(provider, store.clone()).await;

    services
        .credentials()
        .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
        .unwrap()
        .delete(deletion("acct_test"))
        .await
        .expect("delete credential");

    assert_eq!(
        recorded(&events),
        [
            "store.credential_details",
            "store.delete",
            "provider.account_unavailable",
            "provider.account_facts_changed",
        ]
    );
    assert_eq!(store.audit_requests(), ["request-openai"]);
}

#[tokio::test]
async fn openai_import_should_expose_only_explicit_public_errors_without_committing() {
    use gateway_admin::model::AdminErrorKind;

    for (provider_kind, admin_kind) in [
        (ProviderAdminErrorKind::Invalid, AdminErrorKind::Invalid),
        (
            ProviderAdminErrorKind::Unavailable,
            AdminErrorKind::Unavailable,
        ),
        (
            ProviderAdminErrorKind::BadGateway,
            AdminErrorKind::BadGateway,
        ),
    ] {
        let events = events();
        let provider = FakeProviderAdmin::new("openai", events.clone());
        provider.fail_next_with_public_message(provider_kind, "PAT 验证失败，请检查令牌");
        let store = FakeAccountStore::new("openai", events.clone());
        let services = service(provider, store.clone()).await;
        let error = services
            .credentials()
            .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
            .unwrap()
            .import_document(ImportCredentials {
                outbound_proxy_id: None,
                settings: None,
                context: context("import-openai-pat-failure"),
                document: document(),
            })
            .await
            .expect_err("validation must fail before committing accounts");
        assert_eq!(error.kind(), admin_kind);
        assert_eq!(error.to_string(), "PAT 验证失败，请检查令牌");
        assert!(!format!("{error:?}").contains("secret token"));
        assert_eq!(recorded(&events), ["provider.prepare_import"]);
        assert!(store.audit_requests().is_empty());
    }
}

#[tokio::test]
async fn openai_authorization_store_failure_should_release_claim_for_retry() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    provider.retry_authorization_after_abort();
    let store = FakeAccountStore::new("openai", events.clone());
    store.fail_next_commit();
    let services = service(provider.clone(), store).await;
    let command = || CompleteAuthorization {
        settings: None,
        context: context("oauth-store-retry"),
        flow_id: "flow-test".to_owned(),
        callback_url: "http://localhost/callback?code=test&state=test".to_owned(),
    };

    services
        .credentials()
        .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
        .unwrap()
        .start_authorization(StartAuthorization {
            outbound_proxy: None,
            context: context("oauth-store-retry"),
            name: "new OpenAI credential".to_owned(),
            reauthorization: None,
        })
        .await
        .expect("start authorization");
    services
        .credentials()
        .complete_authorization(
            &gateway_core::routing::ProviderKind::new("openai").unwrap(),
            command(),
        )
        .await
        .expect_err("Store commit must fail");
    services
        .credentials()
        .complete_authorization(
            &gateway_core::routing::ProviderKind::new("openai").unwrap(),
            command(),
        )
        .await
        .expect("released claim must permit retry");

    provider.wait_for_quota_requests(1).await;

    assert_eq!(
        recorded(&events),
        [
            "provider.start_authorization",
            "provider.complete_authorization",
            "store.commit_authorization",
            "authorization_guard.abort",
            "provider.complete_authorization",
            "store.commit_authorization",
            "authorization_guard.commit",
            "provider.account_facts_changed",
            "store.load_account_record",
            "provider.quota",
        ]
    );
    assert!(provider.pending().is_none());
}

#[tokio::test]
async fn openai_import_provider_error_should_not_touch_store_transaction() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    provider.fail_next(ProviderAdminErrorKind::Invalid);
    let store = FakeAccountStore::new("openai", events.clone());
    let services = service(provider, store).await;

    services
        .credentials()
        .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
        .unwrap()
        .import_document(ImportCredentials {
            outbound_proxy_id: None,
            settings: None,
            context: context("import-openai-error"),
            document: document(),
        })
        .await
        .expect_err("invalid Provider document");

    assert_eq!(recorded(&events), ["provider.prepare_import"]);
}

#[tokio::test]
async fn openai_reauthorization_should_commit_after_credential_revision_advances() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    let store = FakeAccountStore::new("openai", events.clone());
    let services = service(provider.clone(), store.clone()).await;
    services
        .credentials()
        .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
        .unwrap()
        .start_authorization(StartAuthorization {
            outbound_proxy: None,
            context: context("oauth-start-openai"),
            name: "reauthorize".to_owned(),
            reauthorization: Some(ProviderAccountId::new("acct_test").expect("account ID")),
        })
        .await
        .expect("start reauthorization");

    let pending = provider.pending().expect("pending envelope");
    assert_eq!(pending.provider_kind().as_str(), "openai");
    assert_eq!(
        pending.owner_binding().started_request_id(),
        "oauth-start-openai"
    );
    assert!(matches!(
        pending.target(),
        AuthorizationMutationTarget::Reauthorize { account_id }
            if account_id.as_str() == "acct_test"
    ));
    assert!(!format!("{pending:?}").contains("admin-test"));

    provider.set_current_credential_revision(revision(2));

    let result = services
        .credentials()
        .complete_authorization(
            &gateway_core::routing::ProviderKind::new("openai").unwrap(),
            CompleteAuthorization {
                settings: None,
                context: context("oauth-complete-openai"),
                flow_id: "flow-test".to_owned(),
                callback_url: "http://localhost/callback?code=test&state=test".to_owned(),
            },
        )
        .await
        .expect("complete reauthorization");

    provider.wait_for_quota_requests(1).await;

    assert_eq!(result.credential_revision, Some(revision(3)));

    assert_eq!(
        recorded(&events),
        [
            "store.credential_details",
            "provider.start_authorization",
            "provider.complete_authorization",
            "store.commit_authorization",
            "guard.finish",
            "provider.account_facts_changed",
            "store.load_account_record",
            "provider.quota",
        ]
    );
    assert_eq!(provider.quota_requests().len(), 1);
    assert_eq!(store.audit_requests(), ["oauth-complete-openai"]);
}

fn deletion(account_id: &str) -> CredentialDeletion {
    CredentialDeletion {
        context: context("request-openai"),
        account_ids: vec![ProviderAccountId::new(account_id).expect("account ID")],
    }
}

#[tokio::test]
async fn reauthorization_with_import_settings_releases_claim_without_committing() {
    let events = events();
    let provider = FakeProviderAdmin::new("openai", events.clone());
    let store = FakeAccountStore::new("openai", events.clone());
    let services = service(provider, store.clone()).await;
    services
        .credentials()
        .for_provider(&gateway_core::routing::ProviderKind::new("openai").unwrap())
        .unwrap()
        .start_authorization(StartAuthorization {
            outbound_proxy: None,
            context: context("reauthorization-settings"),
            name: "existing account".to_owned(),
            reauthorization: Some(ProviderAccountId::new("acct_test").expect("account ID")),
        })
        .await
        .expect("start reauthorization");
    let error = services
        .credentials()
        .complete_authorization(
            &gateway_core::routing::ProviderKind::new("openai").unwrap(),
            CompleteAuthorization {
                settings: Some(super::super::accounts::import_settings()),
                context: context("reauthorization-settings"),
                flow_id: "flow-test".to_owned(),
                callback_url: "http://localhost/callback?code=test&state=test".to_owned(),
            },
        )
        .await
        .expect_err("reauthorization must preserve settings");
    assert_eq!(error.kind(), gateway_admin::model::AdminErrorKind::Invalid);
    assert!(!recorded(&events).contains(&"store.commit_authorization"));
    assert!(store.import_settings().is_empty());
}
