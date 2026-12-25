//! OAuth 凭证巡检，单实例部署在运行目录保存规则和有限的脱敏历史

use crate::{
    AccountsService,
    model::{AdminError, AdminErrorKind, accounts::AccountRecord},
    ports::store::AccountStore,
};
use chrono::{DateTime, TimeDelta, Utc};
use futures::StreamExt as _;
use gateway_core::{
    account::{CredentialState, ProviderAccountId},
    task::{
        ScheduledTask, WorkerContribution, WorkerCycleContext, WorkerId, WorkerKind,
        WorkerLeaseRequest, WorkerRegistration, WorkerRunnable, WorkerSchedule, WorkerTaskError,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, Semaphore};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inspection {
    pub at: DateTime<Utc>,
    pub source: String,
    pub result: String,
    pub models: usize,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionState {
    pub enabled: bool,
    pub next_at: Option<DateTime<Utc>>,
    pub pending: Option<String>,
    pub failures: u32,
    pub history: VecDeque<Inspection>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectionRules {
    pub interval_minutes: u32,
    pub retry_minutes: u32,
    pub failure_threshold: u32,
    pub cooldown_minutes: u32,
}

impl Default for InspectionRules {
    fn default() -> Self {
        Self {
            interval_minutes: 30,
            retry_minutes: 5,
            failure_threshold: 2,
            cooldown_minutes: 30,
        }
    }
}

impl InspectionState {
    fn record(&mut self, event: Inspection, rules: InspectionRules) {
        let minutes = match event.result.as_str() {
            "ok" | "account_disabled" | "proxy_disabled" => {
                self.failures = 0;
                rules.interval_minutes
            }
            _ => {
                self.failures = self.failures.saturating_add(1);
                if self.failures >= rules.failure_threshold {
                    rules.cooldown_minutes
                } else {
                    rules.retry_minutes
                }
            }
        };
        self.next_at = self
            .enabled
            .then(|| event.at + TimeDelta::minutes(i64::from(minutes)));
        self.pending = None;
        self.history.push_front(event);
        self.history.truncate(100);
        self.history
            .retain(|e| e.at > Utc::now() - TimeDelta::days(30));
    }
}

type Entries = BTreeMap<String, InspectionState>;

#[derive(Default)]
struct Registry {
    file: Option<PathBuf>,
    entries: Entries,
    rules: InspectionRules,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedInspections {
    Configured {
        rules: InspectionRules,
        entries: Entries,
    },
    Legacy(Entries),
}

impl Registry {
    async fn update(&mut self, id: &str, state: Option<InspectionState>) -> Result<(), AdminError> {
        let mut next = self.entries.clone();
        if let Some(value) = state {
            next.insert(id.to_owned(), value);
        } else {
            next.remove(id);
        }
        self.save(next, self.rules).await
    }

    async fn save(&mut self, entries: Entries, rules: InspectionRules) -> Result<(), AdminError> {
        if let Some(file) = &self.file {
            #[derive(Serialize)]
            struct Snapshot<'a> {
                rules: InspectionRules,
                entries: &'a Entries,
            }
            let bytes = serde_json::to_vec(&Snapshot {
                rules,
                entries: &entries,
            })
            .map_err(|_| storage_error())?;
            let temp = file.with_extension("tmp");
            tokio::fs::write(&temp, bytes)
                .await
                .map_err(|_| storage_error())?;
            tokio::fs::rename(&temp, file)
                .await
                .map_err(|_| storage_error())?;
        }
        self.entries = entries;
        self.rules = rules;
        Ok(())
    }
}

fn storage_error() -> AdminError {
    AdminError::unavailable("凭证巡检状态读写失败")
}

pub struct CredentialOps {
    accounts: Arc<dyn AccountsService>,
    store: Arc<dyn AccountStore>,
    registry: Mutex<Registry>,
    slots: Semaphore,
    locks: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
}

impl CredentialOps {
    pub(crate) fn new(accounts: Arc<dyn AccountsService>, store: Arc<dyn AccountStore>) -> Self {
        Self {
            accounts,
            store,
            registry: Mutex::default(),
            slots: Semaphore::new(3),
            locks: Mutex::default(),
        }
    }

    pub async fn restore(&self, dir: &Path) -> Result<(), AdminError> {
        let file = dir.join("credential-inspections.json");
        let saved = match tokio::fs::read(&file).await {
            Ok(data) => serde_json::from_slice(&data).map_err(|_| storage_error())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                SavedInspections::Legacy(Entries::new())
            }
            Err(_) => return Err(storage_error()),
        };
        let (rules, entries) = match saved {
            SavedInspections::Configured { rules, entries } => (rules, entries),
            SavedInspections::Legacy(mut entries) => {
                // 旧版把停用跳过计为失败，仅保留最近一次跳过之后的连续异常
                for state in entries.values_mut() {
                    if let Some(index) = state.history.iter().position(|e| e.result == "disabled") {
                        state.failures = state.failures.min(index as u32);
                    }
                }
                (InspectionRules::default(), entries)
            }
        };
        *self.registry.lock().await = Registry {
            rules,
            file: Some(file),
            entries,
        };
        Ok(())
    }

    pub async fn rules(&self) -> InspectionRules {
        self.registry.lock().await.rules
    }

    pub async fn set_rules(&self, rules: InspectionRules) -> Result<(), AdminError> {
        if !(1..=1440).contains(&rules.interval_minutes)
            || !(1..=1440).contains(&rules.retry_minutes)
            || !(1..=20).contains(&rules.failure_threshold)
            || !(1..=10080).contains(&rules.cooldown_minutes)
        {
            return Err(AdminError::invalid(
                "巡检间隔、复查间隔、异常阈值或冷却时间超出范围",
            ));
        }
        let mut registry = self.registry.lock().await;
        let mut entries = registry.entries.clone();
        let now = Utc::now();
        for state in entries.values_mut().filter(|s| s.enabled) {
            state.next_at = Some(now);
        }
        registry.save(entries, rules).await
    }

    pub async fn states(&self) -> Entries {
        let mut entries = self.registry.lock().await.entries.clone();
        for item in entries.values_mut() {
            item.history
                .retain(|e| e.at > Utc::now() - TimeDelta::days(30));
        }
        entries
    }

    async fn account(&self, id: &ProviderAccountId) -> Result<AccountRecord, AdminError> {
        self.store
            .load_account_record(id)
            .await
            .map_err(|_| storage_error())?
            .filter(|a| a.provider_kind.as_str() == "openai" && a.authentication_kind == "oauth")
            .ok_or_else(|| AdminError::not_found("未找到 OpenAI OAuth 账号"))
    }

    async fn lock(
        &self,
        id: &ProviderAccountId,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>, AdminError> {
        let mut locks = self.locks.lock().await;
        locks.retain(|_, v| Arc::strong_count(v) > 1);
        locks
            .entry(id.as_str().to_owned())
            .or_default()
            .clone()
            .try_lock_owned()
            .map_err(|_| AdminError::conflict("该账号正在巡检"))
    }

    pub async fn configure(&self, id: &ProviderAccountId, enabled: bool) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.account(id).await?;
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        state.enabled = enabled;
        state.next_at = enabled.then(Utc::now);
        state.pending = None;
        registry.update(id.as_str(), Some(state)).await
    }

    // 授权已成功提交，复验排期失败不能改写授权结果
    pub async fn schedule(&self, id: &ProviderAccountId, source: &'static str) {
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        state.pending = Some(source.to_owned());
        state.next_at = Some(Utc::now());
        if registry.update(id.as_str(), Some(state)).await.is_err() {
            tracing::warn!(account_id=%id,"无法安排凭证复验");
        }
    }

    pub async fn inspect(&self, id: &ProviderAccountId, manual: bool) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        let _permit = self
            .slots
            .try_acquire()
            .map_err(|_| AdminError::conflict("巡检任务繁忙，请稍后重试"))?;
        let key = id.as_str();
        let mut state = self
            .registry
            .lock()
            .await
            .entries
            .get(key)
            .cloned()
            .unwrap_or_default();
        if !manual && state.next_at.is_none_or(|t| t > Utc::now()) {
            return Ok(());
        }
        let account = match self.account(id).await {
            Err(e) if !manual && e.kind() == AdminErrorKind::NotFound => {
                return self.registry.lock().await.update(key, None).await;
            }
            other => other?,
        };
        let source = state
            .pending
            .clone()
            .unwrap_or_else(|| if manual { "manual" } else { "scheduled" }.to_owned());
        let (result, models) = if !account.outbound_proxy_enabled {
            ("proxy_disabled", 0)
        } else if !account.enabled && !manual && state.pending.is_none() {
            ("account_disabled", 0)
        } else if matches!(
            account.credential_state,
            CredentialState::Banned | CredentialState::Invalid | CredentialState::Expired
        ) {
            (account.credential_state.as_str(), 0)
        } else {
            match tokio::time::timeout(Duration::from_secs(30), self.accounts.models(id, true))
                .await
            {
                Err(_) => ("timeout", 0),
                Ok(Err(e)) => (e.kind().as_str(), 0),
                Ok(Ok(data)) if data.models.is_empty() => ("empty", 0),
                Ok(Ok(data)) => ("ok", data.models.len()),
            }
        };
        let mut registry = self.registry.lock().await;
        if registry.entries.get(key).and_then(|s| s.next_at) != state.next_at {
            return Ok(());
        }
        if self.account(id).await?.credential_revision != account.credential_revision {
            return Err(AdminError::conflict("凭据已更新，请重新巡检"));
        }
        state.record(
            Inspection {
                at: Utc::now(),
                source,
                result: result.to_owned(),
                models,
            },
            registry.rules,
        );
        registry.update(key, Some(state)).await
    }

    pub(crate) fn worker(self: &Arc<Self>) -> Result<WorkerContribution, AdminError> {
        let invalid = |_| AdminError::internal("凭证巡检 Worker 配置无效");
        let id = WorkerId::try_new(WorkerKind::QuotaCatalogHealth, "credential-inspections")
            .map_err(invalid)?;
        let schedule = WorkerSchedule::try_new(
            Duration::from_secs(60),
            Duration::from_secs(5),
            Duration::from_secs(60),
            Duration::from_secs(120),
            Duration::from_secs(30),
        )
        .map_err(invalid)?;
        let lease =
            WorkerLeaseRequest::try_new(id.clone(), Duration::from_secs(120)).map_err(invalid)?;
        let registration = WorkerRegistration::try_new(
            id,
            WorkerRunnable::Scheduled {
                schedule,
                lease: Some(lease),
                task: Box::new(InspectionWorker(self.clone())),
            },
        )
        .map_err(invalid)?;
        Ok(WorkerContribution::Registration(registration))
    }
}

struct InspectionWorker(Arc<CredentialOps>);
impl ScheduledTask for InspectionWorker {
    fn run_cycle(
        &self,
        ctx: WorkerCycleContext,
    ) -> futures::future::BoxFuture<'_, Result<(), WorkerTaskError>> {
        Box::pin(async move {
            let now = Utc::now();
            let mut due: Vec<_> = self
                .0
                .registry
                .lock()
                .await
                .entries
                .iter()
                .filter_map(|(id, s)| Some((s.next_at.filter(|t| *t <= now)?, id.clone())))
                .collect();
            due.sort();
            let work = futures::stream::iter(due).for_each_concurrent(3, |(_, key)| async move {
                if let Ok(id) = ProviderAccountId::new(key)
                    && let Err(e) = self.0.inspect(&id, false).await
                {
                    tracing::warn!(account_id=%id,kind=e.kind().as_str(),"凭证巡检未完成");
                }
            });
            let _ = ctx
                .cancellation()
                .run_until_cancelled(tokio::time::timeout(Duration::from_secs(90), work))
                .await;
            Ok(())
        })
    }
}
