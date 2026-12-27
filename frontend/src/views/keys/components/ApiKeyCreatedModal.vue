<script setup lang="ts">
import type { BuiltinProvider } from '@/providers/catalog'
import { ZButton, ZIconButton } from '@codex-proxy/ui'

import { Copy, Upload } from '@lucide/vue'
import { shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import ApiKeyResultDialog from '@/components/ApiKeyResultDialog.vue'
import ClientImportModal from '@/components/ClientImportModal.vue'
import { useCopyText } from '@/composables/useCopyText'

defineProps<{ createdKey: string }>()

const emit = defineEmits<{
  importClient: [provider: BuiltinProvider]
  closed: []
}>()

const { t } = useI18n({ useScope: 'global' })

const open = defineModel<boolean>({ default: false })
const showImport = shallowRef(false)
const copyText = useCopyText()
const internalBaseUrl = 'http://codex-proxy-rs:8080/v1'
</script>

<template>
  <ApiKeyResultDialog
    v-model="open"
    :created-key="createdKey"
    :title="t('keys.created.apiKeyCreated')"
    :description="t('keys.created.description')"
    :notice="t('keys.created.accessNotice')"
    @close="showImport = false" @closed="emit('closed')"
  >
    <div>
      <p class="mb-2 text-z font-medium text-z-text-secondary">
        {{ t('keys.created.internalBaseUrl') }}
      </p>
      <div class="flex items-center gap-2">
        <code class="min-w-0 flex-1 rounded-z bg-z-fill-quaternary px-3 py-2.5 font-mono text-z break-all text-z-text">{{ internalBaseUrl }}</code>
        <ZIconButton text size="default" :aria-label="`${t('common.actions.copy')} ${t('keys.created.internalBaseUrl')}`" @click="copyText(internalBaseUrl)">
          <Copy class="size-4" />
        </ZIconButton>
      </div>
    </div>
    <template #actions>
      <ZButton :disabled="!createdKey" @click="showImport = true">
        <template #icon>
          <Upload class="size-4" />
        </template>
        {{ t('keys.configuration.importTo') }}
      </ZButton>
    </template>
  </ApiKeyResultDialog>
  <ClientImportModal v-model="showImport" @select="emit('importClient', $event)" />
</template>
