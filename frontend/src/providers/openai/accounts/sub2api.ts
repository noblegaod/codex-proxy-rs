import { isRecord } from '@/utils/data'

export interface Sub2ApiEntry {
  id: number
  name: string
  kind: string
  concurrency: number
  groups: string[]
  active: boolean
  proxy: boolean
  review_rules: boolean
  refresh_owner?: 'cpr' | 'sub2api'
  skip?: string
  document?: { accounts: [{ platform: string, type: string, name: string, credentials: Record<string, string> }] }
}

export interface Sub2ApiManifest {
  source: string
  entries: Sub2ApiEntry[]
}

function isEntry(row: unknown): row is Sub2ApiEntry {
  return isRecord(row) && typeof row.id === 'number' && Number.isSafeInteger(row.id) && row.id > 0
    && typeof row.name === 'string' && row.name.length <= 500
    && typeof row.kind === 'string'
    && typeof row.active === 'boolean' && typeof row.proxy === 'boolean'
    && typeof row.review_rules === 'boolean'
    && (row.refresh_owner === undefined || row.refresh_owner === 'cpr' || row.refresh_owner === 'sub2api')
    && typeof row.concurrency === 'number' && Number.isSafeInteger(row.concurrency)
    && Array.isArray(row.groups) && row.groups.every(g => typeof g === 'string')
    && (row.skip === undefined || typeof row.skip === 'string')
}

function withCredentials(entry: Sub2ApiEntry, raw: unknown): Sub2ApiEntry {
  if (entry.skip)
    return entry
  const credentials: Record<string, string> = {}
  const fields = entry.kind === 'oauth'
    ? [
        'access_token',
        'refresh_token',
        'id_token',
        'email',
        'expires_at',
      ]
    : ['base_url', 'api_key', 'api_protocol']
  if (isRecord(raw)) {
    for (const field of fields) {
      const value = field === 'expires_at' && typeof raw[field] === 'number'
        ? String(raw[field])
        : raw[field]
      if (typeof value === 'string' && value.trim())
        credentials[field] = value.trim()
    }
  }
  if (entry.kind === 'oauth'
    ? !credentials.access_token && !credentials.refresh_token
    : !credentials.api_key) {
    return { ...entry, skip: 'missing' }
  }
  return {
    ...entry,
    document: {
      accounts: [
        {
          platform: 'openai',
          type: entry.kind,
          name: entry.name,
          credentials,
        },
      ],
    },
  }
}

function backupEntry(row: Record<string, unknown>, index: number): Sub2ApiEntry {
  const extra = isRecord(row.extra)
    ? row.extra
    : {}
  const credentials = isRecord(row.credentials)
    ? row.credentials
    : {}
  const kind = String(row.type)
  const special = extra.openai_siwc || extra.openai_cpr_session_headers || extra.openai_connections_managed
    || credentials.client_id === 'app_fnr0pYvVwwFDocDumLG3H2Bp'
    || ['agentidentity', 'personalaccesstoken', 'personal_access_token'].includes(String(credentials.auth_mode ?? credentials.openai_auth_mode).toLowerCase())
  const supported = row.platform === 'openai' && ['oauth', 'apikey'].includes(kind)
  return withCredentials({
    id: index + 1,
    kind,
    name: typeof row.name === 'string'
      ? row.name
      : '',
    concurrency: typeof row.concurrency === 'number'
      ? row.concurrency
      : 0,
    groups: [],
    active: true,
    refresh_owner: extra.openai_cpr_refresh_owner === true
      ? 'cpr'
      : undefined,
    proxy: Boolean(row.proxy_key || row.openai_proxy_keys || extra.openai_proxy_mode === 'request'),
    review_rules: Boolean(credentials.model_mapping || credentials.custom_headers || extra.header_overrides),
    skip: !supported
      ? 'unsupported'
      : special ? 'special' : undefined,
  }, credentials)
}

export function readSub2ApiManifest(text: string): Sub2ApiManifest | null {
  const parsed: unknown = JSON.parse(text)
  if (!isRecord(parsed))
    return null
  const data = isRecord(parsed.data) && Array.isArray(parsed.data.accounts)
    ? parsed.data
    : parsed
  if (Array.isArray(data.accounts) && (!data.type || ['sub2api-data', 'sub2api-bundle'].includes(String(data.type)))) {
    if (!data.accounts.length || data.accounts.length > 200 || !data.accounts.every(isRecord))
      return null
    // 普通备份没有来源 ID，行号只能用于预览，不能作为跨文件去重键。
    return {
      source: '',
      entries: data.accounts.map(backupEntry),
    }
  }
  const portable = data.type === 'sub2api-cpr-accounts'
  if ((!portable && data.type !== 'sub2api-cpr-config') || data.version !== 1
    || typeof data.source !== 'string' || !/^[a-z0-9.:[\]-]{1,255}$/i.test(data.source)
    || !Array.isArray(data.entries) || !data.entries.length || data.entries.length > 200
    || !data.entries.every(isEntry)) {
    return null
  }
  return {
    source: data.source.toLowerCase(),
    entries: data.entries.map((row) => {
      const { id, name, kind, concurrency, groups, active, proxy, review_rules, skip, refresh_owner } = row
      const entry = {
        id,
        name,
        kind,
        concurrency,
        groups,
        active,
        proxy,
        review_rules,
        refresh_owner,
        skip,
      }
      return portable
        ? withCredentials(entry, 'credentials' in row
            ? row.credentials
            : undefined)
        : entry
    }),
  }
}
