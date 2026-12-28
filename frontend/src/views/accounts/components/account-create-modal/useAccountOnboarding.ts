import type { Account, AccountImportTask } from '@/api'
import type { Sub2ApiEntry } from '@/providers/openai/accounts/sub2api'
import { computed, ref, shallowRef, watch } from 'vue'
import { batchUpdateAccounts, createAccountImportTask, importAccounts } from '@/api'
import { useAsyncAction } from '@/composables/useAsyncAction'
import { t } from '@/i18n'
import { notification as ZNotification } from '@/plugins/notification'
import { providerAccounts } from '@/providers/accounts'
import { isBuiltinProvider } from '@/providers/catalog'
import { errorMessage, generateRequestId } from '@/utils/operation'
import { accountCreateProvider, accountCreateSourceKey, accountImportSettings, emptyAccountCreateForm } from './accountCreate'
import { accountImportBatches, accountImportDocuments, mixedImportDocuments } from './accountImport'
import { useAccountAuthorization } from './useAccountAuthorization'

export function useAccountOnboarding(options: {
  reload: () => Promise<unknown>
  onLink: (ids: string[], tasks: string[]) => void
  onImportTaskCreated: (task: AccountImportTask, reveal?: boolean) => void
}) {
  const createModalOpen = shallowRef(false)
  const reauthorizingAccount = shallowRef<Account | null>(null)
  const creatingAccountAction = useAsyncAction()
  const createForm = ref(emptyAccountCreateForm())
  const authorization = useAccountAuthorization(id => finishCreate(reauthorizingAccount.value
    ? t('accounts.onboarding.reauthorized')
    : t('accounts.onboarding.accountAdded'), [id]))
  let submissionIds: string[] = []
  watch(createForm, () => {
    submissionIds = []
  }, { deep: true, flush: 'sync' })

  const showCreateModal = computed({
    get: () => createModalOpen.value,
    set: (value: boolean) => {
      createModalOpen.value = value
      if (!value) {
        authorization.cancel()
        if (createForm.value.migration)
          createForm.value.migration.document = undefined
      }
    },
  })

  function clearCreate() {
    authorization.reset()
    reauthorizingAccount.value = null
    createForm.value = emptyAccountCreateForm()
  }

  function requireImportProvider(provider: string | undefined) {
    if (!provider)
      throw new Error(t('accounts.onboarding.providerRequired'))
    if (!isBuiltinProvider(provider))
      throw new Error(t('accounts.onboarding.accountPlatformIsNotSupported'))
    return provider
  }

  async function handleCreate(document?: Record<string, unknown>) {
    const form = createForm.value
    const { mode } = form
    if (mode === 'oauth') {
      await authorization.complete()
      return
    }
    let submitted = 0
    await creatingAccountAction.run(async () => {
      const settings = accountImportSettings(form)
      const outboundProxyId = form.proxyMode === 'proxy'
        ? form.proxyId.trim()
        : undefined
      const provider = accountCreateProvider(form)
      if (form.migration?.document) {
        const { accountIds } = await importAccounts({
          provider: 'openai',
          settings,
          outboundProxyId,
          data: form.migration.document,
        })
        // 只对刚新增的账号启用调度，部分失败后不能重放导入或再次刷新令牌。
        showCreateModal.value = false
        if (form.enabled) {
          try {
            await batchUpdateAccounts({ accountIds, enabled: true })
          }
          catch {
            ZNotification.warning({
              message: t('navigation.ops.checkEnabled'),
            })
            await options.reload()
            return
          }
        }
        await finishCreate(t('accounts.onboarding.accountAdded'), accountIds)
        return
      }
      if (mode === 'api_key') {
        const id = requireImportProvider(provider)
        if (!document || !providerAccounts(id)?.modes.includes(mode))
          throw new Error(t('accounts.onboarding.apiKeyUnsupported'))
        if (form.migration) {
          const source = form.migration.source.split(':').slice(1, -1).join(':')
          const target = typeof document.base_url === 'string'
            ? URL.parse(document.base_url)
            : null
          if (!target || target.hostname === location.hostname || target.hostname === URL.parse(`https://${source}`)?.hostname)
            throw new Error(t('navigation.ops.loop'))
        }
        const { accountIds } = await importAccounts({
          provider: id,
          settings,
          outboundProxyId,
          data: document,
        })
        await finishCreate(t('accounts.onboarding.apiKeyAccountAdded'), accountIds)
        return
      }
      const documents = form.source?.kind === 'bundle'
        ? mixedImportDocuments(form.importTexts.json)
        : accountImportDocuments(requireImportProvider(provider), mode, form.importTexts[mode])
      for (const document of documents)
        requireImportProvider(document.provider)
      const batches = accountImportBatches(documents.map(entry => ({
        provider: entry.provider,
        data: entry.document,
        settings: documents.length === 1
          ? settings
          : { ...settings, name: undefined },
        outboundProxyId,
      })))
      // 同一输入重试时复用每批标识，恢复丢失响应或部分提交，不重复执行 RT 交换
      const linkedTasks: string[] = []
      const ids = submissionIds
      for (const [index, items] of batches.entries()) {
        const task = await createAccountImportTask({ submissionId: ids[index] ??= generateRequestId(), items })
        submitted += 1
        const finished = index === batches.length - 1
        if (finished)
          showCreateModal.value = false
        if (form.quickLink)
          linkedTasks.push(task.taskId)
        options.onImportTaskCreated(task, finished && !form.quickLink)
      }
      if (linkedTasks.length)
        options.onLink([], linkedTasks)
      ZNotification.success({
        message: submitted > 1
          ? t('accounts.onboarding.importTasksCreated', { submitted })
          : t('accounts.onboarding.importTaskCreated'),
      })
    }, {
      onError: () => {
        if (submitted) {
          ZNotification.warning({
            message: t('accounts.onboarding.partialSubmission'),
          })
        }
      },
    })
  }

  async function handleAuthorizeOAuth() {
    if (authorization.busy.value)
      return
    try {
      const form = createForm.value
      const provider = accountCreateProvider(form)
      const account = reauthorizingAccount.value
      const canAuthorize = account
        ? account.capabilities.reauthorize
        : providerAccounts(provider)?.modes.includes('oauth')
      if (!provider || form.mode !== 'oauth' || !canAuthorize)
        throw new Error(t('accounts.onboarding.accountPlatformIsNotSupported'))
      await authorization.start({
        start: {
          provider,
          name: account?.name ?? form.name.trim(),
          accountId: account?.id,
          outboundProxyId: account
            ? undefined
            : form.proxyMode === 'proxy'
              ? form.proxyId.trim()
              : undefined,
        },
        settings: account
          ? undefined
          : accountImportSettings(form),
      })
    }
    catch (cause) {
      ZNotification.error({
        message: errorMessage(cause, t('accounts.onboarding.failedToStartAuthorization')),
      })
    }
  }

  function openCreateAccount() {
    authorization.reset()
    reauthorizingAccount.value = null
    createForm.value = emptyAccountCreateForm()
    showCreateModal.value = true
  }

  function openOpenAI() {
    openCreateAccount()
    createForm.value.source = { kind: 'provider', id: 'openai' }
  }

  function openMigration(entry: Sub2ApiEntry, source: string, groupIds: string[]) {
    openOpenAI()
    Object.assign(createForm.value, {
      name: entry.name,
      mode: entry.document
        ? 'json'
        : entry.kind === 'apikey'
          ? 'api_key'
          : 'oauth',
      concurrencyLimit: entry.concurrency > 0
        ? String(entry.concurrency)
        : '',
      enabled: !!entry.document && entry.active && entry.groups.length === groupIds.length && !entry.review_rules,
      groupIds,
      proxyMode: entry.proxy ? 'proxy' : 'deployment',
      migration: {
        source,
        proxy: entry.proxy,
        document: entry.document,
        refreshHandoff: entry.kind === 'oauth' && entry.document?.accounts[0].credentials.refresh_token && entry.refresh_owner !== 'cpr'
          ? false
          : undefined,
      },
    })
  }

  function openReauthorizeAccount(account: Account) {
    if (!account.capabilities.reauthorize)
      return
    authorization.reset()
    reauthorizingAccount.value = account
    createForm.value = {
      ...emptyAccountCreateForm(),
      source: { kind: 'provider', id: account.provider },
      step: 'import',
    }
    showCreateModal.value = true
    void handleAuthorizeOAuth()
  }

  async function finishCreate(message: string, ids: string[]) {
    if (!reauthorizingAccount.value && createForm.value.quickLink && ids.length)
      options.onLink(ids, [])
    showCreateModal.value = false
    ZNotification.success({ message })
    await options.reload()
  }

  watch(() => accountCreateSourceKey(createForm.value), () => {
    if (reauthorizingAccount.value)
      return
    createForm.value = {
      ...createForm.value,
      quickLink: false,
      mode: createForm.value.source?.kind === 'bundle'
        ? 'json'
        : providerAccounts(accountCreateProvider(createForm.value))?.modes[0] ?? 'json',
      importTexts: { access_token: '', refresh_token: '', json: '' },
    }
  }, { flush: 'sync' })

  watch([
    () => accountCreateSourceKey(createForm.value),
    () => createForm.value.mode,
    () => createForm.value.step,
    () => createForm.value.proxyMode,
    () => createForm.value.proxyMode === 'proxy'
      ? createForm.value.proxyId.trim()
      : '',
  ], () => {
    authorization.reset()
  }, { flush: 'sync' })

  return {
    showCreateModal,
    reauthorizingAccount,
    creatingAccount: creatingAccountAction.loading,
    authorization: authorization.view,
    authorizationCallback: authorization.callback,
    allowReplacement: authorization.allowReplacement,
    openOpenAI,
    openMigration,
    createForm,
    handleCreate,
    handleAuthorizeOAuth,
    openCreateAccount,
    openReauthorizeAccount,
    clearCreate,
  }
}
