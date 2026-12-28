<script setup lang="ts">
import type { AccountGroupRef } from '@/api'

import { ZCheckbox, ZCheckboxGroup, ZInput } from '@codex-proxy/ui'

import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'

const props = withDefaults(
  defineProps<{
    groups: AccountGroupRef[]
    loading?: boolean
    disabled?: boolean
  }>(),
  {
    loading: false,
    disabled: false,
  },
)

const { t } = useI18n({ useScope: 'global' })

const search = ref('')
const shown = computed(() => {
  const q = props.groups.length > 4
    ? search.value.trim().toLowerCase()
    : ''
  return q
    ? props.groups.filter(g => g.name.toLowerCase().includes(q))
    : props.groups
})
const selectedGroupIds = defineModel<string[]>({ required: true })
</script>

<template>
  <div v-if="groups.length > 4" class="mb-2 flex w-full items-center gap-3">
    <ZInput v-model="search" clearable :placeholder="t('groups.filters.searchGroupName')" :aria-label="t('groups.filters.searchGroupName')" />
    <span class="shrink-0 text-z-xs text-z-text-secondary">{{ t('common.batch.selected', { count: selectedGroupIds.length }) }}</span>
  </div>
  <ZCheckboxGroup v-if="groups.length > 0" v-model="selectedGroupIds" :disabled="disabled || loading">
    <div class="grid max-h-52 w-full gap-2 overflow-y-auto sm:grid-cols-2">
      <div
        v-for="group in shown"
        :key="group.id"
        class="flex min-h-11 items-center justify-between gap-3 rounded-z bg-z-fill-quaternary px-3.5 py-2.5"
      >
        <span class="flex min-w-0 items-center gap-2.5">
          <span class="size-3.5 shrink-0 rounded-sm" :style="{ backgroundColor: group.color }" />
          <ZCheckbox :value="group.id" :label="group.name" />
        </span>
        <span v-if="!group.enabled" class="shrink-0 text-z-xs font-emphasis text-z-text-quaternary"> {{ t('common.status.disabled') }} </span>
      </div>
      <span v-if="!shown.length" class="text-z-xs text-z-text-secondary">{{ t('accounts.schedule.noGroupMatch') }}</span>
    </div>
  </ZCheckboxGroup>
  <p v-else class="m-0 rounded-z bg-z-fill-quaternary px-3.5 py-3 text-z-sm font-emphasis text-z-text-secondary">
    {{ loading ? t('groups.selector.loading') : t('groups.selector.empty') }}
  </p>
</template>
