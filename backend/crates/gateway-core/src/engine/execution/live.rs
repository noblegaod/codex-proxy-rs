//! 管理面进程快照：仅保留路由与计量字段，不保留请求体、授权头、会话原文或错误正文。
use super::scope::PendingStartExecution;
use crate::{
    concurrency::ConcurrencyWaitBudget,
    engine::{AttemptRecord, ModelRequestFinalization, ModelRequestId},
    operation::Operation,
};
use std::{sync::Mutex, time::SystemTime};

#[derive(Default)]
pub struct LiveSnapshot {
    pub requests: Vec<LiveRequestSnapshot>,
    pub evicted_at: Option<SystemTime>,
}

#[derive(Clone)]
pub struct LiveRequestSnapshot {
    pub id: String,
    pub started_at: SystemTime,
    pub finished_at: Option<SystemTime>,
    pub stage: &'static str,
    pub actor: Option<(i64, i64)>,
    pub key_id: String,
    pub key_name: Option<String>,
    pub endpoint: String,
    pub model: Option<String>,
    pub transport: &'static str,
    pub upstream_transport: Option<String>,
    pub account_id: Option<String>,
    pub account_name: Option<String>,
    pub attempts: u32,
    pub status: Option<u16>,
    pub error_kind: Option<&'static str>,
    pub tokens: Option<u64>,
    pub revision: u64,
}

pub(in crate::engine) struct LiveRequest {
    row: Mutex<LiveRequestSnapshot>,
    pub(super) key_wait: ConcurrencyWaitBudget,
    pub(in crate::engine) account_wait: ConcurrencyWaitBudget,
}

impl LiveRequest {
    pub(super) fn new(
        request: &PendingStartExecution,
        id: &ModelRequestId,
        started_at: SystemTime,
        draining: crate::lifecycle::CancellationToken,
    ) -> Self {
        let client = &request.client;
        let actor = match &request.operation {
            Operation::Generate(input)
                if input.protocol_payload().protocol()
                    == gateway_protocol::openai::OPENAI_PROTOCOL =>
            {
                client
                    .snapshot
                    .settings()
                    .openai_request_settings()
                    .sub2api_actor(client.policy.key_id(), input.protocol_payload().context())
            }
            _ => None,
        };
        Self {
            key_wait: ConcurrencyWaitBudget::new(
                Some(draining.clone()),
                client.snapshot.revision().get(),
            ),
            account_wait: ConcurrencyWaitBudget::new(
                Some(draining),
                client.snapshot.revision().get(),
            ),
            row: Mutex::new(LiveRequestSnapshot {
                id: id.as_str().to_owned(),
                started_at,
                finished_at: None,
                stage: "running",
                actor,
                key_id: client.policy.key_id().as_str().to_owned(),
                key_name: client.policy.name_snapshot().map(str::to_owned),
                endpoint: request.metadata.endpoint.clone(),
                model: request
                    .target
                    .public_model()
                    .map(|model| model.as_str().to_owned()),
                transport: request.metadata.transport.as_str(),
                upstream_transport: None,
                account_id: None,
                account_name: None,
                attempts: 0,
                status: None,
                error_kind: None,
                tokens: None,
                revision: client.snapshot.revision().get(),
            }),
        }
    }

    pub(super) fn snapshot(&self) -> LiveRequestSnapshot {
        let mut row = self
            .row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if row.finished_at.is_none() {
            if self.key_wait.is_waiting() {
                row.stage = "key_queue";
            } else if self.account_wait.is_waiting() {
                row.stage = "account_queue";
            }
        }
        row
    }

    pub(in crate::engine) fn attempt(&self, attempt: &AttemptRecord) {
        let mut row = self
            .row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        row.account_id = attempt
            .provider_account_ref
            .as_ref()
            .map(|id| id.as_str().to_owned());
        row.account_name = attempt
            .account_snapshot
            .as_ref()
            .map(|account| account.name.clone());
        row.upstream_transport = Some(attempt.upstream_transport.clone());
        row.attempts = attempt.attempt_count.get();
    }

    pub(in crate::engine) fn finish(&self, result: &ModelRequestFinalization) {
        let mut row = self
            .row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        row.stage = result.outcome.as_str();
        row.finished_at = Some(result.completed_at);
        row.status = result.client_status_code;
        row.error_kind = result.error.as_ref().map(|error| error.kind().as_str());
        row.tokens = result.usage.total_tokens;
        row.attempts = result.attempt_count;
        // 部分 Provider 只在建流时上报协议，空终态不能覆盖最后一次尝试。
        if let Some(transport) = &result.upstream_transport {
            row.upstream_transport = Some(transport.clone());
        }
    }

    pub(super) fn reject(&self, kind: &'static str) {
        let mut row = self
            .row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if row.stage == "running" || row.stage == "cancelled" && row.error_kind.is_none() {
            row.finished_at = Some(SystemTime::now());
            row.stage = if kind == "cancelled" {
                "cancelled"
            } else {
                "rejected"
            };
            row.error_kind = Some(kind);
        }
    }

    pub(super) fn close(&self) {
        let mut row = self
            .row
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if row.finished_at.is_none() {
            row.finished_at = Some(SystemTime::now());
            row.stage = "cancelled";
        }
    }
}
