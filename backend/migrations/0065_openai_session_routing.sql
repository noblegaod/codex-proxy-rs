-- 保留原有请求设置约束，允许指定 Client Key 使用 Responses 会话策略
alter table runtime_settings
  drop constraint runtime_settings_openai_request_settings_ck,
  add constraint runtime_settings_openai_request_settings_ck check (
    jsonb_typeof(openai_request_settings_json) = 'object'
    and openai_request_settings_json ?& array['requestCountry', 'oauthGuardianReviewModel', 'residency', 'accountRoutingOverride']
    and openai_request_settings_json - 'requestCountry' - 'oauthGuardianReviewModel' - 'residency' - 'accountRoutingOverride' - 'sessionRouting' = '{}'::jsonb
    and (not (openai_request_settings_json ? 'sessionRouting')
         or jsonb_typeof(openai_request_settings_json->'sessionRouting') = 'object')
    and jsonb_typeof(openai_request_settings_json->'oauthGuardianReviewModel') = 'boolean'
    and jsonb_typeof(openai_request_settings_json->'residency') in ('null', 'string')
    and jsonb_typeof(openai_request_settings_json->'accountRoutingOverride') in ('null', 'string')
    and (
      openai_request_settings_json->'requestCountry' in ('{"mode":"default"}', '{"mode":"passthrough"}', '{"mode":"follow_location"}')
      or (
        (openai_request_settings_json->'requestCountry') ?& array['mode', 'country']
        and openai_request_settings_json->'requestCountry' = jsonb_build_object('mode', 'custom', 'country', openai_request_settings_json->'requestCountry'->>'country')
        and (openai_request_settings_json->'requestCountry'->>'country') collate "C" ~ '^[A-Z]{2}$'
        and jsonb_typeof(openai_request_settings_json->'requestCountry'->'country') = 'string'
      )
    )
  );
