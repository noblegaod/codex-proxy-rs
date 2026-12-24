alter table provider_accounts add column import_source text;
create unique index provider_accounts_import_source_uq
    on provider_accounts (provider_kind, import_source)
    where import_source is not null;
