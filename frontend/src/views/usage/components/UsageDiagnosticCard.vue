<script setup lang="ts">
import type { getUsageRecordInsightsDiagnostics } from '@/api'
import { defineTableColumns, ZCard, ZEmpty, ZSegmented, ZSelect, ZTable } from '@codex-proxy/ui'
import { CornerDownRight } from '@lucide/vue'

import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import AccountPlanBadge from '@/components/account-plan-badge/index.vue'
import ProviderIconGroup from '@/components/ProviderIconGroup.vue'
import { usageErrorReason } from '@/components/usage-records-table/errors'
import { sub2apiProbeLabel, usageAccountDisplay } from '@/components/usage-records-table/presenter'
import { formatLocalizedCompactNumber as formatCompactNumber, formatDuration, formatPercent, formatUsd } from '@/utils/format'

const props = withDefaults(
  defineProps<{
    diagnostics: Diagnostics | null
    error?: string
    loading?: boolean
  }>(),
  {
    loading: false,
  },
)

const emit = defineEmits<{ user: [actor: string] }>()
const { t } = useI18n({ useScope: 'global' })

type Diagnostics = Omit<Awaited<ReturnType<typeof getUsageRecordInsightsDiagnostics>>, 'analytics'>

const dimension = defineModel('dimension', { type: String, required: true })

const dimensionOptions = computed(() => ([
  {
    label: t('usage.fields.model'),
    value: 'model',
  },
  {
    label: t('accounts.account'),
    value: 'account',
  },
  {
    label: t('usage.diagnostics.key'),
    value: 'apiKey',
  },
  {
    label: t('navigation.monitor.user'),
    value: 'sub2apiUser',
  },
  {
    label: t('usage.fields.platformType'),
    value: 'provider',
  },
  {
    label: t('usage.diagnostics.transport'),
    value: 'transport',
  },
  {
    label: t('usage.filters.error'),
    value: 'failureClass',
  },
]))

const resultDimension = computed(() => props.diagnostics?.dimension || dimension.value)
const resultDimensionLabel = computed(
  () => dimensionOptions.value.find(option => option.value === resultDimension.value)?.label ?? t('usage.diagnostics.dimensions'),
)

const diagnosticColumns = computed(() => defineTableColumns<DiagnosticDisplayItem>([
  {
    key: 'nameDisplay',
    label: t('usage.diagnostics.dimensions'),
    kind: 'custom',
    size: 'xl',
  },
  ...(['model', 'account'].includes(resultDimension.value)
    ? defineTableColumns<DiagnosticDisplayItem>([
        {
          key: 'providers',
          label: t('usage.fields.platformType'),
          kind: 'custom',
          align: 'center',
          minWidth: resultDimension.value === 'model'
            ? 72
            : 48,
        },
      ])
    : []),
  ...(resultDimension.value === 'account'
    ? defineTableColumns<DiagnosticDisplayItem>([
        {
          key: 'accountPlanType',
          label: t('usage.fields.subscription'),
          kind: 'status',
          minWidth: 80,
        },
      ])
    : []),
  {
    key: 'requestCount',
    label: t('usage.diagnostics.request'),
    kind: 'numeric',
    minWidth: 72,
  },
  {
    key: 'errorCount',
    label: t('navigation.monitor.result'),
    kind: 'numeric',
    align: 'center',
    minWidth: 116,
  },
  {
    key: 'firstTokenP95Ms',
    label: t('usage.diagnostics.performance'),
    kind: 'numeric',
    minWidth: 132,
  },
  {
    key: 'estimatedCost',
    label: t('usage.fields.cost'),
    kind: 'numeric',
    minWidth: 80,
    formatter: (_, row) => formatUsd(row.estimatedCost),
  },
]))

type DiagnosticDisplayItem = Diagnostics['items'][number] & {
  nameDisplay: ReturnType<typeof diagnosticNameDisplay>
}

