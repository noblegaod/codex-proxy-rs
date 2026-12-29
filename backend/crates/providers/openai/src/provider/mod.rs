//! Codex 的 `gateway-core` Provider adapter

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt, future::BoxFuture};
use gateway_core::account::{
    AccountAffinity, AccountFeedbackStats, AccountRelation, ProviderAccount,
};
use gateway_core::engine::continuation::{ContinuationBinding, NativeContinuationScope};
use gateway_core::engine::middleware::MiddlewareHeader;
use gateway_core::engine::provider::{
    ContinuationRequestObservation, EventStream, Provider, ProviderCallMetadata, ProviderRequest,
    ProviderRequestObservation, ProviderSelectionObservation, ProviderStream,
};
use gateway_core::engine::upstream_adapter::UpstreamAdapterSelection;
use gateway_core::engine::{AttemptContext, AttemptTransport, ContinuationAttempt};
use gateway_core::error::{
    ClientVisibleUpstreamError, ClientVisibleUpstreamResponse, ContinuationFailure,
    ContinuationRecoveryDisposition, OpaqueUpstreamValue, ProviderConnectionObservation,
    ProviderDiagnostic, ProviderError, ProviderErrorKind, RawUpstreamError,
};
use gateway_core::event::{
    FinishReason, GatewayEvent, ProtocolWireEvent, ProviderEvent, ProviderResponseHeader,
    ProviderResponseMetadata, ProviderResponseObservation, ProviderResponseTimings, ResponseMeta,
    UpstreamHttpVersion, WebSocketPoolKind,
};
use gateway_core::lifecycle::CancellationToken;
use gateway_core::operation::{
    CapabilityRequirements, GenerateRequest, ImageRequest, ImageRequestKind, Operation,
    OperationKind, ProviderSessionState, StandaloneSearchRequest,
};
use gateway_core::provider_ports::ProviderSessionAffinityKey;
use gateway_core::routing::{
    ModelCapabilities, ModelPresentation, ProviderCandidate, ProviderCatalogGeneration,
    ProviderKind, ProviderModelCapabilities, UpstreamModelId,
};
use gateway_core::task::{
    DaemonRestartPolicy, DaemonTask, ScheduledTask, WorkerContribution, WorkerCycleContext,
    WorkerDefinitionError, WorkerId, WorkerKind, WorkerLeaseRequest, WorkerRegistration,
    WorkerRunnable, WorkerSchedule, WorkerTaskError,
};
use gateway_core::upstream::{UpstreamSendState, UpstreamTransport};
use gateway_protocol::openai::events::{parse_rate_limit_headers, rate_limits_to_header_pairs};
use gateway_protocol::openai::{CodexGuardianRole, OPENAI_PROTOCOL, codex_guardian_role};
use reqwest::{Client, header::HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;

use crate::billing::normalize_service_tier;
use crate::credential::{
    CodexAccountFailure, CodexCredentialCatalogService, CodexCredentialLease,
    CodexCredentialQuotaService, CodexCredentialRefreshOutcome, CodexCredentialRefreshService,
    CodexCredentialRepository, CodexCredentialSelector, CodexCyberPolicyScope,
    CodexQuotaRefreshPolicy, CodexSessionAffinity, CredentialSelectionError, RuntimeCodexCookie,
    SelectCodexCredential, SelectCodexProviderEndpointCredential, derive_cache_preference,
    derive_codex_cyber_policy_session_key, derive_codex_endpoint_session_affinity,
    derive_codex_session_affinity, derive_codex_transport_key,
    derive_endpoint_affinity_with_headers, derive_live_session_affinity, derive_turn_alias,
};
use crate::profile::{APPCAST_POLL_INTERVAL, CodexDesktopReleaseService, CodexWireProfileState};
use crate::request_identity::{account_session_with_headers, turn_id_with_headers};
use crate::session_transport::CodexSessionTransportRecovery;
use crate::transport::canonical::{
    CodexCanonicalDecoder, CodexCanonicalError, CodexCanonicalOutcome,
};
use crate::transport::catalog::{
    CodexCatalogCapabilityEvidence, CodexCatalogModel, CodexCatalogVisibility,
};
use crate::transport::diagnostics::{
    CodexFailureCategory, CodexUpstreamFailure, CodexUpstreamSendPhase,
};
use crate::transport::protocol::responses::{
    CodexResponsesRequest, HistoryProtocol, PreviousResponseScope, ResponseEventSignals,
    ResponseFields, TransportRequirement, fast_policy_tier, transport_requirement,
};
use crate::transport::request::{
    CodexRequestEncodeError, RequestAccountScope, align_structured_location_fields,
    apply_codex_request_country, encode_generate_payload, scope_request_to_account,
};
use crate::transport::session::CodexSessionIdentity;
use crate::transport::websocket::{
    CodexWebSocketExchangeError, PreviousResponseUnavailableReason, WEBSOCKET_CLOSE_MESSAGE_TOO_BIG,
};
use crate::transport::{
    CODEX_ALPHA_SEARCH_PATH, CODEX_IMAGE_EDITS_PATH, CODEX_IMAGE_GENERATIONS_PATH,
    CODEX_REALTIME_CALLS_PATH, CODEX_RESPONSES_PATH, CodexAccountSelectionTelemetry,
    CodexBackendClient, CodexBackendStreamingResponse, CodexBackendTransport, CodexClientError,
    CodexRateLimitUpdates, CodexRequestContext, CodexResponseMetadata,
    CodexResponseMetadataUpdates, CodexTransportMetrics, CodexUpstreamDiagnostics,
    CodexWebSocketPool, endpoint_url,
};

mod chat;
mod execution;
mod failure;
mod guardian;
mod images;
mod live;
mod media;
mod messages;
mod observation;
mod resources;
mod upstream_adapter;
pub(crate) mod workers;
pub(crate) use live::CodexLiveGateway;
use resources::ResourceBindings;

use execution::{OpenAiContinuationScope, OpenAiSessionState, decode_openai_session_state};
#[doc(hidden)]
pub use failure::openai_failure_affects_account_score;
use failure::*;
use observation::*;

const PROVIDER_NAME: &str = "openai";
const HTTP_SSE_TRANSPORT: &str = "http_sse";
const HTTP_JSON_TRANSPORT: &str = "http_json";
const WEBSOCKET_TRANSPORT: &str = "websocket";
// 额度拒绝后的 usage 补查自身执行时长上限；结算等待的随机延迟见 jitter 模块
const QUOTA_FAILURE_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexProviderTransport {
    HttpOnly,
    PreferWebSocket,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CodexProviderConfigError {
    #[error("Codex provider URL is invalid")]
    InvalidBaseUrl,
}

#[derive(Clone)]
pub struct CodexProvider {
    selector: Arc<CodexCredentialSelector>,
    catalog: Arc<CodexCredentialCatalogService>,
    quota: Arc<CodexCredentialQuotaService>,
    account_feedback: Arc<AccountFeedbackStats>,
    client: CodexBackendClient,
    responses_url: Url,
    image_generations_url: Url,
    image_edits_url: Url,
    search_url: Url,
    live_calls_url: Url,
    session_identity: Option<CodexSessionIdentity>,
    session_transport_recovery: CodexSessionTransportRecovery,
    guardian_routing: guardian::GuardianRouting,
    stream_max_retries: u32,
    resources: ResourceBindings,
    live_gateway: Option<Arc<CodexLiveGateway>>,
}

// 只决定缺失绑定时能否建档，不改写原始历史或工具声明
fn can_start_dialogue(
    body: &Map<String, Value>,
    request: &CodexResponsesRequest,
    context: &AttemptContext,
    allow_desktop_context: bool,
) -> bool {
    if request.turn_state.is_some()
        || request.semantics(None).compact
        || body
            .get("previous_response_id")
            .is_some_and(|v| !v.is_null())
        || body.get("conversation").is_some_and(|v| !v.is_null())
    {
        return false;
    }
    match body.get("input") {
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return false;
            }
            let message = |item: &Value| {
                matches!(
                    item.get("type").and_then(Value::as_str),
                    None | Some("message")
                ) && matches!(
                    item.get("role").and_then(Value::as_str),
                    Some("user" | "developer" | "system")
                )
            };
            // 首轮可以附带 Desktop 环境信息，但附加项本身不能发起对话
            let allow_context = allow_desktop_context
                && items
                    .iter()
                    .any(|item| message(item) && item["role"] == "user");
            if items
                .iter()
                .all(|item| message(item) || (allow_context && desktop_context_item(item)))
            {
                return true;
            }
            // 无会话标识的纯文字历史只可回到唯一授权账号，不能按当前在线数量判断
            request.client_account_session_id.is_none()
                && request.client_thread_id.is_none()
                && request.parent_thread_id.is_none()
                && !request.client_account_follow_only
                && items.iter().all(plain_text_message)
                && context
                    .account_scope()
                    .is_some_and(|scope| scope.allowed_account_ids().take(2).count() == 1)
        }
        _ => false,
    }
}

