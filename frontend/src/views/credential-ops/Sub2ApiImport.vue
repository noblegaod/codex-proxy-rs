<script setup lang="ts">
import type { Account, AccountGroupRef } from '@/api'
import type { Sub2ApiEntry, Sub2ApiManifest } from '@/providers/openai/accounts/sub2api'
import { ZButton, ZDialog } from '@codex-proxy/ui'
import { useFileDialog } from '@vueuse/core'
import { computed, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { readSub2ApiManifest } from '@/providers/openai/accounts/sub2api'

const props = defineProps<{ accounts: Account[], groups: AccountGroupRef[], disabled: boolean }>()
const emit = defineEmits<{
  migrate: [entry: Sub2ApiEntry, source: string, groupIds: string[]]
  reauthorize: [account: Account]
}>()
const { t } = useI18n({ useScope: 'global' })
const visible = shallowRef(false)
const manifest = shallowRef<Sub2ApiManifest>()
const error = shallowRef(false)
const reading = shallowRef(false)
const { open, onChange } = useFileDialog({ accept: 'application/json,.json', multiple: false, reset: true })

watch(visible, (open) => {
  if (!open) {
    manifest.value = undefined
    error.value = false
  }
})

onChange(async (files) => {
  const file = files?.[0]
  if (!file)
    return
  reading.value = true
  manifest.value = undefined
  try {
    if (file.size <= 4 * 1024 * 1024) {
      const content = await file.text()
      if (visible.value)
        manifest.value = readSub2ApiManifest(content) ?? undefined
    }
  }
  catch {
    // 格式错误只展示固定提示，不能回显含有原始文件片段的解析错误
  }
  finally {
    reading.value = false
    error.value = visible.value && !manifest.value
  }
})

const rows = computed(() => {
  const seen = new Set<number>()
  const existing = new Map(props.accounts.filter(a => a.importSource).map(a => [a.importSource, a]))
  return (manifest.value?.entries ?? []).map((entry) => {
    const source = manifest.value?.source
      ? `sub2api:${manifest.value.source}:${entry.id}`
      : ''
    const target = existing.get(source)
    const groupIds: string[] = []
    for (const name of new Set(entry.groups)) {
      const matches = props.groups.filter(g => g.enabled && g.name === name)
      if (matches.length === 1)
        groupIds.push(matches[0]!.id)
    }
    const reasons: string[] = []
    let block = ''
    let reauthorize: Account | undefined
    if (entry.skip || !['oauth', 'apikey'].includes(entry.kind)) {
      if (entry.skip === 'shadow')
        block = t('navigation.ops.shadow')
      else if (entry.skip === 'special')
        block = t('navigation.ops.special')
      else if (entry.skip === 'missing')
        block = t('navigation.ops.missing')
      else
        block = t('navigation.ops.unsupported')
    }
    else if (seen.has(entry.id)) {
      block = t('navigation.ops.duplicate')
    }
    else if (target) {
      block = `${t('navigation.ops.imported')} · ${target.name}`
      if (entry.kind === 'oauth' && target.authenticationKind === 'oauth' && target.capabilities.reauthorize)
        reauthorize = target
    }
    else if (entry.name && props.accounts.some(a => a.name === entry.name || a.email === entry.name)) {
      reasons.push(t('navigation.ops.sameName'))
    }
    if (!block && entry.document && entry.kind === 'oauth' && entry.refresh_owner === 'sub2api')
      block = t('navigation.ops.sourceRefreshing')
    if (entry.document && entry.kind === 'apikey') {
      const [account] = entry.document.accounts
      const url = URL.parse(account.credentials.base_url || 'https://api.openai.com')
      if (!url || url.hostname === location.hostname || url.hostname === URL.parse(`https://${manifest.value?.source}`)?.hostname)
        block = t('navigation.ops.loop')
    }
    seen.add(entry.id)
    if (!entry.active)
      reasons.push(t('navigation.ops.inactiveSource'))
    if (entry.proxy)
      reasons.push(t('navigation.ops.proxyRequired'))
    if (entry.review_rules)
      reasons.push(t('navigation.ops.reviewRules'))
    if (groupIds.length !== entry.groups.length)
      reasons.push(t('navigation.ops.reviewGroups'))
    return {
      source,
      entry,
      groupIds,
      block,
      reauthorize,
      reasons,
    }
  })
})
const skipped = computed(() => rows.value.filter(row => row.block).length)
</script>

<template>
  <ZButton @click="visible = true">
    {{ t('navigation.ops.fromSub') }}
  </ZButton>
  <ZDialog v-model="visible" :title="t('navigation.ops.fromSub')" :description="t('navigation.ops.guideSub')" :width="820">
    <div class="flex flex-wrap items-center gap-3 text-z-sm">
      <ZButton :loading="reading" @click="open()">
        {{ t('accounts.onboarding.uploadFiles') }}
      </ZButton>
      <span v-if="error" role="alert" class="text-z-error-text">{{ t('navigation.ops.badManifest') }}</span>
      <span v-if="manifest">{{ manifest.source }} · {{ t('navigation.ops.importCounts', { total: rows.length, ready: rows.length - skipped, skipped }) }}</span>
    </div>
    <div v-if="rows.length" class="mt-4 max-h-96 overflow-y-auto text-z-sm">
      <div v-for="(row, index) in rows" :key="index" class="flex flex-wrap items-center gap-3 border-t border-z-border-secondary py-3">
        <div class="min-w-40 flex-1 break-all">
          <div class="font-medium">
            #{{ row.entry.id }} {{ row.entry.name }}
          </div>
          <div v-if="!row.block" class="text-z-xs text-z-text-secondary">
            {{ row.entry.kind }} · {{ t('navigation.ops.limit', { n: row.entry.concurrency || '—' }) }} · {{ row.entry.groups.join(' / ') || '—' }}
          </div>
        </div>
        <template v-if="row.block">
          <span class="break-all text-z-text-secondary">{{ row.block }}</span>
          <ZButton v-if="row.reauthorize" size="small" :disabled="disabled" @click="emit('reauthorize', row.reauthorize)">
            {{ t('accounts.actions.reauthorize') }}
          </ZButton>
        </template>
        <template v-else>
          <span class="max-w-60 text-z-xs text-z-warning-text">{{ row.reasons.join(' · ') }}</span>
          <ZButton size="small" :disabled="disabled" @click="emit('migrate', row.entry, row.source, row.groupIds)">
            {{ row.entry.document ? t('navigation.ops.importCredentials') : row.entry.kind === 'oauth' ? t('navigation.ops.add') : t('navigation.ops.enterKey') }}
          </ZButton>
        </template>
      </div>
    </div>
  </ZDialog>
</template>