const displayItems = computed<DiagnosticDisplayItem[]>(() =>
  (props.diagnostics?.items ?? []).map(item => ({
    ...item,
    nameDisplay: diagnosticNameDisplay(item),
  })),
)
const hasData = computed(() => !props.loading && displayItems.value.length > 0)

function diagnosticNameDisplay(item: Diagnostics['items'][number]) {
  if (resultDimension.value === 'sub2apiUser')
    return { primary: item.sub2apiUser || sub2apiProbeLabel(item.key), secondary: item.key }

  if (resultDimension.value === 'account')
    return usageAccountDisplay({ accountName: item.name, accountEmail: item.accountEmail, accountId: item.key })

  if (resultDimension.value === 'failureClass') {
    const text = usageErrorReason(item.key)
    return {
      primary: text ?? item.name,
      secondary: text ? item.key : '',
    }
  }

  const raw = item.name.trim() || t('common.values.unknown')
  const full
    = resultDimension.value === 'transport'
      ? ({ websocket: 'WS', http_sse: 'SSE' }[raw] ?? raw)
      : raw
  if (resultDimension.value !== 'model') {
    return { primary: full, secondary: '' }
  }

  const [primary, secondary = ''] = full.split(/\s+(?:→|->)\s+/, 2)
  return {
    primary: primary || full,
    secondary,
  }
}
</script>

