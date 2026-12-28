-- 智能会话只保存不可逆摘要；别名和准入记录跟随根删除
create table smart_session_bindings (
    root text primary key,
    client_key_id text not null,
    user_id bigint not null,
    account_id text not null,
    outbound_identity text not null,
    revision text not null,
    compatibility boolean not null,
    state text not null default 'active' check (state in ('active','frozen','terminated')),
    pending_request text,
    created_at timestamptz not null default now(),
    renewed_at timestamptz not null default now(),
    expires_at timestamptz not null
);
create index smart_session_owner on smart_session_bindings(client_key_id,user_id);
create index smart_session_account on smart_session_bindings(account_id, state);
create index smart_session_expiry on smart_session_bindings(expires_at);

create table smart_session_aliases (
    alias text primary key,
    root text not null references smart_session_bindings(root) on delete cascade
);
create index smart_session_alias_root on smart_session_aliases(root);

create table smart_session_requests (
    request_id text primary key,
    root text not null references smart_session_bindings(root) on delete cascade,
    dispatch_hash text unique,
    payload_hash text,
    admitted_at timestamptz not null default now(),
    kind text not null
);
create index smart_session_history on smart_session_requests(root,admitted_at desc);

create table smart_session_pauses (
    account_id text primary key references provider_accounts(id) on delete cascade,
    manual boolean not null default false,
    short_limit boolean not null default false,
    week_limit boolean not null default false,
    revision bigint not null default 0
);

alter table outbound_proxies add column consecutive_test_failures integer not null default 0;
