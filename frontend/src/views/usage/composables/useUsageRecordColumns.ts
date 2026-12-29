import type { TableColumn } from '@codex-proxy/ui'
import type { Ref } from 'vue'
import type { UsageListRecord, UsageRecordStatus } from '@/api'
import { clamp, partition } from 'es-toolkit'
import { computed } from 'vue'
import { usageRecordColumns } from '@/components/usage-records-table/columns'
import { useTableColumnSettings } from '@/composables/useTableColumnSettings'
import { t } from '@/i18n'
import { actionColumnWidth } from '@/utils/table'

type ColumnLayout = Record<string, Pick<TableColumn, 'width' | 'minWidth' | 'fixedWidth' | 'hideable' | 'resizable'>>

const requestLayout: ColumnLayout = {
  clientApiKeyName: { fixedWidth: true },
  accountEmail: { hideable: true },
  model: { fixedWidth: true },
  reasoningEffort: { fixedWidth: true },
  actions: { resizable: true, minWidth: 64 },
}

const errorActionWidth = actionColumnWidth(1)
const maxErrorWidth = 370
const errorLayout: ColumnLayout = {
  ...requestLayout,
  transport: { width: 112 },
}

function columnsWithLayout(layout: ColumnLayout) {
  const columns = [...usageRecordColumns.value]
  columns.splice(1, 0, {
    key: 'sub2apiActor',
    label: t('navigation.monitor.actor'),
    kind: 'custom',
    width: 232,
    minWidth: 140,
    resizable: true,
  })
  if (layout === requestLayout) {
    columns.unshift({
      key: 'logicalOutcome',
      label: t('navigation.monitor.result'),
      kind: 'custom',
      width: 90,
    })
  }
  return columns.map(column => ({
    ...column,
    ...layout[column.key],
  }))
}

export function useUsageRecordColumns(status: Ref<UsageRecordStatus>, tableWidth: Readonly<Ref<number>>) {
  const usage = useTableColumnSettings(() => columnsWithLayout(requestLayout), 'usage-records')
  const errors = useTableColumnSettings(() => {
    const [time, details] = partition(columnsWithLayout(errorLayout), column => column.key === 'createdAtDisplay')
    return [
      {
        key: 'errorMessage',
        label: t('usage.filters.error'),
        kind: 'custom',
        fixed: 'left',
        minWidth: 96,
        width: tableWidth.value
          ? clamp((tableWidth.value - errorActionWidth) / 2, 96, maxErrorWidth)
          : maxErrorWidth,
        hideable: false,
      },
      ...time,
      ...details,
    ] satisfies TableColumn<UsageListRecord>[]
  }, 'usage-error-records')
  return computed(() => status.value === 'error'
    ? { layoutKey: 'error', ...errors }
    : { layoutKey: 'usage', ...usage })
}