<template>
  <ZCard
    as="article"
    :header="t('usage.diagnostics.title')"
    :description="t('usage.diagnostics.groupBy', { resultDimensionLabel })"
    class="@container/diagnostics max-h-105 min-w-0 w-full wide-page:h-full"
  >
    <template #actions>
      <div class="flex justify-end">
        <ZSegmented
          v-model="dimension"
          :aria-label="t('usage.diagnostics.diagnosticDimension')"
          :options="dimensionOptions"
          class="min-w-60 @max-[29rem]/diagnostics:hidden @max-md/diagnostics:[&>button]:px-1"
        />
        <ZSelect
          v-model="dimension"
          :aria-label="t('usage.diagnostics.diagnosticDimension')"
          :options="dimensionOptions"
          class="w-full @min-[29rem]/diagnostics:hidden"
        />
      </div>
    </template>

    <template #body>
      <ZTable
        v-if="hasData"
        :key="resultDimension"
        class="min-h-0 max-h-80 w-full wide-page:max-h-none wide-page:contain-[size]"
        :columns="diagnosticColumns"
        :data="displayItems"
        size="small"
        row-key="key"
        :empty-text="t('usage.diagnostics.noDiagnosticDataYet')"
      >
        <template #header-nameDisplay>
          {{ resultDimensionLabel }}
        </template>

        <template #nameDisplay="{ row }">
          <ProviderIconGroup
            v-if="resultDimension === 'provider'"
            :provider="row.key === 'unrouted' ? null : row.key"
            show-platform-label
            size="sm"
          />
          <button v-else-if="resultDimension === 'sub2apiUser'" class="grid max-w-full cursor-pointer gap-1 text-left text-z-primary hover:underline" @click="emit('user', row.key)">
            <span v-if="row.nameDisplay.primary" class="whitespace-normal wrap-anywhere font-medium">{{ row.nameDisplay.primary }}</span>
            <span class="font-mono">{{ row.key }}</span>
          </button>
          <div v-else class="inline-grid max-w-full min-w-0 gap-1">
            <code
              class="block max-w-full truncate font-mono text-z-sm leading-none font-heavy text-z-text"
            >
              {{ row.nameDisplay.primary }}
            </code>
            <span
              v-if="row.nameDisplay.secondary"
              class="flex min-w-0 items-center gap-1.25 text-z-text-secondary"
            >
              <CornerDownRight
                v-if="resultDimension !== 'account'"
                class="size-3.25 shrink-0 text-z-blue-text"
                stroke-width="2.4"
              />
              <code class="block truncate font-mono text-z-xs font-bold">
                {{ row.nameDisplay.secondary }}
              </code>
            </span>
          </div>
        </template>

        <template #providers="{ row }">
          <ProviderIconGroup
            v-if="resultDimension === 'account'"
            :provider="row.providers[0]"
            :platform-icon="row.platformIcon"
            size="sm"
          />
          <div v-else-if="row.providers.length" class="flex flex-wrap items-center justify-center gap-1">
            <ProviderIconGroup v-for="provider in row.providers" :key="provider" :provider="provider" size="sm" />
          </div>
          <span v-else class="text-z-text-quaternary">—</span>
        </template>

        <template #accountPlanType="{ row }">
          <AccountPlanBadge
            :authentication-kind="row.authenticationKind ?? undefined"
            :upstream-peer="row.accountUpstreamPeer"
            :plan-type="row.accountPlanType"
            :plan-type-display="row.accountPlanTypeDisplay || ''"
            size="sm"
          />
        </template>

        <template #requestCount="{ row }">
          <span
            class="grid justify-items-end gap-1 font-mono leading-none tabular-nums"
          >
            <strong class="font-bold text-z-text">
              {{ formatCompactNumber(row.requestCount) }}
            </strong>
            <small class="text-[10px] font-emphasis text-z-text-quaternary">
              {{ formatPercent(row.requestShare) }}
            </small>
          </span>
        </template>

        <template #errorCount="{ row }">
          <div class="grid gap-1 text-z-xs whitespace-nowrap tabular-nums">
            <span v-if="row.successCount" class="text-z-success-text">{{ t('navigation.monitor.succeeded') }} {{ formatCompactNumber(row.successCount) }}</span>
            <span v-if="row.callerErrorCount" class="text-z-warning-text">{{ t('usage.health.point.callerError') }} {{ formatCompactNumber(row.callerErrorCount) }}</span>
            <span v-if="row.errorCount > row.incompleteCount" class="text-z-error-text">{{ t('usage.health.point.serviceFailed') }} {{ formatCompactNumber(row.errorCount - row.incompleteCount) }}</span>
            <span v-if="row.incompleteCount" class="text-z-warning-text">{{ t('navigation.monitor.incomplete') }} {{ formatCompactNumber(row.incompleteCount) }}</span>
            <span v-if="row.cancelledCount" class="text-z-text-secondary">{{ t('navigation.monitor.cancelled') }} {{ formatCompactNumber(row.cancelledCount) }}</span>
          </div>
        </template>

        <template #firstTokenP95Ms="{ row }">
          <div
            class="grid justify-items-end gap-1 font-mono leading-none whitespace-nowrap tabular-nums"
          >
            <span class="inline-flex items-baseline gap-1.5">
              <small class="text-[10px] font-emphasis text-z-text-quaternary">TTFT</small>
              <strong class="font-bold text-z-blue-text">
                {{ formatDuration(row.firstTokenP95Ms) }}
              </strong>
            </span>
            <small class="flex items-center gap-2 text-[10px] font-emphasis text-z-text-quaternary">
              <span>P95 {{ formatDuration(row.latencyP95Ms) }}</span>
              <span :class="row.retryCount > 0 ? 'text-z-orange-text' : undefined">
                {{ t('usage.diagnostics.retries', { count: formatCompactNumber(row.retryCount) }) }}
              </span>
            </small>
          </div>
        </template>

        <template #estimatedCost="{ displayValue }">
          <span class="block truncate font-mono font-bold tabular-nums text-z-green-text">
            {{ displayValue }}
          </span>
        </template>
      </ZTable>
      <ZEmpty
        v-else
        size="small"
        surface="none"
        :title="error || (loading ? t('usage.diagnostics.loading') : t('usage.diagnostics.empty'))"
        class="h-full min-h-40 place-content-center"
      />
    </template>
  </ZCard>
</template>
