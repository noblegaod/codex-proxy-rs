//! 管理员查询、干预与审计智能会话绑定

use super::{PgControlPlaneRepository, append_admin_audit_event_in_transaction, mutation_audit};
use gateway_admin::model::{
    MutationContext,
    audit::MutationAuditOperation,
    settings::{
        BindingAction, BindingChange, BindingQuery, BindingView, SessionBindingPage,
        SessionBindingRow, SessionRequestRow,
    },
};
use gateway_admin::ports::store::{AdminStoreError, AdminStoreErrorKind, AdminStoreResult};
use sqlx::Row;

fn admin_error(source: sqlx::Error) -> AdminStoreError {
    AdminStoreError::new(
        AdminStoreErrorKind::Unavailable,
        "session bindings",
        "database unavailable",
    )
    .with_source(source)
}

fn conflict() -> AdminStoreError {
    AdminStoreError::new(
        AdminStoreErrorKind::Conflict,
        "session bindings",
        "binding changed or in use",
    )
}

impl PgControlPlaneRepository {
    pub(crate) async fn binding_kinds(
        &self,
        ids: &[String],
    ) -> AdminStoreResult<std::collections::BTreeMap<String, String>> {
        let rows = sqlx::query_as::<_, (String, String)>(
            "select request_id,kind from smart_session_requests where request_id=any($1)",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(admin_error)?;
        Ok(rows.into_iter().collect())
    }

    pub async fn change_binding(
        &self,
        command: BindingChange,
        context: &MutationContext,
    ) -> AdminStoreResult<()> {
        let mut tx = self.pool.begin().await.map_err(admin_error)?;
        let BindingChange {
            target,
            revision,
            action,
            reason,
        } = command;
        let changed=match action {
            BindingAction::Pause|BindingAction::Resume=>{
                let manual=action==BindingAction::Pause;
                let exists=sqlx::query_scalar::<_,String>("select id from provider_accounts where provider_kind='openai' and id=$1 for update")
                    .bind(&target).fetch_optional(&mut *tx).await.map_err(admin_error)?;
                if exists.is_none(){return Err(conflict())}
                sqlx::query("insert into smart_session_pauses(account_id,manual,revision)
                    select $1,$2,1 where ($3='0' and $2) or exists(select 1 from smart_session_pauses where account_id=$1 and revision::text=$3)
                    on conflict(account_id) do update set manual=$2,revision=smart_session_pauses.revision+1
                    where smart_session_pauses.revision::text=$3 and smart_session_pauses.manual<>$2")
                    .bind(&target).bind(manual).bind(&revision).execute(&mut *tx).await
            }
            BindingAction::Freeze|BindingAction::Unfreeze|BindingAction::Terminate=>{
                let next=match action{BindingAction::Freeze=>"frozen",BindingAction::Unfreeze=>"active",_=>"terminated"};
                // 先排空目标，再用新语句的快照检查在途，防止刚提交的准入漏出
                sqlx::query("select root from smart_session_bindings where root=$1 for update")
                    .bind(&target).execute(&mut *tx).await.map_err(admin_error)?;
                sqlx::query("update smart_session_bindings b set state=$3,revision=$4
                    where b.root=$1 and b.revision=$2 and b.state<>$3 and b.state<>'terminated'
                    and ($3<>'active' or (b.expires_at>now() and exists(
                        select 1 from provider_accounts a left join outbound_proxies p on p.id=a.outbound_proxy_id
                        where a.id=b.account_id and a.enabled and a.credential_state not in ('banned','invalid','expired')
                          and (p.id is null or (p.enabled and p.consecutive_test_failures<2)))))
                    and ($3<>'terminated' or not exists(
                        select 1 from smart_session_requests r left join model_requests m on m.id=r.request_id
                        where r.root=b.root and (m.outcome='running' or (m.id is null and r.admitted_at>now()-interval '30 minutes'))))")
                    .bind(&target).bind(&revision).bind(next).bind(uuid::Uuid::new_v4().simple().to_string()).execute(&mut *tx).await
            }
        }.map_err(admin_error)?;
        if changed.rows_affected() != 1 {
            return Err(conflict());
        }
        let audit = mutation_audit(
            context,
            MutationAuditOperation::SessionBindingChange,
            &target,
            vec![format!("{action:?}"), revision, reason],
        );
        append_admin_audit_event_in_transaction(&mut tx, audit, None)
            .await
            .map_err(|e| crate::admin_store_error("session binding audit", e))?;
        tx.commit().await.map_err(admin_error)
    }

    pub async fn session_bindings(&self, q: BindingQuery) -> AdminStoreResult<SessionBindingPage> {
        let view = match q.view.unwrap_or(BindingView::Sessions) {
            BindingView::Users => "users",
            BindingView::Accounts => "accounts",
            BindingView::Issues => "issues",
            BindingView::Sessions => "sessions",
        };
        let rows=sqlx::query("with roots as (
            select b.root,b.client_key_id,b.user_id,coalesce(b.account_id,a.id) as account_id,
             b.created_at,b.expires_at,b.compatibility,b.state='frozen' as frozen,
             b.state<>'terminated' and b.expires_at>now() as retained,
             case when $1='accounts' then coalesce(z.revision,0)::text else b.revision end as revision,
             coalesce(nullif(a.name,''),a.email,b.account_id) as account_name, k.name as key_name,
             concat_ws(' · ',p.name,coalesce(p.location_country,p.detected_location_json->>'country')) as proxy,
             coalesce(z.manual,false) as paused,coalesce(z.short_limit or z.week_limit,false) as automatic,
             case when $1<>'accounts' and b.state<>'active' then b.state
              when $1<>'accounts' and b.expires_at<=now() then 'expired'
              when a.id is null or not a.enabled then 'disabled'
              when a.credential_state in ('expired','invalid','banned') then 'authorization'
              when p.id is not null and (not p.enabled or p.consecutive_test_failures>=2) then 'proxy'
              when a.quota_access_state='exhausted' then 'quota'
              when $1<>'accounts' and b.pending_request is not null and coalesce(first_run.outcome,'running') in ('running','incomplete') then 'pending'
              when $1='accounts' and z.manual then 'paused'
              when $1='accounts' and (z.short_limit or z.week_limit) then 'protected'
              else 'active' end as status
            from smart_session_bindings b full join provider_accounts a on a.id=b.account_id
            left join outbound_proxies p on p.id=a.outbound_proxy_id
            left join smart_session_pauses z on z.account_id=a.id
            left join client_api_keys k on k.id=b.client_key_id
            left join model_requests first_run on first_run.id=b.pending_request
            where (($1='accounts' and a.provider_kind='openai') or ($1<>'accounts' and b.root is not null))
              and ($2::bigint is null or b.user_id=$2) and ($3::text is null or coalesce(b.account_id,a.id)=$3)
              and ($4::text is null or b.client_key_id=$4) and ($5::text is null or b.root=$5)
        ), grouped as (
            select case when $1='users' then user_id::text when $1='accounts' then account_id else root end as id,
                case when $1 not in ('users','accounts') then max(root) end as root,
                max(revision) as revision,case when $1<>'accounts' then max(user_id)::text end as user_id,
                case when $1<>'users' then max(account_id) end as account_id,
                case when $1<>'users' then max(account_name) end as account_name,
                max(key_name) as key_name, max(proxy) as proxy,
                case when $1='users' and bool_or(status<>'active') then 'attention' else max(status) end as status,
                bool_or(frozen) as frozen,bool_or(paused) as paused,bool_or(automatic) as automatic,bool_or(compatibility) as compatibility,
                count(root) filter(where retained) as sessions,count(distinct user_id) filter(where retained) as users,count(distinct account_id) as accounts,
                min(created_at) as created_at,max(expires_at) as expires_at,array_agg(root) as roots
            from roots where ($1<>'issues' or status<>'active') group by 1
        ), page as (select *,count(*) over() as total from grouped order by created_at desc nulls last,id limit 50 offset $6)
        select g.*,stats.*, (select count(*) from smart_session_aliases a where a.root=any(g.roots) and a.alias<>a.root) as branches
        from page g cross join lateral (
            select count(*) as requests,coalesce(sum(m.total_tokens),0)::bigint as tokens,
            count(*) filter(where m.outcome in ('failed','incomplete')) as errors,
            count(*) filter(where m.outcome='running') as running,max(r.admitted_at) as last_at
            from smart_session_requests r left join model_requests m on m.id=r.request_id where r.root=any(g.roots)
        ) stats order by g.created_at desc nulls last,g.id")
            .bind(view).bind(q.user_id).bind(q.account_id).bind(q.key_id).bind(&q.root)
            .bind(i64::from(q.page.unwrap_or(1).saturating_sub(1))*50)
            .fetch_all(&self.pool).await.map_err(admin_error)?;
        let total = rows.first().map_or(0, |row| row.get("total"));
        let items = rows
            .iter()
            .map(|r| SessionBindingRow {
                root: r.get("root"),
                user_id: r.get("user_id"),
                user: None,
                account_id: r.get("account_id"),
                revision: r.get("revision"),
                account_name: r.get("account_name"),
                key_name: r.get("key_name"),
                proxy: r.get("proxy"),
                status: r.get("status"),
                frozen: r.get::<Option<bool>, _>("frozen").unwrap_or(false),
                paused: r.get("paused"),
                automatic: r.get("automatic"),
                compatibility: r.get::<Option<bool>, _>("compatibility").unwrap_or(false),
                sessions: r.get("sessions"),
                requests: r.get("requests"),
                errors: r.get("errors"),
                tokens: r.get("tokens"),
                users: r.get("users"),
                accounts: r.get("accounts"),
                branches: r.get("branches"),
                running: r.get("running"),
                created_at: r.get("created_at"),
                last_at: r.get("last_at"),
                expires_at: r.get("expires_at"),
            })
            .collect::<Vec<_>>();
        let mut recent = Vec::new();
        if let Some(root) = q.root
            && !items.is_empty()
        {
            recent=sqlx::query("select r.request_id,r.admitted_at,r.kind,coalesce(m.outcome,'unknown') as outcome,
                m.error_kind,m.total_tokens::bigint as tokens,m.request_observation_json#>>'{request,sub2apiActor}' as actor
                from smart_session_requests r left join model_requests m on m.id=r.request_id
                where r.root=$1 order by r.admitted_at desc limit 50")
                .bind(root).fetch_all(&self.pool).await.map_err(admin_error)?.into_iter()
                .map(|r|SessionRequestRow{request_id:r.get("request_id"),started_at:r.get("admitted_at"),kind:r.get("kind"),
                    outcome:r.get("outcome"),error_kind:r.get("error_kind"),tokens:r.get("tokens"),actor:r.get("actor")}).collect();
        }
        Ok(SessionBindingPage {
            items,
            total,
            recent,
        })
    }
}
