<script setup lang="ts">
import type { SessionRouting } from '@/api'
import { ZCard, ZCheckbox, ZFormItem, ZInputNumber, ZSegmented, ZSelect } from '@codex-proxy/ui'
import { computed, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useApiKeyCatalog } from '@/composables/useApiKeyCatalog'

defineProps<{ disabled: boolean }>()
const settings = defineModel<SessionRouting | undefined>({ required: true })
const { t } = useI18n({ useScope: 'global' })
const { keys, loading, loadKeys } = useApiKeyCatalog()
const options = computed(() => keys.value.map(key => ({ label: `${key.name} · ${key.prefix}`, value: key.id })))
const modes = computed(() => [
  {
    label: t('settings.sessionRouting.off'),
    value: 'off',
  },
  {
    label: t('settings.sessionRouting.key'),
    value: 'key',
  },
  {
    label: t('settings.sessionRouting.session'),
    value: 'session',
  },
  {
    label: t('settings.sessionRouting.locked'),
    value: 'locked',
  },
  {
    label: t('settings.sessionRouting.subUser'),
    value: 'sub2api_user',
  },
])
const mode = computed<SessionRouting['mode'] | 'off'>({
  get: () => settings.value?.mode ?? 'off',
  set: (value) => {
    if (value === 'off') {
      settings.value = undefined
      return
    }
    settings.value = {
      clientKeyIds: [],
      creationMinutes: 10,
      renewalMinutes: 5,
      queueMinutes: 0,
      adoptExisting: false,
      requireInstallation: false,
      ...settings.value,
      mode: value,
    }
  },
})
watch(() => !!settings.value, (active) => {
  if (active && !keys.value.length)
    void loadKeys()
}, { immediate: true })
</script>

<template>
  <ZCard :header="t('settings.sessionRouting.title')" :description="t('settings.sessionRouting.help')" class="@container">
    <div class="grid gap-4 @2xl:grid-cols-2">
      <ZFormItem :label="t('settings.sessionRouting.level')">
        <ZSegmented v-model="mode" :aria-label="t('settings.sessionRouting.level')" :options="modes" :disabled="disabled" />
      </ZFormItem>
      <template v-if="settings">
        <ZFormItem prop="openaiRequestSettings.sessionRouting.clientKeyIds" :label="t('settings.sessionRouting.scope')" :description="t('settings.sessionRouting.autoScope')">
          <ZSelect v-model="settings.clientKeyIds" :options="options" multiple filterable :loading="loading" :disabled="disabled" :aria-label="t('settings.sessionRouting.scope')" class="w-full" />
        </ZFormItem>
        <ZFormItem :label="t('settings.sessionRouting.renewal')" :description="t('settings.sessionRouting.renewalHelp')">
          <ZInputNumber v-model="settings.renewalMinutes" :min="0" :max="43200" :value-on-clear="0" step-strictly :disabled="disabled" :aria-label="t('settings.sessionRouting.renewal')" />
        </ZFormItem>
        <ZFormItem :label="t('settings.sessionRouting.queue')" :description="t('settings.sessionRouting.queueHelp')">
          <ZInputNumber v-model="settings.queueMinutes" :min="0" :max="60" :value-on-clear="0" step-strictly :disabled="disabled" :aria-label="t('settings.sessionRouting.queue')" />
        </ZFormItem>
        <p v-if="mode === 'sub2api_user'" class="text-z-sm text-z-text-secondary">
          {{ t('settings.sessionRouting.subHelp') }}
        </p>
        <template v-if="mode === 'locked' || mode === 'sub2api_user'">
          <ZFormItem v-if="mode === 'locked'" :label="t('settings.sessionRouting.creation')" :description="t('settings.sessionRouting.creationHelp')">
            <ZInputNumber v-model="settings.creationMinutes" :min="0" :max="1440" :value-on-clear="0" step-strictly :disabled="disabled" :aria-label="t('settings.sessionRouting.creation')" />
          </ZFormItem>
          <div class="grid content-start gap-3">
            <ZCheckbox v-if="mode === 'locked'" v-model="settings.adoptExisting" :label="t('settings.sessionRouting.adopt')" :disabled="disabled" />
            <ZCheckbox v-model="settings.requireInstallation" :label="t('settings.sessionRouting.installation')" :disabled="disabled" />
          </div>
        </template>
      </template>
    </div>
  </ZCard>
</template>
