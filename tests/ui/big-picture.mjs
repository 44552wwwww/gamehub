import assert from 'node:assert/strict'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'

const server = await createServer({ server: { host: '127.0.0.1', port: 18923, strictPort: true } })
await server.listen()
let browser
try {
  browser = await chromium.launch({ channel: process.platform === 'darwin' ? 'chrome' : 'msedge', headless: true })
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } })
  page.setDefaultTimeout(4500)
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  await page.addInitScript(() => {
    const mode = location.search.slice(1)
    const count = mode === 'empty' ? 0 : mode === 'long' ? 18 : 4
    const games = Array.from({ length: count }, (_, i) => ({
      gameId: `g${i}`, name: `游戏 ${i}`, revision: 1, programPath: 'D:\\Fixtures\\Game.exe',
      posterUrl: '/tests/ui/fixtures/poster.png', iconUrl: '/tests/ui/fixtures/icon.png',
      roots: [{ kind: 'DIRECTORY', rootId: 'a', path: 'D:\\Fixtures\\Saved' }],
      allowedActions: ['LAUNCH', 'CLOUD_BACKUP', 'BACKUP', 'RESTORE', 'CLEAR_LOCAL', 'UNDO_CLEAR', 'RESTORE_AND_LAUNCH'],
      primaryAction: mode === 'restore' ? 'RESTORE_AND_LAUNCH' : 'LAUNCH',
      processState: 'STOPPED', installState: 'INSTALLED', saveState: 'LOCAL', cloudState: 'AVAILABLE',
      playtimeSeconds: mode === 'new' ? 0 : (i + 1) * 1900,
      lastPlayedAt: mode === 'new' ? null : new Date(Date.UTC(2026, 11, 27 - i)).toISOString(),
    }))
    const waiting = { taskId: 'waiting', gameId: 'g0', action: 'CLOUD_BACKUP', state: 'WAITING_USER', seq: 1, progress: null, result: null, error: null }
    const tasks = mode === 'checking' ? [{ ...waiting, state: 'CHECKING' }] : mode === 'waiting' ? [waiting] : []
    const storage = { state: mode === 'offline' ? 'DISCONNECTED' : 'CONNECTED', provider: 'WebDAV' }
    const removed = new Set()
    const plans = new Map()
    const callbacks = new Map()
    window.calls = []
    window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: 'main' } },
      transformCallback(callback) {
        const id = callbacks.size + 1
        callbacks.set(id, callback)
        return id
      },
      async invoke(command, { input, event, handler } = {}) {
        if (command === 'plugin:event|listen' && event === 'cloudCooldown') {
          window.cooldown = payload => callbacks.get(handler)({ event, payload })
        }
        if (command === 'plugin:event|listen' && event === 'gamepadInput') {
          window.sendPad = action => callbacks.get(handler)({ event, payload: { action, name: 'Xbox' } })
        }
        if (command === 'plugin:event|listen' && event === 'tauri://close-requested') {
          window.requestClose = () => callbacks.get(handler)({ event, payload: null })
        }
        if (command === 'plugin:window|destroy') window.calls.push({ command, input })
        if (command.startsWith('plugin:')) return 1
        window.calls.push({ command, input })
        const game = games.find(g => g.gameId === input?.gameId)
        if (command === 'get_game' && game?.gameId === 'g1' && mode === 'loading') return new Promise(() => {})
        if (command === 'list_snapshots' && mode === 'retry' && game?.gameId === 'g1' && !window.retried) {
          window.retried = true
          return { ok: false, error: { code: 'IO', message: '读取失败', next: 'RETRY', taskId: null } }
        }
        const snapshots = Array.from({ length: mode === 'new' ? 0 : mode === 'long' ? 25 : 3 }, (_, i) => ({
          gameId: game?.gameId, snapshotId: `snap-manual-${i}`, createdAt: new Date(Date.UTC(2026, 11, 27 - i)).toISOString(),
          totalBytes: 52428800, fileCount: 43, archiveSize: 17654323,
        }))
        if (command === 'delete_cloud_snapshot') removed.add(`${input.gameId}:${input.snapshotId}`)
        if (command === 'plan_action') {
          if (window.delayPlan) await new Promise(resolve => { window.releasePlan = resolve })
          const restore = input.action.startsWith('RESTORE')
          const planId = `p${plans.size}`
          const message = restore ? (input.bindingId ? '云端备份已通过校验。' : '请核对本地文件变化。') : '请确认操作。'
          const snapshot = snapshots.find(item => item.snapshotId === input.snapshotId)
          const data = { ...input, planId, snapshot, message,
            requiredConfirmations: restore ? ['REPLACE_LOCAL'] : input.action === 'CLEAR_LOCAL' ? ['CLEAR_LOCAL'] : [],
            restorePreview: restore ? { defaultStrategy: 'MERGE', createFiles: 2, replaceFiles: 8, deleteFiles: 0,
              unchangedFiles: snapshot.fileCount - 10, restoreBytes: 20500, deleteBytes: 0, items: [] } : null }
          plans.set(planId, data)
          return { ok: true, data }
        }
        if (command === 'start_action') {
          if (window.expire) {
            window.expire = false
            return { ok: false, error: { code: 'PLAN_EXPIRED', next: 'REPLAN', message: '预检已过期', taskId: null } }
          }
          const plan = plans.get(input.planId)
          return { ok: true, data: { task: { ...waiting, taskId: input.planId, state: 'FINISHED', gameId: plan.gameId, action: plan.action } } }
        }
        const done = { ...waiting, seq: 2, state: 'FINISHED' }
        const data = {
          get_bootstrap: { games, tasks, storage }, get_game: { game }, list_games: { games },
          get_game_media: null, current_gamepad: 'Xbox', get_auto_backup: { enabled: false },
          launch_game: { launched: false, processState: 'STOPPED' }, resume_task: done, cancel_task: done,
          list_snapshots: { snapshots }, list_recovery_items: { items: snapshots.length ? [{ ...snapshots[0], status: 'AVAILABLE', recoveryId: 'r1' }] : [] },
          list_cloud_snapshots: { snapshots: snapshots.filter(item => !removed.has(`${item.gameId}:${item.snapshotId}`))
            .map(item => ({ ...item, bindingId: 'b1' })), bindingId: 'b1' },
          delete_cloud_snapshot: {},
        }[command]
        return { ok: true, data }
      },
    }
  })
  const el = selector => page.locator(selector)
  const text = (selector, hasText) => el(selector).filter({ hasText })
  const calls = command => page.evaluate(c => window.calls.filter(x => x.command === c).map(x => x.input), command)
  const last = async command => (await calls(command)).at(-1)
  let clicks = 0
  async function click(target, options) {
    const node = typeof target === 'string' ? el(target) : target
    await node.click(options)
    clicks++
  }
  const open = async (mode = '') => {
    await page.goto(`http://127.0.0.1:18923/?${mode}`)
    if (mode !== 'empty') await el('.game-detail h1').waitFor()
    await click('[data-testid=open-big-picture]')
    await el('.bp-home').waitFor()
  }
  const card = i => el('.bp-game-card').nth(i)
  const active = async i => assert.equal(await el('.bp-game-card.is-active').getAttribute('title'), `游戏 ${i}`)
  const hint = name => text('.bp-hints button', name)
  const option = name => text('.bp-panel-scroll button', name)
  const tab = name => text('.bp-page-tabs button', name)
  const main = name => text('.bp-save-main', name)
  const cloud = text('.bp-nav button', '存档管理')
  const chart = text('.bp-nav button', '游戏记录')
  const cancel = text('.bp-confirm-choice', '取消')
  const submit = el('.bp-confirm-choice').last()
  const toggle = el('.bp-confirm-choice.is-toggle')
  const row = i => el('.bp-save-row').nth(i)
  await open()
  assert.equal(await el('.bp-tools img').count(), 0)
  assert.match(await el('.bp-task-link').textContent(), /☰\s*后台任务/)
  for (const state of ['false', 'true']) {
    await click('.bp-tools button')
    assert.equal(await el('.bp-tools button').getAttribute('aria-pressed'), state)
  }
  for (let i = 0; i < 4; i++) {
    await click(card(i))
    await active(i)
    await card(i).dblclick()
    clicks += 2
    assert.equal((await last('launch_game')).gameId, `g${i}`)
  }
  await click('.bp-action')
  assert.equal((await calls('launch_game')).length, 5)
  for (let i = 0; i < 4; i++) {
    await click('.bp-all')
    assert.equal(await el('.bp-panel button:focus').count(), 1)
    await click(el('.bp-library-item').nth(i))
    await active(i)
    await click(chart)
    await click(el('.bp-chart .bp-library-item').nth(i))
    await active(3 - i)
  }
  await click('.bp-all')
  await click('.bp-return')
  assert.equal(await el('.bp-actions button').count(), 2)
  await click('.bp-actions [aria-label="大屏外观"]')
  await click('.bp-return')
  await click(hint('更多选项'))
  await click(option('关闭界面音效'))
  await click(option('开启界面音效'))
  await click('.bp-return')
  await click(chart)
  await click('.bp-chart .bp-return')
  await click(hint('更多选项'))
  await click('.bp-overlay', { position: { x: 10, y: 10 } })
  await click(hint('游戏详情'))
  await click(option('开始游戏'))
  assert.equal((await calls('launch_game')).length, 6)
  assert.equal((await calls('list_cloud_snapshots')).length, 0)
  await click(hint('游戏详情'))
  await click(option('管理存档'))
  await click('.bp-close-page')
  await click('.bp-return')
  await click(hint('管理存档'))
  assert.equal(await el('.bp-nav button').count(), 3)
  await click(tab('本地'))
  await click(tab('云端'))
  assert.equal((await calls('list_cloud_snapshots')).length, 1)
  await click('.bp-tools-toggle')
  await click(main('刷新云端'))
  await click('.bp-tools-toggle')
  assert.equal((await calls('list_cloud_snapshots')).length, 2)
  console.log('Home, library, chart, options, sound, detail and cache OK', clicks)
  for (const local of [false, true]) {
    await click(tab(local ? '本地' : '云端'))
    for (let i = 0; i < 3; i++) {
      const item = row(i)
      for (const action of ['RESTORE', 'RESTORE_AND_LAUNCH']) {
        await item.hover()
        await click(item.locator(action === 'RESTORE' ? '.bp-save-main' : '.bp-save-secondary:not(.danger)'))
        await el('.bp-confirm').waitFor()
        assert.deepEqual(await last('plan_action'), { gameId: 'g0', action, snapshotId: `snap-manual-${i}`, ...local ? {} : { bindingId: 'b1' } })
        assert.equal(await submit.isDisabled(), true)
        await click(toggle)
        assert.equal(await submit.isEnabled(), true)
        if (i === 0 && action === 'RESTORE') {
          const before = (await calls('list_cloud_snapshots')).length
          await page.evaluate(() => window.cooldown(9000))
          assert.equal(await submit.isDisabled(), !local)
          assert.equal(await cancel.isEnabled(), true)
          await page.evaluate(() => window.cooldown(0))
          assert.equal(await submit.isEnabled(), true)
          assert.equal((await calls('list_cloud_snapshots')).length, before)
        }
        await click(toggle)
        assert.equal(await submit.isDisabled(), true)
        await click(cancel)
      }
      if (!local) {
        await item.hover()
        await click('.bp-tools-toggle')
        await click(main('删除此云端版本'))
        await click('.bp-delete-actions button:not(.is-danger)')
        await click('.bp-tools-toggle')
        assert.equal((await calls('delete_cloud_snapshot')).length, 0)
      }
    }
  }
  await click(tab('云端'))
  await row(1).hover()
  await click('.bp-tools-toggle')
  await click(main('删除此云端版本'))
  await click('.bp-delete-actions .is-danger')
  assert.deepEqual(await calls('delete_cloud_snapshot'), [{ gameId: 'g0', bindingId: 'b1', snapshotId: 'snap-manual-1' }])
  assert.equal((await calls('plan_action')).length, 12)
  await row(1).waitFor()
  assert.equal(await el('.bp-save-row').count(), 2)
  assert.equal(await row(1).evaluate(element => element.classList.contains('is-focused')), true)
  await click('.bp-close-page')
  console.log('Each snapshot, restore vs restore-and-launch, confirmation gating, delete and cancel OK', clicks)
  for (const [local, name, action] of [
    [false, '上传云备份', 'CLOUD_BACKUP'], [true, '立即备份', 'BACKUP'], [true, '撤销清空', 'UNDO_CLEAR'],
    [true, '清空本地存档', 'CLEAR_LOCAL'], [true, '恢复', 'RESTORE'], [false, '恢复', 'RESTORE'],
    [true, '恢复并启动', 'RESTORE_AND_LAUNCH'], [false, '恢复并启动', 'RESTORE_AND_LAUNCH'],
  ]) {
    await click(cloud)
    await click(tab(local ? '本地' : '云端'))
    if (action === 'RESTORE_AND_LAUNCH') {
      const item = row(0)
      await item.hover()
      await click(item.locator('.bp-save-secondary:not(.danger)'))
    } else if (action === 'RESTORE') await click(row(0).locator('.bp-save-main'))
    else {
      await click('.bp-tools-toggle')
      await click(main(name).first())
    }
    await el('.bp-confirm').waitFor()
    const plan = await last('plan_action')
    assert.equal(plan.action, action)
    if (action === 'UNDO_CLEAR') assert.equal(plan.options.recoveryId, 'r1')
    if (action === 'BACKUP') {
      await page.evaluate(() => { window.expire = true })
      await click(submit)
      assert.equal(await submit.isDisabled(), true)
      await click(text('.bp-confirm-choice', '重新预检'))
      await el('.bp-confirm-error').waitFor({ state: 'detached' })
      assert.deepEqual(await last('plan_action'), plan)
    }
    if (await toggle.count()) await click(toggle)
    await click(submit)
    await el('.bp-home').waitFor()
    assert.deepEqual((await last('start_action')).confirmations, action.startsWith('RESTORE') ? ['REPLACE_LOCAL'] : action === 'CLEAR_LOCAL' ? ['CLEAR_LOCAL'] : [])
  }
  await click(card(2))
  await click(hint('退出大屏'))
  await click(option('返回桌面模式'))
  await el('.big-picture').waitFor({ state: 'detached' })
  assert.equal((await el('.game-detail h1').innerText()).trim(), '游戏 2')
  await click('.desktop-saves')
  await click(el('.version-option').nth(1))
  await page.evaluate(() => { window.delayPlan = true })
  await click('[data-testid=cloud-restore]')
  assert.equal(await el('.version-option').first().isDisabled(), true)
  assert.equal(await el('.desktop-tabs').evaluate(node => node.inert), true)
  await page.keyboard.press('Escape')
  await el('.local-saves-dialog').waitFor({ state: 'detached' })
  await page.evaluate(() => { window.delayPlan = false; window.releasePlan() })
  await click(el('.recent-line button').nth(2))
  await el('.action-confirm').waitFor()
  assert.equal((await last('plan_action')).snapshotId, 'snap-manual-2')
  assert.equal(await el('.version-option[aria-pressed=true]').getAttribute('title'), 'snap-manual-2')
  await click('.confirm-check input')
  await page.evaluate(() => window.cooldown(9000))
  assert.equal(await el('[data-testid=confirm-action]').isDisabled(), true)
  assert.match(await el('.action-confirm-error').innerText(), /网盘限流/)
  await click(text('.action-dialog-actions button', '取消'))
  await click(text('.desktop-tabs button', '本地快照'))
  await click('[data-testid=local-backup]')
  assert.equal(await el('[data-testid=confirm-action]').isEnabled(), true)
  await click('[data-testid=confirm-action]')
  await page.evaluate(() => window.cooldown(0))
  await el('.local-saves-dialog').waitFor({ state: 'detached' })
  assert.deepEqual(await last('plan_action'), { gameId: 'g2', action: 'BACKUP' })
  await click('[data-testid=open-big-picture]')
  await click(cloud)
  assert.equal(await el('.bp-save-row.is-focused').getAttribute('data-bp-save-action'), '2')
  console.log('All save actions, submit, replan, exit OK', clicks)
  for (const [name, command] of [['继续核对', 'resume_task'], ['尝试取消', 'cancel_task']]) {
    await open(command === 'cancel_task' ? 'checking' : 'waiting')
    assert.equal(await el('.bp-action').isDisabled(), true)
    await click('.bp-task-link')
    if (command === 'resume_task') assert.equal(await option('尝试取消').count(), 0)
    await click(option(name))
    assert.deepEqual(await last(command), { taskId: 'waiting' })
  }
  await open('loading')
  await click(card(1))
  await click(cloud)
  await click('.bp-saves-loading button')
  await active(1)
  await open('offline')
  await click(hint('管理存档'))
  await click(tab('云端'))
  await click(main('查看本地存档'))
  assert.equal(await tab('本地').getAttribute('aria-pressed'), 'true')
  assert.equal((await calls('list_cloud_snapshots')).length, 0)
  await open('retry')
  await click(card(1))
  await click(cloud)
  await click(tab('本地'))
  await click(main('重新读取'))
  await el('.bp-save-error').waitFor({ state: 'detached' })
  await open('restore')
  await click('.bp-action')
  await click('.bp-close-page')
  assert.equal((await calls('launch_game')).length, 0)
  await open('new')
  await click(chart)
  await el('.bp-no-play').waitFor()
  await click('.bp-return')
  await click(cloud)
  assert.match(await el('.bp-save-info').innerText(), /还没有云端存档/)
  await click(tab('本地'))
  assert.match(await el('.bp-save-info').innerText(), /还没有本地快照/)
  await open('empty')
  await click('.bp-action')
  await el('.big-picture').waitFor({ state: 'detached' })
  await open('long')
  for (const [width, height] of [[900, 600], [1920, 1080], [2560, 1440], [3840, 2160]]) {
    await page.setViewportSize({ width, height })
    await click('.bp-all')
    await click(el('.bp-library-item').last())
    await active(17)
    await click(chart)
    await click('.bp-return')
    await click(cloud)
    await row(0).hover()
    await page.keyboard.press('ArrowUp')
    const focused = el('.bp-save-row.is-focused')
    assert.equal(await focused.getAttribute('data-bp-save-action'), '24')
    assert.equal(await el('.bp-save-actions').evaluate(e => e.scrollWidth <= e.clientWidth), true)
    await click('.bp-tools-toggle')
    await click(main('删除此云端版本'))
    await click('.bp-delete-actions button:not(.is-danger)')
    await click('.bp-tools-toggle')
    await click('.bp-close-page')
  }
  await page.setViewportSize({ width: 1280, height: 720 })
  const pad = async action => {
    await page.evaluate(value => window.sendPad(value), action)
    await page.waitForTimeout(40)
  }
  await open('waiting')
  await pad('up')
  await el('.bp-appearance:focus').waitFor()
  await page.evaluate(() => window.requestClose())
  await el('.exit-prompt[open] .btn-quiet-bordered:focus').waitFor()
  await pad('back')
  await el('.bp-appearance:focus').waitFor()
  assert.equal((await calls('plugin:window|destroy')).length, 0)
  await page.evaluate(() => window.requestClose())
  await pad('right')
  await pad('activate')
  assert.equal((await calls('plugin:window|destroy')).length, 1)
  assert.equal((await calls('launch_game')).length, 0)
  await open()
  await pad('edit')
  await pad('activate')
  for (const layout of ['cinema', 'focus', 'cards']) {
    await click(`[data-layout-option="${layout}"]`)
    for (const theme of ['dark', 'light', 'paper']) {
      await click(`[data-theme-option="${theme}"]`)
      assert.equal(await el('.big-picture').getAttribute('data-layout'), layout)
      assert.equal(await el('.big-picture').getAttribute('data-skin'), theme)
      assert.equal(await el('.bp-nav button').count(), 3)
      await el('.bp-game-card.is-active img').waitFor()
      assert.equal(await el('.big-picture img').evaluateAll(images => images.every(image => {
        for (let node = image; node; node = node.parentElement) {
          if (/grayscale|saturate|sepia/.test(getComputedStyle(node).filter)) return false
        }
        return true
      })), true)
    }
  }
  await open()
  assert.equal(await el('.big-picture').getAttribute('data-layout'), 'cards')
  assert.equal(await el('.big-picture').getAttribute('data-skin'), 'paper')
  await pad('right')
  await pad('down')
  assert.equal(await el('.bp-quick button:focus').innerText(), '全部游戏')
  assert.equal(await el('.bp-quick button').count(), 4)
  await pad('edit')
  await el('[data-appearance]').waitFor()
  await pad('back')
  assert.equal(await el('.bp-quick button:focus').innerText(), '全部游戏')
  await pad('left')
  await pad('activate')
  await el('[data-theme-option=paper]').waitFor()
  await pad('back')
  assert.equal(await el('.bp-quick button:focus').innerText(), '大屏外观')
  await pad('up')
  await active(1)
  assert.equal((await calls('launch_game')).length, 0)
  await pad('back')
  await pad('down')
  await pad('activate')
  await el('.big-picture').waitFor({ state: 'detached' })
  await click('.settings-button')
  await el('[data-testid=theme-toggle]').selectOption('light')
  await page.reload()
  assert.equal(await el('html').getAttribute('data-palette'), 'light')
  await click('[data-testid=open-big-picture]')
  assert.equal(await el('.big-picture').getAttribute('data-skin'), 'paper')
  assert.deepEqual(errors, [])
  console.log('Waiting, loading, offline, retry, empty, long lists at four sizes OK. Total clicks:', clicks)
} finally {
  await browser?.close()
  await server.close()
}
