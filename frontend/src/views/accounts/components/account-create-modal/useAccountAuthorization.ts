import type { AccountImportSettings, AccountOAuthStartResponse } from '@/api'
import { computed, onScopeDispose, shallowRef } from 'vue'
import { completeAccountOAuth, startAccountOAuth } from '@/api'
import { ApiError } from '@/api/request'
import { t } from '@/i18n'
import { notification as ZNotification } from '@/plugins/notification'
import { errorMessage } from '@/utils/operation'

type Status = 'idle' | 'starting' | 'waiting' | 'expired' | 'completing'

export interface AccountAuthorizationView {
  flow: AccountOAuthStartResponse | null
  status: Status
  callbackError: string
}

export function openAiFlowState(authUrl: string) {
  if (!URL.canParse(authUrl))
    return null
  const outer = new URL(authUrl)
  const inner = outer.searchParams.get('authorize_url')
  if (outer.origin !== 'https://chatgpt.com' || outer.pathname !== '/codex/desktop-auth' || !inner || !URL.canParse(inner))
    return null
  const url = new URL(inner)
  if (url.origin !== 'https://auth.openai.com' || url.pathname !== '/oauth/authorize' || url.searchParams.getAll('state').length !== 1)
    return null
  return url.searchParams.get('state')
}

// 本地只核对官方回调的格式与本次流程归属，服务端仍须独立验证 state 和 PKCE。
function checkOpenAiCallback(value: string, authUrl: string) {
  if (!value)
    return ''
  const invalid = t('navigation.ops.invalidCallback')
  if (!URL.canParse(value))
    return invalid
  const url = new URL(value)
  const query = url.searchParams
  if (!['http://127.0.0.1:1455', 'http://localhost:1455'].includes(url.origin)
    || url.pathname !== '/auth/callback' || url.username || url.password || url.hash
    || query.getAll('state').length !== 1 || !query.get('state')) {
    return invalid
  }
  if (openAiFlowState(authUrl) !== query.get('state'))
    return t('navigation.ops.wrongFlow')
  if (query.has('error'))
    return t('navigation.ops.declined')
  return query.getAll('code').length === 1 && query.get('code')?.trim()
    ? ''
    : invalid
}

interface AuthorizationRequest {
  start: Parameters<typeof startAccountOAuth>[0]
  settings?: AccountImportSettings
}

export function useAccountAuthorization(onComplete: (id: string) => Promise<void>) {
  const flow = shallowRef<AccountOAuthStartResponse | null>(null)
  const status = shallowRef<Status>('idle')
  const callback = shallowRef('')
  const allowReplacement = shallowRef(false)
  let context: { provider: string, settings?: AccountImportSettings, renewal: boolean, resumeAccountId?: string } | undefined
  const busy = computed(() => status.value === 'starting' || status.value === 'completing')
  const view = computed<AccountAuthorizationView>(() => ({
    flow: flow.value,
    status: status.value,
    callbackError: flow.value && context?.provider === 'openai'
      ? checkOpenAiCallback(callback.value.trim(), flow.value.authorizationUrl)
      : '',
  }))
  let controller: AbortController | undefined
  let expiryTimer: ReturnType<typeof setTimeout> | undefined

  function clearTimers() {
    clearTimeout(expiryTimer)
    expiryTimer = undefined
  }

  function cancel() {
    allowReplacement.value = false
    controller?.abort()
    controller = undefined
    clearTimers()
    context = undefined
  }

  function reset() {
    cancel()
    flow.value = null
    status.value = 'idle'
    callback.value = ''
  }

  function expired() {
    return !flow.value || Date.parse(flow.value.expiresAt) <= Date.now()
  }

  async function start(request: AuthorizationRequest) {
    // 重新生成时保留表单占位，旧回调和提交上下文立即失效
    cancel()
    flow.value = null
    callback.value = ''
    const current = new AbortController()
    controller = current
    status.value = 'starting'
    try {
      const result = await startAccountOAuth(request.start, { signal: current.signal })
      if (current.signal.aborted)
        return
      const expiresAt = Date.parse(result.expiresAt)
      if (!Number.isFinite(expiresAt))
        throw new RangeError(t('accounts.onboarding.invalidExpiry'))
      context = {
        provider: request.start.provider,
        settings: request.settings,
        renewal: Boolean(request.start.accountId),
        resumeAccountId: request.start.resumeAfterLogin ? request.start.accountId : undefined,
      }
      flow.value = result
      status.value = expired()
        ? 'expired'
        : 'waiting'
      expiryTimer = setTimeout(() => {
        // 不取消正在确认的提交，过期后仍接收服务端已经提交的结果。
        if (status.value !== 'completing') {
          status.value = 'expired'
          ZNotification.warning({
            message: t('accounts.onboarding.authorizationExpired'),
          })
        }
      }, Math.max(0, Math.min(expiresAt - Date.now(), 2_147_483_647)))
    }
    catch (cause) {
      if (!current.signal.aborted) {
        reset()
        if (!(cause instanceof ApiError)) {
          ZNotification.error({
            message: errorMessage(cause, t('accounts.onboarding.linkFailed')),
          })
        }
      }
    }
  }

  async function complete() {
    const current = controller
    const currentFlow = flow.value
    if (!current || !currentFlow || !context || busy.value || view.value.callbackError)
      return
    if (context.provider === 'openai' && expired()) {
      status.value = 'expired'
      return
    }
    if (!callback.value.trim()) {
      ZNotification.warning({
        message: t('accounts.onboarding.callbackRequired'),
      })
      return
    }
    status.value = 'completing'
    try {
      const result = await completeAccountOAuth({
        provider: context.provider,
        resumeAccountId: context.resumeAccountId,
        settings: context.settings,
        requireSameIdentity: context.renewal && context.provider === 'openai'
          ? !allowReplacement.value
          : undefined,
        flowId: currentFlow.flowId,
        callbackUrl: callback.value.trim(),
      }, { signal: current.signal })
      if (!current.signal.aborted) {
        clearTimers()
        callback.value = ''
        await onComplete(result.accountId)
      }
    }
    catch (cause) {
      if (!current.signal.aborted) {
        status.value = expired()
          ? 'expired'
          : 'waiting'
        if (!(cause instanceof ApiError)) {
          ZNotification.error({
            message: errorMessage(cause, t('accounts.onboarding.authorizationFailed')),
          })
        }
      }
    }
  }

  onScopeDispose(reset)
  return {
    view,
    callback,
    allowReplacement,
    busy,
    start,
    complete,
    cancel,
    reset,
  }
}
