// Copyright (c) 2026 Harllan He. Licensed under MIT.
// 设置类页面共享原语（自 settings-panel.tsx 拆出，纯代码搬移）：分区卡片、配置行、分段器、开关
import { useRef, type ReactNode } from 'react'
import type { LucideIcon } from 'lucide-react'

/** 分区标题（设计稿 .set-cap） */
export const SET_CAP =
  'flex items-center gap-2 px-0.5 pb-2.5 text-[11px] font-semibold uppercase tracking-[.08em] text-ink-3'
/** 分区卡片（设计稿 .set-card）：复用画布渐变 */
export const SET_CARD = 'overflow-hidden rounded-[12px] border border-transparent bg-chat-canvas shadow-hair'
/** 配置行（设计稿 .set-row） */
export const SET_ROW = 'flex items-center gap-4 border-b-[0.5px] border-hairline px-[18px] py-3.5 transition-colors hover:bg-[color-mix(in_srgb,var(--surface-2)_45%,transparent)] last:border-b-0'
/** 行键名（设计稿 .set-k） */
export const SET_K = 'flex items-center gap-[7px] text-[12.5px] font-semibold text-ink'
/** 行说明（设计稿 .set-d） */
export const SET_D = 'mt-0.5 max-w-[760px] text-[11.5px] leading-[1.5] text-ink-3'
/** 行控件区（设计稿 .set-c） */
export const SET_C = 'ml-auto flex flex-none items-center gap-2'
/** 只读值框（设计稿 .field.w-s） */
export const FIELD_S =
  'flex h-[31px] min-w-[96px] items-center rounded-[7px] border-[0.5px] border-hairline bg-surface-2 px-2.5 font-mono text-[12px] text-ink-2'
/** 分段器容器（设计稿 .seg，8px 圆角与 borderRadius.lg 的 11px 不同，故用字面量） */
export const SEG = 'flex flex-none gap-0.5 rounded-[8px] bg-surface-3 bg-track-glass p-0.5'
/** 分段器档位（设计稿 .seg button） */
export const SEG_BTN =
  'flex h-[27px] items-center gap-[5px] whitespace-nowrap rounded-[6px] px-2.5 text-[12px] font-medium text-ink-2 transition-colors hover:text-ink focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand disabled:pointer-events-none disabled:opacity-50'
/** 分段器激活档（设计稿 .seg button.on） */
export const SEG_BTN_ON = 'bg-surface bg-control-glass font-semibold text-ink shadow-hair'
/** 开关（设计稿 .sw） */
export const SW =
  'relative h-[18px] w-8 flex-none rounded-[10px] border border-transparent transition-colors focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-brand'
/** 开关滑块（设计稿 .sw i）：白色不随主题反转，与设计稿一致 */
export const SW_DOT = 'absolute top-0.5 size-3 rounded-full bg-white shadow-[0_1px_2px_rgba(0,0,0,.28)]'

/** 配置分区：`.set-cap` 标题 + `.set-card` 卡片 */
export function Section({ icon: Icon, title, children }: { icon: LucideIcon; title: string; children: ReactNode }) {
  return (
    <section>
      <div className={SET_CAP}>
        <span className="grid size-5 shrink-0 place-items-center rounded-[5px] bg-surface-3/80 text-ink-2">
          <Icon className="size-3" aria-hidden="true" />
        </span>
        {title}
      </div>
      <div className={SET_CARD}>{children}</div>
    </section>
  )
}

/** 配置行：左列键名 + 说明，右列控件 */
export function Row({ label, desc, children, disabled }: { label: string; desc: string; children: ReactNode; disabled?: boolean }) {
  return (
    <div className={SET_ROW} aria-disabled={disabled || undefined}>
      <div className={`min-w-0 ${disabled ? 'opacity-50' : ''}`}>
        <div className={SET_K}>{label}</div>
        <div className={SET_D}>{desc}</div>
      </div>
      <div className={SET_C}>{children}</div>
    </div>
  )
}

export interface SegOption<T extends string> {
  value: T
  label: string
  icon?: LucideIcon
}

/**
 * 两档互斥选择（设计稿 .seg）。点击已激活档不回调，
 * 使 onSelect 可安全绑定 toggle 式（无参）的状态切换函数 —— 该等价性仅在两档下成立，
 * 故 options 类型收紧为二元组：新增第三档会在此处直接编译报错，
 * 迫使调用方改用显式设值而非 toggle。
 */
export function Seg<T extends string>({
  groupLabel,
  value,
  options,
  onSelect,
  disabled,
}: {
  groupLabel: string
  value: T | undefined
  options: readonly [SegOption<T>, SegOption<T>]
  onSelect: (next: T, x?: number, y?: number) => void
  disabled?: boolean
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const selectedIdx = options.findIndex((o) => o.value === value)

  /** APG radiogroup：方向键从当前焦点档位移并同步选中，焦点跟随目标档 */
  const move = (from: number, delta: number) => {
    const to = (from + delta + options.length) % options.length
    rootRef.current?.querySelectorAll('button')[to]?.focus()
    const next = options[to]
    if (next && next.value !== value) onSelect(next.value)
  }

  return (
    <div ref={rootRef} className={SEG} role="radiogroup" aria-label={groupLabel}>
      {options.map((opt, i) => {
        const on = opt.value === value
        const Icon = opt.icon
        return (
          <button
            key={opt.value}
            type="button"
            role="radio"
            aria-checked={on}
            disabled={disabled}
            // roving tabindex：整组只占一个 Tab 位；value 未加载时回退到首档以免整组无法聚焦
            tabIndex={on || (selectedIdx < 0 && i === 0) ? 0 : -1}
            onKeyDown={(e) => {
              if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
                e.preventDefault()
                move(i, -1)
              } else if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
                e.preventDefault()
                move(i, 1)
              }
            }}
            onClick={(e) => {
              if (!on) onSelect(opt.value, e.clientX, e.clientY)
            }}
            className={`${SEG_BTN} ${on ? SEG_BTN_ON : ''}`}
          >
            {Icon && <Icon className="size-3.5" aria-hidden="true" />}
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}

/** 布尔开关（设计稿 .sw） */
export function Sw({ label, on, onToggle, disabled }: { label: string; on: boolean; onToggle: () => void; disabled?: boolean }) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      aria-label={label}
      disabled={disabled}
      onClick={onToggle}
      className={`${SW} ${on ? 'bg-brand switch-brand-track' : 'bg-track'} disabled:pointer-events-none disabled:opacity-50`}
    >
      <span className={`${SW_DOT} ${on ? 'right-0.5' : 'left-0.5'}`} />
    </button>
  )
}
