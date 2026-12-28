//! 同一事务内准备账号专用分组和入口密钥，只允许中继领取一次

use super::{
    account_groups::insert_account_group_in_transaction,
    append_admin_audit_event_in_transaction, bump_config_revision_in_transaction,
    client_keys::{NewClientApiKey, include_new_routing_key, insert_client_api_key_in_transaction},
};
use crate::{admin_revision, admin_store_error, mutation_audit};
use gateway_admin::{
    model::{
        MutationContext, Revision,
        account_groups::{AccountGroupColor, NewAccountGroup, validate_group_fields},
        audit::MutationAuditOperation,
        client_keys::{QuickLink, RelayLink},
    },
    ports::store::{AdminStoreError, AdminStoreErrorKind, AdminStoreResult},
};
use gateway_core::routing::AccountGroupId;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

fn unavailable(e: sqlx::Error) -> AdminStoreError {
    AdminStoreError::new(
        AdminStoreErrorKind::Unavailable,
        "quick link",
        "database unavailable",
    )
    .with_source(e)
}
fn conflict(message: &'static str) -> AdminStoreError {
    AdminStoreError::new(AdminStoreErrorKind::Conflict, "dedicated link", message)
}

pub(super) async fn prepare(
    pool: &PgPool,
    account: &str,
    secret: String,
    code_hash: Option<String>,
    actor: &MutationContext,
) -> AdminStoreResult<(Revision, QuickLink)> {
    // 和原有分组、密钥变更保持同一加锁顺序，重试时按实际归属复用
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let settings =
        sqlx::query("select config_revision from runtime_settings where id=1 for update")
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
    let a=sqlx::query("select name,enabled,concurrency_limit::bigint as concurrency_limit from provider_accounts where id=$1 and provider_kind='openai' for update")
        .bind(account).fetch_optional(&mut *tx).await.map_err(unavailable)?
        .ok_or_else(||conflict("未找到 OpenAI 账号，请刷新账号列表。"))?;
    let name: String = a.get("name");
    validate_group_fields(&name, None)
        .map_err(|_| conflict("请先编辑账号名称，使用 1–100 个字符。"))?;
    // 改过名称的专用入口按实际成员复用；多个匹配时不能猜测授权对象
    let mut keys=sqlx::query("select k.id,k.name,k.enabled and (starts_at is null or starts_at<=now()) and (expires_at is null or expires_at>now()) as usable,
        array(select account_group_id from client_api_key_groups where client_api_key_id=k.id) as groups
        from client_api_keys k where lower(k.name)=lower($1) or exists(
            select 1 from client_api_key_groups kg join account_group_accounts ag on ag.account_group_id=kg.account_group_id
            where kg.client_api_key_id=k.id and ag.provider_account_id=$2
              and not exists(select 1 from account_group_accounts x where x.account_group_id=ag.account_group_id and x.provider_account_id<>$2)
              and not exists(select 1 from client_api_key_groups y where y.client_api_key_id=k.id and y.account_group_id<>kg.account_group_id))
        limit 2")
        .bind(&name).bind(account).fetch_all(&mut *tx).await.map_err(unavailable)?;
    if keys.len() > 1 {
        return Err(conflict(
            "找到多个专用入口或同名密钥，请在 API 密钥中核对分组后重试。",
        ));
    }
    let key = keys.pop();
    if code_hash.is_some() && key.is_none() {
        return Err(conflict("原入口已变化，请关闭窗口后重新检查账号关联。"));
    }
    let key_name = key.as_ref().map_or_else(|| name.clone(), |k| k.get("name"));
    let existing_group = if let Some(k) = &key {
        let groups = k.get::<Vec<String>, _>("groups");
        if groups.len() != 1 || !k.get::<bool, _>("usable") {
            return Err(conflict(
                "同名密钥已停用、过期或不是单组密钥，请在 API 密钥中核对授权。",
            ));
        }
        Some(groups[0].clone())
    } else {
        None
    };
    let group=sqlx::query("select g.id,g.name,g.enabled,
        array(select provider_account_id from account_group_accounts where account_group_id=g.id) as members,
        exists(select 1 from client_api_key_groups where account_group_id=g.id) as in_use
        from account_groups g where case when $1::text is not null then g.id=$1 else lower(g.name)=lower($2) end")
        .bind(&existing_group).bind(&name).fetch_optional(&mut *tx).await.map_err(unavailable)?;
    let group_created = group.is_none();
    let key_created = key.is_none();
    let (group_id, group_name, add_member) = if let Some(g) = group {
        let members: Vec<String> = g.get("members");
        let can_fill = members.is_empty() && !g.get::<bool, _>("in_use") && key_created;
        if !g.get::<bool, _>("enabled")
            || (!can_fill && (members.len() != 1 || members[0] != account))
        {
            return Err(conflict(
                "关联分组已停用、属于其他账号或正在共享。请在分组管理核对，不会替换现有成员。",
            ));
        }
        (g.get("id"), g.get("name"), can_fill)
    } else {
        if existing_group.is_some() {
            return Err(conflict("关联分组不存在，请先核对密钥授权。"));
        }
        (
            format!("grp_{}", Uuid::now_v7().simple()),
            name.clone(),
            true,
        )
    };
    let key_id = key.map_or_else(
        || format!("key_{}", Uuid::now_v7().simple()),
        |k| k.get("id"),
    );
    let mut changes = Vec::new();
    let revision = if key_created {
        let rev = bump_config_revision_in_transaction(&mut tx)
            .await
            .map_err(|e| admin_store_error("quick link", e))?;
        if group_created {
            let command = NewAccountGroup {
                id: AccountGroupId::new(group_id.clone()).map_err(|_| conflict("分组编号无效"))?,
                name: name.clone(),
                description: None,
                color: AccountGroupColor::parse("#60A5FA80").expect("default group color"),
                fast_mode: Default::default(),
                model_access: Default::default(),
                allow_subagents: true,
                allow_image_generation: true,
            };
            insert_account_group_in_transaction(&mut tx, &command)
                .await
                .map_err(|e| admin_store_error("create dedicated group", e))?;
            changes.push("group_created".into());
        }
        if add_member {
            sqlx::query("insert into account_group_accounts(account_group_id,provider_account_id,created_at) values($1,$2,now())")
                .bind(&group_id).bind(account).execute(&mut *tx).await.map_err(unavailable)?;
            changes.push("group_membership".into());
        }
        let command = NewClientApiKey {
            id: key_id.clone(),
            name: name.clone(),
            label: None,
            group_ids: vec![group_id.clone()],
            key: secret,
            request_profile_overrides: Default::default(),
            validity: Default::default(),
            peer_sharing: Default::default(),
            budget: Default::default(),
            max_concurrency: 0,
            requests_per_minute: 0,
        };
        insert_client_api_key_in_transaction(&mut tx, &command)
            .await
            .map_err(|e| admin_store_error("create dedicated key", e))?;
        changes.push("client_key_created".into());
        if include_new_routing_key(&mut tx, &key_id)
            .await
            .map_err(|_| conflict("无法加入当前会话策略，请核对生效密钥数量和路由配置。"))?
        {
            changes.push("session_routing".into());
        }
        rev
    } else {
        crate::Revision::new(settings.get::<i64, _>("config_revision") as u64)
            .map_err(|e| admin_store_error("quick link", e))?
    };
    let routing_ready=sqlx::query_scalar::<_,bool>("select coalesce(openai_request_settings_json#>>'{sessionRouting,mode}'='sub2api_user'
        and (openai_request_settings_json#>'{sessionRouting,clientKeyIds}') ? $1,false) from runtime_settings where id=1")
        .bind(&key_id).fetch_one(&mut *tx).await.map_err(unavailable)?;
    let enabled = a.get::<bool, _>("enabled");
    if let Some(hash) = code_hash
        && routing_ready
        && enabled
    {
        sqlx::query("delete from sub2api_quick_links where expires_at<=now()")
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query("insert into sub2api_quick_links(code_hash,account_id,group_id,key_id,expires_at)
            values($1,$2,$3,$4,now()+interval '5 minutes') on conflict(key_id) do update set
            code_hash=excluded.code_hash,account_id=excluded.account_id,group_id=excluded.group_id,expires_at=excluded.expires_at")
            .bind(hash).bind(account).bind(&group_id).bind(&key_id).execute(&mut *tx).await.map_err(unavailable)?;
        changes.push("link_issued".into());
    }
    if !changes.is_empty() {
        let audit = mutation_audit(
            actor,
            MutationAuditOperation::Sub2apiQuickLink,
            account,
            changes,
        );
        append_admin_audit_event_in_transaction(&mut tx, audit, revision)
            .await
            .map_err(|e| admin_store_error("quick link audit", e))?;
    }
    tx.commit().await.map_err(unavailable)?;
    Ok((
        admin_revision(revision)?,
        QuickLink {
            account_id: account.to_owned(),
            name,
            group_id,
            group_name,
            key_id,
            key_name,
            group_created,
            key_created,
            routing_ready,
            enabled,
            concurrency: a.get("concurrency_limit"),
            code: None,
        },
    ))
}

// 领取时重新核对授权；预览只返回比对摘要，领取和作废在同一事务中完成
pub(super) async fn redeem(
    pool: &PgPool,
    hash: &str,
    consume: bool,
) -> AdminStoreResult<Option<RelayLink>> {
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let row=sqlx::query("select a.name,a.concurrency_limit::bigint as concurrency_limit,t.account_id,g.name as group_name,t.key_id,k.key
        from sub2api_quick_links t join client_api_keys k on k.id=t.key_id
        join account_groups g on g.id=t.group_id join provider_accounts a on a.id=t.account_id
        join runtime_settings s on s.id=1 where t.code_hash=$1 and t.expires_at>now()
        and a.enabled and g.enabled and k.enabled and a.provider_kind='openai'
        and (k.starts_at is null or k.starts_at<=now()) and (k.expires_at is null or k.expires_at>now())
        and s.openai_request_settings_json#>>'{sessionRouting,mode}'='sub2api_user'
        and (s.openai_request_settings_json#>'{sessionRouting,clientKeyIds}') ? k.id
        and array(select account_group_id from client_api_key_groups where client_api_key_id=k.id)=array[g.id]
        and array(select provider_account_id from account_group_accounts where account_group_id=g.id)=array[a.id]
        for update of t").bind(hash).fetch_optional(&mut *tx).await.map_err(unavailable)?;
    let Some(row) = row else { return Ok(None) };
    if consume {
        sqlx::query("delete from sub2api_quick_links where code_hash=$1")
            .bind(hash)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
    }
    tx.commit().await.map_err(unavailable)?;
    let key: String = row.get("key");
    Ok(Some(RelayLink {
        account_id: row.get("account_id"),
        name: row.get("name"),
        group_name: row.get("group_name"),
        key_id: row.get("key_id"),
        concurrency: row.get("concurrency_limit"),
        fingerprint: hex::encode(Sha256::digest(key.as_bytes())),
        client_key: consume.then_some(key),
    }))
}
