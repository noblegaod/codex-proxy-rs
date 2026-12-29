//! OpenAI 请求的国家、关联标识、路由头与 OAuth 审核模型设置

/// 出站关联标识与缓存键的隔离范围，不改变账号亲和与原生续接归属
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiCorrelationScope {
    #[default]
    ClientAccount,
    ClientKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRoutingMode {
    Key,
    Session,
    Locked,
    Sub2apiUser,
}

impl SessionRoutingMode {
    #[must_use]
    pub const fn locks_account(self) -> bool {
        matches!(self, Self::Locked | Self::Sub2apiUser)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartSessionAdmission {
    Open,
    Drain,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SmartSessionSettings {
    pub client_key_ids: Vec<String>,
    pub admission: SmartSessionAdmission,
    pub idle_hours: u32,
    pub creation_minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRouting {
    pub mode: SessionRoutingMode,
    pub client_key_ids: Vec<String>,
    pub creation_minutes: u32,
    pub renewal_minutes: u32,
    pub queue_minutes: u32,
    pub adopt_existing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_session: Option<SmartSessionSettings>,
    pub require_installation: bool,
}

impl SessionRouting {
    pub fn smart_for(&self, key: &crate::policy::ClientApiKeyId) -> Option<&SmartSessionSettings> {
        self.smart_session.as_ref().filter(|s| {
            self.mode == SessionRoutingMode::Sub2apiUser
                && s.client_key_ids.iter().any(|id| id == key.as_str())
        })
    }

    pub fn validate_key_scope(&self) -> Result<(), &'static str> {
        if self.client_key_ids.is_empty()
            || self.client_key_ids.len() > 200
            || self.client_key_ids.iter().any(|id| {
                !id.strip_prefix("key_").is_some_and(|key| {
                    key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit())
                })
            })
        {
            return Err("会话黏性需选择 1 至 200 个有效密钥，请在路由配置中调整");
        }
        if let Some(s) = &self.smart_session
            && (self.mode != SessionRoutingMode::Sub2apiUser
                || s.client_key_ids.is_empty()
                || s.client_key_ids
                    .iter()
                    .any(|id| !self.client_key_ids.contains(id))
                || !(1..=720).contains(&s.idle_hours)
                || s.creation_minutes > 1440
                || self.renewal_minutes >= s.idle_hours * 60)
        {
            return Err("智能会话仅适用于已选的 Sub2API 入口；请检查保留期、续签间隔和新会话窗口");
        }
        Ok(())
    }
}

/// OpenAI 请求策略与覆盖值
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenAiRequestSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_routing: Option<SessionRouting>,
    pub request_country: OpenAiRequestCountry,
    pub correlation_scope: OpenAiCorrelationScope,
    pub oauth_guardian_review_model: bool,
    pub residency: Option<String>,
    pub account_routing_override: Option<String>,
}

impl OpenAiRequestSettings {
    #[must_use]
    pub fn routing_for(&self, key: &crate::policy::ClientApiKeyId) -> Option<&SessionRouting> {
        self.session_routing
            .as_ref()
            .filter(|settings| settings.client_key_ids.iter().any(|id| id == key.as_str()))
    }

    /// 仅信任管理员明确分配给 Sub2API 的专用客户端密钥。
    #[must_use]
    pub fn sub2api_actor(
        &self,
        key: &crate::policy::ClientApiKeyId,
        context: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<(i64, i64)> {
        if self.routing_for(key)?.mode != SessionRoutingMode::Sub2apiUser {
            return None;
        }
        let user = context.get("sub2api_user_id")?.as_i64()?;
        let api_key = context.get("sub2api_key_id")?.as_i64()?;
        (user > 0 && api_key > 0).then_some((user, api_key))
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(routing) = &self.session_routing
            && (routing.validate_key_scope().is_err()
                || routing.creation_minutes > 1440
                || routing.renewal_minutes > 43200
                || routing.queue_minutes > 60)
        {
            return Err("openai_request_settings.session_routing");
        }
        self.request_country
            .validate()
            .map_err(|_| "openai_request_settings.request_country")?;
        for (field, value) in [
            (
                "openai_request_settings.residency",
                self.residency.as_deref(),
            ),
            (
                "openai_request_settings.account_routing_override",
                self.account_routing_override.as_deref(),
            ),
        ] {
            let Some(value) = value else { continue };
            // WebSocket 握手也通过字符串构造头，提前拒绝无法在两种传输间一致发送的值
            if !http::HeaderValue::from_str(value).is_ok_and(|header| header.to_str().is_ok()) {
                return Err(field);
            }
        }
        Ok(())
    }
}

impl Default for OpenAiRequestSettings {
    fn default() -> Self {
        Self {
            session_routing: None,
            request_country: Default::default(),
            correlation_scope: Default::default(),
            oauth_guardian_review_model: true,
            residency: None,
            account_routing_override: None,
        }
    }
}

/// 独立选择 OpenAI 请求的国家字段，仅自定义模式需要国家代码
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum OpenAiRequestCountry {
    Default {},
    Passthrough {},
    FollowLocation {},
    Custom { country: String },
}

impl Default for OpenAiRequestCountry {
    fn default() -> Self {
        Self::Default {}
    }
}

impl OpenAiRequestCountry {
    pub fn validate(&self) -> Result<(), crate::account::InvalidRequestLocation> {
        if let Self::Custom { country } = self {
            crate::account::validate_country(country)?;
        }
        Ok(())
    }
}
