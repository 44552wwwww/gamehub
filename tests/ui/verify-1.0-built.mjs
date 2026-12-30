/**
 * Browser verification of the built 1.0.0 frontend (dist/ via vite preview).
 * Uses the test-only Tauri IPC mock, never touches real local app data.
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'
import { preview } from 'vite'
import { createMockBackend } from './mock-backend.mjs'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const ROOT = path.resolve(HERE, '..', '..')
const EVIDENCE = path.join(ROOT, 'docs', 'evidence', '1.0')
fs.mkdirSync(EVIDENCE, { recursive: true })
const tauriConfig = JSON.parse(fs.readFileSync(path.join(ROOT, 'src-tauri', 'tauri.conf.json'), 'utf8'))
const TAURI_CSP = tauriConfig.app.security.csp

const EDGE = process.env.GAMEHUB_EDGE_PATH || 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe'
const asset = (name) => `data:image/png;base64,${fs.readFileSync(path.join(HERE, 'fixtures', name)).toString('base64')}`
const assets = { posterUrl: asset('poster.png'), posterAltUrl: asset('poster-alt.png'), iconUrl: asset('icon.png'), iconAltUrl: asset('icon-alt.png') }
const seed = {
  games: [{
    gameId: 'game-seed-1',
    name: '雾谷纪行：重制版',
    programPath: 'D:\\GameHubFixtures\\Games\\FogValley\\FogValley.exe',
    poster: true,
    icon: true,
    roots: [{ rootId: 'root-seed-1', kind: 'DIRECTORY', path: 'D:\\GameHubFixtures\\SaveData\\FogValley' }],
    saveState: 'LOCAL',
  }],
  snapshots: [{
    snapshotId: 'snap-seed-1',
    gameId: 'game-seed-1',
    gameName: '雾谷纪行：重制版',
    createdAt: '2026-12-29T22:00:00+08:00',
    fileCount: 3,
    totalBytes: 3072,
  }],
  taskStepMs: 30,
}

/** Test-only handlers missing from the older generic UI mock. */
function extendMock(arg) {
  const original = window.__TAURI_INTERNALS__.invoke
  const state = { marks: [], commands: [] }
  window.__VERIFY_STATE__ = state
  window.__TAURI_INTERNALS__.invoke = async function (command, args) {
    const input = args && args.input
    state.commands.push(command)
    if (command === 'plugin:event|listen' && args.event === 'gamepadInput') {
      state.press = action => window.__TAURI_INTERNALS__.callbacks[args.handler]({ payload: { action, name: 'Xbox' } })
    }
    switch (command) {
      case 'get_auto_backup':
        return { ok: true, data: { enabled: true, lastSuccessAt: null } }
      case 'set_auto_backup':
        return { ok: true, data: { enabled: Boolean(input && input.enabled), lastSuccessAt: null } }
      case 'list_auto_backup_queue':
        return { ok: true, data: { currentBindingId: null, pending: [] } }
      case 'list_snapshot_marks':
        return { ok: true, data: JSON.parse(JSON.stringify(state.marks)) }
      case 'set_snapshot_mark': {
        const existing = state.marks.find((mark) => mark.snapshotId === input.snapshotId && (mark.bindingId ?? null) === (input.bindingId ?? null))
        if (input.note || input.keep) {
          const mark = {
            gameId: input.gameId,
            snapshotId: input.snapshotId,
            bindingId: input.bindingId ?? null,
            note: input.note ?? '',
            keep: Boolean(input.keep),
            updatedAt: '2026-12-29T23:20:00+08:00',
          }
          if (existing) Object.assign(existing, mark)
          else state.marks.push(mark)
          return { ok: true, data: mark }
        }
        state.marks = state.marks.filter((mark) => !(mark.snapshotId === input.snapshotId && (mark.bindingId ?? null) === (input.bindingId ?? null)))
        return { ok: true, data: null }
      }
      case 'get_process_statuses':
        return { ok: true, data: { games: [{ gameId: 'game-seed-1', processState: 'STOPPED', playtimeSeconds: 0, lastPlayedAt: null }] } }
      case 'prepare_auto_backup':
        return { ok: true, data: { enabled: true, changed: false, fingerprint: null, lastSuccessAt: null } }
      case 'create_auto_backup_after_exit':
        return { ok: true, data: { enabled: false, changed: false, snapshotId: null, pending: null } }
      case 'lookup_game_rule':
        return { ok: true, data: { selected: null, candidates: [] } }
      case 'get_game_media':
        return { ok: true, data: { steamId: null, fetchedAt: null, backdropUrl: null, coverUrl: null, logoUrl: null, posterUrl: null } }
      case 'terminate_game':
        window.__GAMEHUB_MOCK__.finishProcess(input.gameId)
        return { ok: true, data: { gameId: input.gameId, stopped: true, processState: 'STOPPED' } }
      case 'current_gamepad':
        return { ok: true, data: '' }
      case 'fetch_latest_release':
        return { ok: true, data: { tag_name: 'v1.0.0', name: 'GameHub 1.0.0', body: '', html_url: 'https://example.invalid/releases/v1.0.0', published_at: '2026-12-29T00:00:00Z', draft: false, prerelease: false, assets: [] } }
      default:
        return original(command, args)
    }
  }
  // Make the existing seed's screenshot/artwork calls deterministic with no network.
  window.__TAURI_INTERNALS__.invoke.toString = () => 'mock invoke'
}

