import type { Account } from '@/api'

// 临时失败、限流和封禁不是需要用户完成 OAuth 的信号。
export function requiresAuthorization(account: Account) {
  return account.provider === 'openai' && account.authenticationKind === 'oauth'
    && account.enabled && account.capabilities.reauthorize
    && (account.errorReason === 'credential_expired' || account.errorReason === 'credential_invalid'
      || (account.errorReason === 'access_token_expired' && !account.hasRefreshToken))
}
