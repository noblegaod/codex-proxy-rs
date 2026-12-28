//! 固定 `/api/admin` 观测路由与 handler

use crate::SessionState;

use super::*;

pub fn router<S>() -> Router<S>
where
    S: SessionState + Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/admin/operations/live", get(live_monitor::<S>))
        .route("/api/admin/dashboard/summary", get(dashboard_summary::<S>))
        .route("/api/admin/dashboard/trend", get(dashboard_trend::<S>))
        .route("/api/admin/usage/records", get(usage_records::<S>))
        .route(
            "/api/admin/usage/records/detail",
            get(usage_record_detail::<S>),
        )
        .route(
            "/api/admin/usage/records/summary",
            get(usage_records_summary::<S>),
        )
        .route(
            "/api/admin/usage/insights/overview",
            get(usage_insights_overview::<S>),
        )
        .route("/api/admin/usage/insights/health", get(usage_health::<S>))
        .route(
            "/api/admin/usage/insights/performance",
            get(usage_performance::<S>),
        )
        .route("/api/admin/usage/insights/cost", get(usage_cost::<S>))
        .route(
            "/api/admin/usage/insights/diagnostics",
            get(usage_insights_diagnostics::<S>),
        )
        .route("/api/admin/operations/errors", get(ops_errors::<S>))
        .route(
            "/api/admin/diagnostics/export",
            get(super::export::download::<S>),
        )
}

// 只解析 CPR 已记录的用户编号，绝不从入口密钥或上游账号猜测调用人
async fn attach_sub2api_users<'a>(
    service: &dyn gateway_admin::ObservabilityService,
    rows: impl Iterator<Item = (&'a str, &'a mut Option<String>)> + Send,
) {
    let mut targets = BTreeMap::<i64, Vec<&mut Option<String>>>::new();
    for (actor, label) in rows {
        let user = actor.split(" / ").next().unwrap_or_default();
        if let Ok(id) = user.strip_prefix('U').unwrap_or(user).parse::<i64>()
            && id > 0
        {
            targets.entry(id).or_default().push(label);
        }
    }
    let ids = targets.keys().copied().collect::<Vec<_>>();
    for (id, name) in service.sub2api_users(&ids).await {
        if let Some(labels) = targets.remove(&id) {
            for label in labels {
                *label = Some(name.clone());
            }
        }
    }
}

async fn live_monitor<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<LiveQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let minutes = query.minutes.unwrap_or(15);
    if !matches!(minutes, 5 | 15 | 30 | 60) {
        return Err(AdminError::bad_request(
            "Expected a window of 5, 15, 30 or 60 minutes.",
        ));
    }
    let now = std::time::SystemTime::now();
    let since = now - std::time::Duration::from_secs(minutes * 60);
    let snapshot = state.live_requests(since);
    let mut data = LiveMonitorView {
        observed_at: DateTime::<Utc>::from(now).timestamp_millis(),
        truncated: snapshot.evicted_at.is_some_and(|at| at >= since),
        requests: snapshot
            .requests
            .into_iter()
            .map(LiveRequestView::from)
            .collect(),
    };
    let ids = data
        .requests
        .iter()
        .filter(|r| r.sub2api_user_id.is_some())
        .map(|r| r.id.clone())
        .collect::<Vec<_>>();
    let mut kinds = state.admin_services().settings().binding_kinds(&ids).await;
    for row in &mut data.requests {
        row.binding_kind = kinds.remove(&row.id);
    }
    attach_sub2api_users(
        state.admin_services().observability(),
        data.requests
            .iter_mut()
            .filter_map(|row| Some((row.sub2api_user_id.as_deref()?, &mut row.sub2api_user))),
    )
    .await;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data)),
    ))
}

pub(crate) async fn dashboard_summary<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<DashboardQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let kind = query.trend_kind().map_err(map_wire_error)?;
    // 概览与独立趋势使用同一部署日界
    let range = dashboard_today_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let result = state
        .admin_services()
        .observability()
        .dashboard_summary(range, domain_trend_kind(kind))
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(dashboard_view(result, kind, time)),
    ))
}

pub(crate) async fn dashboard_trend<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<DashboardQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let kind = query.trend_kind().map_err(map_wire_error)?;
    let range = dashboard_today_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let result = state
        .admin_services()
        .observability()
        .dashboard_trend(range, domain_trend_kind(kind))
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(trend_view(result, kind, time)),
    ))
}

