// Optional browser check, driven by `python scripts/test_outbound_wire.py <exe> browser`.
// Requires Playwright and Chromium (see PLAYWRIGHT_MODULE / CHROMIUM_EXECUTABLE).
const assert = require('node:assert/strict')
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright')

async function main() {
  const origin = process.env.CACHE_FIXTURE_ORIGIN
  assert.equal(new URL(origin).hostname, '127.0.0.1')
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM_EXECUTABLE, headless: true })
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 900 } })
    await page.route('**/*', r => new URL(r.request().url()).origin === origin ? r.continue() : r.abort())
    await page.goto(origin + '/admin')
    await page.locator('input[type=password]').fill(process.env.CACHE_FIXTURE_ADMIN)
    await page.locator('button[type=submit]').click()
    const nav = page.getByRole('button', { name: '缓存模拟', exact: true })
    await nav.click()
    const toggle = page.getByRole('switch', { name: '同步请求不计缓存（仅此策略）', exact: true })
    const inflation = page.getByRole('textbox', { name: '缓存膨胀比例', exact: true })
    assert.equal(await toggle.getAttribute('aria-checked'), 'false')
    // Even a draft that cannot be saved must not block independent switch persistence.
    await inflation.fill('')
    const patch = page.waitForResponse(r => r.request().method() === 'PATCH' && r.url().includes('/api/admin/cache-profiles/'), { timeout: 5000 })
    await toggle.click()
    const response = await patch
    assert.deepEqual(response.request().postDataJSON(), { zeroCacheOnNonStream: true })
    assert.ok(response.ok())
    const saved = await response.json()
    assert.equal(saved.zeroCacheOnNonStream, true)
    assert.equal(saved.inflationPercent, 100)
    assert.equal(saved.rules[0].writePercent, '100')
    assert.equal(await inflation.inputValue(), '')
    const simulate = page.getByRole('switch', { name: '模拟缓存读写' })
    for (const value of [false, true]) {
      const next = page.waitForResponse(r => r.request().method() === 'PATCH' && r.url().includes('/api/admin/cache-profiles/'))
      await simulate.click()
      const ack = await next
      assert.deepEqual(ack.request().postDataJSON(), { simulateCache: value })
      assert.ok(ack.ok())
      assert.equal((await ack.json()).zeroCacheOnNonStream, true)
      assert.equal(await inflation.inputValue(), '')
    }
    await page.reload()
    await nav.click()
    await toggle.waitFor()
    assert.equal(await toggle.getAttribute('aria-checked'), 'true')
    assert.equal(await inflation.inputValue(), '100')
    // Another admin changes the switch while this tab is editing a name. Saving the
    // form must not replay this tab's stale switch values even if it hasn't refetched.
    const name = page.getByRole('textbox', { name: '配置名称', exact: true })
    // A maximum-length saved name must not give the mobile grid an implicit min-content width.
    const longName = 'W'.repeat(32)
    await name.fill(longName)
    const other = await page.request.patch(origin + '/api/admin/cache-profiles/' + saved.id, {
      headers: { 'x-api-key': process.env.CACHE_FIXTURE_ADMIN }, data: { zeroCacheOnNonStream: false },
    })
    assert.ok(other.ok())
    const put = page.waitForResponse(r => r.request().method() === 'PUT' && r.url().includes('/api/admin/cache-profiles/'))
    await page.getByRole('button', { name: '保存', exact: true }).click()
    const result = await put
    assert.deepEqual(Object.keys(result.request().postDataJSON()).sort(), ['inflationPercent', 'name', 'rules'])
    assert.equal((await result.json()).zeroCacheOnNonStream, false)
    const site = page.getByRole('switch', { name: '同步请求不计缓存（所有 API Key）', exact: true })
    const ack = page.waitForResponse(r => r.request().method() === 'PUT' && r.url().endsWith('/config/outbound-sync-zero'))
    await site.click(); assert.deepEqual(await (await ack).json(), { enabled: true })
    await page.reload(); await nav.click(); await site.waitFor()
    await page.waitForFunction(() => document.querySelector('[aria-label="同步请求不计缓存（所有 API Key）"]')?.getAttribute('aria-checked') === 'true')
    assert.equal(await toggle.getAttribute('aria-checked'), 'false')
    await page.getByText(longName, { exact: true }).waitFor()
    for (const width of [320, 375, 390, 430]) {
      await page.setViewportSize({ width, height: 800 })
      // Wait for the desktop sidebar's margin transition before measuring the mobile layout.
      await page.waitForFunction(() => getComputedStyle(document.querySelector('main')).marginLeft === '0px')
      // The rules can scroll inside their card, but the page must not move with them.
      const layout = await page.locator('main .overflow-x-auto').evaluate(scroller => {
        scroller.scrollLeft = scroller.scrollWidth
        window.scrollTo(document.documentElement.scrollWidth, 0)
        return {
          viewport: document.documentElement.clientWidth,
          page: document.documentElement.scrollWidth,
          pageX: window.scrollX,
          rulesX: scroller.scrollLeft,
        }
      })
      assert.equal(layout.page, layout.viewport, `Page overflow at ${width}px`)
      assert.equal(layout.pageX, 0)
      assert.ok(layout.rulesX > 0, `Rules should remain scrollable at ${width}px`)
    }
    console.log('Browser: draft isolation, stale parameter save, global override, reload and mobile layout verified.')
  } finally { await browser.close() }
}
main().catch(e => { console.error(e.message); process.exitCode = 1 })
