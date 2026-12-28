import type { RequestOptions } from '../request'
import request from '../request'

export type BindingView = 'sessions' | 'accounts' | 'users' | 'issues'
export type BindingAction = 'freeze' | 'unfreeze' | 'terminate' | 'pause' | 'resume'
export interface SessionBinding {
  root: string | null
  revision: string
  userId: string | null
  user: string | null
  accountId: string | null
  accountName: string | null
  keyName: string | null
  proxy: string | null
  status: string
  frozen: boolean
  paused: boolean
  automatic: boolean
  compatibility: boolean
  sessions: number
  requests: number
  errors: number
  tokens: number
  users: number
  accounts: number
  branches: number
  running: number
  createdAt: string | null
  lastAt: string | null
  expiresAt: string | null
}

export interface BindingPage {
  total: number
  items: SessionBinding[]
  recent: {
    requestId: string
    startedAt: string
    kind: string
    outcome: string
    errorKind: string | null
    tokens: number | null
    actor: string | null
  }[]
}

export function getSessionBindings(params: { view: BindingView, page: number, userId?: string, accountId?: string, keyId?: string, root?: string }, options: RequestOptions = {}) {
  return request<BindingPage>({
    url: '/api/admin/session-bindings',
    method: 'GET',
    params,
    ...options,
  })
}

export function changeSessionBinding(data: { action: BindingAction, target: string, revision: string, reason: string }) {
  return request<{ saved: boolean }>({
    url: '/api/admin/session-bindings/change',
    method: 'POST',
    data,
  })
}