pub(crate) async fn usage_records<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let command =
        usage_command(&query, state.admin_services().timezone()).map_err(map_wire_error)?;
    let result = state
        .admin_services()
        .observability()
        .usage_records(command)
        .await
        .map_err(map_service_error)?;
    let mut data = usage_page_view(result, time);
    let ids = data
        .items
        .iter()
        .filter(|r| r.sub2api_actor.is_some())
        .map(|r| r.id.clone())
        .collect::<Vec<_>>();
    let mut kinds = state.admin_services().settings().binding_kinds(&ids).await;
    for row in &mut data.items {
        row.binding_kind = kinds.remove(&row.id);
    }
    attach_sub2api_users(
        state.admin_services().observability(),
        data.items
            .iter_mut()
            .filter_map(|row| Some((row.sub2api_actor.as_deref()?, &mut row.sub2api_user))),
    )
    .await;
    Ok(AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data)))
}

pub(crate) async fn usage_record_detail<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<DetailQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    query.validate().map_err(map_wire_error)?;
    let result = state
        .admin_services()
        .observability()
        .usage_record_detail(query.id.trim())
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(usage_detail_view(result, time)),
    ))
}

pub(crate) async fn usage_records_summary<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageAnalyticsQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let range = usage_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let filter = domain::UsageFilter {
        provider_kind: non_empty(query.provider),
        ..Default::default()
    };
    let result = state
        .admin_services()
        .observability()
        .usage_summary(range, filter)
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(usage_summary_view(
            result,
            crate::time::TimePresenter::new(state.admin_services().timezone()),
        )),
    ))
}

pub(crate) async fn usage_insights_overview<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageAnalyticsQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let range = usage_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let filter = domain::UsageFilter {
        provider_kind: non_empty(query.provider),
        ..Default::default()
    };
    let result = state
        .admin_services()
        .observability()
        .usage_insights(range, filter)
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(usage_insights_view(result, time)),
    ))
}

pub(crate) async fn usage_health<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageAnalyticsQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    usage_metric_response(state, query, domain::UsageInsightMetric::Health).await
}

pub(crate) async fn usage_performance<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageMetricQuery<UsagePerformanceMetricKind>>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let (range, metric) = query.into_parts();
    usage_metric_response(state, range, metric.into()).await
}

pub(crate) async fn usage_cost<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<UsageMetricQuery<UsageCostMetricKind>>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let (range, metric) = query.into_parts();
    usage_metric_response(state, range, metric.into()).await
}

async fn usage_metric_response<S>(
    state: S,
    query: UsageAnalyticsQuery,
    metric: domain::UsageInsightMetric,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let range = usage_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let filter = domain::UsageFilter {
        provider_kind: non_empty(query.provider),
        ..Default::default()
    };
    let result = state
        .admin_services()
        .observability()
        .usage_metric(range, filter, metric)
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(
        StatusCode::OK,
        AdminEnvelope::ok(usage_metric_view(result, time)),
    ))
}

pub(crate) async fn usage_insights_diagnostics<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<DiagnosticsQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let dimension = query.dimension().map_err(map_wire_error)?;
    let range = usage_range(
        query.start_time.as_deref(),
        query.end_time.as_deref(),
        query.period.as_deref(),
        query.as_of,
        state.admin_services().timezone(),
    )
    .map_err(map_wire_error)?;
    let filter = domain::UsageFilter {
        provider_kind: non_empty(query.provider),
        model: non_empty(query.model),
        status_code: parse_status(query.status_code).map_err(map_wire_error)?,
        ..domain::UsageFilter::default()
    };
    let result = state
        .admin_services()
        .observability()
        .diagnostics(range, filter, domain_diagnostic_dimension(dimension))
        .await
        .map_err(map_service_error)?;
    let mut data = diagnostics_view(
        result,
        dimension,
        crate::time::TimePresenter::new(state.admin_services().timezone()),
    );
    if dimension == DiagnosticDimension::Sub2apiUser {
        attach_sub2api_users(
            state.admin_services().observability(),
            data.items
                .iter_mut()
                .map(|row| (row.key.as_str(), &mut row.sub2api_user)),
        )
        .await;
    }
    Ok(AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data)))
}

pub(crate) async fn ops_errors<S>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminQuery(query): AdminQuery<OpsQuery>,
) -> Result<impl IntoResponse, AdminError>
where
    S: SessionState + Send + Sync,
{
    let time = crate::time::TimePresenter::new(state.admin_services().timezone());
    let command = ops_command(&query, state.admin_services().timezone()).map_err(map_wire_error)?;
    let result = state
        .admin_services()
        .observability()
        .ops_errors(command)
        .await
        .map_err(map_service_error)?;
    let data = ops_page_view(result, time);
    Ok(AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data)))
}
