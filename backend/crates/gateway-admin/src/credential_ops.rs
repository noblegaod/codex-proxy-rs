//! OAuth 凭证巡检，单实例部署在运行目录保存规则和有限的脱敏历史

use crate::{
    AccountsService, CredentialsService,
    model::{
        AdminError, AdminErrorKind, MutationActor, MutationContext,
        accounts::{AccountRecord, BatchUpdateAccounts},
        provider_credentials::{
            AuthorizationReceiptKey, AuthorizationStarted, CompleteAuthorization,
            CredentialMutationResult, StartAuthorization,
        },
        proxies::AccountProxySelection,
    },
    ports::{provider::CredentialProbe, store::AccountStore},
};
use chrono::{DateTime, TimeDelta, Utc};
use futures::StreamExt as _;
use gateway_core::{
    account::{CredentialState, OutboundProxy, ProviderAccountId},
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
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectionState {
    #[serde(default)]
    pub cooldown: Option<AccountCooldown>,
    pub enabled: bool,
    pub next_at: Option<DateTime<Utc>>,
    pub pending: Option<String>,
    pub failures: u32,
    pub history: VecDeque<Inspection>,
    #[serde(default)]
    pub recovery: RecoveryState,
}

/// 停调度后等待退出确认，只有确认后才开始计时。重启不保留未完成的登录
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountCooldown {
    pub started_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    login: Option<(AuthorizationReceiptKey, String, OutboundProxy)>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryState {
    pub enabled: bool,
    pub auth_failures: u32,
    pub failures: u32,
    pub exhausted: bool,
    pub cooldown_until: Option<DateTime<Utc>>,
    pub queued_revision: Option<u64>,
    pub verifying: bool,
    pub history: VecDeque<Inspection>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InspectionRules {
    pub interval_minutes: u32,
    pub retry_minutes: u32,
    pub failure_threshold: u32,
    pub cooldown_minutes: u32,
    #[serde(default = "default_refresh_limit")]
    pub refresh_limit: u32,
    #[serde(default = "default_backoff")]
    pub max_backoff_minutes: u32,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
}

fn default_refresh_limit() -> u32 {
    3
}
fn default_backoff() -> u32 {
    60
}
fn default_concurrency() -> usize {
    3
}

impl Default for InspectionRules {
    fn default() -> Self {
        Self {
            interval_minutes: 30,
            retry_minutes: 5,
            failure_threshold: 2,
            cooldown_minutes: 30,
            refresh_limit: default_refresh_limit(),
            max_backoff_minutes: default_backoff(),
            concurrency: default_concurrency(),
        }
    }
}

impl RecoveryState {
    fn failed(&mut self, rules: InspectionRules, now: DateTime<Utc>) {
        self.failures = self.failures.saturating_add(1);
        self.exhausted |= self.failures >= rules.refresh_limit;
        let minutes = rules
            .cooldown_minutes
            .saturating_mul(1 << (self.failures - 1).min(20))
            .min(rules.max_backoff_minutes.max(rules.cooldown_minutes));
        self.cooldown_until = Some(now + TimeDelta::minutes(i64::from(minutes)));
        self.verifying = false;
    }

    fn observe(
        &mut self,
        account: &AccountRecord,
        result: &str,
        rules: InspectionRules,
        now: DateTime<Utc>,
    ) {
        self.queued_revision = None;
        if result == "ok" && self.verifying {
            self.verifying = false;
            self.failures = 0;
            self.exhausted = false;
            self.cooldown_until = None;
        }
        if !matches!(result, "unauthorized" | "expired") {
            self.auth_failures = 0;
            return;
        }
        self.auth_failures = self.auth_failures.saturating_add(1);
        if self.verifying {
            self.failed(rules, now);
            return;
        }
        if self.enabled
            && account.enabled
            && account.has_refresh_token
            && !self.exhausted
            && self.auth_failures >= rules.failure_threshold
            && self.cooldown_until.is_none_or(|until| until <= now)
        {
            self.queued_revision = Some(account.credential_revision.get());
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
            slots: Semaphore::new(16),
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
        let (mut rules, mut entries) = match saved {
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
        rules.max_backoff_minutes = rules.max_backoff_minutes.max(rules.cooldown_minutes);
        // 进程退出时可能已发送刷新请求，不能把未知结果当成可直接重放的任务
        for state in entries.values_mut() {
            if let Some(event) = state.recovery.history.front_mut()
                && event.result == "running"
            {
                event.result = "interrupted".into();
                state.recovery.exhausted = true;
                state.next_at = state.enabled.then(Utc::now);
            }
        }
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
            || !(1..=20).contains(&rules.refresh_limit)
            || !(1..=16).contains(&rules.concurrency)
            || !(rules.cooldown_minutes..=10080).contains(&rules.max_backoff_minutes)
        {
            return Err(AdminError::invalid(
                "请核对巡检规则范围，冷却上限不能小于基础冷却时间",
            ));
        }
        let mut registry = self.registry.lock().await;
        let mut entries = registry.entries.clone();
        let now = Utc::now();
        for state in entries.values_mut() {
            state.recovery.queued_revision = None;
            state.recovery.exhausted |= state.recovery.failures >= rules.refresh_limit;
            if state.enabled && state.cooldown.is_none() {
                state.next_at = Some(now);
            }
        }
        registry.save(entries, rules).await
    }

    pub async fn states(&self) -> Entries {
        let mut entries = self.registry.lock().await.entries.clone();
        for item in entries.values_mut() {
            item.recovery
                .history
                .retain(|e| e.at > Utc::now() - TimeDelta::days(30));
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
            .map_err(|_| AdminError::conflict("该账号正在执行凭证操作，请稍后再试"))
    }

    pub async fn ensure_not_cooling(&self, id: &str) -> Result<(), AdminError> {
        if self
            .registry
            .lock()
            .await
            .entries
            .get(id)
            .is_some_and(|s| s.cooldown.is_some())
        {
            return Err(AdminError::conflict(
                "账号正在冷却，请在凭证运营中通过 2FA 重新登录并启用",
            ));
        }
        Ok(())
    }

    pub async fn cooldown(
        &self,
        context: &MutationContext,
        id: &ProviderAccountId,
    ) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        let account = self.account(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
        if account.enabled {
            self.accounts
                .batch_update(context, scheduling(id, false))
                .await?;
        }
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        state.pending = None;
        state.next_at = None;
        state.recovery.queued_revision = None;
        state.recovery.verifying = false;
        state.cooldown = Some(AccountCooldown::default());
        registry.update(id.as_str(), Some(state)).await?;
        drop(registry);
        if !account.outbound_proxy_enabled {
            return Err(AdminError::conflict(
                "账号已停用，代理不可用，未发送退出请求。请在 ChatGPT 退出所有设备后确认",
            ));
        }
        self.accounts.logout_all(id).await?;
        self.record_logout(id).await
    }

    pub async fn confirm_logout(&self, id: &ProviderAccountId) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.record_logout(id).await
    }

    async fn record_logout(&self, id: &ProviderAccountId) -> Result<(), AdminError> {
        if self.account(id).await?.enabled {
            return Err(AdminError::conflict("账号已启用，请刷新账号状态"));
        }
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        let cooldown = state
            .cooldown
            .as_mut()
            .filter(|c| c.started_at.is_none())
            .ok_or_else(|| AdminError::conflict("当前账号无需确认退出"))?;
        cooldown.started_at = Some(Utc::now());
        registry.update(id.as_str(), Some(state)).await
    }

    pub async fn start_relogin(
        &self,
        credentials: &CredentialsService,
        command: StartAuthorization,
    ) -> Result<AuthorizationStarted, AdminError> {
        let id = command
            .reauthorization
            .clone()
            .ok_or_else(|| AdminError::invalid("请选择冷却账号"))?;
        let Some(AccountProxySelection::Saved(proxy_id)) = command.outbound_proxy.clone() else {
            return Err(AdminError::invalid("重新登录必须指定已启用的代理"));
        };
        let _guard = self.lock(&id).await?;
        let mut state = self
            .registry
            .lock()
            .await
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        let cooldown = state
            .cooldown
            .as_mut()
            .filter(|c| c.started_at.is_some())
            .ok_or_else(|| AdminError::conflict("请先确认已退出所有设备"))?;
        let mut account = self.account(&id).await?;
        if account.enabled {
            return Err(AdminError::conflict("账号已启用，请先核对调度状态"));
        }
        // 先在停用状态绑定出口，后续交换、复验与恢复调度共用同一代理
        if account.outbound_proxy_id.as_ref() != Some(&proxy_id) {
            let mut change = scheduling(&id, false);
            change.outbound_proxy = command.outbound_proxy.clone();
            self.accounts.batch_update(&command.context, change).await?;
            account = self.account(&id).await?;
        }
        let proxy = account
            .effective_outbound_proxy()
            .filter(|_| account.outbound_proxy_id.as_ref() == Some(&proxy_id))
            .ok_or_else(|| AdminError::conflict("指定代理不可用，请启用或重新选择代理"))?;
        let context = command.context.clone();
        let flow = credentials
            .for_provider(&account.provider_kind)?
            .start_authorization(command)
            .await?;
        let key =
            AuthorizationReceiptKey::new(account.provider_kind.clone(), &flow.flow_id, &context)?;
        cooldown.login = Some((key, proxy_id, proxy.clone()));
        self.registry
            .lock()
            .await
            .entries
            .insert(id.to_string(), state);
        Ok(flow)
    }

    pub async fn complete_relogin(
        &self,
        credentials: &CredentialsService,
        id: &ProviderAccountId,
        command: CompleteAuthorization,
    ) -> Result<CredentialMutationResult, AdminError> {
        let _guard = self.lock(id).await?;
        let mut state = self
            .registry
            .lock()
            .await
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        let (expected, proxy_id, proxy) = state
            .cooldown
            .as_ref()
            .and_then(|c| c.login.as_ref())
            .ok_or_else(|| AdminError::conflict("登录流程已失效，请重新选择代理并登录"))?;
        let current = self.account(id).await?;
        let context = command.context.clone();
        let key = AuthorizationReceiptKey::new(
            current.provider_kind.clone(),
            &command.flow_id,
            &context,
        )?;
        if *expected != key {
            return Err(AdminError::conflict(
                "回调不属于本次启动，请使用最新的登录窗口",
            ));
        }
        let matches_proxy = |account: &AccountRecord| {
            !account.enabled
                && account.outbound_proxy_id.as_ref() == Some(proxy_id)
                && account.effective_outbound_proxy() == Some(proxy)
        };
        if !matches_proxy(&current) {
            return Err(AdminError::conflict(
                "账号或代理已变更，请重新选择代理并登录",
            ));
        }
        let result = credentials
            .complete_with_identity_policy(&current.provider_kind, command, true)
            .await?;
        let verified = |account: &AccountRecord| {
            matches_proxy(account)
                && result.credential_revision == Some(account.credential_revision)
        };
        if &result.account_id != id || !verified(&self.account(id).await?) {
            return Err(AdminError::conflict("账号、凭据或代理已变化，请重新登录"));
        }
        let now = tokio::time::Instant::now();
        let models =
            match tokio::time::timeout(Duration::from_secs(30), self.accounts.probe_credential(id))
                .await
            {
                Ok(Ok(CredentialProbe::Models(n))) if n > 0 => n,
                _ => {
                    return Err(AdminError::unavailable(
                        "授权已保存，代理或模型巡检未通过，账号仍停用。请检查代理后重新提交验证",
                    ));
                }
            };
        if !verified(&self.account(id).await?) {
            return Err(AdminError::conflict("复验期间凭据或代理已变化，请重新登录"));
        }
        self.accounts
            .batch_update(&context, scheduling(id, true))
            .await?;
        state.cooldown = None;
        state.recovery.verifying = true;
        let mut registry = self.registry.lock().await;
        state
            .recovery
            .observe(&current, "ok", registry.rules, Utc::now());
        state.record(
            Inspection {
                at: Utc::now(),
                source: "authorized".into(),
                result: "ok".into(),
                models,
                elapsed_ms: now.elapsed().as_millis() as u64,
            },
            registry.rules,
        );
        if let Err(error) = registry.update(id.as_str(), Some(state)).await {
            drop(registry);
            self.accounts
                .batch_update(&context, scheduling(id, false))
                .await?;
            return Err(error);
        }
        Ok(result)
    }

    pub async fn configure(&self, id: &ProviderAccountId, enabled: bool) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
        self.account(id).await?;
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .unwrap_or_default();
        state.recovery.queued_revision = None;
        state.enabled = enabled;
        state.next_at = enabled.then(Utc::now);
        state.pending = None;
        registry.update(id.as_str(), Some(state)).await
    }

    pub async fn remove(&self, id: &ProviderAccountId) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
        self.registry.lock().await.update(id.as_str(), None).await
    }

    pub async fn configure_recovery(
        &self,
        id: &ProviderAccountId,
        enabled: bool,
    ) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
        let account = self.account(id).await?;
        if enabled && !account.has_refresh_token {
            return Err(AdminError::invalid("没有可用的刷新令牌，请先重新授权"));
        }
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .ok_or_else(|| AdminError::not_found("请先添加巡检账号"))?;
        state.recovery.enabled = enabled;
        if !enabled {
            state.recovery.queued_revision = None;
        }
        registry.update(id.as_str(), Some(state)).await
    }

    pub async fn resume_budget(&self, id: &ProviderAccountId) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(id.as_str())
            .cloned()
            .ok_or_else(|| AdminError::not_found("未纳管此账号"))?;
        let recovery = &mut state.recovery;
        if !recovery.exhausted || recovery.queued_revision.is_some() || recovery.verifying {
            return Err(AdminError::conflict("续期状态已变化，请刷新后再操作"));
        }
        recovery.exhausted = false;
        recovery.failures = 0;
        recovery.auth_failures = 0;
        recovery.cooldown_until = recovery.cooldown_until.max(Some(
            Utc::now() + TimeDelta::minutes(i64::from(registry.rules.cooldown_minutes)),
        ));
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
        if state.cooldown.is_some() {
            return;
        }
        if !registry.entries.contains_key(id.as_str()) {
            if source != "authorized" {
                return;
            }
            state.enabled = true;
        }
        state.recovery.queued_revision = None;
        state.recovery.verifying = true;
        state.recovery.auth_failures = 0;
        state.pending = Some(source.to_owned());
        state.next_at = Some(Utc::now());
        if registry.update(id.as_str(), Some(state)).await.is_err() {
            tracing::warn!(account_id=%id,"无法安排凭证复验");
        }
    }

    pub async fn inspect(&self, id: &ProviderAccountId, manual: bool) -> Result<(), AdminError> {
        let _guard = self.lock(id).await?;
        self.ensure_not_cooling(id.as_str()).await?;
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
        // 持有账号锁时仍标为运行表示上轮被取消，先复验，禁止直接重放
        if let Some(last) = state.recovery.history.front_mut()
            && last.result == "running"
        {
            last.result = "interrupted".into();
            state.recovery.exhausted = true;
        }
        if !manual
            && let Some(revision) = state.recovery.queued_revision
            && state.enabled
            && state.recovery.enabled
            && !state.recovery.exhausted
            && account.enabled
            && account.outbound_proxy_enabled
            && account.has_refresh_token
            && !matches!(
                account.credential_state,
                CredentialState::Banned | CredentialState::Invalid
            )
            && account.credential_revision.get() == revision
        {
            return self.refresh_queued(id, state, revision).await;
        }
        let started = tokio::time::Instant::now();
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
            match tokio::time::timeout(Duration::from_secs(30), self.accounts.probe_credential(id))
                .await
            {
                Err(_) => ("timeout", 0),
                Ok(Err(e)) => (e.kind().as_str(), 0),
                Ok(Ok(CredentialProbe::Models(0))) => ("empty", 0),
                Ok(Ok(CredentialProbe::Models(count))) => ("ok", count),
                Ok(Ok(CredentialProbe::Unauthorized)) => ("unauthorized", 0),
                Ok(Ok(CredentialProbe::Forbidden)) => ("forbidden", 0),
                Ok(Ok(CredentialProbe::RateLimited)) => ("rate_limited", 0),
            }
        };
        let mut registry = self.registry.lock().await;
        if registry.entries.get(key).and_then(|s| s.next_at) != state.next_at {
            return Ok(());
        }
        if self.account(id).await?.credential_revision != account.credential_revision {
            return Err(AdminError::conflict("凭据已更新，请重新巡检"));
        }
        let now = Utc::now();
        state
            .recovery
            .observe(&account, result, registry.rules, now);
        state.record(
            Inspection {
                at: now,
                elapsed_ms: started.elapsed().as_millis() as u64,
                source,
                result: result.to_owned(),
                models,
            },
            registry.rules,
        );
        if state.enabled && state.recovery.queued_revision.is_some() {
            state.next_at = Some(now);
        } else {
            state.recovery.queued_revision = None;
        }
        registry.update(key, Some(state)).await
    }

    async fn refresh_queued(
        &self,
        id: &ProviderAccountId,
        mut state: InspectionState,
        revision: u64,
    ) -> Result<(), AdminError> {
        let key = id.as_str();
        let started = tokio::time::Instant::now();
        let at = Utc::now();
        {
            let mut registry = self.registry.lock().await;
            if registry
                .entries
                .get(key)
                .and_then(|s| s.recovery.queued_revision)
                != Some(revision)
            {
                return Ok(());
            }
            state.recovery.queued_revision = None;
            state.recovery.history.push_front(Inspection {
                at,
                source: "auto_refresh".into(),
                result: "running".into(),
                elapsed_ms: 0,
                models: 0,
            });
            state.recovery.history.truncate(100);
            state
                .recovery
                .history
                .retain(|event| event.at > at - TimeDelta::days(30));
            state.next_at = Some(at + TimeDelta::minutes(2));
            registry.update(key, Some(state)).await?;
        }
        let context = MutationContext {
            actor: MutationActor::System,
            request_id: format!("inspection_{}", uuid::Uuid::now_v7().simple()),
        };
        let outcome = self
            .accounts
            .refresh_inspected(&context, id.clone(), revision)
            .await;
        let mut registry = self.registry.lock().await;
        let mut state = registry
            .entries
            .get(key)
            .cloned()
            .ok_or_else(storage_error)?;
        let now = Utc::now();
        let result = if state.pending.is_some() {
            "superseded"
        } else {
            state.next_at = Some(now + TimeDelta::minutes(i64::from(registry.rules.retry_minutes)));
            match outcome {
                Ok(_) => {
                    state.recovery.verifying = true;
                    state.recovery.auth_failures = 0;
                    state.pending = Some("refreshed".into());
                    state.next_at = Some(now);
                    "refreshed"
                }
                Err(e) if e.kind() == AdminErrorKind::Conflict => "conflict",
                Err(e) => {
                    state.recovery.failed(registry.rules, now);
                    e.kind().as_str()
                }
            }
        };
        let event = state
            .recovery
            .history
            .front_mut()
            .ok_or_else(storage_error)?;
        event.result = result.into();
        event.elapsed_ms = started.elapsed().as_millis() as u64;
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

fn scheduling(id: &ProviderAccountId, enabled: bool) -> BatchUpdateAccounts {
    BatchUpdateAccounts {
        account_ids: vec![id.to_string()],
        enabled: Some(enabled),
        rpm_limit: None,
        quota_settings: None,
        auto_use_quota_credits: None,
        concurrency_limit: None,
        weight: None,
        model_access: None,
        group_ids: None,
        outbound_proxy: None,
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
            let concurrency = self.0.rules().await.concurrency;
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
            let work = futures::stream::iter(due).for_each_concurrent(
                concurrency,
                |(_, key)| async move {
                    if let Ok(id) = ProviderAccountId::new(key)
                        && let Err(e) = self.0.inspect(&id, false).await
                    {
                        tracing::warn!(account_id=%id,kind=e.kind().as_str(),"凭证巡检未完成");
                    }
                },
            );
            let _ = ctx
                .cancellation()
                .run_until_cancelled(tokio::time::timeout(Duration::from_secs(90), work))
                .await;
            Ok(())
        })
    }
}
