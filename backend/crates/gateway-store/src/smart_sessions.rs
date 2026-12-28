//! 智能会话持久归属、别名与发送前准入

use gateway_core::account::ProviderAccountId;
use gateway_core::provider_ports::{
    ProviderSessionAffinityKey, ProviderSessionBinding, ProviderSessionClaim, ProviderStoreError,
    ProviderStoreErrorKind, SessionBlock, SmartSessionRequest,
};
use sqlx::{PgPool, Row};
use std::collections::BTreeSet;

fn unavailable(source: sqlx::Error) -> ProviderStoreError {
    crate::provider_unavailable("access smart session", source)
}

pub(crate) async fn load(
    pool: &PgPool,
    key: &ProviderSessionAffinityKey,
    scope: &SmartSessionRequest,
) -> Result<Option<ProviderSessionBinding>, ProviderStoreError> {
    let row = sqlx::query(
        "select b.account_id,b.revision,b.outbound_identity,b.state,b.expires_at<=now() as expired,
                s.root as existing, b.root, b.pending_request, m.outcome, m.upstream_send_state
         from smart_session_aliases p join smart_session_bindings b on b.root=p.root
         left join smart_session_aliases s on s.alias=$1
         left join model_requests m on m.id=b.pending_request
         where p.alias=coalesce($2,$1) and b.client_key_id=$3 and b.user_id=$4",
    )
    .bind(key.expose_to_store())
    .bind(scope.previous.as_deref())
    .bind(scope.client_key.as_str())
    .bind(scope.user)
    .fetch_optional(pool)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else { return Ok(None) };
    let id = ProviderAccountId::new(row.get::<String, _>("account_id")).map_err(|_| {
        ProviderStoreError::new(ProviderStoreErrorKind::InvalidData, "smart session owner")
    })?;
    let mut binding = ProviderSessionBinding::new(id, row.get("revision"))?.with_identity(Some(
        ProviderSessionAffinityKey::try_new(row.get::<String, _>("outbound_identity"))?,
    ));
    let existing = row.get::<Option<&str>, _>("existing");
    let expired = row.get::<bool, _>("expired");
    let pending = row.get::<Option<&str>, _>("pending_request");
    let status = row.get::<Option<&str>, _>("outcome");
    binding.blocked = match row.get::<&str, _>("state") {
        _ if existing.is_some_and(|s| s != row.get::<&str, _>("root")) => {
            Some(SessionBlock::Conflict)
        }
        "terminated" => Some(SessionBlock::Terminated),
        "frozen" => Some(SessionBlock::Frozen),
        _ if expired && scope.compatibility => return Ok(None),
        _ if expired => Some(SessionBlock::Expired),
        _ if existing.is_none() && scope.drain => Some(SessionBlock::Draining),
        _ if pending.is_some_and(|p| p != scope.request_id)
            && (matches!(status, None | Some("running"))
                || (status == Some("incomplete")
                    && row.get::<Option<&str>, _>("upstream_send_state") != Some("not_sent"))) =>
        {
            Some(SessionBlock::Pending)
        }
        _ => None,
    };
    Ok(Some(binding))
}

