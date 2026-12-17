// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 缓存模拟页：管理多份出站缓存配置（每份 = 膨胀比例 + 同步零缓存 + 加权自定义规则），由 API Key 的缓存策略选用
import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { DatabaseZap, Layers, Plus, RefreshCw, Save, SlidersHorizontal, Trash2, Undo2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { confirmDialog } from '@/components/ui/confirm-dialog'
import { PageHead } from '@/components/page-head'
import { Row, Section, Sw, SET_C, SET_CAP, SET_CARD } from '@/components/settings-kit'
import {
  useCacheProfiles,
  useCreateCacheProfile,
  useDeleteCacheProfile,
  useUpdateCacheProfile,
  useSetProfileSwitch,
  useGlobalSyncZero,
  useSetGlobalSyncZero,
} from '@/hooks/use-credentials'
import { toast } from '@/lib/toast'
import { extractErrorMessage } from '@/lib/utils'
import { newId } from '@/lib/id'
import {
  MAX_PROFILES,
  MAX_PROFILE_NAME_CHARS,
  MAX_RULES,
  defaultRuleDraft,
  draftToInput,
  findDuplicateStructure,
  hasErrors,
  isDraftDirty,
  newProfileDraft,
  profileSummary,
  profileToDraft,
  ruleProbabilities,
  validateDraft,
  type FieldError,
  type OutboundDraft,
  type RuleDraft,
} from '@/lib/outbound-cache'
import type { CacheSwitch } from '@/api/credentials'
import type { CacheProfile } from '@/types/api'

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
/** 配置列表项（与对话历史侧栏同一套选中态：brand-soft 底 + 0.5px 品牌线） */
const PROFILE_ITEM =
  'block w-full rounded-[9px] px-3 py-2.5 text-left transition-all focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand'
const PROFILE_ITEM_ON = 'bg-brand-soft shadow-[inset_0_0_0_0.5px_var(--brand-line)]'
const PROFILE_ITEM_OFF = 'hover:bg-[color-mix(in_srgb,var(--brand-soft)_45%,transparent)]'
/** 新建配置在列表中的占位 ID（未保存，不提交后端） */
const NEW_ID = '__new__'

function GlobalSyncSection() {
  const { t } = useTranslation()
  const setting = useGlobalSyncZero()
  const update = useSetGlobalSyncZero()
  return (
    <div className="mb-5">
      <Section icon={SlidersHorizontal} title={t('outboundCache.siteSettings')}>
        <Row label={t('outboundCache.siteZero')} desc={t('outboundCache.siteZeroDesc')}>
          {setting.isError ? (
            <Button variant="outline" onClick={() => setting.refetch()}>{t('common.retry')}</Button>
          ) : (
            <Sw label={t('outboundCache.siteZero')} on={setting.data === true}
              disabled={setting.data === undefined || update.isPending}
              onToggle={() => update.mutate(!setting.data, {
                onSuccess: () => toast.success(t('outboundCache.saved')),
                onError: (e) => toast.error(extractErrorMessage(e)),
              })} />
          )}
        </Row>
      </Section>
    </div>
  )
}

export function CacheSimulationPage() {
  const { t } = useTranslation()
  const { data: profiles, isLoading, isError, refetch, isFetching } = useCacheProfiles()
  const { mutate: createProfile, isPending: isCreating } = useCreateCacheProfile()
  const { mutate: updateProfile, isPending: isUpdating } = useUpdateCacheProfile()
  const { mutate: removeProfile, isPending: isDeleting } = useDeleteCacheProfile()
  const { mutate: setSwitch, isPending: isSwitching } = useSetProfileSwitch()
  const isSaving = isCreating || isUpdating || isDeleting || isSwitching

  /** 当前选中的配置 ID；NEW_ID 表示正在新建；null 表示还未选（数据到达后默认选第一份） */
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [draft, setDraft] = useState<OutboundDraft | null>(null)
  // 用户修改前：服务端数据到达（含保存后 refetch）即同步到草稿
  const [touched, setTouched] = useState(false)

  const list = useMemo(() => profiles ?? [], [profiles])
  const isNew = selectedId === NEW_ID
  const saved = isNew ? undefined : list.find((p) => p.id === selectedId)

  // 默认选第一份；所选配置被删掉（或别处删除）时回落到第一份
  useEffect(() => {
    if (!profiles) return
    if (selectedId === NEW_ID) return
    if (selectedId && profiles.some((p) => p.id === selectedId)) return
    setSelectedId(profiles[0]?.id ?? null)
    setTouched(false)
  }, [profiles, selectedId])

  useEffect(() => {
    if (isNew || touched) return
    setDraft(saved ? profileToDraft(saved, newId) : null)
  }, [saved, isNew, touched])

  const takenNames = useMemo(() => list.filter((p) => p.id !== selectedId).map((p) => p.name), [list, selectedId])
  const errors = useMemo(() => (draft ? validateDraft(draft, takenNames) : null), [draft, takenNames])
  const invalid = !errors || hasErrors(errors)
  const dirty = !!draft && (isNew || isDraftDirty(draft, saved))
  const duplicate = useMemo(
    () => (draft && !invalid ? findDuplicateStructure(draft, list, isNew ? undefined : selectedId ?? undefined) : undefined),
    [draft, invalid, list, isNew, selectedId]
  )
  const probabilities = useMemo(() => ruleProbabilities(draft?.rules ?? []), [draft?.rules])
  const unavailable = !profiles || isLoading || isError || isSaving
  const atLimit = list.length >= MAX_PROFILES

  const errText = (e: FieldError | undefined) => (e ? t(`outboundCache.err.${e}`) : undefined)

  /** 有未保存修改时先确认，避免切换配置丢草稿 */
  const confirmLeave = async () => !dirty || (await confirmDialog(t('outboundCache.confirmLeave')))

  const select = async (id: string) => {
    if (isSaving || id === selectedId) return
    if (!(await confirmLeave())) return
    setSelectedId(id)
    setTouched(false)
  }

  const startNew = async () => {
    if (atLimit || !(await confirmLeave())) return
    setSelectedId(NEW_ID)
    setDraft(newProfileDraft(list, newId, t('outboundCache.newProfileName')))
    setTouched(true)
  }

  const update = (next: OutboundDraft) => {
    setTouched(true)
    setDraft(next)
  }
  const updateRule = (id: string, patch: Partial<RuleDraft>) =>
    draft && update({ ...draft, rules: draft.rules.map((r) => (r.id === id ? { ...r, ...patch } : r)) })
  const addRule = () => draft && update({ ...draft, rules: [...draft.rules, defaultRuleDraft(newId())] })
  const removeRule = (id: string) => draft && update({ ...draft, rules: draft.rules.filter((r) => r.id !== id) })

  const resetDraft = () => {
    if (isNew) {
      setSelectedId(list[0]?.id ?? null)
    } else if (saved) {
      setDraft(profileToDraft(saved, newId))
    }
    setTouched(false)
  }

  const toggleSwitch = (field: CacheSwitch) => {
    if (!draft || unavailable) return
    if (isNew) {
      update({ ...draft, [field]: !draft[field] })
    } else if (saved) {
      setSwitch({ id: saved.id, field, value: !saved[field] }, {
        onSuccess: (p) => {
          // Keep unrelated (even invalid) edits. Only the acknowledged switch is live.
          setDraft((d) => d && { ...d, simulateCache: p.simulateCache, zeroCacheOnNonStream: p.zeroCacheOnNonStream })
          toast.success(t('outboundCache.saved'))
        },
        onError: (e) => toast.error(extractErrorMessage(e)),
      })
    }
  }

  const submit = () => {
    if (!draft) return
    if (invalid) {
      toast.error(t('outboundCache.fixErrors'))
      return
    }
    if (duplicate) {
      toast.error(t('outboundCache.duplicateStructure', { name: duplicate.name }))
      return
    }
    const input = draftToInput(draft)
    const onError = (e: unknown) => toast.error(extractErrorMessage(e))
    if (isNew) {
      createProfile(input, {
        onSuccess: (created) => {
          toast.success(t('outboundCache.created'))
          setSelectedId(created.id)
          setTouched(false)
        },
        onError,
      })
    } else if (saved) {
      updateProfile(
        { id: saved.id, input },
        {
          onSuccess: () => {
            toast.success(t('outboundCache.saved'))
            setTouched(false)
          },
          onError,
        }
      )
    }
  }

  const remove = async (profile: CacheProfile) => {
    const message =
      profile.keyCount > 0
        ? t('outboundCache.confirmDeleteInUse', { name: profile.name, count: profile.keyCount })
        : t('outboundCache.confirmDelete', { name: profile.name })
    if (!(await confirmDialog(message))) return
    removeProfile(profile.id, {
      onSuccess: (d) => {
        toast.success(d.message)
        setSelectedId(null)
        setTouched(false)
      },
      onError: (e) => toast.error(extractErrorMessage(e)),
    })
  }

  const head = (
    <PageHead
      crumb={[t('dashboard.navSystem'), t('outboundCache.title')]}
      title={t('outboundCache.title')}
      note={t('outboundCache.headNote')}
      actions={
        draft && (
          <>
            {dirty && (
              <Button variant="ghost" disabled={isSaving} onClick={resetDraft}>
                <Undo2 aria-hidden="true" />
                {isNew ? t('outboundCache.discardNew') : t('outboundCache.discard')}
              </Button>
            )}
            <Button
              variant="outline"
              disabled={unavailable || !dirty || invalid || !!duplicate}
              onClick={submit}
              title={duplicate ? t('outboundCache.duplicateStructure', { name: duplicate.name }) : undefined}
            >
              {isSaving ? <RefreshCw className="animate-spin" aria-hidden="true" /> : <Save aria-hidden="true" />}
              {t('common.save')}
            </Button>
          </>
        )
      }
    />
  )

  const profileList = (
    <section className="min-w-0 xl:sticky xl:top-4 xl:self-start">
      <div className={`${SET_CAP} justify-between`}>
        <span className="flex items-center gap-2">
          <span className="grid size-5 shrink-0 place-items-center rounded-[5px] bg-surface-3/80 text-ink-2">
            <DatabaseZap className="size-3" aria-hidden="true" />
          </span>
          <span className="whitespace-nowrap">{t('outboundCache.capProfiles')}</span>
          {profiles && <span className="font-mono tabular-nums text-ink-3">{list.length}</span>}
        </span>
        <span className={SET_C}>
          <Button
            variant="outline"
            size="sm"
            disabled={unavailable || isNew || atLimit}
            onClick={startNew}
            title={atLimit ? t('outboundCache.maxProfiles', { count: MAX_PROFILES }) : undefined}
            className="normal-case tracking-normal"
          >
            <Plus aria-hidden="true" />
            {t('outboundCache.newProfile')}
          </Button>
        </span>
      </div>
      <div className={`${SET_CARD} p-1.5`}>
        {isError ? (
          <div className="flex flex-col items-center gap-2 px-3 py-6 text-center text-[12px] text-ink-3">
            {t('common.loadFailed')}
            <Button variant="ghost" size="sm" disabled={isFetching} onClick={() => refetch()}>
              <RefreshCw className={isFetching ? 'animate-spin' : undefined} aria-hidden="true" />
              {t('common.retry')}
            </Button>
          </div>
        ) : !profiles ? (
          <div className="grid place-items-center py-6 text-ink-3">
            <RefreshCw className="size-4 animate-spin" aria-hidden="true" />
          </div>
        ) : (
          <ul className="grid grid-cols-1 gap-0.5 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-1" aria-label={t('outboundCache.capProfiles')}>
            {list.map((p) => {
              const active = p.id === selectedId
              const sum = profileSummary(p)
              return (
                <li key={p.id}>
                  <button
                    type="button"
                    aria-current={active || undefined}
                    onClick={() => void select(p.id)}
                    className={`${PROFILE_ITEM} ${active ? PROFILE_ITEM_ON : PROFILE_ITEM_OFF}`}
                  >
                    <div className={`truncate text-[12.5px] ${active ? 'font-semibold text-ink' : 'font-medium text-ink-2'}`} title={p.name}>
                      {p.name}
                    </div>
                    <div className="mt-0.5 truncate font-mono text-[10.5px] tabular-nums text-ink-3">
                      {t('outboundCache.summary', { rules: p.rules.length, read: sum.read, write: sum.write })}
                    </div>
                    <div className={`mt-0.5 text-[10.5px] ${p.keyCount > 0 ? 'text-brand' : 'text-ink-3'}`}>
                      {p.keyCount > 0 ? t('outboundCache.keyCount', { count: p.keyCount }) : t('outboundCache.keyCountZero')}
                    </div>
                  </button>
                </li>
              )
            })}
            {isNew && draft && (
              <li>
                <div aria-current="true" className={`${PROFILE_ITEM} ${PROFILE_ITEM_ON}`}>
                  <div className="flex items-center gap-1.5">
                    <span className="truncate text-[12.5px] font-semibold text-ink">{draft.name.trim() || t('outboundCache.newProfile')}</span>
                    <span className="shrink-0 rounded-[5px] bg-warn-soft px-1.5 text-[10px] font-semibold leading-[16px] text-warn">
                      {t('outboundCache.unsavedBadge')}
                    </span>
                  </div>
                </div>
              </li>
            )}
            {list.length === 0 && !isNew && (
              <li className="col-span-full px-3 py-5 text-center">
                <div className="text-[12.5px] font-semibold text-ink-2">{t('outboundCache.emptyTitle')}</div>
                <p className="mt-1 text-[11.5px] leading-[1.5] text-ink-3">{t('outboundCache.emptyDesc')}</p>
                <Button size="sm" className="mt-3" disabled={unavailable} onClick={startNew}>
                  <Plus aria-hidden="true" />
                  {t('outboundCache.newProfile')}
                </Button>
              </li>
            )}
          </ul>
        )}
      </div>
    </section>
  )

  if (!draft || !errors) {
    return (
      <div>
        {head}
        <GlobalSyncSection />
        <div className="grid gap-5 pb-[26px] xl:grid-cols-[256px_minmax(0,1fr)]">{profileList}</div>
      </div>
    )
  }

  const locked = isSaving

  return (
    <div>
      {head}
      <GlobalSyncSection />
      <div className="grid gap-5 pb-[26px] xl:grid-cols-[256px_minmax(0,1fr)]">
        {profileList}

        <div className="flex min-w-0 flex-col gap-5">
          <Section icon={SlidersHorizontal} title={t('outboundCache.capGlobal')}>
            <Row label={t('outboundCache.name')} desc={t('outboundCache.nameDesc')}>
              <div className={`w-[220px] ${errors.name ? FIELD_INVALID : ''}`}>
                <Input
                  aria-label={t('outboundCache.name')}
                  aria-invalid={!!errors.name}
                  maxLength={MAX_PROFILE_NAME_CHARS}
                  disabled={locked}
                  value={draft.name}
                  onChange={(e) => update({ ...draft, name: e.target.value })}
                />
                {errors.name && <p className={FIELD_ERR}>{errText(errors.name)}</p>}
              </div>
            </Row>
            <Row label={t('outboundCache.inflation')} desc={t('outboundCache.inflationDesc')}>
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
            <Row label={t('outboundCache.simulate')} desc={t(isNew ? 'outboundCache.simulateDraftDesc' : 'outboundCache.simulateDesc')}>
              <Sw label={t('outboundCache.simulate')} on={saved?.simulateCache ?? draft.simulateCache} disabled={locked}
                onToggle={() => toggleSwitch('simulateCache')} />
            </Row>
            <Row label={t('outboundCache.zeroCacheOnNonStream')} desc={t(isNew ? 'outboundCache.zeroDraftDesc' : 'outboundCache.zeroCacheOnNonStreamDesc')}>
              <Sw
                label={t('outboundCache.zeroCacheOnNonStream')}
                on={saved?.zeroCacheOnNonStream ?? draft.zeroCacheOnNonStream}
                disabled={locked}
                onToggle={() => toggleSwitch('zeroCacheOnNonStream')}
              />
            </Row>
          </Section>

          <section>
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
              <div className="px-[18px] pb-1 pt-3.5 text-[11.5px] leading-[1.5] text-ink-3">{t('outboundCache.rulesDesc')}</div>
              <div className="overflow-x-auto overscroll-x-contain">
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
                      <div key={rule.id} role="row" className={`${RULE_GRID} border-b-[0.5px] border-hairline py-3 last:border-b-0`}>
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
                          title={draft.rules.length <= 1 ? t('outboundCache.keepOneRule') : t('outboundCache.removeRule', { index: i + 1 })}
                          className="hover:bg-danger-soft hover:text-danger hover:[&_svg]:text-danger"
                        >
                          <Trash2 aria-hidden="true" />
                        </Button>
                      </div>
                    )
                  })}
                </div>
              </div>
              {duplicate && (
                <div role="alert" className="border-t-[0.5px] border-hairline bg-warn-soft px-[18px] py-2.5 text-[11.5px] text-warn">
                  {t('outboundCache.duplicateStructure', { name: duplicate.name })}
                </div>
              )}
              <div className="border-t-[0.5px] border-hairline px-[18px] py-2.5 text-[11px] leading-[1.5] text-ink-3">
                {t('outboundCache.formula')}
              </div>
            </div>
          </section>

          {saved && (
            <div className="flex justify-end">
              <Button variant="destructive" disabled={unavailable} onClick={() => void remove(saved)}>
                <Trash2 aria-hidden="true" />
                {t('outboundCache.deleteProfile')}
              </Button>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}
