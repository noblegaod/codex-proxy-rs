<script setup lang="ts">
import type { MonitorRequest, MonitorStage } from '@/api'
import { ZButton, ZCard, ZIconButton, ZInput, ZPageHeader, ZPagination, ZSegmented, ZSelect, ZSwitch, ZTooltip } from '@codex-proxy/ui'
import { Copy, RefreshCw, Settings2, ShieldCheck } from '@lucide/vue'
import { computed, reactive, shallowRef, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { usageErrorReason } from '@/components/usage-records-table/errors'
import { sub2apiProbeLabel } from '@/components/usage-records-table/presenter'
import { useCopyText } from '@/composables/useCopyText'
import UsageDetailModal from '../usage/components/UsageDetailModal.vue'
import MonitorOverview from './MonitorOverview.vue'
import { isFailure, isQueued, useMonitor } from './useMonitor'

const { t, locale } = useI18n({ useScope: 'global' })
const router = useRouter()
const copy = useCopyText()
const detail = useTemplateRef('detail')
const { requests: rawRequests, minutes, snapshot, loading, stale, auto, logins, unavailable, refresh } = useMonitor()
const requests = computed(() => rawRequests.value.map((row) => {
  const probe = !row.sub2apiUser && row.sub2apiUserId && sub2apiProbeLabel(actor(row))
  return probe
    ? { ...row, sub2apiUser: probe }
    : row
}))
const tab = shallowRef('overview')
const page = shallowRef(1)
const pageSize = shallowRef(20)
const search = shallowRef('')
const showFilters = shallowRef(false)
const stageLabel = computed<Record<MonitorStage, string>>(() => ({
  running: t('navigation.monitor.running'),
  key_queue: t('navigation.monitor.key_queue'),
  account_queue: t('navigation.monitor.account_queue'),
  succeeded: t('navigation.monitor.succeeded'),
  failed: t('navigation.monitor.failed'),
  incomplete: t('navigation.monitor.incomplete'),
  rejected: t('navigation.monitor.rejected'),
  cancelled: t('navigation.monitor.cancelled'),
}))
const tabs = computed(() => [
  {
    value: 'overview',
    label: t('navigation.monitor.overview'),
  },
  {
    value: 'logs',
    label: t('navigation.monitor.logs'),
  },
])
const headings = computed(() => [
  t('navigation.monitor.when'),
  t('navigation.monitor.actor'),
  t('navigation.monitor.modelEndpoint'),
  t('navigation.monitor.routed'),
  t('navigation.monitor.status'),
  t('navigation.monitor.duration'),
  t('navigation.monitor.reason'),
])
const windows = computed(() => [5, 15, 30, 60].map(value => ({
  value,
  label: t('navigation.monitor.range', { minutes: value }),
})))
const time = (ts: number) => new Date(ts).toLocaleTimeString(locale.value, { hour12: false })
function protocol(v: string) {
  return ({
    http_json: 'HTTP',
    http_sse: 'SSE',
    websocket: 'WS',
    ws: 'WS',
    sse: 'SSE',
  } as Record<string, string>)[v] ?? v
}
const account = (row: MonitorRequest) => row.accountName || row.accountId || t('navigation.monitor.unassigned')
function actor(row: MonitorRequest) {
  return row.sub2apiUserId
    ? `U${row.sub2apiUserId} / K${row.sub2apiKeyId}`
    : t('navigation.monitor.noActor')
}
function shortId(id: string) {
  return id.length > 10
    ? `…${id.slice(-10)}`
    : id
}
const keyName = (row: MonitorRequest) => row.keyName || row.keyId
const duration = (row: MonitorRequest) => (Math.max(0, (row.finishedAt ?? snapshot.value!.observedAt) - row.startedAt) / 1000).toFixed(2)
const filters = reactive({
  model: '',
  endpoint: '',
  transport: '',
  user: '',
  key: '',
  account: '',
})
type Filter = keyof typeof filters

function field(row: MonitorRequest, name: Filter) {
  switch (name) {
    case 'model': return row.model
    case 'endpoint': return row.endpoint
    case 'transport': return row.transport
    case 'user': return row.sub2apiUserId
    case 'key': return JSON.stringify([row.keyId, row.sub2apiKeyId])
    case 'account': return row.accountId
  }
}
const fields = Object.keys(filters) as Filter[]
const facets = computed(() => fields.map((name) => {
  const options = new Map<string, string>()
  for (const row of requests.value) {
    const value = field(row, name)
    if (!value || options.has(value))
      continue
    let label = value
    if (name === 'key') {
      label = row.sub2apiKeyId
        ? `K${row.sub2apiKeyId} · ${keyName(row)}`
        : keyName(row)
    }
    else if (name === 'user') {
      label = row.sub2apiUser
        ? `${row.sub2apiUser} · U${value}`
        : `U${value}`
    }
    else if (name === 'transport') {
      label = protocol(value)
    }
    else if (name === 'account') {
      label = account(row)
    }
    options.set(value, label)
  }
  const label = {
    model: t('navigation.monitor.all_model'),
    endpoint: t('navigation.monitor.all_endpoint'),
    transport: t('navigation.monitor.all_transport'),
    user: t('navigation.monitor.all_user'),
    key: t('navigation.monitor.all_key'),
    account: t('navigation.monitor.all_account'),
  }[name]
  return {
    name,
    label,
    options: [
      { value: '', label },
      ...Array.from(options, ([value, label]) => ({ value, label })),
    ],
  }
}))

const matches = computed(() => {
  const q = search.value.trim().toLowerCase()
  return requests.value.filter(row => fields.every(name => !filters[name] || field(row, name) === filters[name])
    && (!q || [
      row.id,
      row.model,
      row.endpoint,
      row.errorKind,
      usageErrorReason(row.errorKind),
      row.bindingKind && t(`navigation.bindings.${row.bindingKind}`),
      row.sub2apiUser,
      row.status,
      actor(row),
      row.keyId,
      row.keyName,
      row.accountId,
      row.accountName,
      stageLabel.value[row.stage],
    ].join(' ').toLowerCase().includes(q)))
})
const result = shallowRef('all')
function logGroup(row: MonitorRequest) {
  if (isFailure(row))
    return 'errors'
  return isQueued(row)
    ? 'queued'
    : row.stage
}
const resultOptions = computed(() => {
  const counts = new Map<string, number>()
  for (const row of matches.value) {
    const group = logGroup(row)
    counts.set(group, (counts.get(group) ?? 0) + 1)
  }
  return [
    {
      value: 'all',
      label: t('navigation.monitor.all_result'),
    },
    { value: 'succeeded', label: stageLabel.value.succeeded },
    {
      value: 'errors',
      label: t('usage.filters.error'),
    },
    { value: 'running', label: stageLabel.value.running },
    {
      value: 'queued',
      label: t('navigation.monitor.waiting'),
    },
    { value: 'cancelled', label: stageLabel.value.cancelled },
  ].map(({ value, label }) => ({
    value,
    label: `${label} ${value === 'all'
      ? matches.value.length
      : counts.get(value) ?? 0}`,
  }))
})
const logs = computed(() => result.value === 'all'
  ? matches.value
  : matches.value.filter(row => logGroup(row) === result.value))
const visible = computed(() => logs.value.slice((page.value - 1) * pageSize.value, page.value * pageSize.value))
watch([
  result,
  search,
  filters,
  minutes,
  pageSize,
  tab,
], () => {
  page.value = 1
})
watch(() => logs.value.length, (n) => {
  page.value = Math.min(page.value, Math.max(1, Math.ceil(n / pageSize.value)))
})

function reset() {
  result.value = 'all'
  search.value = ''
  for (const name of fields)
    filters[name] = ''
}

function reason(row: MonitorRequest) {
  if (row.errorKind)
    return usageErrorReason(row.errorKind) ?? row.errorKind
  if (row.stage === 'running') {
    return row.attempts
      ? t('navigation.monitor.awaiting')
      : t('navigation.monitor.selecting')
  }
  if (isQueued(row)) {
    return row.stage === 'key_queue'
      ? t('navigation.monitor.keySlot')
      : t('navigation.monitor.accountSlot')
  }
  return row.tokens == null
    ? '—'
    : `${row.tokens.toLocaleString(locale.value)} Token`
}
</script>

<template>
  <div class="grid w-full min-w-0 flex-none! auto-rows-max grid-cols-1 gap-3">
    <ZPageHeader :title="t('navigation.monitor.title')" :description="t('navigation.monitor.scope')">
      <template #actions>
        <div class="flex flex-wrap items-center gap-2">
          <ZButton @click="router.push('/settings#session-routing')">
            <template #icon>
              <Settings2 class="size-4" />
            </template>
            {{ t('navigation.monitor.settings') }}
          </ZButton>
          <ZButton @click="router.push(logins && !unavailable ? '/credential-ops?review=login' : '/credential-ops')">
            <template #icon>
              <ShieldCheck class="size-4" />
            </template>
            <span v-if="unavailable" class="text-z-warning-text">{{ t('navigation.monitor.loginUnavailable') }}</span>
            <span v-else-if="logins" class="text-z-warning-text">{{ t('navigation.monitor.pendingLogin', { count: logins }) }}</span>
            <span v-else>{{ t('navigation.ops.title') }}</span>
          </ZButton>
        </div>
      </template>
    </ZPageHeader>
    <ZCard>
      <div class="flex flex-wrap items-center gap-3">
        <ZSegmented v-model="tab" :options="tabs" />
        <div class="w-36">
          <ZSelect v-model="minutes" :options="windows" :aria-label="t('navigation.monitor.window')" />
        </div>
        <span v-if="snapshot" class="flex items-center gap-1.5 text-z-xs text-z-text-secondary">
          <i class="size-2 rounded-full" :class="stale || !auto ? 'bg-z-warning' : 'bg-z-success'" />
          {{ matches.length }} / {{ requests.length }} · {{ time(snapshot.observedAt) }}
        </span>
        <div class="ml-auto flex items-center gap-2">
          <ZSwitch v-model="auto" :aria-label="t('navigation.monitor.auto')" />
          <span class="text-z-sm">{{ t('navigation.monitor.auto') }}</span>
          <ZIconButton :aria-label="t('common.actions.refresh')" :disabled="loading" @click="refresh()">
            <RefreshCw class="size-4" :class="{ 'animate-spin': loading }" />
          </ZIconButton>
        </div>
      </div>
      <div class="mt-3 flex flex-wrap items-center gap-2">
        <div class="min-w-48 flex-[2_1_215px]">
          <ZInput v-model="search" clearable :placeholder="t('navigation.monitor.search')" :aria-label="t('navigation.monitor.search')" />
        </div>
        <ZButton class="md:hidden!" :aria-expanded="showFilters" @click="showFilters = !showFilters">
          {{ t('navigation.monitor.filters') }}
          <span v-if="fields.some(name => filters[name])"> · {{ fields.filter(name => filters[name]).length }}</span>
        </ZButton>
        <div v-for="f in facets" :key="f.name" class="min-w-28 flex-[1_1_115px]" :class="{ 'hidden md:block': !showFilters }">
          <ZSelect v-model="filters[f.name]" :filterable="f.name === 'user'" :aria-label="f.label" :options="f.options" />
        </div>
        <ZButton :class="{ 'max-md:hidden!': !showFilters && !search && result === 'all' && !fields.some(name => filters[name]) }" @click="reset">
          {{ t('navigation.monitor.reset') }}
        </ZButton>
      </div>
      <p v-if="stale" role="alert" class="mt-3 text-z-sm text-z-error-text">
        {{ t('navigation.monitor.stale') }}
      </p>
      <p v-if="snapshot?.truncated" role="status" class="mt-3 text-z-sm text-z-warning-text">
        {{ t('navigation.monitor.truncated') }}
      </p>
    </ZCard>
    <MonitorOverview v-if="tab === 'overview' && snapshot" :rows="matches" :minutes="minutes" :now="snapshot.observedAt" @user="filters.user = $event; result = 'all'; tab = 'logs'" />
    <ZCard>
      <div class="mb-3 flex flex-wrap items-center justify-between gap-2">
        <h2 class="font-semibold">
          {{ t('navigation.monitor.logs') }} · {{ logs.length }}
        </h2>
        <ZButton size="small" variant="text" @click="router.push('/usage')">
          {{ t('navigation.monitor.history') }} →
        </ZButton>
      </div>
      <div class="mb-3 overflow-x-auto">
        <ZSegmented v-model="result" :options="resultOptions" :aria-label="t('navigation.monitor.result')" />
      </div>
      <div v-if="visible.length" class="overflow-x-auto">
        <table class="w-full text-left text-z-sm whitespace-nowrap tabular-nums">
          <thead class="text-z-xs text-z-text-secondary">
            <tr>
              <th v-for="label in headings" :key="label" class="px-2 pb-2 font-medium">
                {{ label }}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in visible" :key="r.id" class="border-t border-z-split align-middle">
              <td class="px-2 py-1">
                <span class="flex items-center gap-1.5">
                  {{ time(r.startedAt) }}
                  <ZTooltip :content="r.id" placement="top" effect="light">
                    <button v-if="r.finishedAt != null && r.stage !== 'rejected' && !r.transport.startsWith('internal')" class="cursor-pointer font-mono text-z-xs text-z-primary hover:underline" :aria-label="r.id" @click="detail?.open({ id: r.id, logicalOutcome: r.stage })">
                      {{ shortId(r.id) }}
                    </button>
                    <span v-else class="font-mono text-z-xs text-z-text-secondary">{{ shortId(r.id) }}</span>
                  </ZTooltip>
                  <ZIconButton size="small" text :aria-label="t('navigation.monitor.copy')" @click="copy(r.id)"><Copy class="size-3.5" /></ZIconButton>
                </span>
              </td>
              <td class="px-2 py-1">
                <ZTooltip v-if="r.sub2apiUser" :content="r.sub2apiUser" effect="light">
                  <span class="mr-1 inline-block max-w-52 truncate align-middle font-medium">{{ r.sub2apiUser }}</span>
                </ZTooltip>
                <span v-if="r.bindingKind" class="mr-1 text-z-xs text-z-primary">{{ t(`navigation.bindings.${r.bindingKind}`) }}</span>
                <span class="font-mono text-z-xs">{{ actor(r) }}</span>
                <span class="ml-1 text-z-xs text-z-text-secondary">{{ keyName(r) }}</span>
              </td>
              <td class="px-2 py-1">
                {{ r.model || '—' }}
                <span class="ml-1 text-z-xs text-z-text-secondary">{{ r.endpoint }}</span>
              </td>
              <td class="px-2 py-1">
                {{ account(r) }}
                <span class="ml-1 text-z-xs text-z-text-secondary">
                  {{ t('navigation.monitor.tries', { count: r.attempts }) }} · v{{ r.revision }}
                </span>
              </td>
              <td class="px-2 py-1">
                <span class="font-medium" :class="isFailure(r) ? 'text-z-error-text' : isQueued(r) ? 'text-z-warning-text' : r.stage === 'succeeded' ? 'text-z-success-text' : 'text-z-text-secondary'">
                  {{ stageLabel[r.stage] }} {{ r.status }}
                </span>
                <span class="ml-1 text-z-xs text-z-text-secondary">
                  {{ protocol(r.transport) }}<span v-if="r.upstreamTransport"> → {{ protocol(r.upstreamTransport) }}</span>
                </span>
              </td>
              <td class="px-2 py-1">
                {{ duration(r) }} s
              </td>
              <td class="px-2 py-1 text-z-xs text-z-text-secondary">
                <ZTooltip v-if="r.errorKind && usageErrorReason(r.errorKind)" :content="r.errorKind" effect="light">
                  <span class="text-z-error-text">{{ reason(r) }}</span>
                </ZTooltip>
                <span v-else>{{ reason(r) }}</span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-else-if="!stale || snapshot" class="py-10 text-center text-z-sm text-z-text-secondary">
        {{ !snapshot && loading ? t('common.status.loading') : t('navigation.monitor.empty') }}
      </p>
      <ZPagination v-if="logs.length > 10" v-model:current-page="page" v-model:page-size="pageSize" :total="logs.length" :page-sizes="[10, 20, 50]" />
    </ZCard>
    <UsageDetailModal ref="detail" />
  </div>
</template>
