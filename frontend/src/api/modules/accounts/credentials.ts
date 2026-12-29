import type { RequestOptions } from '../../request'
import type { AccountIdParam, AccountModelAccess, AccountRefreshResponse } from './types'
import request from '../../request'

export interface AccountImportResponse {
  importedCount: number
  accountIds: string[]
}

export type ImportItemStatus = 'pending' | 'running' | 'succeeded' | 'failed' | 'unknown' | 'skipped'

export interface AccountImportTask {
  taskId: string
  createdAt: string
  createdAtDisplay: string
  finishedAt: string | null
  finishedAtDisplay: string | null
  stopRequested: boolean
  total: number
  counts: Record<ImportItemStatus, number> & { importedAccounts: number }
}

export interface AccountImportTaskItem {
  index: number
  provider: string
  status: ImportItemStatus
  accountIds: string[]
  message: string | null
}

export interface AccountImportTaskDetail extends AccountImportTask {
  items: AccountImportTaskItem[]
}

export interface AccountOAuthCompleteResponse {
  accountId: string
}

export interface AccountOAuthStartResponse {
  flowId: string
  authorizationUrl: string
  expiresAt: string
}

export interface AccountImportSettings {
  createOnly?: boolean
  importSource?: string
  platformIcon?: string
  name?: string
  notes?: string
  enabled: boolean
  concurrencyLimit: number | null
  rpmLimit: number | null
  weight: number
  modelAccess?: AccountModelAccess
  groupIds: string[]
}

export interface AccountImportParam {
  outboundProxyId?: string
  settings?: AccountImportSettings
  provider: string
  data: unknown
}

interface AccountImportTaskIdParam {
  taskId: string
}

interface CreateAccountImportTaskParam {
  submissionId: string
  items: AccountImportParam[]
}

interface AccountOAuthStartParam {
  resumeAfterLogin?: boolean
  outboundProxyId?: string
  provider: string
  name: string
  accountId?: string
}

interface AccountOAuthCompleteParam {
  resumeAccountId?: string
  requireSameIdentity?: boolean
  settings?: AccountImportSettings
  provider: string
  flowId: string
  callbackUrl: string
}

export type InspectionAction = 'enable' | 'pause' | 'inspect' | 'enable_recovery' | 'pause_recovery' | 'resume_budget' | 'remove' | 'cooldown' | 'confirm_logout'

export interface Inspection {
  elapsedMs: number
  at: string
  result: string
  source: string
  models: number
}

export interface InspectionState {
  cooldown: { startedAt: string | null } | null
  enabled: boolean
  nextAt: string | null
  pending: string | null
  failures: number
  recovery: {
    enabled: boolean
    authFailures: number
    failures: number
    exhausted: boolean
    cooldownUntil: string | null
    queuedRevision: number | null
    verifying: boolean
    history: Inspection[]
  }
  history: Inspection[]
}

export interface InspectionRules {
  intervalMinutes: number
  retryMinutes: number
  failureThreshold: number
  cooldownMinutes: number
  refreshLimit: number
  maxBackoffMinutes: number
  concurrency: number
}

export function getInspectionRules(options: RequestOptions = {}) {
  return request<InspectionRules>({
    url: '/api/admin/accounts/inspections/rules',
    method: 'GET',
    ...options,
  })
}

export function saveInspectionRules(data: InspectionRules) {
  return request<InspectionRules>({
    url: '/api/admin/accounts/inspections/rules',
    method: 'POST',
    data,
  })
}

export function getInspections(options: RequestOptions = {}) {
  return request<Record<string, InspectionState>>({
    url: '/api/admin/accounts/inspections',
    method: 'GET',
    ...options,
  })
}

export function runInspection(accountId: string, action: InspectionAction) {
  return request<boolean>({
    url: '/api/admin/accounts/inspections',
    method: 'POST',
    data: { accountId, action },
    timeout: 40_000,
  })
}

interface AccountExportParam {
  accountIds: string
  confirm: string
}

interface AccountExportResponse {
  version: 1
  exportedAt: string
  fileName: string
  documents: unknown[]
}

interface AccountImportTaskListResponse {
  items: AccountImportTask[]
}

export function exportAccounts(data: AccountExportParam) {
  return request<AccountExportResponse>({
    url: '/api/admin/accounts/export',
    method: 'GET',
    params: data,
  })
}

export function refreshAccount(data: AccountIdParam) {
  return request<AccountRefreshResponse>({
    url: '/api/admin/accounts/refresh',
    method: 'POST',
    data,
  })
}

export function importAccounts(data: AccountImportParam, options: RequestOptions = {}) {
  return request<AccountImportResponse>({
    url: '/api/admin/accounts/import',
    method: 'POST',
    ...providerInputBody(data),
    ...options,
  })
}

export function createAccountImportTask(data: CreateAccountImportTaskParam) {
  return request<AccountImportTask>({
    url: '/api/admin/accounts/import-tasks',
    method: 'POST',
    ...providerInputBody(data),
  })
}

export function getAccountImportTasks(options: RequestOptions = {}) {
  return request<AccountImportTaskListResponse>({
    url: '/api/admin/accounts/import-tasks',
    method: 'GET',
    ...options,
  })
}

export function getAccountImportTask(data: AccountImportTaskIdParam, options: RequestOptions = {}) {
  return request<AccountImportTaskDetail>({
    url: '/api/admin/accounts/import-tasks/detail',
    method: 'GET',
    params: data,
    ...options,
  })
}

export function stopAccountImportTask(data: AccountImportTaskIdParam) {
  return request<AccountImportTaskDetail>({
    url: '/api/admin/accounts/import-tasks/stop',
    method: 'POST',
    data,
  })
}

export function startAccountOAuth(data: AccountOAuthStartParam, options: RequestOptions = {}) {
  return request<AccountOAuthStartResponse>({
    url: '/api/admin/accounts/oauth/start',
    method: 'POST',
    ...providerInputBody(data),
    ...options,
  })
}

function providerInputBody(data: object) {
  // Provider 文档是不透明 JSON，先编码，避免 HTTP 客户端合并配置时过滤特殊字段名。
  return {
    headers: { 'Content-Type': 'application/json' },
    data: JSON.stringify(data),
  }
}

export function completeAccountOAuth(data: AccountOAuthCompleteParam, options: RequestOptions = {}) {
  return request<AccountOAuthCompleteResponse>({
    url: '/api/admin/accounts/oauth/complete',
    method: 'POST',
    ...(data.resumeAccountId
      ? { timeout: 90_000 }
      : {}),
    data,
    ...options,
  })
}
