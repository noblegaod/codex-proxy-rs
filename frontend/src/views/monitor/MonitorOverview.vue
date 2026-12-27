<script setup lang="ts">
import type { EChartsOption } from 'echarts'
import type { MonitorRequest } from '@/api'
import { ZCard } from '@codex-proxy/ui'
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import BaseChart from '@/components/base-chart/index.vue'
import { useChartPalette } from '@/composables/useChartPalette'
import { isFailure, isQueued } from './useMonitor'

const props = defineProps<{ rows: MonitorRequest[], now: number, minutes: number }>()
const emit = defineEmits<{ user: [id: string] }>()
const { t, locale } = useI18n({ useScope: 'global' })
const { palette } = useChartPalette()
const fmt = (n: number) => n.toLocaleString(locale.value)
function seconds(ms: number | undefined) {
  return ms == null
    ? '—'
    : `${(ms / 1000).toFixed(2)} s`
}
const summary = computed(() => {
  const rows = props.rows
  const running = rows.filter(r => r.stage === 'running')
  const active = new Set(running.map(r => r.accountId).filter(Boolean)).size
  const queued = rows.filter(isQueued)
  const keys = queued.filter(r => r.stage === 'key_queue').length
  const samples = rows.flatMap(r => r.finishedAt == null
    ? []
    : [
        Math.max(0, r.finishedAt - r.startedAt),
      ]).sort((a, b) => a - b)
  const tokens = rows.reduce((n, r) => n + (r.tokens ?? 0), 0)
  const errors = rows.filter(isFailure).length
  const rpm = rows.filter(r => r.startedAt >= props.now - props.minutes * 60_000).length / props.minutes
  return [
    {
      label: t('navigation.monitor.requests'),
      value: fmt(rows.length),
      detail: `${fmt(tokens)} Token`,
    },
    {
      label: t('navigation.monitor.frequency'),
      value: rpm.toFixed(2),
      detail: t('navigation.monitor.perMinute'),
    },
    {
      label: t('navigation.monitor.mean'),
      value: samples.length
        ? seconds(samples.reduce((n, v) => n + v, 0) / samples.length)
        : '—',
      detail: `P95 · ${seconds(samples[Math.ceil(samples.length * 0.95) - 1])}`,
    },
    {
      label: t('navigation.monitor.running'),
      value: fmt(running.length),
      detail: t('navigation.monitor.activeAccounts', { count: active }),
      color: palette.value.success,
    },
    {
      label: t('navigation.monitor.waiting'),
      value: fmt(queued.length),
      detail: t('navigation.monitor.depth', { keys, accounts: queued.length - keys }),
      color: queued.length ? palette.value.warning : undefined,
    },
    {
      label: t('navigation.monitor.errors'),
      value: fmt(errors),
      detail: t('navigation.monitor.rejections', { count: rows.filter(r => r.stage === 'rejected').length }),
      color: errors ? palette.value.danger : undefined,
    },
  ]
})

const users = computed(() => {
  const grouped = new Map<string, { id: string, label: string, requests: number, success: number, errors: number, cancelled: number, pending: number, tokens: number }>()
  for (const row of props.rows) {
    const id = row.sub2apiUserId
    if (!id)
      continue
    const user = grouped.get(id) ?? {
      id,
      label: row.sub2apiUser ?? '',
      requests: 0,
      success: 0,
      errors: 0,
      cancelled: 0,
      pending: 0,
      tokens: 0,
    }
    user.requests++
    user.tokens += row.tokens ?? 0
    if (row.stage === 'succeeded')
      user.success++
    else if (isFailure(row))
      user.errors++
    else if (row.stage === 'cancelled')
      user.cancelled++
    else
      user.pending++
    grouped.set(id, user)
  }
  return [
    ...grouped.values(),
  ].sort((a, b) => b.requests - a.requests)
})
const trend = computed<EChartsOption>(() => {
  const p = palette.value
  const since = props.now - props.minutes * 60_000
  const first = Math.floor(since / 60_000)
  const buckets = Array.from({ length: props.minutes + 1 }, (_, i) => ({
    label: new Date((first + i) * 60_000).toLocaleTimeString(locale.value, { hour: '2-digit', minute: '2-digit', hour12: false }),
    total: 0,
    errors: 0,
  }))
  for (const row of props.rows) {
    const bucket = buckets[Math.floor(row.startedAt / 60_000) - first]
    if (bucket && row.startedAt >= since) {
      bucket.total++
      if (isFailure(row))
        bucket.errors++
    }
  }
  return {
    animation: false,
    color: [p.info, p.danger],
    tooltip: { trigger: 'axis', renderMode: 'richText', confine: true },
    grid: {
      left: 40,
      top: 12,
      right: 24,
      bottom: 30,
    },
    xAxis: {
      type: 'category',
      boundaryGap: false,
      data: buckets.map(b => b.label),
      axisLabel: { color: p.textSecondary, hideOverlap: true },
      axisTick: { show: false },
      axisLine: {
        lineStyle: { color: p.divider },
      },
    },
    yAxis: {
      type: 'value',
      minInterval: 1,
      splitNumber: 3,
      axisLabel: { color: p.textSecondary },
      splitLine: {
        lineStyle: { color: p.grid },
      },
    },
    series: [
      {
        name: t('navigation.monitor.requests'),
        type: 'line',
        data: buckets.map(b => b.total),
        symbolSize: 5,
        areaStyle: { opacity: 0.09 },
      },
      {
        name: t('navigation.monitor.errors'),
        type: 'line',
        data: buckets.map(b => b.errors),
        symbolSize: 4,
      },
    ],
  }
})

