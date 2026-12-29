//! Provider 会话亲和、绑定和排除事实

use super::{ProviderStoreError, ProviderStoreErrorKind};
use crate::{account::ProviderAccountId, identity::ProviderKind, policy::ClientApiKeyId};
use futures::future::BoxFuture;
use std::{collections::BTreeSet, fmt, time::Duration};

/// Provider 从原始会话锚点派生的不可逆亲和键
#[derive(Clone, Eq)]
pub struct ProviderSessionAffinityKey(String, Option<Box<SmartSessionRequest>>);

/// 智能会话的可信来源，原始会话标识不出 Provider
#[derive(Clone, PartialEq, Eq)]
pub struct SmartSessionRequest {
    pub client_key: ClientApiKeyId,
    pub user: i64,
    pub request_id: String,
    pub dispatch: Option<(String, String)>,
    pub compatibility: bool,
    pub previous: Option<String>,
    pub drain: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionBlock {
    Frozen,
    Terminated,
    Expired,
    Conflict,
    Pending,
    Draining,
}

// 请求上下文用于准入；跨轮次比较、别名与索引都只看稳定的会话摘要
impl PartialEq for ProviderSessionAffinityKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl Ord for ProviderSessionAffinityKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}
impl PartialOrd for ProviderSessionAffinityKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl std::hash::Hash for ProviderSessionAffinityKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl ProviderSessionAffinityKey {
    pub fn try_new(value: impl Into<String>) -> Result<Self, ProviderStoreError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 128
            || !value.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            return Err(ProviderStoreError::new(
                ProviderStoreErrorKind::InvalidData,
                "validate provider session affinity key",
            ));
        }
        Ok(Self(value, None))
    }

    #[must_use]
    pub fn with_smart_session(mut self, request: SmartSessionRequest) -> Self {
        self.1 = Some(Box::new(request));
        self
    }

    pub fn smart_session(&self) -> Option<&SmartSessionRequest> {
        self.1.as_deref()
    }

    pub fn expose_to_store(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ProviderSessionAffinityKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ProviderSessionAffinityKey([OPAQUE])")
    }
}

/// 会话绑定快照；版本区分同一账号的不同认领，防止过期和 A → B → A 后的旧写入
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSessionBinding {
    account_id: ProviderAccountId,
    pub blocked: Option<SessionBlock>,
    revision: String,
    identity: Option<ProviderSessionAffinityKey>,
}

impl ProviderSessionBinding {
    pub fn new(
        account_id: ProviderAccountId,
        revision: String,
    ) -> Result<Self, ProviderStoreError> {
        if revision.len() != 32 || !revision.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ProviderStoreError::new(
                ProviderStoreErrorKind::InvalidData,
                "decode provider session binding revision",
            ));
        }
        Ok(Self {
            account_id,
            blocked: None,
            revision,
            identity: None,
        })
    }

    #[must_use]
    pub const fn account_id(&self) -> &ProviderAccountId {
        &self.account_id
    }

    #[must_use]
    pub fn with_identity(mut self, identity: Option<ProviderSessionAffinityKey>) -> Self {
        self.identity = identity;
        self
    }

    #[must_use]
    pub const fn identity(&self) -> Option<&ProviderSessionAffinityKey> {
        self.identity.as_ref()
    }

    #[must_use]
    pub fn revision(&self) -> &str {
        &self.revision
    }
}

/// 已观测请求关联及其账号迁移权限，由 Provider 解释协议后写入
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSessionAlias {
    pub session_key: ProviderSessionAffinityKey,
    pub root_session_key: Option<ProviderSessionAffinityKey>,
    pub follow_only: bool,
}

/// 发送前需要核对版本的会话绑定；首次认领的 expected 为空
#[derive(Clone, Copy)]
pub struct ProviderSessionClaim<'a> {
    pub key: &'a ProviderSessionAffinityKey,
    pub expected: Option<&'a ProviderSessionBinding>,
    pub account: &'a ProviderAccountId,
    pub ttl: Duration,
    pub identity: Option<&'a ProviderSessionAffinityKey>,
    pub renewal_interval: Duration,
}

/// 仅成功的内置轮询推进游标；有会话的分配必须同时提交绑定
#[derive(Clone, Copy)]
pub enum ProviderAccountAdmission<'a> {
    Session(ProviderSessionClaim<'a>),
    RoundRobin {
        client_key: &'a ClientApiKeyId,
        cursor: u64,
        session: Option<ProviderSessionClaim<'a>>,
    },
}

impl<'a> ProviderAccountAdmission<'a> {
    #[must_use]
    pub const fn session(self) -> Option<ProviderSessionClaim<'a>> {
        match self {
            Self::Session(session) => Some(session),
            Self::RoundRobin { session, .. } => session,
        }
    }
}

/// 固定归属与普通会话分开保存，Provider 解释不透明的带版本记录
pub trait ProviderResourceStore: Send + Sync {
    fn load_resource<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, ProviderStoreError>>;

