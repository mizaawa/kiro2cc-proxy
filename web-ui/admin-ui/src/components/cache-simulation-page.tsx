// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 缓存模拟页：出站缓存结构改写（开关 + 全局膨胀比例 + 加权自定义规则）
import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { DatabaseZap, Layers, Plus, RefreshCw, Save, Trash2, Undo2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { PageHead } from '@/components/page-head'
import { Row, Section, Sw, SET_C, SET_CAP, SET_CARD } from '@/components/settings-kit'
import { useOutboundCache, useSetOutboundCache } from '@/hooks/use-credentials'
import { toast } from '@/lib/toast'
import { extractErrorMessage } from '@/lib/utils'
import { newId } from '@/lib/id'
import {
  MAX_RULES,
  configToDraft,
  defaultRuleDraft,
  draftToConfig,
  hasErrors,
  isDraftDirty,
  ruleProbabilities,
  validateDraft,
  type FieldError,
  type OutboundDraft,
  type RuleDraft,
} from '@/lib/outbound-cache'

/** 规则表格列：序号 / 缓存读取 / 相对缓存写入 / 缓存膨胀 / 权重 / 概率 / 操作 */
const RULE_GRID =
  'grid grid-cols-[28px_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_minmax(0,0.8fr)_56px_31px] items-start gap-3'
/** 表头单元格 */
const RULE_TH = 'text-[10.5px] font-semibold uppercase tracking-[.08em] text-ink-3'
/** 字段错误文案 */
const FIELD_ERR = 'mt-1 text-[10.5px] leading-[1.4] text-danger'
/** 错误态输入框外观：带单位的 Input 外框是其首个子 div，无单位时是 input 本身；
 *  用 ! 压过 Input 自带的 focus 品牌色边框，聚焦时仍保持错误红框 */
const FIELD_INVALID =
  '[&>div]:!border-danger [&>div]:bg-danger-soft [&>input]:!border-danger [&>input]:bg-danger-soft'

const EMPTY_DRAFT: OutboundDraft = { inflationPercent: '100', rules: [defaultRuleDraft('init')] }

export function CacheSimulationPage() {
  const { t } = useTranslation()
  const { data, isLoading, isError, refetch, isFetching } = useOutboundCache()
  const { mutate: save, isPending: isSaving } = useSetOutboundCache()
  const [draft, setDraft] = useState<OutboundDraft>(EMPTY_DRAFT)
  // 用户首次修改前：服务端数据到达（含保存后 refetch）即同步到草稿
  const [touched, setTouched] = useState(false)

  useEffect(() => {
    if (data && !touched) setDraft(configToDraft(data, newId))
  }, [data, touched])

  const enabled = !!data?.enabled
  const errors = useMemo(() => validateDraft(draft), [draft])
  const invalid = hasErrors(errors)
  const dirty = isDraftDirty(draft, data)
  const probabilities = useMemo(() => ruleProbabilities(draft.rules), [draft.rules])
  // 只锁膨胀和规则。同步零缓存是独立的即时开关。
  const unavailable = !data || isLoading || isError || isSaving
  const locked = enabled || unavailable
  const zeroCacheOnNonStream = data?.zeroCacheOnNonStream ?? false

  const errText = (e: FieldError | undefined) => (e ? t(`outboundCache.err.${e}`) : undefined)

  const update = (next: OutboundDraft) => {
    setTouched(true)
    setDraft(next)
  }
  const updateRule = (id: string, patch: Partial<RuleDraft>) =>
    update({ ...draft, rules: draft.rules.map((r) => (r.id === id ? { ...r, ...patch } : r)) })
  const addRule = () => update({ ...draft, rules: [...draft.rules, defaultRuleDraft(newId())] })
  const removeRule = (id: string) => update({ ...draft, rules: draft.rules.filter((r) => r.id !== id) })

  const resetDraft = () => {
    if (data) setDraft(configToDraft(data, newId))
    setTouched(false)
  }

  const submit = (nextEnabled: boolean) => {
    if (invalid) {
      toast.error(t('outboundCache.fixErrors'))
      return
    }
    save(draftToConfig({ enabled: nextEnabled, zeroCacheOnNonStream }, draft), {
      onSuccess: (d) => {
        toast.success(d.message)
        setTouched(false)
      },
      onError: (e) => toast.error(extractErrorMessage(e)),
    })
  }

  // 即时开关只提交已保存的规则；未保存的草稿（包括校验错误）仍留在表单。
  const setSwitch = (key: 'enabled' | 'zeroCacheOnNonStream', value: boolean) => {
    if (!data) return
    save({ ...data, [key]: value }, {
      onSuccess: (d) => toast.success(d.message),
      onError: (e) => toast.error(extractErrorMessage(e)),
    })
  }

  // 开启主模拟开关时沿用原行为，连同当前规则草稿一起保存。
  const toggleEnabled = () => enabled ? setSwitch('enabled', false) : submit(true)

  const switchDesc = isError
    ? t('common.loadFailed')
    : !enabled && invalid
      ? t('outboundCache.fixErrors')
      : t('outboundCache.enabledDesc')

  return (
    <div>
      <PageHead
        crumb={[t('dashboard.navSystem'), t('outboundCache.title')]}
        title={t('outboundCache.title')}
        note={t('outboundCache.headNote')}
        actions={
          <>
            {dirty && !enabled && (
              <Button variant="ghost" disabled={isSaving} onClick={resetDraft}>
                <Undo2 aria-hidden="true" />
                {t('outboundCache.discard')}
              </Button>
            )}
            <Button
              variant="outline"
              disabled={locked || !dirty || invalid}
              onClick={() => submit(false)}
              title={enabled ? t('outboundCache.lockedHint') : undefined}
            >
              {isSaving ? <RefreshCw className="animate-spin" aria-hidden="true" /> : <Save aria-hidden="true" />}
              {t('common.save')}
            </Button>
          </>
        }
      />

      <div className="flex flex-col gap-5 pb-[26px]">
        <Section icon={DatabaseZap} title={t('outboundCache.capSwitch')}>
          <Row label={t('outboundCache.enabled')} desc={switchDesc}>
            {isError && (
              <Button variant="ghost" size="sm" disabled={isFetching} onClick={() => refetch()}>
                <RefreshCw className={isFetching ? 'animate-spin' : undefined} aria-hidden="true" />
                {t('common.retry')}
              </Button>
            )}
            <Sw
              label={t('outboundCache.enabled')}
              on={enabled}
              disabled={unavailable || (!enabled && invalid)}
              onToggle={toggleEnabled}
            />
          </Row>
          {enabled && (
            <div className="border-t-[0.5px] border-hairline bg-brand-soft px-[18px] py-2.5 text-[11.5px] text-brand">
              {t('outboundCache.lockedHint')}
            </div>
          )}
        </Section>

        <Section icon={Layers} title={t('outboundCache.capGlobal')}>
          <Row label={t('outboundCache.inflation')} desc={t('outboundCache.inflationDesc')} disabled={enabled}>
            <div className={`w-[130px] ${errors.inflationPercent ? FIELD_INVALID : ''}`}>
              <Input
                inputMode="numeric"
                unit="%"
                aria-label={t('outboundCache.inflation')}
                aria-invalid={!!errors.inflationPercent}
                disabled={locked}
                value={draft.inflationPercent}
                onChange={(e) => update({ ...draft, inflationPercent: e.target.value })}
                className="tabular-nums"
              />
              {errors.inflationPercent && <p className={FIELD_ERR}>{errText(errors.inflationPercent)}</p>}
            </div>
          </Row>
          <Row label={t('outboundCache.zeroCacheOnNonStream')} desc={t('outboundCache.zeroCacheOnNonStreamDesc')}>
            <Sw
              label={t('outboundCache.zeroCacheOnNonStream')}
              on={zeroCacheOnNonStream}
              disabled={unavailable}
              onToggle={() => setSwitch('zeroCacheOnNonStream', !zeroCacheOnNonStream)}
            />
          </Row>
        </Section>

        <section aria-disabled={enabled || undefined}>
          <div className={`${SET_CAP} justify-between`}>
            <span className="flex items-center gap-2">
              <span className="grid size-5 shrink-0 place-items-center rounded-[5px] bg-surface-3/80 text-ink-2">
                <Layers className="size-3" aria-hidden="true" />
              </span>
              {t('outboundCache.capRules')}
            </span>
            <span className={SET_C}>
              <Button
                variant="outline"
                size="sm"
                disabled={locked || draft.rules.length >= MAX_RULES}
                onClick={addRule}
                className="normal-case tracking-normal"
              >
                <Plus aria-hidden="true" />
                {t('outboundCache.addRule')}
              </Button>
            </span>
          </div>
          <div className={SET_CARD}>
            <div className={`px-[18px] pb-1 pt-3.5 text-[11.5px] leading-[1.5] text-ink-3 ${enabled ? 'opacity-50' : ''}`}>
              {t('outboundCache.rulesDesc')}
            </div>
            <div className="overflow-x-auto">
              <div className="min-w-[720px] px-[18px] pb-2">
                <div className={`${RULE_GRID} border-b-[0.5px] border-hairline py-2.5`} role="row">
                  <span className={RULE_TH}>#</span>
                  <span className={RULE_TH}>{t('outboundCache.colRead')}</span>
                  <span className={RULE_TH}>{t('outboundCache.colWrite')}</span>
                  <span className={RULE_TH}>{t('outboundCache.colInflation')}</span>
                  <span className={RULE_TH}>{t('outboundCache.colWeight')}</span>
                  <span className={`${RULE_TH} text-right`}>{t('outboundCache.colProbability')}</span>
                  <span className="sr-only">{t('common.delete')}</span>
                </div>
                {draft.rules.map((rule, i) => {
                  const err = errors.rules[i] ?? {}
                  const p = probabilities[i]
                  const field = (
                    key: 'readPercent' | 'writePercent' | 'inflationPercent' | 'weight',
                    label: string,
                    opts: { unit?: string; placeholder?: string }
                  ) => (
                    <div className={`min-w-0 ${err[key] ? FIELD_INVALID : ''}`}>
                      <Input
                        inputMode={key === 'readPercent' || key === 'writePercent' ? 'text' : 'numeric'}
                        unit={opts.unit}
                        placeholder={opts.placeholder}
                        aria-label={`${label} #${i + 1}`}
                        aria-invalid={!!err[key]}
                        disabled={locked}
                        value={rule[key]}
                        onChange={(e) => updateRule(rule.id, { [key]: e.target.value })}
                        className="tabular-nums"
                      />
                      {err[key] && <p className={FIELD_ERR}>{errText(err[key])}</p>}
                    </div>
                  )
                  return (
                    <div
                      key={rule.id}
                      role="row"
                      className={`${RULE_GRID} border-b-[0.5px] border-hairline py-3 last:border-b-0`}
                    >
                      <span className="pt-[7px] font-mono text-[12px] tabular-nums text-ink-3">{i + 1}</span>
                      {field('readPercent', t('outboundCache.colRead'), { unit: '%', placeholder: '90 / 50-90' })}
                      {field('writePercent', t('outboundCache.colWrite'), { unit: '%', placeholder: '60 / 40-80' })}
                      {field('inflationPercent', t('outboundCache.colInflation'), {
                        unit: '%',
                        placeholder: t('outboundCache.followGlobal', { value: draft.inflationPercent || '—' }),
                      })}
                      {field('weight', t('outboundCache.colWeight'), {})}
                      <span className="pt-[7px] text-right font-mono text-[12px] tabular-nums text-ink-2">
                        {p == null ? '—' : `${p}%`}
                      </span>
                      <Button
                        variant="ghost"
                        size="icon"
                        disabled={locked || draft.rules.length <= 1}
                        onClick={() => removeRule(rule.id)}
                        aria-label={t('outboundCache.removeRule', { index: i + 1 })}
                        title={
                          draft.rules.length <= 1
                            ? t('outboundCache.keepOneRule')
                            : t('outboundCache.removeRule', { index: i + 1 })
                        }
                        className="hover:bg-danger-soft hover:text-danger hover:[&_svg]:text-danger"
                      >
                        <Trash2 aria-hidden="true" />
                      </Button>
                    </div>
                  )
                })}
              </div>
            </div>
            <div className={`border-t-[0.5px] border-hairline px-[18px] py-2.5 text-[11px] leading-[1.5] text-ink-3 ${enabled ? 'opacity-50' : ''}`}>
              {t('outboundCache.formula')}
            </div>
          </div>
        </section>
      </div>
    </div>
  )
}