// 先取得账号容量，再用一个短事务提交绑定、分支和请求关联；冲突由选号器释放租约后重读
pub(crate) async fn admit(
    pool: &PgPool,
    claim: ProviderSessionClaim<'_>,
    scope: &SmartSessionRequest,
) -> Result<bool, ProviderStoreError> {
    let mut tx = pool.begin().await.map_err(unavailable)?;
    let sid = claim.key.expose_to_store();
    let identity = claim
        .identity
        .ok_or_else(|| {
            ProviderStoreError::new(
                ProviderStoreErrorKind::InvalidData,
                "missing session identity",
            )
        })?
        .expose_to_store();
    let ttl = claim.ttl.as_secs_f64();
    let (root, kind) = if let Some(binding) = claim.expected {
        let row=sqlx::query("select b.root,a.alias is null as fork from smart_session_aliases p
            join smart_session_bindings b on b.root=p.root
            left join smart_session_aliases a on a.alias=$1
            where p.alias=coalesce($2,$1) and b.revision=$3 and b.state='active' and b.expires_at>now()
              and b.account_id=$4 and b.outbound_identity=$5 and b.user_id=$6 and b.client_key_id=$7
              and (a.alias is null or a.root=b.root) for update of b")
            .bind(sid).bind(scope.previous.as_deref()).bind(binding.revision()).bind(claim.account.as_str())
            .bind(identity).bind(scope.user).bind(scope.client_key.as_str()).fetch_optional(&mut *tx).await.map_err(unavailable)?;
        let Some(row) = row else { return Ok(false) };
        let root = row.get::<String, _>("root");
        let fork = row.get::<bool, _>("fork");
        if fork && scope.drain {
            return Ok(false);
        }
        sqlx::query("update smart_session_bindings set
            renewed_at=case when renewed_at+$3*interval '1 second'<=now() then now() else renewed_at end,
            expires_at=case when renewed_at+$3*interval '1 second'<=now() then now()+$2*interval '1 second' else expires_at end,
            pending_request=case when pending_request=$4 then pending_request end
            where root=$1 and (renewed_at+$3*interval '1 second'<=now() or pending_request is not null)")
            .bind(&root).bind(ttl).bind(claim.renewal_interval.as_secs_f64()).bind(&scope.request_id).execute(&mut *tx).await.map_err(unavailable)?;
        (root, if fork { "branch" } else { "reuse" })
    } else {
        if scope.drain || scope.previous.is_some() {
            return Ok(false);
        }
        // 与设置保存互斥，避免停建或移出试点后，旧快照重新创建根绑定
        let open = sqlx::query_scalar::<_,bool>("select coalesce(
            (openai_request_settings_json #> '{sessionRouting,smartSession,clientKeyIds}') ? $1
            and openai_request_settings_json #>> '{sessionRouting,smartSession,admission}'='open',false)
            from runtime_settings where id=1 for share")
            .bind(scope.client_key.as_str()).fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !open {
            return Err(ProviderStoreError::new(
                ProviderStoreErrorKind::Unavailable,
                "smart session scope changed",
            ));
        }
        // 与暂停分配操作共用同一账号行锁，关闭筛选到准入之间的竞态
        let allowed = sqlx::query_scalar::<_, bool>(
            "select enabled from provider_accounts where id=$1 for share",
        )
        .bind(claim.account.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if allowed != Some(true) {
            return Ok(false);
        }
        if scope.compatibility {
            sqlx::query("delete from smart_session_bindings where root=$1 and compatibility and expires_at<=now() and state='active'")
                .bind(sid).execute(&mut *tx).await.map_err(unavailable)?;
        }
        let insert=sqlx::query("insert into smart_session_bindings(root,client_key_id,user_id,account_id,outbound_identity,revision,compatibility,pending_request,expires_at)
            select $1,$2,$3,$4,$5,$6,$7,$8,now()+$9*interval '1 second'
            where not exists(select 1 from smart_session_pauses where account_id=$4 and (manual or short_limit or week_limit))
            on conflict do nothing")
            .bind(sid).bind(scope.client_key.as_str()).bind(scope.user).bind(claim.account.as_str()).bind(identity)
            .bind(uuid::Uuid::new_v4().simple().to_string()).bind(scope.compatibility).bind(&scope.request_id).bind(ttl)
            .execute(&mut *tx).await.map_err(unavailable)?;
        if insert.rows_affected() == 0 {
            return Ok(false);
        }
        (sid.to_owned(), "new")
    };
    if kind != "reuse"
        && sqlx::query(
            "insert into smart_session_aliases(alias,root) values ($1,$2) on conflict do nothing",
        )
        .bind(sid)
        .bind(&root)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected()
            == 0
    {
        return Ok(false);
    }
    let used=sqlx::query("insert into smart_session_requests(request_id,root,kind,dispatch_hash,payload_hash) values($1,$2,$3,$4,$5) on conflict do nothing")
        .bind(&scope.request_id).bind(&root).bind(if scope.compatibility{"compatibility"}else{kind})
        .bind(scope.dispatch.as_ref().map(|d| &d.0)).bind(scope.dispatch.as_ref().map(|d| &d.1))
        .execute(&mut *tx).await.map_err(unavailable)?;
    if used.rows_affected() == 0 {
        let same=sqlx::query_scalar::<_,bool>("select exists(select 1 from smart_session_requests
            where request_id=$1 and root=$2 and dispatch_hash is not distinct from $3 and payload_hash is not distinct from $4)")
            .bind(&scope.request_id).bind(&root).bind(scope.dispatch.as_ref().map(|d|&d.0)).bind(scope.dispatch.as_ref().map(|d|&d.1))
            .fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !same {
            return Err(ProviderStoreError::new(
                ProviderStoreErrorKind::Conflict,
                "duplicate relay dispatch",
            ));
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(true)
}

pub(crate) async fn paused(
    pool: &PgPool,
    windows: &[(ProviderAccountId, Option<u64>, Option<u64>)],
) -> Result<BTreeSet<ProviderAccountId>, ProviderStoreError> {
    let ids = windows
        .iter()
        .map(|(id, _, _)| id.as_str())
        .collect::<Vec<_>>();
    let short = windows
        .iter()
        .map(|(_, v, _)| v.map(|n| n as i32))
        .collect::<Vec<_>>();
    let week = windows
        .iter()
        .map(|(_, _, v)| v.map(|n| n as i32))
        .collect::<Vec<_>>();
    // 剩余量以基点计；未知窗口不触发暂停，也不能清除已知的额度保护
    let rows=sqlx::query_scalar::<_,String>("with inputs as (
        select x.id,coalesce(x.five<=500 or (p.short_limit and x.five < 1000),p.short_limit,false) as short_limit,
               coalesce(x.week<=300 or (p.week_limit and x.week < 1000),p.week_limit,false) as week_limit,
               p.manual,p.short_limit as old_short,p.week_limit as old_week,
               (a.credential_state in ('banned','invalid','expired') or not pr.enabled or pr.consecutive_test_failures>=2) as unhealthy
        from unnest($1::text[],$2::integer[],$3::integer[]) x(id,five,week) join provider_accounts a on a.id=x.id
        left join smart_session_pauses p on p.account_id=a.id left join outbound_proxies pr on pr.id=a.outbound_proxy_id
    ), saved as (
        insert into smart_session_pauses(account_id,short_limit,week_limit)
        select id,short_limit,week_limit from inputs where short_limit<>coalesce(old_short,false) or week_limit<>coalesce(old_week,false)
        order by id on conflict(account_id) do update set short_limit=excluded.short_limit,week_limit=excluded.week_limit
    ) select id from inputs where manual or unhealthy or short_limit or week_limit")
        .bind(&ids).bind(&short).bind(&week).fetch_all(pool).await.map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .filter_map(|id| ProviderAccountId::new(id).ok())
        .collect())
}