const distributions = computed(() => {
  const p = palette.value
  const colors = [
    p.info,
    p.success,
    p.warning,
    p.reasoning,
    p.danger,
    p.normal,
  ]
  return (['model', 'account'] as const).map((kind) => {
    const counts = new Map<string, { name: string, value: number }>()
    for (const row of props.rows) {
      const key = kind === 'model'
        ? row.model
        : row.accountId
      const name = kind === 'model'
        ? row.model
        : row.accountName || row.accountId
      if (!key || !name)
        continue
      counts.set(key, { name, value: (counts.get(key)?.value ?? 0) + 1 })
    }
    const sorted = [
      ...counts.values(),
    ].sort((a, b) => b.value - a.value)
    const total = sorted.reduce((sum, item) => sum + item.value, 0)
    const items = sorted.slice(0, 5)
    if (sorted.length > 5) {
      items.push({
        name: t('navigation.monitor.other'),
        value: sorted.slice(5).reduce((sum, item) => sum + item.value, 0),
      })
    }
    const option: EChartsOption = {
      animation: false,
      color: colors,
      series: [
        {
          type: 'pie',
          radius: ['69%', '94%'],
          data: items,
          label: { show: false },
          silent: true,
        },
      ],
    }
    return { kind, items, total, colors, option }
  })
})
</script>

<template>
  <ZCard>
    <div class="grid grid-cols-2 gap-x-3 gap-y-5 pl-7 sm:grid-cols-3 min-[961px]:pl-0 xl:grid-cols-6">
      <div v-for="stat in summary" :key="stat.label" class="min-w-0">
        <div class="text-z-sm text-z-text-secondary">
          {{ stat.label }}
        </div>
        <div class="my-1 text-xl font-semibold tabular-nums sm:text-2xl" :style="{ color: stat.color }">
          {{ stat.value }}
        </div>
        <div class="text-z-xs text-z-text-secondary">
          {{ stat.detail }}
        </div>
      </div>
    </div>
  </ZCard>
  <ZCard v-if="rows.length">
    <div class="mb-2 flex flex-wrap items-center gap-4 text-z-xs">
      <h2 class="mr-auto text-z-base font-semibold">
        {{ t('navigation.monitor.trend') }}
      </h2>
      <span v-for="(label, i) in [t('navigation.monitor.requests'), t('navigation.monitor.errors')]" :key="label" class="flex items-center gap-1.5">
        <i class="size-2 rounded-full" :style="{ background: i ? palette.danger : palette.info }" />
        {{ label }}
      </span>
    </div>
    <BaseChart :option="trend" :height="160" />
  </ZCard>
  <div v-if="rows.length" class="grid min-w-0 gap-3 lg:grid-cols-2">
    <ZCard v-for="d in distributions" :key="d.kind" class="min-w-0">
      <h2 class="mb-2 font-semibold">
        {{ d.kind === 'model' ? t('navigation.monitor.model') : t('navigation.monitor.account') }}
      </h2>
      <div v-if="d.total" class="flex items-center gap-4">
        <div class="relative w-1/3 max-w-36 shrink-0">
          <BaseChart :option="d.option" :height="128" />
          <span class="absolute inset-0 grid place-items-center font-semibold tabular-nums">{{ fmt(d.total) }}</span>
        </div>
        <div class="min-w-0 flex-1 space-y-1.5 text-z-xs">
          <div v-for="(item, i) in d.items" :key="i" class="flex items-center gap-2 tabular-nums">
            <i class="size-2 shrink-0 rounded-sm" :style="{ background: d.colors[i] }" />
            <span class="min-w-0 flex-1 truncate">{{ item.name }}</span>
            <span>{{ fmt(item.value) }}</span>
            <span class="w-14 text-right text-z-text-secondary">{{ (100 * item.value / d.total).toFixed(1) }}%</span>
          </div>
        </div>
      </div>
      <div v-else class="grid h-32 place-items-center text-z-sm text-z-text-secondary">
        {{ t('navigation.monitor.unassigned') }}
      </div>
    </ZCard>
  </div>
  <ZCard v-if="users.length" :header="t('navigation.monitor.users')">
    <div class="max-h-64 overflow-auto">
      <table class="w-full text-left text-z-sm whitespace-nowrap tabular-nums">
        <thead class="sticky top-0 bg-z-bg-container text-z-xs text-z-text-secondary">
          <tr>
            <th v-for="label in [t('navigation.monitor.user'), t('navigation.monitor.requests'), t('navigation.monitor.succeeded'), t('usage.health.errors'), t('navigation.monitor.cancelled'), t('navigation.monitor.pending'), 'Token']" :key="label" class="px-2 py-2 font-medium">
              {{ label }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="user in users" :key="user.id" class="border-t border-z-split">
            <td class="px-2 py-2">
              <button class="cursor-pointer text-z-primary hover:underline" @click="emit('user', user.id)">
                {{ user.label }} U{{ user.id }}
              </button>
            </td>
            <td class="px-2">
              {{ fmt(user.requests) }}
            </td>
            <td class="px-2 text-z-success-text">
              {{ fmt(user.success) }}
            </td>
            <td class="px-2" :aria-label="t('usage.diagnostics.errors', { count: fmt(user.errors) })" :class="{ 'text-z-error-text': user.errors }">
              {{ fmt(user.errors) }}
            </td>
            <td class="px-2">
              {{ fmt(user.cancelled) }}
            </td>
            <td class="px-2">
              {{ fmt(user.pending) }}
            </td>
            <td class="px-2">
              {{ fmt(user.tokens) }}
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </ZCard>
</template>