function installAudioProbe() {
  window.__AUDIO_PROBE__ = { decodeOk: [], decodeFail: [], starts: [], previews: [] }
  const probe = window.__AUDIO_PROBE__
  const originalPlay = HTMLAudioElement.prototype.play
  HTMLAudioElement.prototype.play = function () {
    probe.previews.push(this.src)
    return originalPlay.call(this)
  }
  const originalDecode = AudioContext.prototype.decodeAudioData
  AudioContext.prototype.decodeAudioData = function (...args) {
    const promise = originalDecode.apply(this, args)
    promise
      .then((buffer) => probe.decodeOk.push({ duration: buffer.duration, channels: buffer.numberOfChannels }))
      .catch((error) => probe.decodeFail.push(String(error)))
    return promise
  }
  const originalSource = AudioContext.prototype.createBufferSource
  AudioContext.prototype.createBufferSource = function () {
    const source = originalSource.call(this)
    const originalStart = source.start.bind(source)
    source.start = (...args) => {
      probe.starts.push({ duration: source.buffer?.duration, channels: source.buffer?.numberOfChannels })
      return originalStart(...args)
    }
    return source
  }
}

const checks = []
function check(condition, message) {
  if (!condition) throw new Error('assertion failed: ' + message)
  checks.push(message)
  console.log('  ok  ' + message)
}
async function shot(page, name) {
  const file = path.join(EVIDENCE, name)
  await page.screenshot({ path: file, animations: 'disabled', caret: 'hide' })
  checks.push(`screenshot ${name}`)
  return name
}

