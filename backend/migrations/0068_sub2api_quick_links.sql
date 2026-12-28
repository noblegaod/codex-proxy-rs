-- 接入码只存摘要和授权范围，不复制账号凭据或密钥
create table sub2api_quick_links (
    code_hash text primary key,
    account_id text not null references provider_accounts(id) on delete cascade,
    group_id text not null references account_groups(id) on delete cascade,
    key_id text not null references client_api_keys(id) on delete cascade,
    expires_at timestamptz not null,
    unique(key_id)
);
create index sub2api_quick_links_expire on sub2api_quick_links(expires_at);
