// Copyright (c) 2026 Harllan He. Licensed under MIT.
// API Key 缓存策略单选：固定「透传」+ 缓存模拟页里创建的每份配置（新建与编辑对话框共用）
import { useTranslation } from 'react-i18next'
import { Check, DatabaseZap } from 'lucide-react'
import { Button } from '@/components/ui/button'
import type { CacheProfile } from '@/types/api'

interface CacheStrategyPickerProps {
  /** 缓存配置列表；undefined = 加载中 */
  profiles: CacheProfile[] | undefined
  /** 选中的配置 ID；null = 透传 */
  value: string | null
  onChange: (id: string | null) => void
}

/** 与「限制方式」同一套按钮组：选中 default，未选中 outline */
export function CacheStrategyPicker({ profiles, value, onChange }: CacheStrategyPickerProps) {
  const { t } = useTranslation()
  // 编辑时 Key 可能还指向已删除的配置：后端按透传处理，这里如实提示
  const missing = value != null && profiles != null && !profiles.some((p) => p.id === value)
  const option = (id: string | null, label: string) => {
    const on = id === value || (id === null && missing)
    return (
      <Button
        key={id ?? 'passthrough'}
        type="button"
        size="sm"
        role="radio"
        aria-checked={on}
        variant={on ? 'default' : 'outline'}
        onClick={() => onChange(id)}
        title={label}
        className="max-w-[220px]"
      >
        {on && <Check className="h-3.5 w-3.5" aria-hidden="true" />}
        <span className="truncate">{label}</span>
      </Button>
    )
  }
  return (
    <div>
      <label id="cache-strategy-label" className="text-sm font-medium">
        {t('apiKeys.cacheStrategyLabel')}
      </label>
      <p className="text-xs text-muted-foreground mt-0.5">{t('apiKeys.cacheStrategyHint')}</p>
      <div role="radiogroup" aria-labelledby="cache-strategy-label" className="flex flex-wrap gap-2 mt-2">
        {option(null, t('apiKeys.cachePassthrough'))}
        {(profiles ?? []).map((p) => option(p.id, p.name))}
      </div>
      {missing && <p className="text-xs text-warn mt-1.5">{t('apiKeys.cacheProfileMissing')}</p>}
      {profiles != null && profiles.length === 0 && (
        <p className="text-xs text-muted-foreground mt-1.5">
          <DatabaseZap className="h-3 w-3 inline mr-1" aria-hidden="true" />
          {t('apiKeys.cacheProfilesEmpty')}
        </p>
      )}
    </div>
  )
}