let server
let browser
let failed = null
try {
  server = await preview({
    root: ROOT,
    configFile: path.join(ROOT, 'vite.config.ts'),
    logLevel: 'error',
    preview: {
      host: '127.0.0.1',
      port: 4173,
      strictPort: false,
      // Mirror the production Tauri CSP. A Vite preview without this header
      // previously hid the real failure: connect-src blocked the WAV fetches.
      headers: { 'Content-Security-Policy': TAURI_CSP },
    },
  })
  const baseUrl = server.resolvedUrls.local[0]
  console.log('preview', baseUrl)
  browser = await chromium.launch({ executablePath: EDGE, headless: true })
  const context = await browser.newContext({ viewport: { width: 1120, height: 720 }, deviceScaleFactor: 1, locale: 'zh-CN', colorScheme: 'dark', reducedMotion: 'reduce' })
  const page = await context.newPage()
  const pageErrors = []
  page.on('pageerror', (error) => pageErrors.push(String(error)))
  await page.addInitScript(createMockBackend, { seed, assets })
  await page.addInitScript(extendMock)
  await page.addInitScript(installAudioProbe)
  await page.addInitScript(() => {
    localStorage.setItem('gamehub.bigPicture.theme', 'paper')
    localStorage.setItem('gamehub.bigPicture.layout', 'cards')
  })
  await page.goto(baseUrl, { waitUntil: 'load' })
  await page.locator('.game-detail h1').waitFor({ state: 'visible' })

  // The generic mock does not implement Tauri window events. Dismiss that
  // mock-only toast so it cannot intercept pointer events in the screenshots.
  const mockToastButton = page.locator('.toast button')
  if (await mockToastButton.count()) {
    await mockToastButton.first().click({ force: true })
    await page.locator('.toast').waitFor({ state: 'detached' })
  }
  // Version is shown in settings, not necessarily in the main body.
  await page.locator('.settings-button').click()
  const settings = page.locator('dialog.desktop-settings[open]')
  await settings.waitFor({ state: 'visible' })
  check((await settings.innerText()).includes('v1.0.0'), 'settings shows v1.0.0')
  check((await settings.innerText()).includes('大屏 UI 音效'), 'settings exposes UI sound configuration')
  await settings.locator('[data-testid="ui-sound-settings"]').click()
  const sound = page.locator('.ui-sound-dialog')
  await sound.waitFor({ state: 'visible' })
  check((await sound.locator('.ui-sound-row').count()) === 4, 'UI sound dialog has four action rows')
  const firstSelect = sound.locator('.ui-sound-row select').first()
  check((await firstSelect.locator('option').count()) === 30, 'UI sound dialog bundles 30 Nintendo library WAVs')
  const defaultSelection = await firstSelect.inputValue()
  check(defaultSelection === 'tick', 'default move sound is tick from the Nintendo library')
  await firstSelect.selectOption('home')
  check((await page.evaluate(() => JSON.parse(localStorage.getItem('gamehub.uiSoundSelection.v1')).move)) === 'home', 'changing a sound persists per action')
  await sound.getByRole('button', { name: '恢复默认' }).click()
  await sound.locator('.ui-sound-row select').first().waitFor()
  check((await firstSelect.inputValue()) === 'tick', 'restore default resets the action selection')
  await shot(page, '01-ui-sound-settings.png')
  await sound.getByRole('button', { name: '完成' }).click()
  await sound.waitFor({ state: 'detached' })

  // Open the cloud connection dialog from the topbar and check the first-use copy.
  await page.locator('.storage-chip').click()
  const storage = page.locator('.storage-dialog')
  await storage.waitFor({ state: 'visible' })
  const storageText = await storage.innerText()
  check(storageText.includes('连接夸克'), 'first-use cloud dialog offers 连接夸克')
  check(storageText.includes('暂时跳过'), 'first-use cloud dialog offers 暂时跳过')
  check(storageText.includes('高级设置（端口 / WebDAV）'), 'WebDAV/port fields live in advanced settings')
  check((await storage.locator('[data-testid="embedded-start"]').innerText()).trim() === '连接夸克', 'primary embedded action label is 连接夸克')
  await shot(page, '02-quark-connect-first-use.png')
  await storage.locator('.icon-button').click()
  await storage.waitFor({ state: 'detached' })

  // Open local saves and write a note / toggle permanent retention.
  await page.locator('.desktop-saves').click()
  const localDialog = page.locator('[data-testid="local-saves-dialog"]')
  await localDialog.waitFor({ state: 'visible' })
  const note = localDialog.locator('.snapshot-note-input')
  await note.waitFor({ state: 'visible' })
  await note.fill('最终 Boss 前')
  await localDialog.locator('.snapshot-mark button').click()
  await page.waitForFunction(() => {
    const state = window.__VERIFY_STATE__
    return state && state.marks.some((mark) => mark.note === '最终 Boss 前')
  })
  check((await note.inputValue()) === '最终 Boss 前', 'snapshot note is saved and stays visible')
  const keep = localDialog.locator('.snapshot-keep input')
  await keep.check()
  await page.waitForFunction(() => window.__VERIFY_STATE__.marks.some((mark) => mark.keep === true))
  check(await keep.isChecked(), 'permanent keep checkbox toggles on')
  check((await localDialog.innerText()).includes('永久保留'), 'snapshot detail shows permanent retention')
  await shot(page, '03-local-snapshot-note-keep.png')
  await localDialog.locator('.icon-button').click()
  await localDialog.waitFor({ state: 'detached' })

  // Paper skin hover regression: the generic hover rule uses --mint, which is
  // white in this skin. Hovering must not turn buttons white-on-paper.
  await page.locator('[data-testid="open-big-picture"]').click()
  const big = page.locator('.big-picture')
  await big.waitFor({ state: 'visible' })
  await page.waitForFunction(() => window.__AUDIO_PROBE__ && window.__AUDIO_PROBE__.decodeOk.length >= 4, null, { timeout: 8000 })
  const initialDecoded = await page.evaluate(() => window.__AUDIO_PROBE__.decodeOk.map((item) => item.duration).slice().sort((a, b) => a - b))
  check(initialDecoded.length >= 4 && initialDecoded.every((duration) => duration > 0), 'default sound samples actually decode under the Tauri CSP')
  check(initialDecoded.some((duration) => Math.abs(duration - 0.0634166667) < 0.003), 'default enter & back buffer is decoded, not synthesized fallback')
  check((await big.getAttribute('data-skin')) === 'paper', 'big picture opened with paper skin')
  const headerHover = big.locator('.bp-tools button').first()
  const headerBefore = await headerHover.evaluate((el) => getComputedStyle(el).color)
  await headerHover.hover()
  await page.waitForTimeout(220)
  const headerAfter = await headerHover.evaluate((el) => getComputedStyle(el).color)
  check(headerAfter === headerBefore && headerAfter !== 'rgb(255, 255, 255)', 'paper topbar hover stays dark and visible')
  const navHover = big.locator('.bp-nav button:not([aria-current])').first()
  const navBefore = await navHover.evaluate((el) => getComputedStyle(el).color)
  await navHover.hover()
  await page.waitForTimeout(220)
  check((await navHover.evaluate((el) => getComputedStyle(el).color)) === navBefore, 'paper nav hover stays visible')
  const quickHover = big.locator('.bp-quick button').first()
  const quickBefore = await quickHover.evaluate((el) => getComputedStyle(el).color)
  await quickHover.hover()
  await page.waitForTimeout(220)
  check((await quickHover.evaluate((el) => getComputedStyle(el).color)) === quickBefore, 'paper quick action hover stays visible')

  // The sound settings entry lives inside the big-picture "大屏外观" palette panel.
  await big.locator('.bp-quick button').filter({ hasText: '大屏外观' }).click()
  const appearance = big.locator('.bp-panel')
  await appearance.waitFor({ state: 'visible' })
  check((await appearance.innerText()).includes('大屏外观'), 'paper palette opens 大屏外观')
  check(await appearance.locator('[data-sound-settings]').isVisible(), '界面音效设置 entry is inside 大屏外观')
  await shot(page, '04-big-picture-appearance.png')
  await appearance.locator('[data-sound-settings]').click()
  const bigSound = page.locator('.ui-sound-dialog')
  await bigSound.waitFor({ state: 'visible' })
  check((await bigSound.locator('.ui-sound-row').count()) === 4, 'big-picture sound entry opens the four-action dialog')
  await shot(page, '05-big-picture-sound-settings.png')
  const press = action => page.evaluate(key => window.__VERIFY_STATE__.press(key), action)
  check(await bigSound.locator('select').count() === 0 && await bigSound.locator('.ui-sound-preset:focus').count() === 1, '大屏打开时聚焦预设，不使用下拉框')
  await press('right')
  await press('activate')
  check(await page.evaluate(() => localStorage.getItem('gamehub.uiSoundPreset.v1')) === 'switch', '手柄确认预设后即时保存')
  await press('down')
  const soundName = bigSound.locator('.ui-sound-picker span').first()
  const previews = () => page.evaluate(() => window.__AUDIO_PROBE__.previews.length)
  const beforePreview = await previews()
  await press('right')
  await press('activate')
  await press('left')
  check(await previews() === beforePreview + 3 && await soundName.innerText() === 'tick', '左右切换自动试听，确认键重复试听')
  const visited = new Set()
  for (let index = 0; index < 30; index++) {
    visited.add(await soundName.innerText())
    await press('right')
  }
  check(visited.size === 30 && await soundName.innerText() === 'tick', '30 个音效可循环选择')
  for (let index = 0; index < 30 && await soundName.innerText() !== 'home'; index++) await press('right')
  check(await page.evaluate(() => JSON.parse(localStorage.getItem('gamehub.uiSoundSelection.v1')).move === 'home' &&
    localStorage.getItem('gamehub.uiSoundPreset.v1') === 'custom'), '单项调整自动切换为自定义并保存')
  for (const action of ['start', 'backup', 'tab-next', 'edit']) await press(action)
  check(await bigSound.isVisible() && await big.getAttribute('data-skin') === 'paper', '弹窗屏蔽底层主题与快捷键')
  await press('back')
  await bigSound.waitFor({ state: 'detached' })
  check(await appearance.locator('[data-sound-settings]:focus').count() === 1, '返回只关闭音效弹窗，焦点回到入口')
  check(await big.isVisible(), 'closing sound settings returns to the same big-picture session')
  await page.waitForFunction(() => window.__AUDIO_PROBE__.decodeOk.length >= 8 && window.__AUDIO_PROBE__.decodeFail.length === 0, null, { timeout: 8000 })
  const afterChange = await page.evaluate(() => window.__AUDIO_PROBE__)
  check(afterChange.decodeOk.some((item) => Math.abs(item.duration - 1.069875) < 0.01), 'live sound change reloads and decodes the selected home WAV')
  await page.keyboard.press('ArrowRight')
  await page.waitForTimeout(600)
  const latestStart = await page.evaluate(() => window.__AUDIO_PROBE__.starts.at(-1) ?? null)
  check(latestStart && Math.abs(latestStart.duration - 1.069875) < 0.01, 'action sound actually plays the selected home buffer, not old tick/synth')

  const unexpected = await page.evaluate(() => window.__GAMEHUB_MOCK__.snapshot().unexpectedErrors)
  if (unexpected.length) console.error('unexpected IPC errors:', unexpected)
  check(unexpected.length === 0, 'no unexpected IPC errors in browser run')
  check(pageErrors.length === 0, 'no page errors in browser run')

  // End-game process button: desktop and big-picture both call terminate_game
  // and unlock the running state. A fresh context starts with RUNNING seed.
  const stopContext = await browser.newContext({ viewport: { width: 1120, height: 720 }, deviceScaleFactor: 1, locale: 'zh-CN', colorScheme: 'dark', reducedMotion: 'reduce' })
  const stopPage = await stopContext.newPage()
  const stopErrors = []
  stopPage.on('pageerror', (error) => stopErrors.push(String(error)))
  await stopPage.addInitScript(createMockBackend, { seed: { ...seed, games: [{ ...seed.games[0], processState: 'RUNNING' }] }, assets })
  await stopPage.addInitScript(extendMock)
  await stopPage.addInitScript(() => {
    localStorage.setItem('gamehub.bigPicture.theme', 'paper')
    localStorage.setItem('gamehub.bigPicture.layout', 'cards')
  })
  await stopPage.goto(baseUrl, { waitUntil: 'load' })
  await stopPage.locator('.game-detail h1').waitFor({ state: 'visible' })
  const desktopStop = stopPage.locator('.btn-launch')
  check((await desktopStop.innerText()).includes('结束游戏') && await desktopStop.isEnabled(), 'desktop primary button becomes clickable 结束游戏 while running')
  await shot(stopPage, '06-desktop-end-game.png')
  await desktopStop.click()
  await stopPage.waitForFunction(() => window.__GAMEHUB_MOCK__.snapshot().games.find((game) => game.gameId === 'game-seed-1').processState === 'STOPPED')
  await stopPage.waitForFunction(() => document.querySelector('.btn-launch')?.textContent.includes('开始游戏'))
  await stopPage.waitForFunction(() => document.body.innerText.includes('游戏已结束'), null, { timeout: 3000 })
  check(true, 'desktop end-game reports the stopped state')

  await stopPage.reload({ waitUntil: 'load' })
  await stopPage.locator('.game-detail h1').waitFor({ state: 'visible' })
  await stopPage.locator('[data-testid="open-big-picture"]').click()
  const stopBig = stopPage.locator('.big-picture')
  await stopBig.waitFor({ state: 'visible' })
  const bigStop = stopBig.locator('.bp-hints button').filter({ hasText: '结束游戏' }).first()
  check(await bigStop.isVisible(), 'big picture primary action becomes 结束游戏 while the game is running')
  await shot(stopPage, '07-big-picture-end-game.png')
  await bigStop.click()
  await stopPage.waitForFunction(() => window.__GAMEHUB_MOCK__.snapshot().games.find((game) => game.gameId === 'game-seed-1').processState === 'STOPPED')
  await stopPage.waitForFunction(() => document.querySelector('.big-picture')?.innerText.includes('开始游戏'))
  check(stopErrors.length === 0, 'no page errors during end-game checks')
  await stopContext.close()

  const motionPage = await browser.newPage({ viewport: { width: 1120, height: 720 }, reducedMotion: 'no-preference' })
  await motionPage.addInitScript(createMockBackend, { seed: { games: [...seed.games,
    { ...seed.games[0], gameId: 'game-seed-2', name: '星海漫游' }] }, assets })
  await motionPage.addInitScript(extendMock)
  await motionPage.goto(baseUrl)
  await motionPage.locator('[data-testid="open-big-picture"]').click()
  const title = motionPage.locator('.bp-identity')
  await title.waitFor()
  const initialTitle = await title.innerText()
  for (const key of ['ArrowRight', 'ArrowLeft', 'ArrowRight']) await motionPage.keyboard.press(key)
  const animations = await title.evaluate(element => element.getAnimations().map(animation => animation.effect.getTiming().duration))
  check(await title.innerText() !== initialTitle && animations.length === 1 && animations[0] === 360, '连续切换后标题仅保留一个 360ms 动画')
  await motionPage.emulateMedia({ reducedMotion: 'reduce' })
  await motionPage.keyboard.press('ArrowLeft')
  check(await title.innerText() === initialTitle && await title.evaluate(element => element.getAnimations().length) === 0, '减少动态效果时标题无动画')
  await motionPage.close()

  const report = { baseUrl, passed: checks.length, checks, screenshots: fs.readdirSync(EVIDENCE).filter((name) => name.endsWith('.png')).sort(), pageErrors, unexpected }
  fs.writeFileSync(path.join(EVIDENCE, 'run-report.json'), JSON.stringify(report, null, 2))
  console.log(`PASS ${checks.length} checks`)
} catch (error) {
  failed = error
  console.error('FAIL', error)
} finally {
  if (browser) await browser.close().catch(() => {})
  if (server) await server.close().catch(() => {})
}
if (failed) process.exitCode = 1