    /// 仅在原记录和占用令牌匹配时修改，已失效的记录不能被迟到的请求复活
    fn update_resource<'a>(
        &'a self,
        provider: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        update: ResourceUpdate<'a>,
    ) -> BoxFuture<'a, Result<bool, ProviderStoreError>>;
}

pub enum ResourceUpdate<'a> {
    Create {
        value: &'a [u8],
        ttl: Duration,
    },
    Touch {
        expected: &'a [u8],
        ttl: Duration,
    },
    /// 回写响应派生的事实，保留准入时设置的过期时间
    Replace {
        expected: &'a [u8],
        value: &'a [u8],
    },
    /// 比较快照后一起替换内容与剩余寿命
    ReplaceWithTtl {
        expected: &'a [u8],
        value: &'a [u8],
        ttl: Duration,
    },
    Remove {
        expected: &'a [u8],
    },
    Claim {
        expected: &'a [u8],
        token: &'a str,
        lease: Duration,
        ttl: Duration,
    },
    Renew {
        expected: &'a [u8],
        token: &'a str,
        lease: Duration,
        ttl: Duration,
    },
    Release {
        expected: &'a [u8],
        token: &'a str,
        ttl: Duration,
    },
}

/// 客户端作用域内的会话账号绑定，原始会话身份由 Provider 哈希后传入
pub trait ProviderSessionAffinityPort: Send + Sync {
    fn resources(&self) -> &dyn ProviderResourceStore;

    fn load<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
    ) -> BoxFuture<'a, Result<Option<ProviderSessionBinding>, ProviderStoreError>>;

    /// 读取本 Client Key 和 Provider 的下一轮位置，不推进游标
    /// 仅影响新根和首次独立兼容请求，已有归属不得因此换号
    fn paused_accounts<'a>(
        &'a self,
        _windows: &'a [(ProviderAccountId, Option<u64>, Option<u64>)],
    ) -> BoxFuture<'a, Result<BTreeSet<ProviderAccountId>, ProviderStoreError>> {
        Box::pin(async { Ok(BTreeSet::new()) })
    }

    fn round_robin_cursor<'a>(
        &'a self,
        provider: &'a ProviderKind,
        client_key: &'a ClientApiKeyId,
    ) -> BoxFuture<'a, Result<u64, ProviderStoreError>>;

    /// 原子核对并提交会话版本和轮询位置；冲突时均不写入，调用方释放租约重选
    fn admit_account<'a>(
        &'a self,
        provider: &'a ProviderKind,
        admission: ProviderAccountAdmission<'a>,
    ) -> BoxFuture<'a, Result<bool, ProviderStoreError>>;

    /// 显式观测到的请求关联只指向会话键，不缓存账号，迁移后仍读取当前绑定
    fn load_alias<'a>(
        &'a self,
        provider: &'a ProviderKind,
        alias: &'a ProviderSessionAffinityKey,
    ) -> BoxFuture<'a, Result<Option<ProviderSessionAlias>, ProviderStoreError>>;

    /// 只允许首次关联或同目标续期，冲突时禁止把同一轮次改指其他会话
    fn bind_alias<'a>(
        &'a self,
        provider: &'a ProviderKind,
        alias: &'a ProviderSessionAffinityKey,
        session: &'a ProviderSessionAlias,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<bool, ProviderStoreError>>;
}

/// Provider 会话内已失败账号的可丢失排除集
///
/// Provider 自行派生会话键并决定何时写入或清理；Core 只承载调度所需的账号 ID
/// 与 compare-and-swap revision，不解释任一 Provider 协议字段
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSessionExclusions {
    excluded_accounts: BTreeSet<ProviderAccountId>,
    revision: String,
}

impl ProviderSessionExclusions {
    #[must_use]
    pub const fn new(excluded_accounts: BTreeSet<ProviderAccountId>, revision: String) -> Self {
        Self {
            excluded_accounts,
            revision,
        }
    }

    #[must_use]
    pub const fn excluded_accounts(&self) -> &BTreeSet<ProviderAccountId> {
        &self.excluded_accounts
    }

    #[must_use]
    pub fn revision(&self) -> &str {
        &self.revision
    }
}

/// 可丢失的 Provider 会话级账号排除状态
///
/// 该端口不接收协议正文；Provider 只能以不可逆会话键、账号 ID 和固定 TTL 操作
pub trait ProviderSessionExclusionPort: Send + Sync {
    fn load<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
    ) -> BoxFuture<'a, Result<Option<ProviderSessionExclusions>, ProviderStoreError>>;

    fn record_failure<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        account_id: &'a ProviderAccountId,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<ProviderSessionExclusions, ProviderStoreError>>;

    fn clear<'a>(
        &'a self,
        provider_kind: &'a ProviderKind,
        key: &'a ProviderSessionAffinityKey,
        expected_revision: &'a str,
    ) -> BoxFuture<'a, Result<bool, ProviderStoreError>>;
}
