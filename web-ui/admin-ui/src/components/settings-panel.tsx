// Copyright (c) 2026 Harllan He. Licensed under MIT.
import { useState } from 'react'
import { toast } from '@/lib/toast'
import { useTranslation } from 'react-i18next'
import { Bug, Cpu, Download, FileText, History, Info, Monitor, Pencil, Palette, Server, ShieldCheck } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { PageHead } from '@/components/page-head'
import { DumpFilesDialog } from '@/components/dump-files-dialog'
import { FIELD_S, Row, Section, Seg, Sw } from '@/components/settings-kit'
import {
  useLoadBalancingMode, useSetLoadBalancingMode,
  useSuggestionMode, useSetSuggestionMode,
  useClientTokenPassthrough, useSetClientTokenPassthrough,
  useThinkingAsText, useSetThinkingAsText,
  useThinkingCollapse, useSetThinkingCollapse,
  useShowSessionCredits, useSetShowSessionCredits,
  useRedact, useSetRedact,
  useCliProtocol, useSetCliProtocol,
  useDumpKiroBody, useSetDumpKiroBody,
  useDebugLogs, useSetDebugLogs,
  useRuntimeConfig, useSetRuntimeConfig,
  useAuthKeys, useSetAuthKeys,
} from '@/hooks/use-credentials'
import { useCodexEnabled, useSetCodexEnabled } from '@/hooks/use-codex'
import { extractErrorMessage } from '@/lib/utils'
import { useWindowScrolled } from '@/hooks/use-window-scrolled'
import { LANG_STORAGE_KEY } from '@/i18n'

/** 管理密码掩码：固定 12 位，不随真实长度变化以免泄露长度信息 */
const PSW_MASK = '∗'.repeat(12)

interface SettingsPanelProps {
  onOpenPrompts: () => void
  onOpenThemeSettings: () => void
  onOpenChangelog: () => void
}