// 与 Sub2API 的 isStandaloneResponseInput 一致，带调用标识的回执仍须跟随原绑定
fn desktop_context_item(item: &Value) -> bool {
    match item.get("type").and_then(Value::as_str) {
        Some("additional_tools" | "configuration_update") => true,
        Some("function_call_output") => {
            item["namespace"] == "agent"
                && item["name"]
                    .as_str()
                    .is_some_and(|name| !name.trim().is_empty())
                && item["output"].is_string()
                && item.get("role").is_none()
                && item.get("content").is_none()
                && ["call_id", "tool_call_id"].iter().all(|field| {
                    item.get(field)
                        .is_none_or(|id| id.as_str().is_some_and(|id| id.trim().is_empty()))
                })
        }
        _ => false,
    }
}

fn plain_text_message(item: &Value) -> bool {
    if !matches!(
        item.get("role").and_then(Value::as_str),
        Some("user" | "assistant" | "developer" | "system")
    ) || !matches!(
        item.get("type").and_then(Value::as_str),
        None | Some("message")
    ) || [
        "id",
        "call_id",
        "tool_calls",
        "function_call",
        "encrypted_content",
    ]
    .iter()
    .any(|key| item.get(key).is_some_and(|v| !v.is_null()))
    {
        return false;
    }
    match item.get("content") {
        Some(Value::String(_)) => true,
        Some(Value::Array(parts)) => {
            !parts.is_empty()
                && parts.iter().all(|part| {
                    matches!(
                        part.get("type").and_then(Value::as_str),
                        Some("input_text" | "output_text" | "text")
                    ) && part.get("text").is_some_and(Value::is_string)
                })
        }
        _ => false,
    }
}

