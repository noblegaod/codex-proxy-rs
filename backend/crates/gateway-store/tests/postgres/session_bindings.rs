//! 智能会话并发首绑、重启读回、暂停与恢复

use super::TestDatabase;
use gateway_core::account::ProviderAccountId;
use gateway_core::policy::ClientApiKeyId;
use gateway_core::provider_ports::{
    ProviderAccountAdmission, ProviderSessionAffinityKey, ProviderSessionAffinityPort,
    ProviderSessionClaim, SessionBlock, SmartSessionRequest,
};
use gateway_core::routing::ProviderKind;
use gateway_store::redis::RedisProviderSessionAffinityRepository;
use std::time::Duration;

#[tokio::test]
async fn smart_session_atomic_claim_pause_and_reopen() {
    let Some(db) = TestDatabase::create("smart_sessions").await else {
        return;
    };
    let Some(url) = crate::support::test_env("CPR_TEST_REDIS_URL") else {
        db.close().await;
        return;
    };
    let connection = redis::Client::open(url)
        .unwrap()
        .get_connection_manager()
        .await
        .unwrap();
    let repo = || {
        RedisProviderSessionAffinityRepository::new(connection.clone(), "smart-session-test")
            .unwrap()
            .with_smart_sessions(db.pool.clone())
    };
    let a = repo();
    let b = repo();
    let provider = ProviderKind::new("openai").unwrap();
    let owner = ProviderAccountId::new("acct_smart").unwrap();
    sqlx::query("insert into provider_accounts(id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,credential_observed_at,created_at,updated_at) values('acct_smart','openai','Test','oauth','{}',false,now(),now(),now())").execute(&db.pool).await.unwrap();
    let scope = SmartSessionRequest {
        user: 42,
        dispatch: Some(("dispatch-a".into(), "input-a".into())),
        request_id: "req_smart".into(),
        compatibility: false,
        previous: None,
        drain: false,
        client_key: ClientApiKeyId::new("key_0000000000000000000000000000000a").unwrap(),
    };
    use gateway_core::settings::{
        SessionRouting, SessionRoutingMode, SmartSessionAdmission, SmartSessionSettings,
    };
    use gateway_store::postgres::{PgRuntimeSettingsRepository, RuntimeSettingsRepository};
    let settings = PgRuntimeSettingsRepository::new(db.pool.clone());
    let mut pilot = super::runtime_settings::settings_with_margin(600);
    pilot.values.openai_request_settings.session_routing = Some(SessionRouting {
        mode: SessionRoutingMode::Sub2apiUser,
        client_key_ids: vec![scope.client_key.as_str().to_owned()],
        creation_minutes: 10,
        renewal_minutes: 5,
        queue_minutes: 0,
        adopt_existing: false,
        require_installation: true,
        smart_session: Some(SmartSessionSettings {
            admission: SmartSessionAdmission::Open,
            creation_minutes: 10,
            idle_hours: 720,
            client_key_ids: vec![scope.client_key.as_str().to_owned()],
        }),
    });
    settings.update_runtime_settings(pilot).await.unwrap();
    let key = ProviderSessionAffinityKey::try_new("root")
        .unwrap()
        .with_smart_session(scope.clone());
    let identity = ProviderSessionAffinityKey::try_new("outbound").unwrap();
    let claim = ProviderSessionClaim {
        key: &key,
        expected: None,
        account: &owner,
        identity: Some(&identity),
        ttl: Duration::from_secs(3600),
        renewal_interval: Duration::from_secs(300),
    };
    let (one, two) = tokio::join!(
        a.admit_account(&provider, ProviderAccountAdmission::Session(claim)),
        b.admit_account(&provider, ProviderAccountAdmission::Session(claim))
    );
    assert_ne!(one.unwrap(), two.unwrap());
    let current = repo().load(&provider, &key).await.unwrap().unwrap();
    assert_eq!(current.account_id(), &owner);
    let duplicate = ProviderSessionAffinityKey::try_new("duplicate")
        .unwrap()
        .with_smart_session(SmartSessionRequest {
            request_id: "req_duplicate".into(),
            ..scope.clone()
        });
    let err = a
        .admit_account(
            &provider,
            ProviderAccountAdmission::Session(ProviderSessionClaim {
                key: &duplicate,
                ..claim
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.kind(),
        gateway_core::provider_ports::ProviderStoreErrorKind::Conflict
    );
    assert!(a.load(&provider, &duplicate).await.unwrap().is_none());
    let child = ProviderSessionAffinityKey::try_new("child")
        .unwrap()
        .with_smart_session(SmartSessionRequest {
            previous: Some("root".into()),
            dispatch: None,
            request_id: "req_child".into(),
            ..scope
        });
    assert_eq!(
        a.load(&provider, &child).await.unwrap().unwrap().blocked,
        Some(SessionBlock::Pending)
    );
    sqlx::query("update smart_session_bindings set pending_request=null")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(
        b.admit_account(
            &provider,
            ProviderAccountAdmission::Session(ProviderSessionClaim {
                key: &child,
                expected: Some(&current),
                ..claim
            })
        )
        .await
        .unwrap()
    );
    for (left, paused) in [
        (Some(500), true),
        (None, true),
        (Some(800), true),
        (Some(1000), false),
    ] {
        assert_eq!(
            a.paused_accounts(&[(owner.clone(), left, None)])
                .await
                .unwrap()
                .contains(&owner),
            paused
        );
    }
    use gateway_admin::model::{
        MutationActor, MutationContext,
        settings::{BindingAction, BindingChange, BindingQuery, BindingView},
    };
    let manager = gateway_store::postgres::PgControlPlaneRepository::new(db.pool.clone());
    let actor = MutationContext {
        actor: MutationActor::AdminApiKey,
        request_id: "req_binding_test".into(),
    };
    let change = |target: &str, action, revision: &str| BindingChange {
        action,
        target: target.into(),
        revision: revision.into(),
        reason: "maintenance".into(),
    };
    for view in [
        BindingView::Sessions,
        BindingView::Users,
        BindingView::Accounts,
        BindingView::Issues,
    ] {
        let page = manager
            .session_bindings(BindingQuery {
                view: Some(view),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(page.total, if view == BindingView::Issues { 0 } else { 1 });
    }
    let detail = manager
        .session_bindings(BindingQuery {
            root: Some("root".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(detail.recent.len(), 2);
    assert_eq!(detail.items[0].branches, 1);
    manager
        .change_binding(change(owner.as_str(), BindingAction::Pause, "0"), &actor)
        .await
        .unwrap();
    assert!(
        a.paused_accounts(&[(owner.clone(), Some(9999), None)])
            .await
            .unwrap()
            .contains(&owner)
    );
    manager
        .change_binding(change(owner.as_str(), BindingAction::Resume, "1"), &actor)
        .await
        .unwrap();
    manager
        .change_binding(
            change("root", BindingAction::Freeze, current.revision()),
            &actor,
        )
        .await
        .unwrap();
    assert!(
        manager
            .change_binding(
                change("root", BindingAction::Unfreeze, current.revision()),
                &actor
            )
            .await
            .is_err()
    );
    assert_eq!(
        a.load(&provider, &child).await.unwrap().unwrap().blocked,
        Some(SessionBlock::Frozen)
    );
    assert!(
        !a.admit_account(
            &provider,
            ProviderAccountAdmission::Session(ProviderSessionClaim {
                expected: Some(&current),
                ..claim
            })
        )
        .await
        .unwrap()
    );
    let frozen = a.load(&provider, &key).await.unwrap().unwrap();
    manager
        .change_binding(
            change("root", BindingAction::Unfreeze, frozen.revision()),
            &actor,
        )
        .await
        .unwrap();
    let active = a.load(&provider, &key).await.unwrap().unwrap();
    assert_eq!(active.blocked, None);
    assert!(
        settings
            .update_runtime_settings(super::runtime_settings::settings_with_margin(600))
            .await
            .is_err()
    );
    assert!(
        manager
            .change_binding(
                change("root", BindingAction::Terminate, active.revision()),
                &actor
            )
            .await
            .is_err()
    );
    sqlx::query("update smart_session_requests set admitted_at=now()-interval '1 hour'")
        .execute(&db.pool)
        .await
        .unwrap();
    manager
        .change_binding(
            change("root", BindingAction::Terminate, active.revision()),
            &actor,
        )
        .await
        .unwrap();
    assert_eq!(
        a.load(&provider, &child).await.unwrap().unwrap().blocked,
        Some(SessionBlock::Terminated)
    );
    let audits: i64 = sqlx::query_scalar(
        "select count(*) from admin_audit_events where action='session_binding.change'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(audits, 5);
    settings
        .update_runtime_settings(super::runtime_settings::settings_with_margin(600))
        .await
        .unwrap();
    db.close().await;
}