export function SettingsPanel({
  onOpenPrompts,
  onOpenThemeSettings,
  onOpenChangelog,
}: SettingsPanelProps) {
  const { t, i18n } = useTranslation()
  // 吸顶页头用：滚动离顶后切换极光实底，防止正文内容透字（与更新日志页同款）
  const scrolled = useWindowScrolled()
  const { data: loadBalancingData, isLoading: isLoadingMode } = useLoadBalancingMode()
  const { mutate: setLoadBalancingMode, isPending: isSettingMode } = useSetLoadBalancingMode()
  const { data: suggestionModeData, isError: suggestionModeError, isLoading: isLoadingSuggestionMode } = useSuggestionMode()
  const { mutate: setSuggestionMode, isPending: isSettingSuggestionMode } = useSetSuggestionMode()
  const { data: tokenPassthroughData, isError: tokenPassthroughError, isLoading: isLoadingTokenPassthrough } = useClientTokenPassthrough()
  const { mutate: setTokenPassthrough, isPending: isSettingTokenPassthrough } = useSetClientTokenPassthrough()
  const { data: thinkingAsTextData, isError: thinkingAsTextError, isLoading: isLoadingThinkingAsText } = useThinkingAsText()
  const { mutate: setThinkingAsText, isPending: isSettingThinkingAsText } = useSetThinkingAsText()
  const { data: thinkingCollapseData, isError: thinkingCollapseError, isLoading: isLoadingThinkingCollapse } = useThinkingCollapse()
  const { mutate: setThinkingCollapse, isPending: isSettingThinkingCollapse } = useSetThinkingCollapse()
  const { data: showSessionCreditsData, isError: showSessionCreditsError, isLoading: isLoadingShowSessionCredits } = useShowSessionCredits()
  const { mutate: setShowSessionCredits, isPending: isSettingShowSessionCredits } = useSetShowSessionCredits()
  const { data: redactSecretsData, isError: redactSecretsError, isLoading: isLoadingRedactSecrets } = useRedact('secrets')
  const { mutate: setRedactSecrets, isPending: isSettingRedactSecrets } = useSetRedact('secrets')
  const { data: redactPersonalData, isError: redactPersonalError, isLoading: isLoadingRedactPersonal } = useRedact('personal')
  const { mutate: setRedactPersonal, isPending: isSettingRedactPersonal } = useSetRedact('personal')
  const { data: cliProtocolData, isError: cliProtocolError, isLoading: isLoadingCliProtocol } = useCliProtocol()
  const { mutate: setCliProtocolMut, isPending: isSettingCliProtocol } = useSetCliProtocol()
  const { data: dumpKiroBodyData, isError: dumpKiroBodyError, isLoading: isLoadingDumpKiroBody } = useDumpKiroBody()
  const { mutate: setDumpKiroBody, isPending: isSettingDumpKiroBody } = useSetDumpKiroBody()
  const { data: debugLogsData, isError: debugLogsError, isLoading: isLoadingDebugLogs } = useDebugLogs()
  const { mutate: setDebugLogsMut, isPending: isSettingDebugLogs } = useSetDebugLogs()
  const { data: codexEnabledData, isError: codexEnabledError, isLoading: isLoadingCodexEnabled } = useCodexEnabled()
  const { mutate: setCodexEnabledMut, isPending: isSettingCodexEnabled } = useSetCodexEnabled()
  const { data: authKeysData, isLoading: isLoadingAuthKeys } = useAuthKeys()
  const { mutate: setAuthKeysMut, isPending: isSettingAuthKeys } = useSetAuthKeys()
  const [adminPswDraft, setAdminPswDraft] = useState('')
  const [editingAdminPsw, setEditingAdminPsw] = useState(false)
  const { data: runtimeConfigData, isError: isRuntimeConfigError, isLoading: isLoadingRuntimeConfig } = useRuntimeConfig()
  const { mutate: setRuntimeConfigMut, isPending: isSettingRuntimeConfig } = useSetRuntimeConfig()
  const [runtimeDraft, setRuntimeDraft] = useState<{ chunkLines: string; port: string; proxyUrl: string }>({
    chunkLines: '',
    port: '',
    proxyUrl: '',
  })
  const [editingRuntime, setEditingRuntime] = useState<'chunkLines' | 'port' | 'proxyUrl' | null>(null)
  // dump 文件浏览弹窗开关；弹窗关闭时列表查询不下发请求
  const [dumpFilesOpen, setDumpFilesOpen] = useState(false)

  const lang = i18n.language === 'en' ? 'en' : 'zh'

  const changeLanguage = (next: 'zh' | 'en') => {
    i18n.changeLanguage(next)
    localStorage.setItem(LANG_STORAGE_KEY, next)
  }

  const changeMode = (next: 'priority' | 'balanced') => {
    setLoadBalancingMode(next, {
      onSuccess: () =>
        toast.success(
          t('settings.switchedTo', {
            mode: next === 'priority' ? t('settings.priorityMode') : t('settings.balancedMode'),
          })
        ),
      onError: (e) => toast.error(extractErrorMessage(e)),
    })
  }

  const saveAdminPsw = () => {
    setAuthKeysMut(
      { adminPsw: adminPswDraft.trim() },
      {
        onSuccess: () => {
          toast.success(t('settings.adminPasswordUpdated'))
          setEditingAdminPsw(false)
          setAdminPswDraft('')
        },
        onError: (e) => toast.error(extractErrorMessage(e)),
      }
    )
  }

  const saveRuntimeField = (field: 'chunkLines' | 'port' | 'proxyUrl') => {
    const payload: {
      writeChunkingMaxLines?: number
      port?: number
      proxyUrl?: string
    } = {}
    if (field === 'chunkLines') payload.writeChunkingMaxLines = Number(runtimeDraft.chunkLines)
    else if (field === 'port') payload.port = Number(runtimeDraft.port)
    else payload.proxyUrl = runtimeDraft.proxyUrl.trim()

    setRuntimeConfigMut(payload, {
      onSuccess: (d) => {
        toast.success(d.message)
        setEditingRuntime(null)
      },
      onError: (e) => toast.error(extractErrorMessage(e)),
    })
  }

  const startEditRuntime = (field: 'chunkLines' | 'port' | 'proxyUrl') => {
    if (field === 'chunkLines') setRuntimeDraft((d) => ({ ...d, chunkLines: String(runtimeConfigData?.writeChunkingMaxLines ?? '') }))
    else if (field === 'port') setRuntimeDraft((d) => ({ ...d, port: String(runtimeConfigData?.port ?? '') }))
    else setRuntimeDraft((d) => ({ ...d, proxyUrl: runtimeConfigData?.proxyUrl ?? '' }))
    setEditingRuntime(field)
  }

  const cancelEditRuntime = () => {
    setEditingRuntime(null)
    setRuntimeDraft({ chunkLines: '', port: '', proxyUrl: '' })
  }

  const runtimeCanSave = (field: 'chunkLines' | 'port' | 'proxyUrl') => {
    if (field === 'chunkLines') {
      // 与后端 Option<u32> 对齐：非负整数且 ≤ 4294967295（0 = 不追加约束）
      return /^\d+$/.test(runtimeDraft.chunkLines) && Number(runtimeDraft.chunkLines) <= 4294967295
    }
    if (field === 'port') {
      return /^\d+$/.test(runtimeDraft.port) && Number(runtimeDraft.port) >= 1 && Number(runtimeDraft.port) <= 65535
    }
    return true
  }

  /** 运行时配置行共用的编辑态控件（Input + 保存/取消按钮） */
  const runtimeEditor = (
    field: 'chunkLines' | 'port' | 'proxyUrl',
    value: string,
    onChange: (v: string) => void,
    inputType: 'text' | 'number',
    canSave: boolean
  ) => (
    <>
      <Input
        type={inputType}
        aria-label={t(
          field === 'chunkLines'
            ? 'settings.writeChunkingMaxLines'
            : field === 'port'
              ? 'settings.port'
              : 'settings.proxyUrl'
        )}
        autoFocus
        disabled={isSettingRuntimeConfig}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        // 数值类（chunkLines/port）用短输入框，URL 类（proxyUrl）保留宽输入框
        className={field === 'proxyUrl' ? 'w-[290px]' : 'w-[110px]'}
      />
      <Button size="sm" disabled={!canSave || isSettingRuntimeConfig} onClick={() => saveRuntimeField(field)}>
        {t('common.save')}
      </Button>
      <Button variant="ghost" size="sm" disabled={isSettingRuntimeConfig} onClick={cancelEditRuntime}>
        {t('common.cancel')}
      </Button>
    </>
  )

  return (
    <div>
      {/* 吸顶页头：与更新日志页 / 使用文档页同款（sticky + 滚动后切换极光实底防正文透字）；
          负边距抵消 <main> 的 px-9 py-7，让吸顶背景铺满内容区 */}
      <div
        data-scrolled={scrolled ? '' : undefined}
        className="sticky top-0 max-md:top-12 z-20 -mx-9 max-md:-mx-3.5 -mt-7 max-md:mt-0 bg-sticky-canvas px-9 max-md:px-3.5 pb-3 pt-7 max-md:pt-3"
      >
        <PageHead
          crumb={[t('dashboard.navSystem'), t('settings.title')]}
          title={t('settings.title')}
          note={t('settings.headNote')}
        />
      </div>

      <div className="flex flex-col gap-5 pb-[26px]">
        <Section icon={Server} title={t('settings.capService')}>
          <Row label={t('settings.loadBalancingMode')} desc={t('settings.selectStrategyDesc')}>
            <Seg
              groupLabel={t('settings.loadBalancingMode')}
              value={loadBalancingData?.mode}
              options={[
                { value: 'priority' as const, label: t('settings.priorityMode') },
                { value: 'balanced' as const, label: t('settings.balancedMode') },
              ]}
              onSelect={changeMode}
              disabled={isLoadingMode || isSettingMode}
            />
          </Row>
          <Row label={t('prompts.title')} desc={t('prompts.desc')}>
            <Button type="button" variant="ghost" onClick={onOpenPrompts}>
              <FileText aria-hidden="true" />
              {t('prompts.manage')}
            </Button>
          </Row>
          <Row label={t('settings.suggestionMode')} desc={suggestionModeError ? t('common.loadFailed') : t('settings.suggestionModeDesc')}>
            <Sw
              label={t('settings.suggestionMode')}
              on={!!suggestionModeData?.enabled}
              disabled={suggestionModeError || isLoadingSuggestionMode || isSettingSuggestionMode}
              onToggle={() =>
                setSuggestionMode(!suggestionModeData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.cliProtocol')} desc={cliProtocolError ? t('common.loadFailed') : t('settings.cliProtocolDesc')}>
            <Sw
              label={t('settings.cliProtocol')}
              on={!!cliProtocolData?.enabled}
              disabled={cliProtocolError || isLoadingCliProtocol || cliProtocolData === undefined || isSettingCliProtocol}
              onToggle={() => {
                if (cliProtocolData === undefined) return
                setCliProtocolMut(!cliProtocolData.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }}
            />
          </Row>
          <Row label={t('settings.clientTokenPassthrough')} desc={tokenPassthroughError ? t('common.loadFailed') : t('settings.clientTokenPassthroughDesc')}>
            <Sw
              label={t('settings.clientTokenPassthrough')}
              on={!!tokenPassthroughData?.enabled}
              disabled={tokenPassthroughError || isLoadingTokenPassthrough || isSettingTokenPassthrough}
              onToggle={() =>
                setTokenPassthrough(!tokenPassthroughData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.thinkingAsText')} desc={thinkingAsTextError ? t('common.loadFailed') : t('settings.thinkingAsTextDesc')}>
            <Sw
              label={t('settings.thinkingAsText')}
              on={!!thinkingAsTextData?.enabled}
              disabled={thinkingAsTextError || isLoadingThinkingAsText || isSettingThinkingAsText}
              onToggle={() =>
                setThinkingAsText(!thinkingAsTextData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          {/* 折叠依赖「思考内容文本化」：后者关闭时整行置灰且不可点击（已存的折叠值保留，不改写） */}
          <Row
            label={t('settings.thinkingCollapse')}
            desc={thinkingCollapseError ? t('common.loadFailed') : t('settings.thinkingCollapseDesc')}
            disabled={!thinkingAsTextData?.enabled}
          >
            <Sw
              label={t('settings.thinkingCollapse')}
              on={!!thinkingCollapseData?.enabled}
              disabled={
                !thinkingAsTextData?.enabled ||
                thinkingCollapseError ||
                isLoadingThinkingCollapse ||
                isSettingThinkingCollapse
              }
              onToggle={() =>
                setThinkingCollapse(!thinkingCollapseData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.showSessionCredits')} desc={showSessionCreditsError ? t('common.loadFailed') : t('settings.showSessionCreditsDesc')}>
            <Sw
              label={t('settings.showSessionCredits')}
              on={!!showSessionCreditsData?.enabled}
              disabled={showSessionCreditsError || isLoadingShowSessionCredits || isSettingShowSessionCredits}
              onToggle={() =>
                setShowSessionCredits(!showSessionCreditsData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.redactSecrets')} desc={redactSecretsError ? t('common.loadFailed') : t('settings.redactSecretsDesc')}>
            <Sw
              label={t('settings.redactSecrets')}
              on={!!redactSecretsData?.enabled}
              disabled={redactSecretsError || isLoadingRedactSecrets || isSettingRedactSecrets}
              onToggle={() =>
                setRedactSecrets(!redactSecretsData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.redactPersonal')} desc={redactPersonalError ? t('common.loadFailed') : t('settings.redactPersonalDesc')}>
            <Sw
              label={t('settings.redactPersonal')}
              on={!!redactPersonalData?.enabled}
              disabled={redactPersonalError || isLoadingRedactPersonal || isSettingRedactPersonal}
              onToggle={() =>
                setRedactPersonal(!redactPersonalData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.writeChunkingMaxLines')} desc={t('settings.writeChunkingMaxLinesDesc')}>
            {editingRuntime === 'chunkLines' ? (
              runtimeEditor(
                'chunkLines',
                runtimeDraft.chunkLines,
                (v) => setRuntimeDraft((d) => ({ ...d, chunkLines: v })),
                'number',
                runtimeCanSave('chunkLines')
              )
            ) : (
              <>
                <div className={FIELD_S}>{isLoadingRuntimeConfig ? t('common.loading') : (runtimeConfigData?.writeChunkingMaxLines ?? '—')}</div>
                <Button variant="ghost" size="sm" disabled={isLoadingRuntimeConfig || isRuntimeConfigError || isSettingRuntimeConfig} onClick={() => startEditRuntime('chunkLines')}>
                  <Pencil />
                  {t('common.edit')}
                </Button>
              </>
            )}
          </Row>
          <Row label={t('settings.port')} desc={t('settings.portDesc')}>
            {editingRuntime === 'port' ? (
              runtimeEditor(
                'port',
                runtimeDraft.port,
                (v) => setRuntimeDraft((d) => ({ ...d, port: v })),
                'number',
                runtimeCanSave('port')
              )
            ) : (
              <>
                <div className={FIELD_S}>{isLoadingRuntimeConfig ? t('common.loading') : (runtimeConfigData?.port ?? '—')}</div>
                <Button variant="ghost" size="sm" disabled={isLoadingRuntimeConfig || isRuntimeConfigError || isSettingRuntimeConfig} onClick={() => startEditRuntime('port')}>
                  <Pencil />
                  {t('common.edit')}
                </Button>
              </>
            )}
          </Row>
          <Row label={t('settings.proxyUrl')} desc={t('settings.proxyUrlDesc')}>
            {editingRuntime === 'proxyUrl' ? (
              runtimeEditor(
                'proxyUrl',
                runtimeDraft.proxyUrl,
                (v) => setRuntimeDraft((d) => ({ ...d, proxyUrl: v })),
                'text',
                true
              )
            ) : (
              <>
                <div className={`${FIELD_S} max-w-[280px] truncate`}>
                  {isLoadingRuntimeConfig ? t('common.loading') : runtimeConfigData?.proxyUrl || '—'}
                </div>
                <Button variant="ghost" size="sm" disabled={isLoadingRuntimeConfig || isRuntimeConfigError || isSettingRuntimeConfig} onClick={() => startEditRuntime('proxyUrl')}>
                  <Pencil />
                  {t('common.edit')}
                </Button>
              </>
            )}
          </Row>
          <div className="px-4 py-2 text-[11px] text-ink-3">{t('settings.runtimeConfigSaveHint')}</div>
        </Section>

        <Section icon={ShieldCheck} title={t('settings.capSecurity')}>
          <Row label={t('settings.adminPassword')} desc={t('settings.adminPasswordHint')}>
            {editingAdminPsw ? (
              <>
                <Input
                  type="text"
                  autoFocus
                  placeholder={t('settings.adminPasswordPlaceholder')}
                  value={adminPswDraft}
                  onChange={(e) => setAdminPswDraft(e.target.value)}
                  className="w-[290px]"
                />
                <Button size="sm" disabled={!adminPswDraft.trim() || isSettingAuthKeys} onClick={saveAdminPsw}>
                  {t('common.save')}
                </Button>
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    setEditingAdminPsw(false)
                    setAdminPswDraft('')
                  }}
                >
                  {t('common.cancel')}
                </Button>
              </>
            ) : (
              <>
                <div className={FIELD_S}>
                  {isLoadingAuthKeys ? t('common.loading') : authKeysData?.adminPsw ? PSW_MASK : '—'}
                </div>
                <Button
                  variant="ghost"
                  size="sm"
                  disabled={isLoadingAuthKeys}
                  onClick={() => {
                    setAdminPswDraft('')
                    setEditingAdminPsw(true)
                  }}
                >
                  <Pencil />
                  {t('common.edit')}
                </Button>
              </>
            )}
          </Row>
        </Section>

        <Section icon={Monitor} title={t('settings.capUi')}>
          <Row label={t('settings.language')} desc={t('settings.languageDesc')}>
            <Seg
              groupLabel={t('settings.language')}
              value={lang}
              options={[
                { value: 'zh' as const, label: t('settings.languageZh') },
                { value: 'en' as const, label: t('settings.languageEn') },
              ]}
              onSelect={changeLanguage}
            />
          </Row>
          <Row label={t('settings.theme')} desc={t('settings.themeDesc')}>
            <Button type="button" variant="ghost" onClick={onOpenThemeSettings}>
              <Palette aria-hidden="true" />
              {t('dashboard.navTheme')}
            </Button>
          </Row>
        </Section>

        <Section icon={Cpu} title={t('settings.capOther')}>
          <Row label={t('settings.codexEnabled')} desc={codexEnabledError ? t('common.loadFailed') : t('settings.codexEnabledDesc')}>
            <Sw
              label={t('settings.codexEnabled')}
              on={!!codexEnabledData?.enabled}
              disabled={codexEnabledError || isLoadingCodexEnabled || isSettingCodexEnabled}
              onToggle={() =>
                setCodexEnabledMut(!codexEnabledData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
        </Section>

        <Section icon={Bug} title={t('settings.capDebug')}>
          <Row label={t('settings.dumpKiroBody')} desc={dumpKiroBodyError ? t('common.loadFailed') : t('settings.dumpKiroBodyDesc')}>
            {/* 不随开关置灰：开关读取失败（dumpKiroBodyError）时落盘历史仍可下载 */}
            <Button
              type="button"
              variant="outline"
              aria-label={t('settings.downloadDumpFiles')}
              onClick={() => setDumpFilesOpen(true)}
            >
              <Download aria-hidden="true" />
              <span className="hidden sm:inline">{t('settings.downloadDumpFiles')}</span>
            </Button>
            <Sw
              label={t('settings.dumpKiroBody')}
              on={!!dumpKiroBodyData?.enabled}
              disabled={dumpKiroBodyError || isLoadingDumpKiroBody || isSettingDumpKiroBody}
              onToggle={() =>
                setDumpKiroBody(!dumpKiroBodyData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
          <Row label={t('settings.debugLogs')} desc={debugLogsError ? t('common.loadFailed') : t('settings.debugLogsDesc')}>
            <Sw
              label={t('settings.debugLogs')}
              on={!!debugLogsData?.enabled}
              disabled={debugLogsError || isLoadingDebugLogs || isSettingDebugLogs}
              onToggle={() =>
                setDebugLogsMut(!debugLogsData?.enabled, {
                  onSuccess: (d) => toast.success(d.message),
                  onError: (e) => toast.error(extractErrorMessage(e)),
                })
              }
            />
          </Row>
        </Section>

        <Section icon={Info} title={t('settings.capAbout')}>
          <Row label={t('settings.changelog')} desc={t('settings.changelogDesc')}>
            <Button type="button" variant="ghost" onClick={onOpenChangelog}>
              <History aria-hidden="true" />
              {t('settings.openChangelog')}
            </Button>
          </Row>
        </Section>
      </div>

      <DumpFilesDialog open={dumpFilesOpen} onOpenChange={setDumpFilesOpen} />
    </div>
  )
}