struct PreparedGenerateRequest {
    anchor: Option<(&'static str, String)>,
    sub2api_user: Option<i64>,
    upstream: CodexResponsesRequest,
    previous_session: Option<OpenAiSessionState>,
    continuation_requested: bool,
    session_affinity: Option<CodexSessionAffinity>,
    cyber_policy_session_key: Option<ProviderSessionAffinityKey>,
}

impl PreparedGenerateRequest {
    fn checked_native_continuation_scope(
        &self,
        context: &AttemptContext,
        direct_model: bool,
    ) -> Result<PreviousResponseScope, ProviderError> {
        if (self.continuation_requested || self.upstream.previous_response_id().is_some())
            && self.previous_session.is_none()
            && context
                .openai_request_settings()
                .routing_for(context.client_api_key_ref())
                .is_some_and(|s| s.mode.locks_account())
            && !context.is_diagnostic_required_account()
        {
            return Err(map_selection_error(
                CredentialSelectionError::SessionRouting {
                    code: "session_history_unverified",
                    message: "找不到上一条回复的原账号。请切回原会话；无法恢复时请新建空白对话，不要重发历史记录或工具结果。",
                },
            ));
        }
        // 公用中继 Key 不等于相同用户。只有原用户可以续接已保存的响应。
        if (self.previous_session.is_some() || self.upstream.previous_response_id().is_some())
            && self
                .previous_session
                .as_ref()
                .and_then(|state| state.sub2api_user)
                != self.sub2api_user
        {
            return Err(ProviderError::invalid_request(
                "这条回复属于其他用户。请切回原 Sub2API 用户继续，或新建对话并发送必要上下文。",
            )
            .with_request_details(
                "sub2api_continuation_mismatch",
                Some("previous_response_id"),
            )
            .with_retry_prohibited());
        }
        checked_native_continuation_scope(
            self.previous_session.as_ref(),
            self.continuation_requested,
            self.upstream.model(),
            context,
            direct_model,
        )
    }
}

fn checked_native_continuation_scope(
    previous_session: Option<&OpenAiSessionState>,
    continuation_requested: bool,
    upstream_model: &str,
    context: &AttemptContext,
    direct_model: bool,
) -> Result<PreviousResponseScope, ProviderError> {
    if continuation_requested
        && !guardian::continuation_model_matches(
            previous_session.and_then(|state| state.reviewer_model.as_deref()),
            upstream_model,
            direct_model,
        )
    {
        return Err(continuation_replay_required_error("review_model_changed"));
    }
    let pin = context.continuation().and_then(ContinuationBinding::pinned);
    let scope = match previous_session.map(|state| state.continuation_scope) {
        Some(OpenAiContinuationScope::Persisted) => PreviousResponseScope::Persisted,
        Some(OpenAiContinuationScope::ConnectionLocal) => PreviousResponseScope::ConnectionLocal,
        Some(OpenAiContinuationScope::ReplayRequired) => PreviousResponseScope::ExternalUnknown,
        None => match pin.map(|pin| pin.scope()) {
            Some(NativeContinuationScope::Persisted) => PreviousResponseScope::Persisted,
            Some(NativeContinuationScope::ConnectionLocal) => {
                PreviousResponseScope::ConnectionLocal
            }
            None => PreviousResponseScope::ExternalUnknown,
        },
    };
    // 已知不能脱离原连接的重放必须在选号前拒绝，避免失败请求先改写共享绑定
    // Native 仍交给连接池核对原连接；此处不推测连接是否存活或上游状态是否可用
    if pin.is_some()
        && matches!(
            context.continuation_attempt(),
            ContinuationAttempt::ReplayOwner | ContinuationAttempt::ReplayAny
        )
        && scope == PreviousResponseScope::ConnectionLocal
    {
        tracing::warn!(
            request_id = context.request_id().as_str(),
            attempt_index = context.attempt_index().get(),
            continuation_scope = "connection_local",
            continuation_attempt = context.continuation_attempt().as_str(),
            continuation_recovery_disposition = "client_replay_required",
            continuation_recovery_action = "stop_proxy_recovery",
            "OpenAI connection-local continuation replay was rejected before send"
        );
        return Err(continuation_replay_required_error("scope_unavailable"));
    }
    Ok(scope)
}

struct SelectedGenerate {
    previous_session: Option<OpenAiSessionState>,
    oauth_identity: Option<String>,
    state_owner_relation: AccountRelation,
    lease: CodexCredentialLease,
    account_selection_wait_ms: u64,
    frozen_requirements: CapabilityRequirements,
    direct_model: bool,
}

impl CodexProvider {
    fn prepare_generate_request(
        &self,
        generate: &GenerateRequest,
        mut upstream: CodexResponsesRequest,
        context: &AttemptContext,
        previous_session: Option<&OpenAiSessionState>,
    ) -> Result<PreparedGenerateRequest, ProviderError> {
        let anchor = crate::transport::request::derive_conversation_anchor(&upstream);
        let continuation_requested = generate.native_continuation_requested();
        if let Some(conversation_id) = previous_session
            .as_ref()
            .and_then(|state| state.conversation_id.as_ref())
        {
            upstream.local_conversation_id = Some(conversation_id.clone());
        } else if let (Some(identity), Some((_, value))) = (&self.session_identity, &anchor) {
            upstream.local_conversation_id = Some(identity.local_conversation_id(value));
        }
        let payload = generate.protocol_payload();
        let sub2api_user =
            if payload.protocol() == OPENAI_PROTOCOL && !context.is_diagnostic_required_account() {
                context
                    .openai_request_settings()
                    .sub2api_actor(context.client_api_key_ref(), payload.context())
                    .map(|(user, _)| user)
            } else {
                None
            };
        let smart = context
            .openai_request_settings()
            .routing_for(context.client_api_key_ref())
            .and_then(|s| s.smart_for(context.client_api_key_ref()));
        let session_affinity = match sub2api_user {
            Some(user)
                if let Some(config) = smart
                    && !(user > (1_i64 << 52)
                        && payload
                            .context()
                            .get("sub2api_key_id")
                            .and_then(Value::as_i64)
                            == Some(user)) =>
            {
                CodexSessionAffinity::for_smart_session(
                    &upstream,
                    gateway_core::provider_ports::SmartSessionRequest {
                        client_key: context.client_api_key_ref().clone(),
                        user,
                        request_id: context.request_id().as_str().to_owned(),
                        dispatch: payload
                            .context()
                            .get("sub2api_dispatch_id")
                            .and_then(Value::as_str)
                            .zip(
                                payload
                                    .context()
                                    .get("sub2api_payload_hash")
                                    .and_then(Value::as_str),
                            )
                            .map(|(id, body_hash)| {
                                use sha2::{Digest, Sha256};
                                let dispatch = Sha256::digest(format!(
                                    "{}\0{user}\0{id}",
                                    context.client_api_key_ref().as_str()
                                ));
                                (hex::encode(dispatch), body_hash.to_owned())
                            }),
                        compatibility: false,
                        previous: previous_session
                            .as_ref()
                            .and_then(|state| state.smart_session.clone()),
                        drain: config.admission
                            == gateway_core::settings::SmartSessionAdmission::Drain,
                    },
                )
            }
            Some(user) => CodexSessionAffinity::for_sub2api_user(
                &upstream,
                user,
                context.client_api_key_ref(),
            ),
            None => derive_codex_session_affinity(&upstream, context.client_api_key_ref()),
        };
        if let Some(affinity) = &session_affinity
            && let Some(route) = affinity.key().smart_session()
            && upstream.stream()
            && !upstream.store()
            && !upstream.force_http_sse
            && !upstream.is_guardian()
            && !upstream.semantics(None).compact
        {
            upstream.smart_session_stream = true;
            // 续写沿用原连接键。首轮按入口、用户和对话隔离，无会话号的独立输入按请求隔离
            if previous_session.is_none() {
                let anchor = if route.compatibility {
                    route.request_id.as_str()
                } else {
                    upstream
                        .local_conversation_id
                        .as_deref()
                        .unwrap_or_default()
                };
                upstream.local_conversation_id =
                    Some(format!("{}:{anchor}", affinity.persistence_hash()));
            }
        }
        let cyber_policy_session_key =
            derive_codex_cyber_policy_session_key(payload, context.client_api_key_ref());
        if let Some(affinity) = &session_affinity
            && let Some(route) = affinity.key().smart_session()
            && route.compatibility
            && (continuation_requested
                || previous_session.is_some()
                || affinity.follow_only()
                || upstream.client_thread_id.is_some()
                || !can_start_dialogue(payload.body(), &upstream, context, false))
        {
            return Err(ProviderError::invalid_request(
                "无法确认续写归属。请切回原会话继续；原会话已丢失时，请新建空白对话，不要重发旧工具结果。",
            ).with_request_details("session_history_unverified", None).with_retry_prohibited());
        }
        Ok(PreparedGenerateRequest {
            sub2api_user,
            upstream,
            previous_session: previous_session.cloned(),
            anchor,
            continuation_requested,
            session_affinity,
            cyber_policy_session_key,
        })
    }

