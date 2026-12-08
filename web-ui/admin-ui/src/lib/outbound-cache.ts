// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 出站缓存模拟表单逻辑（与后端 src/cache/outbound.rs 的校验规则保持一致）
import type { OutboundCacheConfig, OutboundCacheRule } from '@/types/api'

/** 膨胀比例上限（%），与后端 MAX_INFLATION_PERCENT 一致 */
export const MAX_INFLATION_PERCENT = 10000
/** 权重上限，与后端 MAX_WEIGHT 一致 */
export const MAX_WEIGHT = 1000000
/** 规则条数上限，与后端 MAX_RULES 一致 */
export const MAX_RULES = 100

/** 表单草稿：所有输入框均为原始字符串，保存时再转换 */
export interface RuleDraft {
  /** 前端列表 key（不提交后端） */
  id: string
  readPercent: string
  writePercent: string
  /** 空字符串 = 跟随全局 */
  inflationPercent: string
  weight: string
}

export interface OutboundDraft {
  inflationPercent: string
  rules: RuleDraft[]
}

/** 字段错误码，对应 i18n key `outboundCache.err.<code>` */
export type FieldError = 'required' | 'int' | 'percentMax' | 'rangeOrder' | 'inflationMax' | 'weightMin' | 'weightMax'

export interface RuleErrors {
  readPercent?: FieldError
  writePercent?: FieldError
  inflationPercent?: FieldError
  weight?: FieldError
}

export interface DraftErrors {
  inflationPercent?: FieldError
  rules: RuleErrors[]
}

const INT_RE = /^\d+$/

/** 新增条目的初始值：读取 90%、相对写入 60%、膨胀跟随全局、权重 1 */
export function defaultRuleDraft(id: string): RuleDraft {
  return { id, readPercent: '90', writePercent: '60', inflationPercent: '', weight: '1' }
}

/** 校验百分比：整数（0~100）或 `a-b` 范围（a ≤ b ≤ 100） */
export function validatePercent(raw: string): FieldError | undefined {
  const s = raw.trim()
  if (s === '') return 'required'
  const parts = s.split('-')
  if (parts.length > 2) return 'int'
  const nums = parts.map((p) => p.trim())
  if (nums.some((p) => !INT_RE.test(p))) return 'int'
  const values = nums.map(Number)
  if (values.some((v) => v > 100)) return 'percentMax'
  if (values.length === 2 && values[0] > values[1]) return 'rangeOrder'
  return undefined
}

/** 校验膨胀比例；`optional` 为 true 时允许留空（跟随全局） */
export function validateInflation(raw: string, optional: boolean): FieldError | undefined {
  const s = raw.trim()
  if (s === '') return optional ? undefined : 'required'
  if (!INT_RE.test(s)) return 'int'
  if (Number(s) > MAX_INFLATION_PERCENT) return 'inflationMax'
  return undefined
}

/** 校验权重：整数，1 ~ MAX_WEIGHT */
export function validateWeight(raw: string): FieldError | undefined {
  const s = raw.trim()
  if (s === '') return 'required'
  if (!INT_RE.test(s)) return 'int'
  const n = Number(s)
  if (n < 1) return 'weightMin'
  if (n > MAX_WEIGHT) return 'weightMax'
  return undefined
}

export function validateDraft(draft: OutboundDraft): DraftErrors {
  return {
    inflationPercent: validateInflation(draft.inflationPercent, false),
    rules: draft.rules.map((r) => ({
      readPercent: validatePercent(r.readPercent),
      writePercent: validatePercent(r.writePercent),
      inflationPercent: validateInflation(r.inflationPercent, true),
      weight: validateWeight(r.weight),
    })),
  }
}

export function hasErrors(errors: DraftErrors): boolean {
  if (errors.inflationPercent) return true
  return errors.rules.some((r) => Object.values(r).some(Boolean))
}

/** 规范化百分比文本：去空白，`90-90` 收敛为 `90`（与后端序列化一致） */
function normalizePercent(raw: string): string {
  const parts = raw.split('-').map((p) => String(Number(p.trim())))
  return parts.length === 2 && parts[0] === parts[1] ? parts[0] : parts.join('-')
}

/** 草稿 → API 请求体（调用方须先确认无校验错误） */
export function draftToConfig(
  switches: Pick<OutboundCacheConfig, 'enabled' | 'zeroCacheOnNonStream'>,
  draft: OutboundDraft
): OutboundCacheConfig {
  return {
    enabled: switches.enabled,
    zeroCacheOnNonStream: switches.zeroCacheOnNonStream ?? false,
    inflationPercent: Number(draft.inflationPercent.trim()),
    rules: draft.rules.map<OutboundCacheRule>((r) => ({
      readPercent: normalizePercent(r.readPercent),
      writePercent: normalizePercent(r.writePercent),
      inflationPercent: r.inflationPercent.trim() === '' ? null : Number(r.inflationPercent.trim()),
      weight: Number(r.weight.trim()),
    })),
  }
}

/** API 响应 → 草稿 */
export function configToDraft(config: OutboundCacheConfig, makeId: () => string): OutboundDraft {
  return {
    inflationPercent: String(config.inflationPercent),
    rules: config.rules.map((r) => ({
      id: makeId(),
      readPercent: r.readPercent,
      writePercent: r.writePercent,
      inflationPercent: r.inflationPercent == null ? '' : String(r.inflationPercent),
      weight: String(r.weight),
    })),
  }
}

/** 草稿与已保存配置是否一致（忽略即时开关与前端 id） */
export function isDraftDirty(draft: OutboundDraft, saved: OutboundCacheConfig | undefined): boolean {
  if (!saved) return false
  if (hasErrors(validateDraft(draft))) return true
  const next = draftToConfig(saved, draft)
  return next.inflationPercent !== saved.inflationPercent || next.rules.length !== saved.rules.length ||
    next.rules.some((r, i) => {
      const other = saved.rules[i]
      return r.readPercent !== other.readPercent || r.writePercent !== other.writePercent ||
        r.inflationPercent !== other.inflationPercent || r.weight !== other.weight
    })
}

/**
 * 每条规则的触发概率（%，保留 1 位小数）；权重非法的条目返回 null，
 * 其余条目只按合法权重计算分母
 */
export function ruleProbabilities(rules: RuleDraft[]): (number | null)[] {
  const weights = rules.map((r) => (validateWeight(r.weight) ? null : Number(r.weight.trim())))
  const total = weights.reduce<number>((sum, w) => sum + (w ?? 0), 0)
  return weights.map((w) => (w == null || total <= 0 ? null : Math.round((w / total) * 1000) / 10))
}
