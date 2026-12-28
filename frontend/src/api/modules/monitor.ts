import type { RequestOptions } from '../request'
import request from '../request'

export type MonitorStage = 'running' | 'key_queue' | 'account_queue' | 'succeeded' | 'failed' | 'incomplete' | 'cancelled' | 'rejected'

export interface MonitorRequest {
  id: string
  startedAt: number
  finishedAt: number | null
  stage: MonitorStage
  bindingKind?: string
  sub2apiUser?: string
  sub2apiUserId: string | null
  sub2apiKeyId: string | null
  keyId: string
  keyName: string | null
  endpoint: string
  model: string | null
  transport: string
  upstreamTransport: string | null
  accountId: string | null
  accountName: string | null
  attempts: number
  status: number | null
  errorKind: string | null
  tokens: number | null
  revision: number
}

export interface MonitorSnapshot {
  observedAt: number
  truncated: boolean
  requests: MonitorRequest[]
}

export function getLiveMonitor(minutes: number, options: RequestOptions = {}) {
  return request<MonitorSnapshot>({
    url: '/api/admin/operations/live',
    method: 'GET',
    params: { minutes },
    ...options,
  })
}