    async fn remember_generate_turn(
        &self,
        generate: &GenerateRequest,
        headers: &[MiddlewareHeader],
        context: &AttemptContext,
        affinity: Option<&CodexSessionAffinity>,
    ) -> Result<(), ProviderError> {
        if context.is_diagnostic_required_account() {
            return Ok(());
        }
        if let Some(affinity) = affinity
            && let Some(turn) = turn_id_with_headers(
                generate.protocol_payload().body(),
                generate.protocol_payload().context(),
                headers,
            )
            .and_then(|turn| derive_turn_alias(&turn, context.client_api_key_ref()))
        {
            self.selector
                .remember_turn(
                    &turn,
                    affinity,
                    context.account_selection_policy().session_affinity_ttl(),
                )
                .await
                .map_err(map_selection_error)?;
        }
        Ok(())
    }

    fn client_for_request(
        &self,
        context: &AttemptContext,
        account: &ProviderAccount,
    ) -> Result<CodexBackendClient, ProviderError> {
        let mut client = self.client.clone();
        client.peer_route = context
            .extension_scope()
            .peer_route()
            .filter(|_| self.selector.is_peer(account))
            .cloned();
        let profile = self.request_wire_profile(context)?;
        client = client.with_websocket_settings(*context.openai_websocket_pool());
        Ok(client.with_request_profile(profile))
    }

    fn request_wire_profile(
        &self,
        context: &AttemptContext,
    ) -> Result<crate::profile::CodexWireProfile, ProviderError> {
        let profile = match context.request_profile() {
            None => self.client.profile_state().snapshot(),
            Some(profile) => serde_json::from_value::<crate::profile::CodexWireProfile>(
                Value::Object(profile.expose_to_provider().clone()),
            )
            .map_err(|error: serde_json::Error| {
                let diagnostic = ProviderDiagnostic::new(format!(
                    "OpenAI request profile decoding failed: {:?}, line={}, column={}",
                    error.classify(),
                    error.line(),
                    error.column(),
                ))
                .with_classification("prepare", "request_profile_decode_failed");
                provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
                    .with_diagnostic(diagnostic)
            })?,
        };
        Ok(profile.with_request_settings(context.openai_request_settings()))
    }

