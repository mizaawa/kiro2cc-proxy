// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 出站缓存模拟表单逻辑（与后端 src/cache/outbound.rs 的校验规则保持一致）
import type { CacheProfile, CacheProfileInput, OutboundCacheRule } from '@/types/api'

/** 膨胀比例上限（%），与后端 MAX_INFLATION_PERCENT 一致 */
export const MAX_INFLATION_PERCENT = 10000
/** 权重上限，与后端 MAX_WEIGHT 一致 */
export const MAX_WEIGHT = 1000000
/** 规则条数上限，与后端 MAX_RULES 一致 */
export const MAX_RULES = 100
/** 配置份数上限，与后端 MAX_PROFILES 一致 */
export const MAX_PROFILES = 50
/** 配置名称最大字符数，与后端 MAX_PROFILE_NAME_CHARS 一致 */
export const MAX_PROFILE_NAME_CHARS = 32
/** 保留名称（不区分大小写）：API Key 缓存策略里「透传」是固定选项 */
const RESERVED_NAMES = ['透传', 'passthrough']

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
  name: string
  simulateCache: boolean
  zeroCacheOnNonStream: boolean
  inflationPercent: string
  rules: RuleDraft[]
}

/** 字段错误码，对应 i18n key `outboundCache.err.<code>` */
export type FieldError =
  | 'required'
  | 'int'
  | 'percentMax'
  | 'rangeOrder'
  | 'inflationMax'
  | 'weightMin'
  | 'weightMax'
  | 'nameRequired'
  | 'nameTooLong'
  | 'nameReserved'
  | 'nameTaken'

export interface RuleErrors {
  readPercent?: FieldError
  writePercent?: FieldError
  inflationPercent?: FieldError
  weight?: FieldError
}

export interface DraftErrors {
  name?: FieldError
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

/** 校验配置名称；`takenNames` 为其他配置的名称（不含正在编辑的这份） */
export function validateName(raw: string, takenNames: string[] = []): FieldError | undefined {
  const name = raw.trim()
  if (name === '') return 'nameRequired'
  if ([...name].length > MAX_PROFILE_NAME_CHARS) return 'nameTooLong'
  const lower = name.toLowerCase()
  if (RESERVED_NAMES.includes(lower)) return 'nameReserved'
  if (takenNames.some((n) => n.trim().toLowerCase() === lower)) return 'nameTaken'
  return undefined
}

export function validateDraft(draft: OutboundDraft, takenNames: string[] = []): DraftErrors {
  return {
    name: validateName(draft.name, takenNames),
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
  if (errors.name || errors.inflationPercent) return true
  return errors.rules.some((r) => Object.values(r).some(Boolean))
}

/** 规范化百分比文本：去空白，`90-90` 收敛为 `90`（与后端序列化一致） */
function normalizePercent(raw: string): string {
  const parts = raw.split('-').map((p) => String(Number(p.trim())))
  return parts.length === 2 && parts[0] === parts[1] ? parts[0] : parts.join('-')
}

/** 草稿 → API 请求体（调用方须先确认无校验错误） */
export function draftToInput(draft: OutboundDraft): CacheProfileInput {
  return {
    name: draft.name.trim(),
    simulateCache: draft.simulateCache ?? true,
    zeroCacheOnNonStream: draft.zeroCacheOnNonStream,
    inflationPercent: Number(draft.inflationPercent.trim()),
    rules: draft.rules.map<OutboundCacheRule>((r) => ({
      readPercent: normalizePercent(r.readPercent),
      writePercent: normalizePercent(r.writePercent),
      inflationPercent: r.inflationPercent.trim() === '' ? null : Number(r.inflationPercent.trim()),
      weight: Number(r.weight.trim()),
    })),
  }
}

/** 已保存的配置 → 草稿 */
export function profileToDraft(profile: CacheProfileInput, makeId: () => string): OutboundDraft {
  return {
    name: profile.name,
    simulateCache: profile.simulateCache ?? true,
    zeroCacheOnNonStream: profile.zeroCacheOnNonStream,
    inflationPercent: String(profile.inflationPercent),
    rules: profile.rules.map((r) => ({
      id: makeId(),
      readPercent: r.readPercent,
      writePercent: r.writePercent,
      inflationPercent: r.inflationPercent == null ? '' : String(r.inflationPercent),
      weight: String(r.weight),
    })),
  }
}

/** 新建配置的初始草稿：名称按「配置 N」顺延到第一个未占用的编号 */
export function newProfileDraft(
  existing: Pick<CacheProfile, 'name'>[],
  makeId: () => string,
  namePrefix: string
): OutboundDraft {
  const taken = new Set(existing.map((p) => p.name.trim().toLowerCase()))
  let n = existing.length + 1
  while (taken.has(`${namePrefix} ${n}`.toLowerCase())) n += 1
  return {
    name: `${namePrefix} ${n}`,
    simulateCache: true,
    zeroCacheOnNonStream: false,
    inflationPercent: '100',
    rules: [defaultRuleDraft(makeId())],
  }
}

/** 草稿与已保存配置是否一致（忽略前端 id）；`saved` 为 undefined 表示尚未保存的新配置 */
export function isDraftDirty(draft: OutboundDraft, saved: CacheProfileInput | undefined): boolean {
  if (!saved) return true
  if (hasErrors(validateDraft(draft))) return true
  const next = draftToInput(draft)
  return next.name !== saved.name || next.simulateCache !== (saved.simulateCache ?? true) || next.zeroCacheOnNonStream !== saved.zeroCacheOnNonStream ||
    next.inflationPercent !== saved.inflationPercent || next.rules.length !== saved.rules.length ||
    next.rules.some((r, i) => {
      const other = saved.rules[i]
      return r.readPercent !== other.readPercent || r.writePercent !== other.writePercent ||
        r.inflationPercent !== other.inflationPercent || r.weight !== other.weight
    })
}

/** 缓存结构指纹：规则排序后比较，膨胀留空按配置膨胀折算（与后端 same_structure 一致） */
function structureKey(input: CacheProfileInput): string {
  const range = (v: string) => {
    const [a, b = a] = v.split('-')
    return `${Number(a)}-${Number(b)}`
  }
  const rules = input.rules
    .map((r) => [range(r.readPercent), range(r.writePercent), r.inflationPercent ?? input.inflationPercent, r.weight].join('/'))
    .sort()
  return `${input.simulateCache === false ? 0 : 1}|${input.zeroCacheOnNonStream ? 1 : 0}|${rules.join(',')}`
}

/** 找出与草稿缓存结构完全相同的其他配置（草稿须无校验错误）；`selfId` 为正在编辑的配置 */
export function findDuplicateStructure(
  draft: OutboundDraft,
  profiles: CacheProfile[],
  selfId: string | undefined
): CacheProfile | undefined {
  const key = structureKey(draftToInput(draft))
  return profiles.find((p) => p.id !== selfId && structureKey(p) === key)
}

/** 用于列表摘要：读取范围、写入范围的并集（如「读 30-90% · 写 60%」） */
export function profileSummary(profile: CacheProfileInput): { read: string; write: string } {
  const span = (values: string[]) => {
    const nums = values.flatMap((v) => v.split('-').map(Number))
    const lo = Math.min(...nums)
    const hi = Math.max(...nums)
    return lo === hi ? `${lo}` : `${lo}-${hi}`
  }
  return {
    read: span(profile.rules.map((r) => r.readPercent)),
    write: span(profile.rules.map((r) => r.writePercent)),
  }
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
