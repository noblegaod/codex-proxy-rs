//! 管理员凭证巡检接口
use super::*;
use crate::SessionState;

pub(super) fn router<S>() -> Router<S>
where
    S: SessionState + Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/api/admin/accounts/inspections/rules",
            get(rules::<S>).post(set_rules::<S>),
        )
        .route(
            "/api/admin/accounts/inspections",
            get(list::<S>).post(update::<S>),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Action {
    account_id: String,
    action: Operation,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Cooldown,
    ConfirmLogout,
    Enable,
    Pause,
    Inspect,
    EnableRecovery,
    PauseRecovery,
    Remove,
    ResumeBudget,
}

async fn list<S: SessionState + Send + Sync>(
    _auth: AdminAuth,
    State(state): State<S>,
) -> impl IntoResponse {
    let data = state.admin_services().credential_ops().states().await;
    AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data))
}

async fn update<S: SessionState + Send + Sync>(
    auth: AdminAuth,
    State(state): State<S>,
    AdminJson(input): AdminJson<Action>,
) -> Result<impl IntoResponse, AdminError> {
    let id = AccountActionRequest {
        account_id: input.account_id,
    }
    .into_id()
    .map_err(map_wire_error)?;
    let ops = state.admin_services().credential_ops();
    match input.action {
        Operation::Cooldown => ops.cooldown(&auth.context().mutation_context(), &id).await,
        Operation::ConfirmLogout => ops.confirm_logout(&id).await,
        Operation::Enable => ops.configure(&id, true).await,
        Operation::Pause => ops.configure(&id, false).await,
        Operation::Inspect => ops.inspect(&id, true).await,
        Operation::EnableRecovery => ops.configure_recovery(&id, true).await,
        Operation::PauseRecovery => ops.configure_recovery(&id, false).await,
        Operation::Remove => ops.remove(&id).await,
        Operation::ResumeBudget => ops.resume_budget(&id).await,
    }
    .map_err(map_service_error)?;
    Ok(AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(true)))
}

async fn rules<S: SessionState + Send + Sync>(
    _auth: AdminAuth,
    State(state): State<S>,
) -> impl IntoResponse {
    let data = state.admin_services().credential_ops().rules().await;
    AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(data))
}

async fn set_rules<S: SessionState + Send + Sync>(
    _auth: AdminAuth,
    State(state): State<S>,
    AdminJson(input): AdminJson<gateway_admin::InspectionRules>,
) -> Result<impl IntoResponse, AdminError> {
    state
        .admin_services()
        .credential_ops()
        .set_rules(input)
        .await
        .map_err(map_service_error)?;
    Ok(AdminResponse::new(StatusCode::OK, AdminEnvelope::ok(input)))
}