    // Provider 构造集中装配独立领域服务和透明传输依赖，拆分参数会模糊所有权
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        selector: Arc<CodexCredentialSelector>,
        catalog: Arc<CodexCredentialCatalogService>,
        quota: Arc<CodexCredentialQuotaService>,
        account_feedback: Arc<AccountFeedbackStats>,
        http: Client,
        profile: CodexWireProfileState,
        base_url: String,
        websocket_pool: Arc<CodexWebSocketPool>,
        stream_max_retries: u32,
    ) -> Result<Self, CodexProviderConfigError> {
        let responses_url = Url::parse(&endpoint_url(&base_url, CODEX_RESPONSES_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let image_generations_url =
            Url::parse(&endpoint_url(&base_url, CODEX_IMAGE_GENERATIONS_PATH))
                .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let image_edits_url = Url::parse(&endpoint_url(&base_url, CODEX_IMAGE_EDITS_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let search_url = Url::parse(&endpoint_url(&base_url, CODEX_ALPHA_SEARCH_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let live_calls_url = Url::parse(&endpoint_url(&base_url, CODEX_REALTIME_CALLS_PATH))
            .map_err(|_| CodexProviderConfigError::InvalidBaseUrl)?;
        let client =
            CodexBackendClient::new(http, base_url, profile).with_websocket_pool(websocket_pool);
        Ok(Self {
            resources: ResourceBindings::new(&selector),
            selector,
            catalog,
            quota,
            account_feedback,
            client,
            responses_url,
            image_generations_url,
            image_edits_url,
            search_url,
            live_calls_url,
            session_identity: None,
            session_transport_recovery: CodexSessionTransportRecovery::default(),
            guardian_routing: guardian::GuardianRouting::default(),
            stream_max_retries,
            live_gateway: None,
        })
    }

    #[must_use]
    pub(crate) fn with_timezone(
        mut self,
        timezone: gateway_core::time::DeploymentTimeZone,
    ) -> Self {
        self.client = self.client.with_timezone(timezone);
        self
    }

    pub(crate) fn with_session_identity(mut self, identity: CodexSessionIdentity) -> Self {
        self.session_identity = Some(identity);
        self
    }

    /// 绑定 Live 语音的共享归属与账号级 sideband 网关
    /// 需要凭据仓库句柄；未绑定时不暴露 sideband 与 hangup 能力。
    pub(crate) fn with_live_support(mut self, repository: CodexCredentialRepository) -> Self {
        let gateway = Arc::new(CodexLiveGateway::new(
            self.resources.clone(),
            repository,
            self.client.clone(),
        ));
        self.live_gateway = Some(gateway);
        self
    }
}

impl fmt::Debug for CodexProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CodexProvider")
            .field("selector", &"<account-selector>")
            .field("catalog", &"<ttl-catalog>")
            .finish()
    }
}

fn compile_model_capabilities(
    model: &CodexCatalogModel,
    tiers: BTreeSet<gateway_protocol::request::Daybreak>,
) -> ProviderModelCapabilities {
    // 模型进入目录即可发布 Generate 能力，`supported_in_api` 仅作提示
    // 普通请求和诊断请求均以上游响应为准
    let mut capabilities = ModelCapabilities::new(
        BTreeSet::from([OperationKind::Generate, OperationKind::CountTokens]),
        None,
    )
    .with_native_generation_protocols([
        gateway_protocol::openai::OPENAI_PROTOCOL,
        gateway_protocol::anthropic::ANTHROPIC_PROTOCOL,
    ])
    .with_translated_generation_protocols([gateway_protocol::chat_completions::CHAT_PROTOCOL])
    .with_upstream_feature_validation();
    for tier in tiers {
        capabilities = capabilities.with_feature(
            gateway_core::operation::Feature::Daybreak(tier),
            gateway_core::routing::SupportLevel::Native,
        );
    }
    ProviderModelCapabilities::new(model.request_model().clone(), capabilities)
        .with_presentation(codex_model_presentation(model))
}

fn codex_model_presentation(model: &CodexCatalogModel) -> ModelPresentation {
    let capabilities = model.capabilities();
    let reasoning_efforts = capabilities.reasoning_efforts().to_vec();
    // Codex 目录不声明默认 effort；有 medium 时对齐官方 picker 缺省，否则取首项
    let default_reasoning = reasoning_efforts
        .iter()
        .find(|effort| effort.as_str() == "medium")
        .or_else(|| reasoning_efforts.first())
        .cloned();
    let hidden = matches!(
        model.metadata().visibility(),
        Some(CodexCatalogVisibility::Hide | CodexCatalogVisibility::None)
    );

    ModelPresentation::new(
        Some(model.display_name().to_owned()),
        model.metadata().description().map(str::to_owned),
    )
    .with_reasoning(default_reasoning, reasoning_efforts)
    .with_context_window_tokens(
        model
            .limits()
            .context_window_tokens()
            .map(std::num::NonZeroU64::get),
    )
    .with_max_context_window_tokens(
        model
            .limits()
            .max_context_window_tokens()
            .map(std::num::NonZeroU64::get),
    )
    .with_image_input(capabilities.image_input() == CodexCatalogCapabilityEvidence::DeclaredNative)
    // Codex Responses 工具协议随 API 支持一并可用；只有明确不支持才关闭
    .with_agent_tools(
        capabilities.responses_api() != CodexCatalogCapabilityEvidence::DeclaredUnsupported,
        capabilities.parallel_tool_calls() == CodexCatalogCapabilityEvidence::DeclaredNative,
    )
    .with_search_tool(capabilities.web_search() == CodexCatalogCapabilityEvidence::DeclaredNative)
    .with_image_detail_original(
        capabilities.image_detail_original() == CodexCatalogCapabilityEvidence::DeclaredNative,
    )
    .with_verbosity(capabilities.verbosity() == CodexCatalogCapabilityEvidence::DeclaredNative)
    .with_service_tiers(model.metadata().service_tiers().to_vec())
    .with_hidden(hidden)
}

#[async_trait]
impl Provider for CodexProvider {
    fn is_direct_account(&self, authentication_kind: &str) -> bool {
        crate::credential::is_direct_account_kind(authentication_kind)
    }

    fn direct_account_model(
        &self,
        model: &gateway_core::routing::PublicModelId,
        operation: &Operation,
        previous: Option<&ProviderSessionState>,
        settings: &gateway_core::settings::SettingsValues,
    ) -> Option<UpstreamModelId> {
        guardian::review_model(
            settings
                .openai_request_settings()
                .oauth_guardian_review_model,
            model,
            operation,
            previous,
        )
    }

    async fn allows_direct_model_scope(
        &self,
        operation: &Operation,
        client_key: &gateway_core::policy::ClientApiKeyId,
        scope: &gateway_core::routing::FrozenAccountScope,
        policy: gateway_core::account::AccountSelectionPolicy,
    ) -> Result<bool, ProviderError> {
        let Operation::Generate(generate) = operation else {
            return Ok(true);
        };
        let payload = generate.protocol_payload();
        if policy.account_affinity() != AccountAffinity::Strict
            || !crate::request_identity::follows_session_with_headers(
                payload.body(),
                payload.context(),
                &[],
            )
        {
            return Ok(true);
        }
        let session = account_session_with_headers(payload.body(), payload.context(), &[]);
        let Some(affinity) =
            crate::credential::root_session_affinity(session.as_deref(), client_key)
        else {
            return Ok(true);
        };
        let binding = self
            .selector
            .lookup_session_affinity(affinity.key())
            .await
            .map_err(map_selection_error)?;
        Ok(binding.is_none_or(|binding| scope.allows(binding.account_id())))
    }

    fn resolve_request_profile(
        &self,
        configuration: &gateway_core::account::OpaqueProviderData,
    ) -> Result<gateway_core::account::OpaqueProviderData, ProviderError> {
        let selection = crate::profile::identity::RequestProfileSelection::parse(configuration)
            .map_err(|error| {
                provider_error(
                    ProviderErrorKind::InvalidRequest,
                    UpstreamSendState::NotSent,
                )
                .with_diagnostic(profile_diagnostic(&error))
            })?;
        let profile = selection
            .resolve(self.client.profile_state())
            .map_err(|error| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
                    .with_diagnostic(profile_diagnostic(&error))
            })?;
        crate::profile::selection::object(&profile).map_err(|error| {
            provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent)
                .with_diagnostic(profile_diagnostic(&error))
        })
    }

    fn name(&self) -> &'static str {
        PROVIDER_NAME
    }

    fn live_gateway(&self) -> Option<Arc<dyn gateway_core::live::LiveGateway>> {
        self.live_gateway
            .clone()
            .map(|gateway| gateway as Arc<dyn gateway_core::live::LiveGateway>)
    }

    fn catalog_generation(&self) -> ProviderCatalogGeneration {
        self.catalog.catalog_generation()
    }

    fn recovered_session_transport(
        &self,
        transport: &UpstreamTransport,
    ) -> Option<UpstreamTransport> {
        match transport.as_str() {
            HTTP_SSE_TRANSPORT => UpstreamTransport::new(WEBSOCKET_TRANSPORT).ok(),
            _ => None,
        }
    }

    fn request_observation(
        &self,
        operation: &Operation,
        client_api_key_id: &gateway_core::policy::ClientApiKeyId,
    ) -> ProviderRequestObservation {
        let Operation::Generate(request) = operation else {
            let affinity = match operation {
                Operation::Search(request) => derive_codex_endpoint_session_affinity(
                    request.payload(),
                    client_api_key_id,
                    "id",
                ),
                Operation::GenerateImage(request) => derive_codex_endpoint_session_affinity(
                    request.payload(),
                    client_api_key_id,
                    "session_id",
                ),
                _ => None,
            };
            return ProviderRequestObservation {
                requested_model: match operation {
                    Operation::Search(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    Operation::GenerateImage(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    Operation::CountTokens(request) => {
                        observation::endpoint_requested_model(request.payload())
                    }
                    _ => None,
                },
                continuation: ContinuationRequestObservation {
                    affinity_hash: affinity.map(|affinity| affinity.persistence_hash().to_owned()),
                    ..Default::default()
                },
                ..Default::default()
            };
        };
        let payload = request.protocol_payload();
        if payload.protocol() != OPENAI_PROTOCOL {
            return ProviderRequestObservation::default();
        }
        let previous_reasoning_effort_override = request
            .provider_session_state(PROVIDER_NAME)
            .filter(|state| state.extension_owner().is_none())
            .and_then(|_| decode_openai_session_state(request))
            .and_then(|state| state.reasoning_effort_override);
        let previous_response_id = ResponseFields(payload.body()).previous_response_id();
        let session =
            gateway_protocol::openai::codex_account_session_id(payload.body(), payload.context());
        let continuation = ContinuationRequestObservation {
            sub2api_actor: None,
            affinity_hash: crate::credential::root_session_affinity(
                session.as_deref(),
                client_api_key_id,
            )
            .map(|affinity| affinity.persistence_hash().to_owned()),
            turn_hash: gateway_protocol::openai::codex_turn_id(payload.body(), payload.context())
                .and_then(|turn| derive_turn_alias(&turn, client_api_key_id))
                .map(|key| key.expose_to_store().to_owned()),
            previous_response_id_hash: previous_response_id.map(|response_id| {
                gateway_core::diagnostics::response_id_hash(
                    response_id.as_bytes(),
                    client_api_key_id.as_str(),
                )
            }),
            requested: previous_response_id.is_some(),
        };
        ProviderRequestObservation {
            requested_model: None,
            previous_reasoning_effort_override,
            continuation,
        }
    }

    fn model_catalog_is_exhaustive(&self) -> bool {
        false
    }

    async fn query_model_capabilities(
        &self,
    ) -> Result<Vec<ProviderModelCapabilities>, ProviderError> {
        // 能力发现读取已发布事实；冷启动和配置失效由 Provider 后台任务重建目录
        let snapshot = self
            .catalog
            .cached()
            .map_err(|_| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
            })?
            .ok_or_else(|| {
                provider_error(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
            })?;
        let mut accounts = snapshot.model_catalog_accounts();
        let mut daybreak = snapshot.daybreak_tiers();
        Ok(snapshot
            .models()
            .iter()
            .map(|model| {
                let tiers = daybreak
                    .remove(model.request_model().as_str())
                    .unwrap_or_default();
                compile_model_capabilities(model, tiers).with_catalog_accounts(
                    accounts
                        .remove(model.request_model().as_str())
                        .unwrap_or_default(),
                )
            })
            .collect())
    }

    async fn query_client_model_catalog(
        &self,
        _client_api_key_id: &gateway_core::policy::ClientApiKeyId,
        scope: &gateway_core::account::scope::FrozenAccountScope,
        protocol: &str,
        _client_version: &str,
        _peer_route: Option<&reqwest::header::HeaderValue>,
        has_upstream_adapters: bool,
    ) -> Result<
        Option<Vec<gateway_core::routing::ProviderModelDescriptor>>,
        gateway_core::routing::ProviderCatalogUnavailable,
    > {
        if !matches!(
            protocol,
            gateway_protocol::openai::OPENAI_PROTOCOL
                | gateway_protocol::anthropic::ANTHROPIC_PROTOCOL
        ) {
            return Ok(None);
        }
        self.catalog
            .client_model_catalog(scope, protocol, has_upstream_adapters)
            .await
            .map(Some)
            .map_err(|_| gateway_core::routing::ProviderCatalogUnavailable)
    }

    async fn execute(
        self: Arc<Self>,
        request: ProviderRequest,
        context: AttemptContext,
    ) -> Result<ProviderStream, ProviderError> {
        if request.candidate().provider().as_str() != PROVIDER_NAME {
            return Err(provider_error(
                ProviderErrorKind::InvalidRequest,
                UpstreamSendState::NotSent,
            ));
        }
        let candidate = request.candidate();
        if context.cancellation().is_cancelled() {
            return Err(provider_error(
                ProviderErrorKind::Cancelled,
                UpstreamSendState::NotSent,
            ));
        }
        if context.deadline().is_elapsed() {
            return Err(provider_error(
                ProviderErrorKind::Timeout,
                UpstreamSendState::NotSent,
            ));
        }
        if let Operation::GenerateImage(image) = request.operation() {
            return self.execute_image(image, candidate, context).await;
        }
        if let Operation::Search(search) = request.operation() {
            return self.execute_search(search, candidate, context).await;
        }
        if let Operation::CountTokens(count) = request.operation() {
            return self.execute_count_tokens(count, candidate, context).await;
        }
        if let Operation::ProviderHttp(request) = request.operation() {
            if request.endpoint() == "transcribe" {
                return self.execute_transcription(request, context).await;
            }
            if matches!(
                request.endpoint(),
                "video-files" | "video-uploaded" | "video-mcp"
            ) {
                return self.execute_media(request, context).await;
            }
            return self
                .execute_live_call(request.clone(), candidate.upstream_model(), context)
                .await;
        }
        let Operation::Generate(generate) = request.operation() else {
            return Err(provider_error(
                ProviderErrorKind::Unsupported,
                UpstreamSendState::NotSent,
            ));
        };
        let Some(upstream_model) = candidate.upstream_model() else {
            return Err(provider_error(
                ProviderErrorKind::Protocol,
                UpstreamSendState::NotSent,
            ));
        };
        let adapter = context.upstream_adapter(candidate.provider(), upstream_model)?;
        let adapted = matches!(adapter, UpstreamAdapterSelection::Adapter(_));
        let payload = generate.protocol_payload();
        let routing = context
            .openai_request_settings()
            .routing_for(context.client_api_key_ref())
            .filter(|_| {
                payload.protocol() == OPENAI_PROTOCOL && !context.is_diagnostic_required_account()
            });
        let locked = routing.is_some_and(|settings| settings.mode.locks_account());
        if locked
            && matches!(
                context.continuation_attempt(),
                ContinuationAttempt::ReplayAny
                    | ContinuationAttempt::ReplayOwner
                    | ContinuationAttempt::RotateForClientReplay(_)
            )
        {
            return Err(ProviderError::session_migration_blocked());
        }
        if !adapted
            && generate
                .provider_session_state(PROVIDER_NAME)
                .is_some_and(|state| state.extension_owner().is_some())
        {
            return Err(if locked {
                ProviderError::session_migration_blocked()
            } else {
                continuation_replay_required_error("scope_unavailable")
            });
        }
        // 选号只借用入站字段，完整编码与本地传输身份在中间件改写后生成
        let responses =
            (payload.protocol() == OPENAI_PROTOCOL).then_some(ResponseFields(payload.body()));
        let guardian = responses
            .as_ref()
            .is_some_and(|fields| fields.incoming_guardian(payload.context()));
        let direct_model = candidate.requires_direct_authentication();
        let previous_session = if adapted {
            None
        } else {
            decode_openai_session_state(generate)
        };
        let native = responses.as_ref().filter(|_| !adapted);
        if native.is_some() && routing.is_none() {
            checked_native_continuation_scope(
                previous_session.as_ref(),
                generate.native_continuation_requested(),
                upstream_model.as_str(),
                &context,
                direct_model,
            )?;
        }
        let native_affinity = || {
            responses.as_ref().and_then(|_| {
                crate::credential::session_affinity_with_headers(
                    payload.body(),
                    payload.context(),
                    &[],
                    context.client_api_key_ref(),
                )
            })
        };
        let mut preselection = if routing.is_some() && !adapted {
            let upstream = encode_generate_payload(generate, upstream_model.as_str(), || false)
                .map_err(map_request_error)?;
            Some(self.prepare_generate_request(
                generate,
                upstream,
                &context,
                previous_session.as_ref(),
            )?)
        } else {
            None
        };
        if let Some(prepared) = preselection.as_ref() {
            prepared
                .checked_native_continuation_scope(&context, direct_model)
                .map_err(|error| {
                    if locked {
                        locked_session_error(error)
                    } else {
                        error
                    }
                })?;
        }
        // 无标识的智能兼容入口仍只接受独立输入；显式新根由选号器校验创建窗口。
        let allow_desktop_context = preselection.as_ref().is_some_and(|prepared| {
            prepared.sub2api_user.is_some()
                && prepared
                    .session_affinity
                    .as_ref()
                    .and_then(|affinity| affinity.key().smart_session())
                    .is_none_or(|route| !route.compatibility)
        });
        let may_start_dialogue = !locked
            || preselection.as_ref().is_some_and(|prepared| {
                can_start_dialogue(
                    payload.body(),
                    &prepared.upstream,
                    &context,
                    allow_desktop_context,
                )
            });
        let selection_session_affinity = match &mut preselection {
            Some(prepared) => prepared.session_affinity.take(),
            None => native_affinity(),
        };
        let selection_cyber_policy_key = responses.as_ref().and_then(|_| {
            derive_codex_cyber_policy_session_key(payload, context.client_api_key_ref())
        });
        let allow_preference =
            context.continuation_attempt() == ContinuationAttempt::None && !guardian;
        let cache_preference = native
            .filter(|_| {
                allow_preference
                    && selection_session_affinity.is_none()
                    && previous_session.is_none()
            })
            .and_then(|_| {
                derive_cache_preference(
                    payload,
                    upstream_model.as_str(),
                    context.client_api_key_ref(),
                )
            });
        let requires_websocket = native.is_some_and(|fields| {
            preselection.as_ref().map_or_else(|| fields.incoming_transport(payload.context()), |prepared| transport_requirement(&prepared.upstream)).requires_websocket()
                || (context.continuation_attempt() == ContinuationAttempt::Native
                    && (previous_session.as_ref().is_some_and(|state| {
                        state.continuation_scope == OpenAiContinuationScope::ConnectionLocal
                    }) || matches!(context.continuation(), Some(ContinuationBinding::Pinned(binding))
                        if binding.scope() == NativeContinuationScope::ConnectionLocal)))
        });
        if let ContinuationAttempt::RotateForClientReplay(_) = context.continuation_attempt()
            && selection_session_affinity.is_none()
        {
            // 客户端重放前的换号须有会话绑定，后续完整请求才能使用新账号
            return Err(provider_error(
                ProviderErrorKind::NoEligibleAccount,
                UpstreamSendState::NotSent,
            ));
        }
        let protocol_affinity = if !adapted
            && payload.protocol() == gateway_protocol::chat_completions::CHAT_PROTOCOL
        {
            crate::credential::derive_chat_session_affinity(
                payload.context(),
                context.client_api_key_ref(),
                allow_preference,
            )
        } else {
            crate::credential::derive_messages_session_affinity(
                payload,
                &[],
                context.client_api_key_ref(),
            )
        };
        let account_affinity = selection_session_affinity
            .as_ref()
            .or(cache_preference.as_ref())
            .or(protocol_affinity.as_ref());
        if routing.is_some_and(|settings| {
            settings.mode == gateway_core::settings::SessionRoutingMode::Sub2apiUser
        }) && context
            .openai_request_settings()
            .sub2api_actor(context.client_api_key_ref(), payload.context())
            .is_none()
        {
            return Err(ProviderError::invalid_request(
                "缺少 Sub2API 用户或密钥标识。请通过 Sub2API 发起请求；直连 CPR 请使用未纳入此策略的密钥。",
            )
            .with_request_details("sub2api_identity_required", None)
            .with_retry_prohibited());
        }
        if locked {
            crate::request_identity::validate_locked_session(
                payload.body(),
                payload.context(),
                &[],
            )?;
        }
        if locked && adapted {
            return Err(ProviderError::invalid_request(
                "当前会话已锁定账号，请切回原生 /v1/responses 接口继续。",
            ));
        }
        let profile = locked
            .then(|| self.request_wire_profile(&context))
            .transpose()?;
        let selection_started_at = Instant::now();
        let selection = async {
            self.selector
                .select_generation(
                    &SelectCodexCredential {
                        protocol: generate.protocol_payload().protocol(),
                        upstream_model: upstream_model.as_str(),
                        request_url: &self.responses_url,
                        attempt: &context,
                        session_affinity_key: account_affinity.map(CodexSessionAffinity::key),
                    },
                    crate::credential::GenerationConstraints {
                        cyber_policy_session_key: selection_cyber_policy_key.as_ref(),
                        session_affinity: account_affinity,
                        routing,
                        locked_profile: profile.as_ref(),
                        may_create: may_start_dialogue
                            && !generate.native_continuation_requested()
                            && generate.provider_session_state(PROVIDER_NAME).is_none()
                            // Desktop 首轮允许显式 null，非空引用已由 can_start_dialogue 排除
                            && (allow_desktop_context
                                || !payload.body().contains_key("previous_response_id")),
                        requires_websocket,
                        guardian,
                        daybreak: generate.daybreak(),
                    },
                )
                .await
                .map_err(|error| {
                    let can_request_replay = !locked
                        && matches!(
                            error,
                            CredentialSelectionError::QueueRejected(
                                gateway_core::concurrency::QueueRejection::Timeout
                            )
                        )
                        && context.continuation_attempt() == ContinuationAttempt::Native
                        && !adapted
                        && selection_session_affinity.is_some();
                    let mut error = map_selection_error(error);
                    if locked {
                        if error.kind() == ProviderErrorKind::NoEligibleAccount
                            && error.client_visible_upstream_error().is_none()
                        {
                            error = error.with_client_visible_upstream_error(
                                ClientVisibleUpstreamError::new(
                                    "当前没有可用账号。请核对所选模型，换回原模型或联系管理员。",
                                    None,
                                    None,
                                ),
                            );
                        }
                        return locked_session_error(error).with_retry_prohibited();
                    }
                    if can_request_replay {
                        error.with_continuation_recovery_disposition(
                            ContinuationRecoveryDisposition::ClientReplayRequired,
                        )
                    } else {
                        error
                    }
                })
        };
        // 恢复期间排队也消耗启动窗口；只包住选账号，不限制业务响应时长
        let lease = if let Some(remaining) = context.connection_budget().startup_remaining() {
            tokio::time::timeout(remaining, selection)
                .await
                .map_err(|_| {
                    provider_error(ProviderErrorKind::Timeout, UpstreamSendState::NotSent)
                })??
        } else {
            selection.await?
        };
        let account_selection_wait_ms =
            u64::try_from(selection_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        // 账号可能在快照编译后轮换认证方式；专用审核目标不能发给新换入的 API Key。
        if direct_model
            && !crate::credential::is_direct_account_kind(lease.account().authentication_kind())
        {
            return Err(map_selection_error(
                CredentialSelectionError::NoEligibleCredential,
            ));
        }
        if matches!(
            context.continuation_attempt(),
            ContinuationAttempt::RotateForClientReplay(_)
        ) {
            // Core 已确认允许换号；选号器迁移共享绑定后，完整历史仍须由客户端提供
            // 不将旧账号的 previous_response_id 或增量输入发送给替代账号
            lease.release().await.map_err(map_selection_error)?;
            return Err(continuation_replay_required_error("account_rotated"));
        }
        let adapter = context.upstream_adapter_for_account(
            candidate.provider(),
            upstream_model,
            lease.account_id(),
        )?;
        if locked && adapter.is_some() {
            lease.release().await.map_err(map_selection_error)?;
            return Err(ProviderError::invalid_request(
                "当前会话已锁定账号，请切回原生 /v1/responses 接口继续。",
            ));
        }
        if adapter.is_some() {
            // 适配器自行解释业务改写，宿主轮次关联只使用本次选号已确认的会话
            self.remember_generate_turn(
                generate,
                &[],
                &context,
                selection_session_affinity.as_ref(),
            )
            .await?;
        }
        let provider_kind = ProviderKind::new(PROVIDER_NAME)
            .map_err(|_| provider_error(ProviderErrorKind::Protocol, UpstreamSendState::NotSent))?;
        let account_id = lease.account_id().clone();
        // 账号确定后再判断强制档位，避免借用其他账号的同名模型；attempt 可以继续改写正文
        let mut operation = Operation::Generate(generate.clone());
        if payload.protocol() == OPENAI_PROTOCOL
            && !(adapter.is_none()
                && matches!(
                    lease.authentication(),
                    crate::credential::CodexRuntimeAuthentication::OAuth(_)
                )
                && codex_guardian_role(payload.body(), payload.context())
                    == Some(CodexGuardianRole::Housekeeper))
            && let Some(tier) = fast_policy_tier(
                context.fast_mode_for_account(lease.account_id(), upstream_model.as_str()),
                payload.body().get("service_tier"),
                |tier| lease.advertises_tier(upstream_model, tier),
            )
        {
            let invalid = || {
                provider_error(
                    ProviderErrorKind::InvalidRequest,
                    UpstreamSendState::NotSent,
                )
            };
            let mut body = payload.body().clone();
            body.insert("service_tier".into(), Value::String(tier.into()));
            let wire = serde_json::to_vec(&body).map_err(|_| invalid())?;
            operation = operation
                .replace_middleware_wire(OPENAI_PROTOCOL, wire.into())
                .map_err(|_| invalid())?;
        }
        let frozen_requirements = operation.capability_requirements();
        let provider = Arc::clone(&self);
        let oauth_identity = matches!(
            lease.authentication(),
            crate::credential::CodexRuntimeAuthentication::OAuth(_)
        )
        .then(|| crate::request_identity::oauth_identity_key(lease.account()));
        let state_owner_relation = context.state_owner_relation(
            &provider_kind,
            &account_id,
            previous_session.as_ref().map(|state| {
                state.account_id == account_id.as_str()
                    && state
                        .oauth_identity
                        .as_ref()
                        .is_none_or(|identity| Some(identity) == oauth_identity.as_ref())
            }),
        );
        let context = context
            .with_account_relation(state_owner_relation.or_binding(lease.account_relation()));
        let terminal_context = context.clone();
        let terminal_model = upstream_model.clone();
        context
            .execute_middleware(
                operation,
                provider_kind,
                Some(upstream_model.as_str().to_owned()),
                account_id,
                Box::new(move |operation, middleware_headers| {
                    Box::pin(async move {
                        if let Some(adapter) = adapter {
                            return provider.execute_upstream_adapter(
                                operation,
                                middleware_headers,
                                terminal_model,
                                terminal_context,
                                lease,
                                account_selection_wait_ms,
                                frozen_requirements,
                                adapter,
                            );
                        }
                        provider
                            .execute_selected_protocol_generate(
                                operation,
                                middleware_headers,
                                terminal_model,
                                terminal_context,
                                SelectedGenerate {
                                    previous_session,
                                    oauth_identity,
                                    state_owner_relation,
                                    lease,
                                    account_selection_wait_ms,
                                    frozen_requirements,
                                    direct_model,
                                },
                            )
                            .await
                    })
                }),
            )
            .await
            .map_err(|error| {
                if locked {
                    locked_session_error(error)
                } else {
                    error
                }
            })
    }
}

impl CodexProvider {
    // 原生协议严格匹配已选账号，只有 Chat 进入内置转换装配
    async fn execute_selected_protocol_generate(
        self: Arc<Self>,
        operation: Operation,
        headers: Vec<MiddlewareHeader>,
        model: UpstreamModelId,
        context: AttemptContext,
        selected: SelectedGenerate,
    ) -> Result<ProviderStream, ProviderError> {
        if operation.capability_requirements() != selected.frozen_requirements {
            return Err(ProviderError::invalid_request(
                "Middleware changed generation capabilities after account selection.",
            ));
        }
        match (
            operation.protocol(),
            selected.lease.authentication().api_protocol(),
        ) {
            (gateway_protocol::chat_completions::CHAT_PROTOCOL, _) => {
                self.execute_selected_chat(operation, headers, model, context, selected)
                    .await
            }
            (OPENAI_PROTOCOL, crate::credential::ApiKeyProtocol::Responses) => {
                self.execute_selected_generate(
                    operation,
                    headers,
                    model,
                    context,
                    selected,
                    HistoryProtocol::Responses,
                )
                .await
            }
            (
                gateway_protocol::anthropic::ANTHROPIC_PROTOCOL,
                crate::credential::ApiKeyProtocol::Messages,
            ) => {
                self.execute_native_messages(operation, headers, model, context, selected)
                    .await
            }
            _ => Err(provider_error(
                ProviderErrorKind::Unsupported,
                UpstreamSendState::NotSent,
            )),
        }
    }
}
