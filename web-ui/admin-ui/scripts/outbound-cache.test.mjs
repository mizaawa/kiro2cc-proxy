// Copyright (c) 2026 Harllan He. Licensed under MIT.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const {
  validatePercent,
  validateInflation,
  validateWeight,
  validateDraft,
  hasErrors,
  draftToConfig,
  configToDraft,
  isDraftDirty,
  ruleProbabilities,
  defaultRuleDraft,
} = await import('../src/lib/outbound-cache.ts')

const zh = JSON.parse(readFileSync(new URL('../src/i18n/locales/zh.json', import.meta.url), 'utf8'))
const en = JSON.parse(readFileSync(new URL('../src/i18n/locales/en.json', import.meta.url), 'utf8'))

const rule = (readPercent, writePercent, inflationPercent, weight, id = 'r') => ({
  id,
  readPercent,
  writePercent,
  inflationPercent,
  weight,
})

test('新增条目初始值为 90 / 60 / 空 / 1', () => {
  const r = defaultRuleDraft('x')
  assert.deepEqual(
    { read: r.readPercent, write: r.writePercent, inflation: r.inflationPercent, weight: r.weight },
    { read: '90', write: '60', inflation: '', weight: '1' }
  )
})

test('百分比接受整数与范围，拒绝越界与非法格式', () => {
  for (const ok of ['0', '90', '100', '50-90', ' 50 - 90 ', '70-70']) {
    assert.equal(validatePercent(ok), undefined, ok)
  }
  assert.equal(validatePercent(''), 'required')
  assert.equal(validatePercent('101'), 'percentMax')
  assert.equal(validatePercent('50-101'), 'percentMax')
  assert.equal(validatePercent('90-50'), 'rangeOrder')
  for (const bad of ['a', '1.5', '-5', '5-', '1-2-3']) {
    assert.equal(validatePercent(bad), 'int', bad)
  }
})

test('膨胀比例：全局必填，条目可留空', () => {
  assert.equal(validateInflation('', false), 'required')
  assert.equal(validateInflation('', true), undefined)
  assert.equal(validateInflation('100', false), undefined)
  assert.equal(validateInflation('10001', true), 'inflationMax')
  assert.equal(validateInflation('1.5', true), 'int')
})

test('权重最小为 1，须为整数', () => {
  assert.equal(validateWeight('1'), undefined)
  assert.equal(validateWeight('0'), 'weightMin')
  assert.equal(validateWeight(''), 'required')
  assert.equal(validateWeight('2.5'), 'int')
  assert.equal(validateWeight('1000001'), 'weightMax')
})

test('权重 3/1/2 时第三条概率为 2/6', () => {
  const probs = ruleProbabilities([rule('90', '60', '', '3'), rule('90', '60', '', '1'), rule('90', '60', '', '2')])
  assert.deepEqual(probs, [50, 16.7, 33.3])
  // 非法权重的条目不参与分母
  assert.deepEqual(ruleProbabilities([rule('90', '60', '', '1'), rule('90', '60', '', '0')]), [100, null])
})

test('草稿与请求体互转，空膨胀转为 null，90-90 收敛为 90', () => {
  const draft = { inflationPercent: ' 120 ', rules: [rule(' 50-90 ', '70-70', '', ' 3 ')] }
  assert.equal(hasErrors(validateDraft(draft)), false)
  const config = draftToConfig({ enabled: true, zeroCacheOnNonStream: true }, draft)
  assert.deepEqual(config, {
    enabled: true,
    zeroCacheOnNonStream: true,
    inflationPercent: 120,
    rules: [{ readPercent: '50-90', writePercent: '70', inflationPercent: null, weight: 3 }],
  })
  const back = configToDraft(config, () => 'id')
  assert.deepEqual(back.rules[0], rule('50-90', '70', '', '3', 'id'))
  assert.equal(isDraftDirty(back, config), false)
  assert.equal(isDraftDirty({ ...back, inflationPercent: '130' }, config), true)
})

test('页面用到的 i18n key 在中英文件中都存在', () => {
  const keys = ['title', 'enabled', 'zeroCacheOnNonStream', 'zeroCacheOnNonStreamDesc', 'inflation', 'addRule', 'colRead', 'colWrite', 'colInflation', 'colWeight', 'removeRule', 'lockedHint']
  const errs = ['required', 'int', 'percentMax', 'rangeOrder', 'inflationMax', 'weightMin', 'weightMax']
  for (const locale of [zh, en]) {
    assert.equal(typeof locale.dashboard.navCacheSim, 'string')
    for (const k of keys) assert.equal(typeof locale.outboundCache[k], 'string', k)
    for (const k of errs) assert.equal(typeof locale.outboundCache.err[k], 'string', k)
  }
  assert.deepEqual(Object.keys(zh.outboundCache), Object.keys(en.outboundCache))
})

test('saving rules keeps the independent switch; toggling it alone does not dirty the rule draft', () => {
  const saved = { enabled: false, inflationPercent: 147, rules: [
    { weight: 3, inflationPercent: null, writePercent: '30-60', readPercent: '10' },
    { weight: 7, inflationPercent: 125, writePercent: '60', readPercent: '70-90' },
  ] }
  const draft = configToDraft(saved, () => 'id')
  for (const zeroCacheOnNonStream of [false, true]) {
    const toggled = { ...saved, zeroCacheOnNonStream }
    assert.equal(isDraftDirty(draft, toggled), false)
    assert.deepEqual(draftToConfig(toggled, draft), toggled)
    assert.deepEqual(draftToConfig({ ...toggled, enabled: true }, { ...draft, inflationPercent: '159' }),
      { ...toggled, enabled: true, inflationPercent: 159 })
  }
  // Older API responses do not have the switch.
  assert.equal(draftToConfig(saved, draft).zeroCacheOnNonStream, false)
})
