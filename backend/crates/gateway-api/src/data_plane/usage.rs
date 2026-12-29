//! Bearer Key 的只读额度查询，与自助页面共用当前预算账本

use std::time::SystemTime;

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use gateway_core::{engine::execution::AuthenticatedClient, metering::Decimal};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ApiState, SessionState as _,
    data_plane::middleware::{self as plugin_middleware, RequestInput},
};

use super::{
    auth::{ClientKeyHeaders, client_access_error_response, verify_client},
    error::{missing_client_api_key_response, openai_error_response},
};

pub(super) fn router() -> Router<ApiState> {
    Router::new()
        .route(super::router::USAGE_PATH, get(usage))
        .layer(middleware::map_response(crate::no_store))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageQuery {}

async fn usage(
    State(state): State<ApiState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    let client = match verify_client(state.data_plane(), &headers, ClientKeyHeaders::Bearer).await {
        Ok(client) => client,
        Err(error) => return client_access_error_response(error.into()),
    };
    let include_quota = headers.get("x-sub2api-quota").is_some_and(|v| v == "1");
    let routes = headers.get("x-sub2api-route-ids").cloned();
    plugin_middleware::query_response(
        state.data_plane().execution(),
        client,
        RequestInput::query(super::router::USAGE_PATH.to_owned(), None, &headers),
        move |client| usage_response(state, client, include_quota, routes, uri),
    )
    .await
}

async fn usage_response(
    state: ApiState,
    client: AuthenticatedClient,
    include_quota: bool,
    routes: Option<axum::http::HeaderValue>,
    uri: axum::http::Uri,
) -> Response {
    // 范围只能来自宿主认证后的身份，不接受插件或调用者指定 Key、账号或时间窗口
    if Query::<UsageQuery>::try_from_uri(&uri).is_err() {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "Usage query does not accept query parameters.",
            "invalid_request_error",
            "invalid_usage_query",
        )
        .into_response();
    }
    if let Some(header) = routes {
        let key = client.policy().key_id();
        let dedicated = client
            .snapshot()
            .settings()
            .openai_request_settings()
            .routing_for(key)
            .is_some_and(|r| r.mode == gateway_core::settings::SessionRoutingMode::Sub2apiUser);
        if !dedicated {
            return StatusCode::FORBIDDEN.into_response();
        }
        let Some((ids, actors)) = header.to_str().ok().and_then(route_selectors) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        return match state
            .admin_services()
            .observability()
            .sub2api_routes(key.as_str(), &ids, &actors)
            .await
        {
            Ok(rows) => Json(json!({ "routes": rows })).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
    }
    let budget = match state
        .admin_services()
        .key_usage()
        .budget_for_client(client.policy().key_id())
        .await
    {
        Ok(Some(budget)) => budget,
        Ok(None) => return missing_client_api_key_response().into_response(),
        Err(_) => {
            return openai_error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Key usage is temporarily unavailable.",
                "server_error",
                "usage_unavailable",
            )
            .into_response();
        }
    };
    let mut body = json!({
        "unit": "USD",
        "daily": window(budget.limits.daily_usd, budget.daily_used_usd, budget.daily_resets_at()),
        "weekly": window(budget.limits.weekly_usd, budget.weekly_used_usd, budget.weekly_resets_at()),
    });
    if include_quota
        && client
            .snapshot()
            .settings()
            .openai_request_settings()
            .routing_for(client.policy().key_id())
            .is_some_and(|r| r.mode == gateway_core::settings::SessionRoutingMode::Sub2apiUser)
        && let Some(quota) = subscription_quota(&state, &client).await
    {
        body["subscription"] = quota;
    }
    Json(body).into_response()
}

// 请求号和主体必须一一对应。不能只按用户绑定来推测历史账号。
fn route_selectors(raw: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut ids = Vec::new();
    let mut actors = Vec::new();
    for row in raw.split(',') {
        let mut parts = row.split(':');
        let id = parts.next()?;
        let user = parts.next()?.parse::<i64>().ok()?;
        let key = parts.next()?.parse::<i64>().ok()?;
        if ids.len() >= 64
            || parts.next().is_some()
            || user <= 0
            || user >= (1_i64 << 52)
            || key <= 0
            || id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        ids.push(id.to_owned());
        actors.push(format!("U{user} / K{key}"));
    }
    Some((ids, actors))
}

// 仅专用分组可查看订阅快照。多账号池没有统一的重置点，不合并百分比。
async fn subscription_quota(state: &ApiState, client: &AuthenticatedClient) -> Option<Value> {
    use gateway_admin::model::provider_credentials::QuotaLocalUsageAttribution;

    let scope = client.catalog_scope();
    if scope.routing_snapshot().groups_snapshot().is_empty() {
        return None;
    }
    let mut single = None;
    let mut count = 0;
    for (index, id) in scope
        .allowed_account_ids()
        .filter(|id| {
            scope
                .account_provider(id)
                .is_some_and(|p| p.as_str() == "openai")
        })
        .enumerate()
    {
        if index >= 8 {
            return Some(json!({"status": "pool"}));
        }
        let item = state
            .admin_services()
            .accounts()
            .quota(id, false)
            .await
            .ok()?;
        if item.account.enabled {
            count += 1;
            single = Some(item.quota);
        }
    }
    if count != 1 {
        return Some(json!({"status": if count == 0 { "empty" } else { "pool" }}));
    }
    let quota = single?;
    let windows: Vec<_> = quota
        .windows
        .iter()
        .filter(|w| {
            w.local_usage_attribution == QuotaLocalUsageAttribution::AccountWide
                && w.limit_id.as_deref() == Some("codex")
                && matches!(w.window_seconds, Some(18_000 | 604_800))
                && w.used_percent.is_some()
        })
        .map(|w| {
            json!({
                "seconds": w.window_seconds,
                "usedPercent": w.used_percent,
                "resetAt": w.reset_at,
            })
        })
        .collect();
    Some(json!({
        "status": "single",
        "observedAt": quota.observed_at,
        "windows": windows,
    }))
}

fn window(total: Decimal, used: Decimal, resets_at: Option<SystemTime>) -> Value {
    let limited = total != Decimal::ZERO;
    json!({
        "total": limited.then(|| total.canonical()),
        "used": used.canonical(),
        "remaining": limited.then(|| total.saturating_sub(used).canonical()),
        "resetsAt": resets_at.map(DateTime::<Utc>::from),
    })
}
