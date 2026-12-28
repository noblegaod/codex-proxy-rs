//! 验证专用分组、密钥和一次性接入码的事务边界
use super::TestDatabase;
use gateway_admin::{
    model::{MutationActor, MutationContext},
    ports::store::ClientKeyStore,
};
use gateway_store::postgres::PgAdminClientKeyStore;
use uuid::Uuid;

#[tokio::test]
async fn quick_link_is_atomic_scoped_and_single_use() {
    let Some(db) = TestDatabase::create("quick_link").await else {
        return;
    };
    let store = PgAdminClientKeyStore::new(db.pool.clone());
    let ctx = MutationContext {
        actor: MutationActor::AdminApiKey,
        request_id: "test-provision".into(),
    };
    sqlx::query("insert into provider_accounts(id,provider_kind,name,authentication_kind,provider_credentials_json,has_refresh_token,credential_observed_at,created_at,updated_at)
        values('acct_a','openai','Alice','oauth','{}',false,now(),now(),now()),('acct_b','openai','Bob','oauth','{}',false,now(),now(),now())")
        .execute(&db.pool).await.unwrap();
    let make = || Uuid::new_v4().simple().to_string();
    let (a, b) = tokio::join!(
        store.quick_link("acct_a", make(), None, &ctx),
        store.quick_link("acct_a", make(), None, &ctx)
    );
    let (a, b) = (a.unwrap().1, b.unwrap().1);
    assert_eq!(a.group_id, b.group_id);
    assert_eq!(a.key_id, b.key_id);
    assert_ne!(a.key_created, b.key_created);
    assert!(!a.routing_ready);
    sqlx::query("update account_groups set name='legacy' where id=$1")
        .bind(&a.group_id)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("update runtime_settings set openai_request_settings_json=jsonb_set(openai_request_settings_json,'{sessionRouting}',$1::jsonb) where id=1")
        .bind(sqlx::types::Json(serde_json::json!({"mode":"sub2api_user","clientKeyIds":[a.key_id],"renewalMinutes":5,"queueMinutes":0,"creationMinutes":10,"requireInstallation":true,"adoptExisting":false}))).execute(&db.pool).await.unwrap();
    sqlx::query("update client_api_keys set name='old-key' where id=$1")
        .bind(&a.key_id)
        .execute(&db.pool)
        .await
        .unwrap();
    let hash = make();
    let link = store
        .quick_link("acct_a", make(), Some(hash.clone()), &ctx)
        .await
        .unwrap()
        .1;
    assert!(link.routing_ready);
    assert_eq!(link.key_name, "old-key");
    assert_eq!(link.key_id, a.key_id);
    assert_eq!(link.group_name, "legacy");
    assert!(
        store
            .relay_link(&hash, false)
            .await
            .unwrap()
            .unwrap()
            .client_key
            .is_none()
    );
    let (r1, r2) = tokio::join!(store.relay_link(&hash, true), store.relay_link(&hash, true));
    assert_ne!(r1.unwrap().is_some(), r2.unwrap().is_some());
    let hash = make();
    store
        .quick_link("acct_a", make(), Some(hash.clone()), &ctx)
        .await
        .unwrap();
    sqlx::query("update client_api_keys set name='Alice' where id=$1")
        .bind(&a.key_id)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("insert into account_group_accounts values($1,'acct_b',now())")
        .bind(&a.group_id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(store.relay_link(&hash, true).await.unwrap().is_none());
    assert!(
        store
            .quick_link("acct_a", make(), None, &ctx)
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from client_api_keys")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        1
    );
    db.close().await;
}
