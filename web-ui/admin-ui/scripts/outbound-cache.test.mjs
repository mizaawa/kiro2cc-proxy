// Copyright (c) 2026 Harllan He. Licensed under MIT.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const {
  validatePercent,
  validateInflation,
  validateWeight,
  validateName,
  validateDraft,
  hasErrors,
  draftToInput,
  profileToDraft,
  newProfileDraft,
  isDraftDirty,
  findDuplicateStructure,
  profileSummary,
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
const draftOf = (name, rules, extra = {}) => ({ name, simulateCache: true, zeroCacheOnNonStream: false, inflationPercent: '100', rules, ...extra })
const saved = (id, name, rules, extra = {}) => ({
  id,
  name,
  keyCount: 0,
  simulateCache: true,
  zeroCacheOnNonStream: false,
  inflationPercent: 100,
  rules,
  ...extra,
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

test('膨胀比例：配置必填，条目可留空', () => {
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

test('配置名称：必填、长度、保留名、与其他配置不重名（忽略大小写与空白）', () => {
  assert.equal(validateName('  '), 'nameRequired')
  assert.equal(validateName('长'.repeat(33)), 'nameTooLong')
  assert.equal(validateName('长'.repeat(32)), undefined)
  assert.equal(validateName('透传'), 'nameReserved')
  assert.equal(validateName(' PassThrough '), 'nameReserved')
  assert.equal(validateName('Alpha', [' alpha ']), 'nameTaken')
  assert.equal(validateName('Alpha', ['Beta']), undefined)
})

test('权重 3/1/2 时第三条概率为 2/6', () => {
  const probs = ruleProbabilities([rule('90', '60', '', '3'), rule('90', '60', '', '1'), rule('90', '60', '', '2')])
  assert.deepEqual(probs, [50, 16.7, 33.3])
  assert.deepEqual(ruleProbabilities([rule('90', '60', '', '1'), rule('90', '60', '', '0')]), [100, null])
})

test('草稿与请求体互转：名称去空白，空膨胀转 null，90-90 收敛为 90', () => {
  const draft = draftOf(' 稳定 ', [rule(' 50-90 ', '70-70', '', ' 3 ')], { inflationPercent: ' 120 ', zeroCacheOnNonStream: true })
  assert.equal(hasErrors(validateDraft(draft)), false)
  const input = draftToInput(draft)
  assert.deepEqual(input, {
    name: '稳定',
    simulateCache: true,
    zeroCacheOnNonStream: true,
    inflationPercent: 120,
    rules: [{ readPercent: '50-90', writePercent: '70', inflationPercent: null, weight: 3 }],
  })
  const back = profileToDraft(input, () => 'id')
  assert.deepEqual(back.rules[0], rule('50-90', '70', '', '3', 'id'))
  assert.equal(isDraftDirty(back, input), false)
  assert.equal(isDraftDirty({ ...back, inflationPercent: '130' }, input), true)
  assert.equal(isDraftDirty({ ...back, name: '别名' }, input), true)
  assert.equal(isDraftDirty({ ...back, zeroCacheOnNonStream: false }, input), true)
  assert.equal(isDraftDirty({ ...back, simulateCache: false }, input), true)
  // 未保存的新配置始终视为有修改
  assert.equal(isDraftDirty(back, undefined), true)
})

test('新建配置名称顺延到未占用的编号', () => {
  const ids = ['a', 'b', 'c']
  const make = () => ids.shift() ?? 'z'
  assert.equal(newProfileDraft([], make, '配置').name, '配置 1')
  assert.equal(newProfileDraft([{ name: '配置 2' }], make, '配置').name, '配置 3')
  const d = newProfileDraft([{ name: 'Profile 1' }, { name: 'profile 2' }], make, 'Profile')
  assert.equal(d.name, 'Profile 3')
  assert.equal(hasErrors(validateDraft(d, ['Profile 1', 'profile 2'])), false)
})

test('缓存结构重复检测与后端一致：与规则顺序、膨胀写在哪一层无关，排除自身', () => {
  const profiles = [
    saved('a', 'Alpha', [
      { readPercent: '90', writePercent: '60', inflationPercent: null, weight: 1 },
      { readPercent: '10', writePercent: '0', inflationPercent: null, weight: 2 },
    ]),
  ]
  const same = draftOf('Other', [rule('10', '0', '100', '2', 'x'), rule('90-90', '60', '', '1', 'y')])
  assert.equal(findDuplicateStructure(same, profiles, undefined)?.id, 'a')
  // 编辑 Alpha 自己时不算重复
  assert.equal(findDuplicateStructure(same, profiles, 'a'), undefined)
  assert.equal(findDuplicateStructure({ ...same, simulateCache: false }, profiles, undefined), undefined)
  assert.equal(findDuplicateStructure({ ...same, zeroCacheOnNonStream: true }, profiles, undefined), undefined)
  assert.equal(findDuplicateStructure({ ...same, inflationPercent: '120' }, profiles, undefined), undefined)
})

test('列表摘要显示读写范围的并集', () => {
  const p = saved('a', 'A', [
    { readPercent: '30-60', writePercent: '60', inflationPercent: null, weight: 1 },
    { readPercent: '90', writePercent: '60', inflationPercent: 150, weight: 1 },
  ])
  assert.deepEqual(profileSummary(p), { read: '30-90', write: '60' })
})

test('页面与缓存策略用到的 i18n key 在中英文件中都存在且结构一致', () => {
  const keys = ['title', 'capProfiles', 'newProfile', 'newProfileName', 'emptyTitle', 'emptyDesc', 'name', 'inflation',
    'zeroCacheOnNonStream', 'zeroCacheOnNonStreamDesc', 'simulate', 'simulateDesc', 'zeroDraftDesc', 'addRule', 'colRead', 'colWrite', 'colInflation', 'colWeight',
    'removeRule', 'confirmDelete', 'confirmDeleteInUse', 'confirmLeave', 'duplicateStructure', 'keyCount_one',
    'keyCount_other', 'keyCountZero', 'summary', 'unsavedBadge', 'deleteProfile', 'discardNew']
  const errs = ['required', 'int', 'percentMax', 'rangeOrder', 'inflationMax', 'weightMin', 'weightMax', 'nameRequired',
    'nameTooLong', 'nameReserved', 'nameTaken']
  const apiKeys = ['cacheStrategyLabel', 'cacheStrategyHint', 'cachePassthrough', 'cacheProfileMissing', 'cacheProfilesEmpty']
  for (const locale of [zh, en]) {
    assert.equal(typeof locale.dashboard.navCacheSim, 'string')
    for (const k of keys) assert.equal(typeof locale.outboundCache[k], 'string', k)
    for (const k of errs) assert.equal(typeof locale.outboundCache.err[k], 'string', k)
    for (const k of apiKeys) assert.equal(typeof locale.apiKeys[k], 'string', k)
  }
  assert.deepEqual(Object.keys(zh.outboundCache), Object.keys(en.outboundCache))
  assert.deepEqual(Object.keys(zh.outboundCache.err), Object.keys(en.outboundCache.err))
  assert.deepEqual(Object.keys(zh.apiKeys), Object.keys(en.apiKeys))
  // 旧版全局开关的文案已随按钮移除
  for (const locale of [zh, en]) {
    for (const gone of ['enabled', 'enabledDesc', 'lockedHint', 'capSwitch']) assert.equal(locale.outboundCache[gone], undefined, gone)
  }
})
