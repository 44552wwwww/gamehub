#!/usr/bin/env node
/**
 * GameHub first-slice UI acceptance run (headless Edge + self-managed Vite dev server).
 *
 * - Starts its own Vite dev server on 127.0.0.1:1420, or on a free port if 1420 is
 *   occupied. It never reuses an unknown server and never kills other processes.
 *   Set GAMEHUB_UI_BASE_URL to reuse an already running GameHub dev server instead
 *   (the script then neither starts nor stops a server).
 * - Launches the installed Microsoft Edge in headless mode via playwright-core.
 *   No browser is downloaded; set GAMEHUB_EDGE_PATH to override the executable.
 * - Installs `window.__TAURI_INTERNALS__.invoke` through addInitScript with the
 *   in-memory mock in `mock-backend.mjs` BEFORE any page script runs. The mock is
 *   test-only and is never part of the production bundle.
 * - Drives the real Vue UI, asserts state through the mock snapshot and writes
 *   screenshots to docs/evidence/ui/ (all >= 1120x720 except explicitly marked
 *   900x600 minimum-window comparisons).
 *
 * Run: pnpm test:ui
 */
import fs from 'node:fs'
import net from 'node:net'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'
import { createServer } from 'vite'
import { createMockBackend } from './mock-backend.mjs'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const ROOT = path.resolve(HERE, '..', '..')
const EVIDENCE = path.join(ROOT, 'docs', 'evidence', 'ui')
const FIXTURES = path.join(HERE, 'fixtures')

const VIEW_1120 = { width: 1120, height: 720 }
const VIEW_900 = { width: 900, height: 600 }

/** Fixed fake Windows paths returned by the mock file picker. Nothing is touched on disk. */
const P = {
  program: 'D:\\GameHubFixtures\\Games\\FogValley\\FogValley.exe',
  program2: 'D:\\GameHubFixtures\\Games\\SecondGame\\SecondGame.exe',
  saveDirectory: 'D:\\GameHubFixtures\\SaveData\\FogValley',
  saveFile: 'D:\\GameHubFixtures\\SaveData\\FogValley\\slot01.sav',
  secondGameDirectory: 'D:\\GameHubFixtures\\Games\\SecondGame',
  secondGameSaves: 'D:\\GameHubFixtures\\Games\\SecondGame\\Saves',
  posterAlt: 'D:\\GameHubFixtures\\Artwork\\fog-valley-poster-alt.png',
  iconAlt: 'D:\\GameHubFixtures\\Artwork\\fog-valley-icon-alt.png',
}

let baseUrl = ''
let checksPassed = 0
const scenarioResults = []
const screenshots = []

// ---------------------------------------------------------------------------
// tiny assertion / wait helpers
// ---------------------------------------------------------------------------

function check(condition, message) {
  if (!condition) throw new Error(`断言失败：${message}`)
  checksPassed += 1
  console.log(`  ok  ${message}`)
}

function brief(value) {
  const text = typeof value === 'string' ? JSON.stringify(value) : JSON.stringify(value)
  if (text === undefined) return String(value)
  return text.length > 140 ? `${text.slice(0, 90)}…<${text.length} chars>…${text.slice(-24)}` : text
}

function checkEqual(actual, expected, message) {
  check(actual === expected, `${message}（实际 ${brief(actual)}，期望 ${brief(expected)}）`)
}

const tick = (page, ms = 40) => page.waitForTimeout(ms)

async function waitFor(page, fn, arg, description, timeout = 8000) {
  try {
    await page.waitForFunction(fn, arg, { timeout, polling: 50 })
  } catch (error) {
    const firstLine = String(error.message || error).split('\n')[0]
    throw new Error(`等待超时：${description}（${firstLine}）`)
  }
}

async function textOf(locator) {
  return (await locator.first().innerText()).replace(/\s+/g, ' ').trim()
}

function extractBgUrl(value) {
  return value.replace(/^url\(["']?/, '').replace(/["']?\)$/, '')
}

async function snapshot(page) {
  return page.evaluate(() => window.__GAMEHUB_MOCK__.snapshot())
}

async function setPick(page, purpose, pick) {
  await page.evaluate(({ purpose, pick }) => window.__GAMEHUB_MOCK__.setPick(purpose, pick), { purpose, pick })
}

function readPngSize(file) {
  const buffer = fs.readFileSync(file)
  if (buffer.toString('ascii', 1, 4) !== 'PNG') throw new Error(`不是 PNG 文件：${file}`)
  return { width: buffer.readUInt32BE(16), height: buffer.readUInt32BE(20), bytes: buffer.length }
}

async function shot(page, name, viewport) {
  const file = path.join(EVIDENCE, name)
  await page.evaluate(() => document.fonts.ready)
  await tick(page, 30)
  await page.screenshot({ path: file, animations: 'disabled', caret: 'hide' })
  const size = readPngSize(file)
  check(
    size.width === viewport.width && size.height === viewport.height,
    `截图 ${name} 为 ${size.width}×${size.height}（${Math.round(size.bytes / 1024)} KiB）`,
  )
  screenshots.push({ file: `docs/evidence/ui/${name}`, ...size, viewport: `${viewport.width}x${viewport.height}` })
}

async function assertClean(issues, label) {
  // The Tauri window has no browser tab; headless Edge additionally requests /favicon.ico
  // and logs a 404 console error for it. That is dev-browser chrome, not an app defect.
  // The console error for that 404 carries the favicon URL in its location; the request does
  // not always surface as a page response, so identify it by location instead of by status.
  const realHttpErrors = issues.httpErrors.filter((item) => !(item.url.endsWith('/favicon.ico') && item.status === 404))
  const realConsoleErrors = issues.consoleErrors.filter(
    (entry) => !(entry.url.endsWith('/favicon.ico') && /Failed to load resource.*404/i.test(entry.text)),
  )
  check(issues.pageErrors.length === 0, `${label}：没有未捕获的页面异常${issues.pageErrors.length ? ` → ${issues.pageErrors.join(' | ')}` : ''}`)
  check(
    realConsoleErrors.length === 0,
    `${label}：没有 console.error${realConsoleErrors.length ? ` → ${realConsoleErrors.map((entry) => `${entry.text} @ ${entry.url}`).join(' | ')}` : ''}`,
  )
  check(issues.failedRequests.length === 0, `${label}：没有失败的资源请求${issues.failedRequests.length ? ` → ${issues.failedRequests.join(' | ')}` : ''}`)
  check(
    realHttpErrors.length === 0,
    `${label}：没有 4xx/5xx 资源${realHttpErrors.length ? ` → ${realHttpErrors.map((item) => `${item.status} ${item.url}`).join(' | ')}` : ''}`,
  )
}

async function assertNoPageOverflow(page, label) {
  const m = await page.evaluate(() => ({
    docW: document.documentElement.scrollWidth,
    docH: document.documentElement.scrollHeight,
    winW: window.innerWidth,
    winH: window.innerHeight,
  }))
  check(m.docW <= m.winW && m.docH <= m.winH, `${label}：页面没有横向/纵向溢出（${m.docW}×${m.docH} ≤ ${m.winW}×${m.winH}）`)
}

async function waitForDetailTitle(page, expected) {
  await waitFor(
    page,
    (value) => {
      const h1 = document.querySelector('.game-detail h1')
      return !!h1 && (h1.textContent || '').trim() === value
    },
    expected,
    `详情标题为「${expected}」`,
  )
}

async function waitForEditorReady(page, expectedName) {
  await waitFor(
    page,
    (value) => {
      const modal = document.querySelector('.editor-modal')
      const name = document.querySelector('#game-name')
      const button = document.querySelector('.path-picker button')
      return !!modal && !!name && name.value === value && !!button && !button.disabled
    },
    expectedName,
    `编辑草稿就绪且名称回填为「${expectedName}」`,
  )
}

async function waitForToast(page, expected) {
  await waitFor(
    page,
    (value) => {
      const span = document.querySelector('.toast span')
      return !!span && span.textContent.trim() === value
    },
    expected,
    `toast 提示为「${expected}」`,
  )
}

async function closeToast(page) {
  const close = page.locator('.toast button[aria-label="关闭提示"]')
  if ((await page.locator('.toast').count()) > 0) {
    await close.click()
    await page.locator('.toast').waitFor({ state: 'detached' })
  }
}

async function waitForFinishedTasks(page, count) {
  await waitFor(
    page,
    (expected) => window.__GAMEHUB_MOCK__.snapshot().tasks.filter((task) => task.state === 'FINISHED').length >= expected,
    count,
    `已有 ${count} 个 FINISHED 任务`,
    10000,
  )
}

// ---------------------------------------------------------------------------
// environment discovery / server lifecycle
// ---------------------------------------------------------------------------

function findEdge() {
  const candidates = [
    process.env.GAMEHUB_EDGE_PATH,
    process.env['PROGRAMFILES(X86)'] && path.join(process.env['PROGRAMFILES(X86)'], 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    process.env.PROGRAMFILES && path.join(process.env.PROGRAMFILES, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
    process.env.LOCALAPPDATA && path.join(process.env.LOCALAPPDATA, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
  ].filter(Boolean)
  for (const candidate of candidates) {
    if (fs.existsSync(candidate)) return candidate
  }
  throw new Error(
    '没有找到本机 Microsoft Edge。请安装 Edge，或用 GAMEHUB_EDGE_PATH 指向 msedge.exe（本脚本不会下载浏览器）。',
  )
}

function isPortFree(port) {
  return new Promise((resolve) => {
    const server = net.createServer()
    server.once('error', () => resolve(false))
    server.once('listening', () => server.close(() => resolve(true)))
    server.listen(port, '127.0.0.1')
  })
}

function findFreePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const address = server.address()
      const port = typeof address === 'object' && address ? address.port : 0
      server.close(() => resolve(port))
    })
  })
}

async function startDevServer() {
  let port = 1420
  if (!(await isPortFree(port))) {
    port = await findFreePort()
    console.log(`端口 1420 被占用：本脚本不杀进程，改为在空闲端口 ${port} 启动自己的 Vite dev server。`)
  }
  const server = await createServer({
    root: ROOT,
    configFile: path.join(ROOT, 'vite.config.ts'),
    logLevel: 'error',
    server: { host: '127.0.0.1', port, strictPort: true },
  })
  await server.listen()
  const local = server.resolvedUrls?.local ?? []
  const url = (local.find((item) => item.includes('127.0.0.1')) ?? local[0] ?? `http://127.0.0.1:${port}/`).replace(/\/?$/, '/')
  return { server, url }
}

async function verifyExternalServer(url) {
  const response = await fetch(url)
  if (!response.ok) throw new Error(`GAMEHUB_UI_BASE_URL 不可访问：${url} → HTTP ${response.status}`)
  const html = await response.text()
  if (!html.includes('<title>GameHub</title>')) throw new Error(`GAMEHUB_UI_BASE_URL 不是 GameHub 页面：${url}`)
}

// ---------------------------------------------------------------------------
// browser page lifecycle
// ---------------------------------------------------------------------------

const ASSETS = {
  posterUrl: `data:image/png;base64,${fs.readFileSync(path.join(FIXTURES, 'poster.png')).toString('base64')}`,
  posterAltUrl: `data:image/png;base64,${fs.readFileSync(path.join(FIXTURES, 'poster-alt.png')).toString('base64')}`,
  iconUrl: `data:image/png;base64,${fs.readFileSync(path.join(FIXTURES, 'icon.png')).toString('base64')}`,
  iconAltUrl: `data:image/png;base64,${fs.readFileSync(path.join(FIXTURES, 'icon-alt.png')).toString('base64')}`,
}

async function openPage(browser, options = {}) {
  const { seed = {}, viewport = VIEW_1120 } = options
  const context = await browser.newContext({
    viewport,
    deviceScaleFactor: 1,
    locale: 'zh-CN',
    timezoneId: 'Asia/Shanghai',
    colorScheme: 'dark',
    reducedMotion: 'reduce',
  })
  const page = await context.newPage()
  const issues = { pageErrors: [], consoleErrors: [], failedRequests: [], httpErrors: [] }
  page.on('pageerror', (error) => issues.pageErrors.push(String(error)))
  page.on('console', (message) => {
    if (message.type() === 'error') {
      const location = message.location()
      issues.consoleErrors.push({ text: message.text(), url: location.url || '' })
    }
  })
  page.on('requestfailed', (request) => {
    issues.failedRequests.push(`${request.method()} ${request.url()} ${request.failure()?.errorText ?? ''}`)
  })
  page.on('response', (response) => {
    if (response.status() >= 400) issues.httpErrors.push({ status: response.status(), url: response.url() })
  })
  await page.addInitScript(createMockBackend, { seed, assets: ASSETS })
  await page.goto(baseUrl, { waitUntil: 'load' })
  return { context, page, issues }
}

async function runScenario(name, body) {
  console.log(`\n=== ${name} ===`)
  const before = checksPassed
  try {
    await body()
    scenarioResults.push({ name, ok: true, checks: checksPassed - before })
    console.log(`PASS  ${name}（${checksPassed - before} 项断言）`)
  } catch (error) {
    scenarioResults.push({ name, ok: false, checks: checksPassed - before, error: String(error?.stack || error) })
    console.error(`FAIL  ${name}\n${error?.stack || error}`)
    throw error
  }
}

// ---------------------------------------------------------------------------
// scenario: seeded detail without artwork (fallback poster / glyph icon / long path)
// ---------------------------------------------------------------------------

const LONG_PROGRAM_PATH =
  'D:\\GameHubFixtures\\Games\\FogValley\\Extremely Long Directory Name For The Fog Valley Remake\\Season 2026\\Distribution\\FogValley.exe'

async function scenarioFallback(browser) {
  await runScenario('回退配图详情：海报回退、列表图标回退、长路径截断可展开、右键菜单', async () => {
    const { context, page, issues } = await openPage(browser, {
      seed: {
        games: [
          {
            gameId: 'game-seed-1',
            name: '雾谷纪行',
            programPath: LONG_PROGRAM_PATH,
            roots: [],
            poster: false,
            icon: false,
            saveState: 'NOT_CONFIGURED',
          },
        ],
      },
      viewport: VIEW_1120,
    })
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行')
      check((await page.locator('.hero-poster').count()) === 0, '无海报时不渲染 hero-poster 图片')
      check((await page.locator('.hero-fallback').count()) === 1, '无海报时渲染默认封面回退')
      checkEqual(await textOf(page.locator('.hero-letter')), '雾', '默认封面回退显示游戏名首字')
      check((await page.locator('.game-icon .glyph').count()) === 1, '无图标时左栏渲染字形回退')
      check((await page.locator('.game-icon img').count()) === 0, '无图标时不渲染空 img')
      const detailText = await page.locator('.game-detail').innerText()
      check(detailText.includes('本机可启动'), '详情标签显示“本机可启动”')
      check(detailText.includes('仅启动，未管理存档'), '本地进度卡显示“仅启动，未管理存档”')
      check(detailText.includes('未连接') && detailText.includes('尚未连接真实网盘'), '云端备份卡明确显示未连接')
      check(detailText.includes('未登记存档位置，GameHub 只负责启动游戏，不读取或改动存档。'), '无存档位置时显示说明文案')
      const launch = page.locator('.btn-launch')
      checkEqual(await textOf(launch), '开始游戏', 'LAUNCH_ONLY 的主按钮文案为“开始游戏”')
      check(!(await launch.isDisabled()), 'LAUNCH_ONLY 主按钮可用')
      await launch.click({ trial: true })

      // long path: truncated while collapsed, fully readable after expanding
      const programButton = page.locator('.info-panel .path-button').first()
      check((await programButton.getAttribute('title')) === LONG_PROGRAM_PATH, '路径按钮 title 携带完整路径')
      const collapsed = await programButton.locator('span').evaluate((el) => ({
        scrollWidth: el.scrollWidth,
        clientWidth: el.clientWidth,
        whiteSpace: getComputedStyle(el).whiteSpace,
        height: el.getBoundingClientRect().height,
      }))
      check(collapsed.scrollWidth > collapsed.clientWidth, '折叠时长路径发生省略截断（scrollWidth > clientWidth）')
      checkEqual(collapsed.whiteSpace, 'nowrap', '折叠路径为单行')
      await shot(page, '01-detail-fallback-1120x720.png', VIEW_1120)
      await programButton.click()
      await tick(page, 60)
      const expanded = await programButton.locator('span').evaluate((el) => ({
        scrollWidth: el.scrollWidth,
        clientWidth: el.clientWidth,
        whiteSpace: getComputedStyle(el).whiteSpace,
        height: el.getBoundingClientRect().height,
      }))
      checkEqual(expanded.whiteSpace, 'normal', '点击路径按钮后展开为可换行')
      check(expanded.height > collapsed.height, '展开后的长路径占更多行高')
      check(expanded.scrollWidth <= expanded.clientWidth + 1, '展开后的路径没有横向溢出')
      check((await programButton.getAttribute('class') ?? '').includes('expanded'), '展开后按钮带 expanded 状态')
      await programButton.click()
      check(!(await programButton.getAttribute('class') ?? '').includes('expanded'), '再次点击收起路径')

      // right-click context menu on the list item
      await page.locator('.game-item').click({ button: 'right' })
      const contextMenu = page.locator('.context-menu')
      await contextMenu.waitFor({ state: 'visible' })
      checkEqual(
        (await contextMenu.locator('[role="menuitem"]').allInnerTexts()).join('|'),
        '更换图标|编辑游戏',
        '右键菜单提供“更换图标 / 编辑游戏”',
      )
      const box = await contextMenu.boundingBox()
      const vp = page.viewportSize()
      check(box.x >= 0 && box.y >= 0 && box.x + box.width <= vp.width && box.y + box.height <= vp.height, '右键菜单完整位于视口内')
      await shot(page, '02-list-context-menu-1120x720.png', VIEW_1120)
      await contextMenu.getByRole('menuitem', { name: '编辑游戏' }).click()
      await page.locator('.editor-modal').waitFor({ state: 'visible' })
      await waitForEditorReady(page, '雾谷纪行')
      check((await page.locator('.editor-modal #editor-title').innerText()).trim() === '编辑游戏', '右键“编辑游戏”打开编辑弹窗')
      await page.locator('.editor-modal .icon-button').click()
      await page.locator('.editor-modal').waitFor({ state: 'detached' })
      await assertClean(issues, '回退详情场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: main journey
// ---------------------------------------------------------------------------

async function scenarioMainJourney(browser) {
  await runScenario('主流程：空库→添加→取消不改旧图→编辑保存→网盘说明→更多→移出→空库', async () => {
    const { context, page, issues } = await openPage(browser, { seed: {}, viewport: VIEW_1120 })
    try {
      // ---------- empty library ----------
      await page.locator('.empty-library').waitFor({ state: 'visible' })
      await waitFor(
        page,
        () => window.__GAMEHUB_MOCK__.snapshot().calls.some((call) => call.command === 'get_bootstrap'),
        undefined,
        'get_bootstrap 已调用',
      )
      checkEqual(await page.title(), 'GameHub', '页面标题为 GameHub')
      const topbarText = await page.locator('.topbar').innerText()
      check(topbarText.includes('添加游戏') && topbarText.includes('从网盘找回'), '顶栏显示“添加游戏 / 从网盘找回”')
      check((await page.locator('.storage-chip').innerText()).includes('网盘：未连接'), '顶栏网盘状态为“网盘：未连接”')
      check((await page.locator('.window-controls button').count()) === 3, '无边框顶栏提供最小化/最大化/关闭三个自绘窗口按钮')
      await page.locator('.settings-button').click()
      await page.locator('[data-testid="theme-toggle"]').selectOption('light')
      await page.locator('[aria-label="关闭设置"]').click()
      await page.waitForTimeout(120)
      checkEqual(await page.locator('html').getAttribute('data-theme'), 'light', '配色选项可切换到缤纷白')
      checkEqual(await page.evaluate(() => localStorage.getItem('gamehub.theme')), 'light', '缤纷白写入本机偏好')
      const lightTopbarBg = await page.locator('.topbar').evaluate((el) => getComputedStyle(el).backgroundColor)
      check(lightTopbarBg.includes('255, 255, 255'), `缤纷白顶栏背景 (actual ${lightTopbarBg})`)
      await shot(page, '10a-light-theme-1120x720.png', VIEW_1120)
      await page.locator('.settings-button').click()
      await page.locator('[data-testid="theme-toggle"]').selectOption('dark')
      await page.locator('[aria-label="关闭设置"]').click()
      checkEqual(await page.locator('html').getAttribute('data-theme'), 'dark', '配色选项可切回薄荷夜色')
      checkEqual(await page.evaluate(() => localStorage.getItem('gamehub.theme')), 'dark', '深色主题写入本机偏好')
      check((await page.locator('.empty-library .empty-card button').count()) === 1, '空库主区域只有 1 个按钮')
      check((await page.locator('.empty-library .empty-card button').innerText()).includes('添加游戏'), '空库主区域的唯一按钮是“添加游戏”')
      check((await page.locator('.game-list, .game-detail').count()) === 0, '空库不渲染游戏列表或详情')
      await assertNoPageOverflow(page, '空库 1120×720')
      await shot(page, '03-empty-library-1120x720.png', VIEW_1120)

      // ---------- add game + artwork preview ----------
      await page.locator('.empty-card .btn-primary').click()
      const modal = page.locator('.editor-modal')
      await modal.waitFor({ state: 'visible' })
      checkEqual((await modal.locator('#editor-title').innerText()).trim(), '添加游戏', '添加弹窗标题为“添加游戏”')
      check(
        (await modal.getAttribute('role')) === 'dialog' && (await modal.getAttribute('aria-modal')) === 'true',
        '编辑器具备 dialog / aria-modal',
      )

      await modal.locator('.path-picker button').click()
      await waitFor(
        page,
        () => document.querySelector('.path-picker .picked-copy strong')?.textContent?.trim() === 'FogValley.exe',
        undefined,
        '选择程序后显示 FogValley.exe',
      )
      checkEqual(await modal.locator('#game-name').inputValue(), 'FogValley', '选择程序后默认用文件名预填游戏名称')
      await modal.locator('#game-name').fill('雾谷纪行')
      check((await modal.locator('.field-hint span').last().innerText()).includes('4 / 80'), '名称计数显示 4 / 80')
      await modal.locator('.editor-scroll').evaluate((el) => {
        el.scrollTop = 0
      })
      await tick(page, 60)
      await shot(page, '04-editor-add-filled-1120x720.png', VIEW_1120)

      await setPick(page, 'SAVE_DIRECTORY', { path: P.saveDirectory })
      await modal.getByRole('button', { name: '添加存档目录' }).click()
      await waitFor(page, () => document.querySelectorAll('.root-draft-row').length === 1, undefined, '添加一个存档目录草稿')
      const rootRowText = await modal.locator('.root-draft-row').innerText()
      check(
        rootRowText.includes('目录') && rootRowText.includes('FogValley') && rootRowText.includes(P.saveDirectory),
        '存档目录草稿展示类型、名称与完整路径',
      )
      check(!rootRowText.includes('已登记'), '新增存档根不显示“已登记”标签')

      await modal.locator('.artwork-card').nth(0).getByRole('button', { name: '选择海报' }).click()
      await modal.locator('.artwork-card').nth(0).locator('.draft-badge', { hasText: '待保存新图' }).waitFor()
      await waitFor(
        page,
        () => document.querySelector('.artwork-card .poster-drop')?.style.backgroundImage.includes('data:image/png'),
        undefined,
        '海报预览显示 PNG data URL',
      )
      const posterBg1 = await modal.locator('.poster-drop').evaluate((el) => el.style.backgroundImage)
      check(posterBg1.includes('data:image/png'), '海报预览使用 PNG data URL（不引用原选图路径）')
      await modal.locator('.artwork-card').nth(1).getByRole('button', { name: '选择图标' }).click()
      await modal.locator('.icon-preview img').waitFor({ state: 'visible' })
      await modal.locator('.artwork-card').nth(1).locator('.draft-badge', { hasText: '待保存新图' }).waitFor()
      const iconSrc1 = await modal.locator('.icon-preview img').getAttribute('src')
      check(iconSrc1?.startsWith('data:image/png;base64,'), '图标预览为 PNG data URL')

      await modal.locator('.editor-scroll').evaluate((el) => {
        el.scrollTop = el.scrollHeight
      })
      await tick(page, 80)
      await modal.locator('.editor-footer .btn-primary').click({ trial: true })
      await shot(page, '05-editor-artwork-preview-1120x720.png', VIEW_1120)

      await modal.locator('.editor-footer .btn-primary').click()
      await modal.waitFor({ state: 'detached' })
      await waitForDetailTitle(page, '雾谷纪行')
      await waitFor(
        page,
        () => {
          const hero = document.querySelector('.hero-poster')
          const icon = document.querySelector('.game-icon img')
          return !!hero && hero.complete && hero.naturalWidth === 1280 && !!icon && icon.complete && icon.naturalWidth === 256
        },
        undefined,
        '保存后详情海报与列表图标加载完成',
      )
      await waitFor(
        page,
        () => document.querySelector('.game-item .game-item-name')?.textContent?.trim() === '雾谷纪行',
        undefined,
        '保存后列表出现“雾谷纪行”',
      )
      await waitForToast(page, '游戏已保存到本地库')
      await tick(page, 60) // 等 toast 的进入过渡结束（translateY 8px → 0）再量位置
      const toastRect = await page.locator('.toast').boundingBox()
      const footerRects = await page.locator('.detail-footer button').evaluateAll((els) =>
        els.map((el) => {
          const rect = el.getBoundingClientRect()
          return { x: rect.x, y: rect.y, width: rect.width, height: rect.height, text: (el.textContent || '').trim() }
        }),
      )
      const overlapsFooterButton = footerRects.some(
        (rect) =>
          toastRect.x < rect.x + rect.width &&
          toastRect.x + toastRect.width > rect.x &&
          toastRect.y < rect.y + rect.height &&
          toastRect.y + toastRect.height > rect.y,
      )
      check(
        footerRects.length > 0 && !overlapsFooterButton,
        `保存成功 toast 不遮挡详情底部的 更换海报 / 编辑游戏 / 更多 按钮 [toast=${JSON.stringify(toastRect)} footer=${JSON.stringify(footerRects)}]`,
      )
      await shot(page, '06-detail-saved-toast-1120x720.png', VIEW_1120)

      const heroPosterSrc = await page.locator('.hero-poster').getAttribute('src')
      const listIconSrc = await page.locator('.game-icon img').getAttribute('src')
      check((await page.locator('.hero-poster').count()) === 1 && (await page.locator('.hero-fallback').count()) === 0, '保存后详情显示海报图片（不是回退）')
      checkEqual(heroPosterSrc, extractBgUrl(posterBg1), '详情海报与编辑器预览一致')
      checkEqual(listIconSrc, iconSrc1, '列表图标与编辑器预览一致')
      const detailText = await page.locator('.game-detail').innerText()
      check(detailText.includes('1 个存档位置已登记') && detailText.includes(P.saveDirectory), '详情展示已登记的存档位置')
      check(detailText.includes('本机可启动') && detailText.includes('未连接') && detailText.includes('尚未连接真实网盘'), '详情表明本机可启动且网盘未连接')

      let snap = await snapshot(page)
      check(snap.games.length === 1 && snap.games[0].name === '雾谷纪行', 'mock 库中登记 1 款游戏')
      const g1 = snap.games[0]
      check(g1.saveState === 'LOCAL' && g1.revision === 1 && g1.rulesVersion === 1, '首存后 saveState=LOCAL / revision=1 / rulesVersion=1')
      check(g1.roots.length === 1 && g1.roots[0].kind === 'DIRECTORY' && g1.roots[0].path === P.saveDirectory, '首存后登记 1 个存档目录')
      check(g1.posterUrl?.startsWith('[data-url:') && g1.iconUrl?.startsWith('[data-url:'), '后端记录中保存了海报与图标（data URL）')
      check(snap.savedInputs.length === 1, 'save_game 只调用 1 次')
      const in1 = snap.savedInputs[0]
      check(
        in1.gameId === null && in1.expectedRevision === 0 && in1.appearance.expectedRevision === 0 && in1.name === '雾谷纪行',
        '首次 save_game 传输 camelCase 契约字段',
      )
      check(
        in1.roots.length === 1 && in1.roots[0].rootId === null && typeof in1.roots[0].selectionId === 'string' && in1.roots[0].kind === 'DIRECTORY',
        '新存档根提交 rootId=null + selectionId',
      )
      check(in1.appearance.poster.mode === 'REPLACE' && typeof in1.appearance.poster.previewId === 'string', '海报 choice 为 REPLACE + previewId')
      check(in1.appearance.icon.mode === 'REPLACE' && typeof in1.appearance.icon.previewId === 'string', '图标 choice 为 REPLACE + previewId')
      check(typeof in1.programSelectionId === 'string' && in1.programSelectionId.length > 0, '程序提交 pick_local 返回的 selectionId')
      check(snap.calls.every((call) => call.argKeys.length === 1 && call.argKeys[0] === 'input'), '每次 invoke 只有一个 input 入参')
      const commandsUsed = new Set(snap.calls.map((call) => call.command))
      for (const command of ['get_bootstrap', 'begin_edit', 'pick_local', 'preview_artwork', 'save_game', 'get_game']) {
        check(commandsUsed.has(command), `流程实际调用 ${command}`)
      }
      check(snap.unexpectedErrors.length === 0, 'mock 未记录未知命令或契约违规')
      check(snap.edits.length === 0, '保存成功后编辑草稿已销毁')

      await closeToast(page)
      await shot(page, '07-detail-with-artwork-1120x720.png', VIEW_1120)

      // ---------- edit: choose new poster, then cancel; old image must stay ----------
      const savedPosterSrc = await page.locator('.hero-poster').getAttribute('src')
      const savedListIconSrc = await page.locator('.game-icon img').getAttribute('src')
      await page.locator('.detail-footer-left').getByRole('button', { name: '编辑游戏' }).click()
      const editModal = page.locator('.editor-modal')
      await editModal.waitFor({ state: 'visible' })
      await waitForEditorReady(page, '雾谷纪行')
      checkEqual((await editModal.locator('#editor-title').innerText()).trim(), '编辑游戏', '编辑弹窗标题为“编辑游戏”')
      check(
        (await editModal.locator('.root-draft-row').count()) === 1 && (await editModal.locator('.root-draft-row').innerText()).includes('已登记'),
        '编辑弹窗回填已登记存档位置（带“已登记”标签）',
      )
      const oldPosterBg = await editModal.locator('.poster-drop').evaluate((el) => el.style.backgroundImage)
      checkEqual(extractBgUrl(oldPosterBg), savedPosterSrc, '编辑弹窗初始海报为已保存海报')
      check(await editModal.locator('.artwork-card').nth(0).locator('.artwork-actions .text-button').first().isDisabled(), '未拖动时“居中可见区域”按钮禁用')
      await editModal.locator('#game-name').fill('雾谷纪行（未保存草稿）')
      await setPick(page, 'POSTER', { path: P.posterAlt })
      await editModal.locator('.artwork-card').nth(0).getByRole('button', { name: '更换海报' }).click()
      await editModal.locator('.artwork-card').nth(0).locator('.draft-badge', { hasText: '待保存新图' }).waitFor()
      const draftPosterBg = await editModal.locator('.poster-drop').evaluate((el) => el.style.backgroundImage)
      check(
        extractBgUrl(draftPosterBg) !== savedPosterSrc && draftPosterBg.includes('data:image/png'),
        '选择新海报后仅在草稿中切换预览',
      )
      await editModal.locator('.editor-footer').getByRole('button', { name: '取消' }).click()
      await editModal.waitFor({ state: 'detached' })
      checkEqual((await page.locator('.game-detail h1').innerText()).trim(), '雾谷纪行', '取消编辑后详情名称保持旧值')
      checkEqual(await page.locator('.hero-poster').getAttribute('src'), savedPosterSrc, '取消编辑后海报保持旧图')
      checkEqual((await page.locator('.game-item .game-item-name').innerText()).trim(), '雾谷纪行', '取消编辑后列表名称保持旧值')
      snap = await snapshot(page)
      check(snap.savedInputs.length === 1 && snap.games[0].name === '雾谷纪行', '取消编辑未调用 save_game、后端记录未改')
      check(
        snap.edits.length === 0 && snap.calls.filter((call) => call.command === 'cancel_edit').length === 1,
        '取消时调用 cancel_edit 并清理草稿',
      )

      // ---------- edit again: rename + add save file + replace poster/icon + drag focus, then save ----------
      await page.locator('.detail-footer-left').getByRole('button', { name: '编辑游戏' }).click()
      const edit2 = page.locator('.editor-modal')
      await edit2.waitFor({ state: 'visible' })
      await waitForEditorReady(page, '雾谷纪行')
      checkEqual(
        extractBgUrl(await edit2.locator('.poster-drop').evaluate((el) => el.style.backgroundImage)),
        savedPosterSrc,
        '重新打开编辑时草稿已丢弃，显示已保存海报',
      )
      await edit2.locator('#game-name').fill('雾谷纪行：重制版')
      await setPick(page, 'SAVE_FILE', { path: P.saveFile })
      await edit2.getByRole('button', { name: '添加存档文件' }).click()
      await waitFor(page, () => document.querySelectorAll('.root-draft-row').length === 2, undefined, '新增单文件存档根')
      const rootRows = await edit2.locator('.root-draft-row').allInnerTexts()
      check(
        rootRows[0].includes('目录') && rootRows[0].includes('已登记') && rootRows[1].includes('文件') && rootRows[1].includes('slot01.sav') && !rootRows[1].includes('已登记'),
        '编辑中新增单文件存档根，旧根保持“已登记”',
      )

      await setPick(page, 'POSTER', { path: P.posterAlt })
      await edit2.locator('.artwork-card').nth(0).getByRole('button', { name: '更换海报' }).click()
      await edit2.locator('.artwork-card').nth(0).locator('.draft-badge', { hasText: '待保存新图' }).waitFor()
      const bgAlt = await edit2.locator('.poster-drop').evaluate((el) => el.style.backgroundImage)
      check(extractBgUrl(bgAlt) !== savedPosterSrc, '新海报预览替换了旧海报')
      await setPick(page, 'ICON', { path: P.iconAlt })
      await edit2.locator('.artwork-card').nth(1).getByRole('button', { name: '更换图标' }).click()
      await edit2.locator('.artwork-card').nth(1).locator('.draft-badge', { hasText: '待保存新图' }).waitFor()
      const iconAltSrc = await edit2.locator('.icon-preview img').getAttribute('src')
      check(iconAltSrc !== savedListIconSrc && iconAltSrc?.startsWith('data:image/png'), '新图标预览替换了旧图标')

      // drag the poster preview to adjust the visible area (posterFocus); the preview must move with it
      await edit2.locator('.poster-drop').scrollIntoViewIfNeeded()
      const posterBox = await edit2.locator('.poster-drop').boundingBox()
      const focusBefore = await edit2.locator('.poster-drop').evaluate((el) => getComputedStyle(el).backgroundPosition)
      await page.mouse.move(posterBox.x + posterBox.width / 2, posterBox.y + posterBox.height / 2)
      await page.mouse.down()
      await page.mouse.move(posterBox.x + posterBox.width / 2 - 70, posterBox.y + posterBox.height / 2 - 20, { steps: 6 })
      await page.mouse.up()
      await tick(page, 60)
      const focusAfter = await edit2.locator('.poster-drop').evaluate((el) => getComputedStyle(el).backgroundPosition)
      const resetFocus = edit2.locator('.artwork-card').nth(0).locator('.artwork-actions .text-button').first()
      check(!(await resetFocus.isDisabled()), '拖动海报后“居中可见区域”变为可用（posterFocus 已改变）')
      check(focusAfter !== focusBefore, `拖动后海报预览的可见区域随 posterFocus 移动（backgroundPosition ${focusBefore} → ${focusAfter}）`)
      await resetFocus.click()
      await tick(page, 40)
      checkEqual(
        await edit2.locator('.poster-drop').evaluate((el) => getComputedStyle(el).backgroundPosition),
        '50% 50%',
        '点击“居中可见区域”把预览恢复为 50% 50%',
      )
      check(await resetFocus.isDisabled(), '重置居中后“居中可见区域”按钮恢复禁用')

      await edit2.locator('.editor-scroll').evaluate((el) => {
        el.scrollTop = el.scrollHeight
      })
      await tick(page, 80)
      await shot(page, '08-editor-edit-draft-1120x720.png', VIEW_1120)

      await edit2.locator('.editor-footer .btn-primary').click()
      await edit2.waitFor({ state: 'detached' })
      await waitForDetailTitle(page, '雾谷纪行：重制版')
      await waitFor(
        page,
        () => document.querySelector('.game-item .game-item-name')?.textContent?.trim() === '雾谷纪行：重制版',
        undefined,
        '保存后列表名称更新为“雾谷纪行：重制版”',
      )
      await waitFor(
        page,
        () => {
          const hero = document.querySelector('.hero-poster')
          const icon = document.querySelector('.game-icon img')
          return !!hero && hero.complete && hero.naturalWidth === 1280 && !!icon && icon.complete && icon.naturalWidth === 256
        },
        undefined,
        '编辑保存后海报与图标加载完成',
      )
      const newHeroSrc = await page.locator('.hero-poster').getAttribute('src')
      const newIconSrc = await page.locator('.game-icon img').getAttribute('src')
      check(newHeroSrc === extractBgUrl(bgAlt) && newHeroSrc !== savedPosterSrc, '保存后详情海报替换为新图')
      check(newIconSrc === iconAltSrc && newIconSrc !== savedListIconSrc, '保存后列表图标替换为新图')
      await waitForToast(page, '游戏已保存到本地库')
      snap = await snapshot(page)
      check(snap.savedInputs.length === 2 && snap.games.length === 1, '编辑保存后仍只有 1 款游戏，save_game 共 2 次')
      const g2 = snap.games[0]
      const in2 = snap.savedInputs[1]
      check(g2.revision === 2 && g2.rulesVersion === 2, '编辑后 revision=2、rulesVersion=2')
      check(
        g2.roots.length === 2 && g2.roots[0].path === P.saveDirectory && g2.roots[1].kind === 'FILE' && g2.roots[1].path === P.saveFile,
        '编辑后登记 2 个存档根（目录 + 单文件）',
      )
      check(in2.gameId === g2.gameId && in2.expectedRevision === 1 && in2.appearance.expectedRevision === 1, '编辑 save_game 带原 gameId 与 expectedRevision=1')
      check(in2.roots[0].rootId === g2.roots[0].rootId && in2.roots[0].selectionId === null, '旧存档根以 rootId 保留，selectionId=null')
      check(in2.roots[1].rootId === null && typeof in2.roots[1].selectionId === 'string', '新增存档文件以 selectionId 提交')
      check(in2.appearance.poster.mode === 'REPLACE' && in2.appearance.icon.mode === 'REPLACE', '海报与图标分别提交 REPLACE')
      check(
        Math.abs(in2.appearance.posterFocus.x - 0.5) < 0.001 && Math.abs(in2.appearance.posterFocus.y - 0.5) < 0.001,
        '“居中可见区域”提交 posterFocus=0.5/0.5',
      )
      const infoKeys = await page.locator('.info-row .info-key').allInnerTexts()
      checkEqual(infoKeys.join('|'), '游戏程序|存档目录|存档文件', '详情路径区按程序 / 存档目录 / 存档文件展示')
      const detailText2 = await page.locator('.game-detail').innerText()
      check(detailText2.includes('2 个存档位置已登记'), '详情本地进度显示 2 个位置')
      check(detailText2.includes(P.saveFile), '详情展示新增存档文件路径')

      const pathButtons = page.locator('.info-panel .path-button')
      checkEqual(await pathButtons.count(), 3, '详情有 3 个可展开路径')
      const programButton = pathButtons.first()
      checkEqual(await programButton.getAttribute('title'), P.program, '路径按钮 title 为完整路径')
      await programButton.click()
      check((await programButton.getAttribute('class') ?? '').includes('expanded'), '点击路径按钮后展开')
      checkEqual(await programButton.locator('span').evaluate((el) => getComputedStyle(el).whiteSpace), 'normal', '展开后路径换行显示')
      await programButton.click()
      check(!(await programButton.getAttribute('class') ?? '').includes('expanded'), '再次点击收起路径')

      await closeToast(page)
      await shot(page, '09-detail-edited-1120x720.png', VIEW_1120)

      // ---------- storage dialog: real connection form, still honestly disconnected ----------
      await page.locator('.topbar').getByRole('button', { name: '从网盘找回' }).click()
      const storageDialog = page.locator('.storage-dialog')
      await storageDialog.waitFor({ state: 'visible' })
      checkEqual((await storageDialog.locator('#storage-title').innerText()).trim(), '连接网盘', '网盘入口打开真实连接表单')
      checkEqual((await storageDialog.locator('.storage-status-card strong').innerText()).trim(), '未连接', '网盘状态卡为“未连接”')
      check(
        (await storageDialog.locator('.storage-status-card').getAttribute('class') ?? '').includes('is-disconnected'),
        '网盘状态卡使用未连接样式',
      )
      check(
        !(await storageDialog.locator('.is-connected').count()) && !(await storageDialog.locator('.storage-status-card').evaluate((el) => el.classList.contains('is-connected'))),
        '网盘弹窗不存在已连接状态元素',
      )
      const storageText = await storageDialog.innerText()
      check(
        storageText.includes('一键连接夸克（推荐）') && storageText.includes('GameHub 已内置 OpenList') && storageText.includes('打开授权页'),
        '未连接时显示内置 OpenList 一键入口，不要求用户先安装连接器',
      )
      check(!storageText.includes('夸克 ·') && !/\bsnap-/.test(storageText), '未伪造云端快照或网盘条目')
      const storageButtons = (await storageDialog.getByRole('button').allInnerTexts()).map((text) => text.trim())
      check(
        storageButtons.includes('一键启动内置 OpenList 并打开授权页') && storageButtons.includes('知道了'),
        '未连接时显示一键启动按钮且没有伪造上传入口',
      )
      check(!(await storageDialog.locator('[data-testid="storage-connect-form"]').isVisible()), '已有 OpenList 的高级手动表单默认折叠')
      await storageDialog.locator('.storage-manual summary').click()
      check(await storageDialog.locator('[data-testid="storage-connect-form"]').isVisible(), '高级手动表单可展开作为后备')
      await storageDialog.locator('.storage-manual summary').click()
      await shot(page, '10-storage-disconnected-1120x720.png', VIEW_1120)
      await storageDialog.getByRole('button', { name: '知道了' }).click()
      await storageDialog.waitFor({ state: 'detached' })
      await page.locator('.storage-chip').click()
      await storageDialog.waitFor({ state: 'visible' })
      checkEqual((await storageDialog.locator('#storage-title').innerText()).trim(), '连接网盘', '顶栏网盘状态 chip 同样打开连接表单')
      await page.keyboard.press('Escape')
      await storageDialog.waitFor({ state: 'detached' })
      check((await page.locator('.storage-dialog').count()) === 0, 'Escape 关闭网盘说明弹窗')

      // ---------- more menu, open location, unlink ----------
      const moreButton = page.locator('.more-wrap > button')
      await moreButton.scrollIntoViewIfNeeded()
      await moreButton.click()
      const moreMenu = page.locator('.more-menu')
      await moreMenu.waitFor({ state: 'visible' })
      const moreBox = await moreMenu.boundingBox()
      const vp = page.viewportSize()
      check(
        moreBox.x >= 0 && moreBox.y >= 0 && moreBox.x + moreBox.width <= vp.width && moreBox.y + moreBox.height <= vp.height,
        '“更多”菜单完整位于 1120×720 视口内',
      )
      checkEqual(
        (await moreMenu.locator('[role="menuitem"]').allInnerTexts()).join('|'),
        '编辑游戏与外观|打开程序位置|移出列表',
        '“更多”菜单顺序：编辑 / 打开位置 / 移出',
      )
      await shot(page, '11-more-menu-1120x720.png', VIEW_1120)
      await page.keyboard.press('Escape')
      await moreMenu.waitFor({ state: 'detached' })
      check((await page.locator('.more-menu').count()) === 0, 'Escape 关闭“更多”菜单')

      await moreButton.click()
      await moreMenu.waitFor({ state: 'visible' })
      await page.locator('.hero-tags').click()
      await moreMenu.waitFor({ state: 'detached' })
      check((await page.locator('.more-menu').count()) === 0, '点击菜单外部关闭“更多”菜单')

      await moreButton.click()
      await moreMenu.waitFor({ state: 'visible' })
      await moreMenu.getByRole('menuitem', { name: '打开程序位置' }).click()
      await waitFor(
        page,
        () => {
          const calls = window.__GAMEHUB_MOCK__.snapshot().calls
          const last = calls[calls.length - 1]
          return !!last && last.command === 'open_location'
        },
        undefined,
        'open_location 已调用',
      )
      snap = await snapshot(page)
      const openCall = snap.calls.find((call) => call.command === 'open_location')
      check(openCall?.input.gameId === g2.gameId, '“打开程序位置”调用 open_location({gameId})')
      await moreMenu.waitFor({ state: 'detached' })

      // cancel the unlink confirmation first
      await moreButton.click()
      await moreMenu.waitFor({ state: 'visible' })
      await moreMenu.getByRole('menuitem', { name: '移出列表' }).click()
      const dialog = page.locator('.action-dialog')
      await dialog.waitFor({ state: 'visible' })
      checkEqual((await dialog.locator('#action-title').innerText()).trim(), '移出游戏列表？', '移出确认弹窗标题')
      const desc = await dialog.locator('#action-desc').innerText()
      check(
        desc.includes('雾谷纪行：重制版') && desc.includes('不会删除游戏程序、存档或云端历史') && desc.includes('配图会保留'),
        '确认弹窗写明游戏名与不会删除的范围',
      )
      checkEqual((await dialog.locator('.btn-danger').innerText()).trim(), '移出列表', '确认按钮为危险色“移出列表”')
      await shot(page, '12-unlink-confirm-1120x720.png', VIEW_1120)
      await dialog.getByRole('button', { name: '取消' }).click()
      await dialog.waitFor({ state: 'detached' })
      checkEqual((await page.locator('.game-detail h1').innerText()).trim(), '雾谷纪行：重制版', '取消移出后游戏仍在')

      await moreButton.scrollIntoViewIfNeeded()
      await moreButton.click()
      await moreMenu.waitFor({ state: 'visible' })
      await moreMenu.getByRole('menuitem', { name: '移出列表' }).click()
      await dialog.waitFor({ state: 'visible' })
      await dialog.locator('.btn-danger').click()
      await dialog.waitFor({ state: 'detached' })
      await page.locator('.empty-library').waitFor({ state: 'visible' })
      await waitFor(
        page,
        () => document.querySelector('.toast span')?.textContent?.includes('移出列表') === true,
        undefined,
        '移出成功提示出现',
      )
      check((await page.locator('.toast span').innerText()).includes('游戏文件和存档没有被删除'), '移出成功提示说明未删除游戏文件和存档')
      snap = await snapshot(page)
      check(snap.games.length === 0 && snap.edits.length === 0, '移出后 mock 库为空且无残留草稿')
      const unlinkCalls = snap.calls.filter((call) => call.command === 'unlink_game')
      check(
        unlinkCalls.length === 1 && typeof unlinkCalls[0].input.requestId === 'string' && unlinkCalls[0].input.requestId.length > 8,
        '确认移出调用 unlink_game 并带 requestId',
      )
      check(
        (await page.locator('.empty-library .empty-card button').count()) === 1 &&
          (await page.locator('.empty-library .empty-card button').innerText()).includes('添加游戏'),
        '移出后回到只有添加入口的空库',
      )
      check((await page.locator('.game-detail, .game-item').count()) === 0, '移出后不残留列表项或详情')
      await shot(page, '13-empty-after-unlink-1120x720.png', VIEW_1120)

      // every command the UI actually used is covered by the mock, nothing else called
      const known = new Set([
        'get_bootstrap',
        'list_games',
        'get_game',
        'begin_edit',
        'cancel_edit',
        'pick_local',
        'preview_artwork',
        'save_game',
        'unlink_game',
        'launch_game',
        'open_location',
        'get_task',
        'get_request',
        'plan_action',
        'start_action',
        'resume_task',
        'cancel_task',
        'list_recovery_items',
        'list_snapshots',
      ])
      check(snap.calls.every((call) => known.has(call.command)), '主流程只调用了合同内的真实命令')
      await assertClean(issues, '主流程场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: 900x600 minimum window
// ---------------------------------------------------------------------------

async function scenarioMinWindow(browser) {
  await runScenario('最小窗口 900×600：详情 / 更多菜单 / 编辑器 / 空库不溢出', async () => {
    const seed = {
      games: [
        {
          gameId: 'game-seed-1',
          name: '雾谷纪行：重制版',
          programPath: P.program,
          poster: true,
          icon: true,
          roots: [
            { rootId: 'root-seed-1', kind: 'DIRECTORY', path: P.saveDirectory },
            { rootId: 'root-seed-2', kind: 'FILE', path: P.saveFile },
          ],
          saveState: 'LOCAL',
        },
      ],
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_900 })
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行：重制版')
      await waitFor(
        page,
        () => {
          const img = document.querySelector('.hero-poster')
          return !!img && img.complete && img.naturalWidth === 1280
        },
        undefined,
        '900×600 详情海报加载完成',
      )
      await assertNoPageOverflow(page, '900×600 详情')

      const topbarItems = await page.evaluate(() =>
        Array.from(document.querySelectorAll('.topbar .brand, .top-actions > *')).map((el) => {
          const rect = el.getBoundingClientRect()
          return { x: rect.x, right: rect.right, y: rect.y, bottom: rect.bottom, text: (el.innerText || '').replace(/\s+/g, ' ').trim() }
        }),
      )
      checkEqual(topbarItems.length, 5, '顶栏含品牌 + 添加游戏 + 从网盘找回 + 网盘状态 + 主题切换')
      for (const item of topbarItems) {
        check(
          item.x >= 0 && item.right <= 900 && item.y >= 0 && item.bottom <= 64.5,
          `顶栏项在 900 宽内且未溢出：「${item.text}」[${item.x.toFixed(0)}, ${item.right.toFixed(0)}]`,
        )
      }
      check(
        topbarItems.every((a, i) => topbarItems.every((b, j) => i === j || a.right <= b.x + 0.5 || b.right <= a.x + 0.5)),
        '顶栏各项互不重叠',
      )
      const statusColumns = await page.locator('.status-grid').evaluate((el) => getComputedStyle(el).gridTemplateColumns.split(' ').length)
      checkEqual(statusColumns, 2, '900×600 下状态卡为 2 列')
      const listWidth = await page.locator('.game-list').evaluate((el) => el.getBoundingClientRect().width)
      check(listWidth >= 180 && listWidth <= 225, `900×600 下左栏宽度 ${listWidth}px（≈220px 设计值）`)
      await shot(page, '14-detail-900x600.png', VIEW_900)

      const pane = page.locator('.detail-pane')
      await pane.evaluate((el) => {
        el.scrollTop = el.scrollHeight
      })
      await tick(page, 80)
      const moreButton = page.locator('.more-wrap > button')
      await moreButton.scrollIntoViewIfNeeded()
      const moreButtonBox = await moreButton.boundingBox()
      check(
        moreButtonBox.x >= 0 && moreButtonBox.y >= 0 && moreButtonBox.x + moreButtonBox.width <= 900 && moreButtonBox.y + moreButtonBox.height <= 600,
        '滚到底部后“更多”按钮完整可见',
      )
      await moreButton.click()
      const moreMenu = page.locator('.more-menu')
      await moreMenu.waitFor({ state: 'visible' })
      const menuBox = await moreMenu.boundingBox()
      const paneBox = await pane.boundingBox()
      check(
        menuBox.x >= 0 && menuBox.y >= 0 && menuBox.x + menuBox.width <= 900 && menuBox.y + menuBox.height <= 600,
        '900×600 下“更多”菜单完整位于视口内',
      )
      check(
        menuBox.y >= paneBox.y - 0.5 && menuBox.y + menuBox.height <= paneBox.y + paneBox.height + 0.5,
        '“更多”菜单没有被详情滚动容器裁切',
      )
      await shot(page, '15-more-menu-900x600.png', VIEW_900)
      await page.keyboard.press('Escape')
      await moreMenu.waitFor({ state: 'detached' })

      // editor at 900x600
      await page.locator('.detail-footer-left').getByRole('button', { name: '编辑游戏' }).click()
      const modal = page.locator('.editor-modal')
      await modal.waitFor({ state: 'visible' })
      await waitForEditorReady(page, '雾谷纪行：重制版')
      const modalBox = await modal.boundingBox()
      check(
        modalBox.x >= 0 && modalBox.y >= 0 && modalBox.x + modalBox.width <= 900 && modalBox.y + modalBox.height <= 600,
        '900×600 下编辑弹窗完整位于视口内',
      )
      const editorOverflow = await modal.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth, sh: el.scrollHeight, ch: el.clientHeight }))
      check(editorOverflow.sw <= editorOverflow.cw + 1, '900×600 下编辑弹窗没有横向溢出')
      checkEqual(
        await modal.locator('.artwork-grid').evaluate((el) => getComputedStyle(el).gridTemplateColumns.split(' ').length),
        1,
        '900×600 下外观区改为 1 列',
      )
      await modal.locator('.editor-footer .btn-primary').click({ trial: true })
      await shot(page, '16-editor-900x600.png', VIEW_900)
      await modal.locator('.editor-scroll').evaluate((el) => {
        el.scrollTop = el.scrollHeight
      })
      await tick(page, 80)
      const scrollOverflow = await modal.locator('.editor-scroll').evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth }))
      check(scrollOverflow.sw <= scrollOverflow.cw + 1, '900×600 下编辑内容滚动区没有横向溢出')
      const saveBox = await modal.locator('.editor-footer .btn-primary').boundingBox()
      check(saveBox.y + saveBox.height <= 600 && saveBox.x + saveBox.width <= 900, '滚动到外观区后底部“保存修改”仍完整可见')
      await modal.locator('.editor-footer .btn-primary').click({ trial: true })
      await shot(page, '17-editor-artwork-900x600.png', VIEW_900)
      await page.keyboard.press('Escape')
      await modal.waitFor({ state: 'detached' })
      check((await page.locator('.editor-modal').count()) === 0, 'Escape 关闭编辑器，草稿取消')
      await assertClean(issues, '900×600 详情与编辑场景')

      const empty = await openPage(browser, { seed: {}, viewport: VIEW_900 })
      try {
        await empty.page.locator('.empty-library').waitFor({ state: 'visible' })
        await waitFor(
          empty.page,
          () => window.__GAMEHUB_MOCK__.snapshot().calls.some((call) => call.command === 'get_bootstrap'),
          undefined,
          '900×600 空库 get_bootstrap 已调用',
        )
        await assertNoPageOverflow(empty.page, '900×600 空库')
        const cardBox = await empty.page.locator('.empty-card').boundingBox()
        check(cardBox.x >= 0 && cardBox.y >= 64 && cardBox.x + cardBox.width <= 900 && cardBox.y + cardBox.height <= 600, '900×600 下空库卡片完整可见')
        await shot(empty.page, '18-empty-library-900x600.png', VIEW_900)
        await assertClean(empty.issues, '900×600 空库场景')
      } finally {
        await empty.context.close()
      }
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: business errors stay in the editor and can be corrected
// ---------------------------------------------------------------------------

async function scenarioEditorErrors(browser) {
  await runScenario('业务错误：PROGRAM_ALREADY_REGISTERED / ROOT_MIXED_DIRECTORY 留在编辑器并显示纯文本，可修正后保存', async () => {
    const seed = {
      games: [
        {
          gameId: 'game-seed-old',
          name: '旧港来信',
          programPath: P.program,
          roots: [],
          saveState: 'NOT_CONFIGURED',
        },
      ],
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_1120 })
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '旧港来信')
      await page.locator('[data-testid="add-game"]').click()
      const modal = page.locator('.editor-modal')
      await modal.waitFor({ state: 'visible' })
      await waitForEditorReady(page, '')
      await modal.locator('.path-picker button').click()
      await waitFor(
        page,
        () => document.querySelector('.path-picker .picked-copy strong')?.textContent?.trim() === 'FogValley.exe',
        undefined,
        '选择程序 FogValley.exe',
      )
      await modal.locator('#game-name').fill('重复测试游戏')
      await modal.locator('.editor-footer .btn-primary').click()
      const formError = modal.locator('.form-error')
      await formError.waitFor({ state: 'visible' })
      const duplicateMessage = (await formError.locator('p').innerText()).trim()
      check(
        duplicateMessage.includes('已登记为“旧港来信”') && duplicateMessage.includes('无需重复添加'),
        `PROGRAM_ALREADY_REGISTERED 文案显示在编辑器内：「${duplicateMessage}」`,
      )
      check((await modal.count()) === 1 && (await modal.getAttribute('role')) === 'dialog', '业务失败后编辑器没有关闭')
      checkEqual(await modal.locator('#game-name').inputValue(), '重复测试游戏', '业务失败后仍保留用户输入')
      let snap = await snapshot(page)
      check(snap.games.length === 1 && snap.savedInputs.length === 0, '业务失败没有写入新游戏')
      check(snap.edits.length === 1, '业务失败后编辑草稿仍保留，可修改重试')
      checkEqual(snap.businessErrors[snap.businessErrors.length - 1].code, 'PROGRAM_ALREADY_REGISTERED', 'mock 返回 PROGRAM_ALREADY_REGISTERED')
      check((await formError.locator('p').evaluate((el) => el.children.length)) === 0, '错误文案以纯文本节点渲染（无 HTML 注入）')
      await shot(page, '19-editor-error-duplicate-program-1120x720.png', VIEW_1120)

      // change the program to a fresh executable, then choose the install directory as a save root
      await setPick(page, 'PROGRAM', { path: P.program2 })
      await modal.locator('.path-picker button').click()
      await waitFor(
        page,
        () => document.querySelector('.path-picker .picked-copy strong')?.textContent?.trim() === 'SecondGame.exe',
        undefined,
        '更换程序为 SecondGame.exe',
      )
      await setPick(page, 'SAVE_DIRECTORY', { path: P.secondGameDirectory })
      await modal.getByRole('button', { name: '添加存档目录' }).click()
      await waitFor(page, () => document.querySelectorAll('.root-draft-row').length === 1, undefined, '添加混合目录草稿')
      await modal.locator('.editor-footer .btn-primary').click()
      await waitFor(
        page,
        () => document.querySelector('.form-error p')?.textContent?.includes('这个目录包含游戏程序') === true,
        undefined,
        'ROOT_MIXED_DIRECTORY 文案出现',
      )
      const mixedMessage = (await modal.locator('.form-error p').innerText()).trim()
      check(mixedMessage.includes('属于安装或混合目录') && mixedMessage.includes('请选择该游戏专用的存档子目录'), `ROOT_MIXED_DIRECTORY 文案显示在编辑器内：「${mixedMessage}」`)
      check((await modal.count()) === 1, 'ROOT_MIXED_DIRECTORY 失败后编辑器仍然没有关闭')
      checkEqual(await modal.locator('#game-name').inputValue(), '重复测试游戏', '第二次失败后仍保留名称输入')
      snap = await snapshot(page)
      checkEqual(snap.businessErrors[snap.businessErrors.length - 1].code, 'ROOT_MIXED_DIRECTORY', 'mock 返回 ROOT_MIXED_DIRECTORY')
      check(snap.games.length === 1 && snap.savedInputs.length === 0 && snap.edits.length === 1, '第二次业务失败同样未写入游戏、未丢弃草稿')
      await shot(page, '20-editor-error-mixed-directory-1120x720.png', VIEW_1120)

      // correct the root: pick a dedicated subdirectory, remove the mixed one, then save
      await setPick(page, 'SAVE_DIRECTORY', { path: P.secondGameSaves })
      await modal.getByRole('button', { name: '添加存档目录' }).click()
      await waitFor(page, () => document.querySelectorAll('.root-draft-row').length === 2, undefined, '添加合法存档子目录草稿')
      const rows = modal.locator('.root-draft-row')
      let invalidIndex = -1
      for (let index = 0; index < (await rows.count()); index += 1) {
        const title = await rows.nth(index).locator('.root-draft-copy span').getAttribute('title')
        if (title === P.secondGameDirectory) invalidIndex = index
      }
      check(invalidIndex >= 0, '能在草稿列表中定位混合目录对应的行')
      await rows.nth(invalidIndex).getByRole('button', { name: '移除' }).click()
      await waitFor(page, () => document.querySelectorAll('.root-draft-row').length === 1, undefined, '移除混合目录草稿')
      check((await rows.first().innerText()).includes(P.secondGameSaves), '仅保留专用存档子目录草稿')
      await modal.locator('.editor-footer .btn-primary').click()
      await modal.waitFor({ state: 'detached' })
      await waitForDetailTitle(page, '重复测试游戏')
      check((await page.locator('.game-item .game-item-name').allInnerTexts()).join('|') === '旧港来信|重复测试游戏', '修正后保存成功，列表出现新游戏')
      snap = await snapshot(page)
      check(snap.games.length === 2 && snap.savedInputs.length === 1 && snap.edits.length === 0, '修正后仅成功写入 1 款新游戏')
      const added = snap.games.find((game) => game.gameId !== 'game-seed-old')
      check(added.programPath === P.program2 && added.roots.length === 1 && added.roots[0].path === P.secondGameSaves && added.saveState === 'LOCAL', '新游戏保存了修正后的程序与专用存档目录')
      await assertClean(issues, '编辑器业务错误场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: launch -> running state, no edit / more actions offered
// ---------------------------------------------------------------------------

async function scenarioLaunch(browser) {
  await runScenario('启动：launch_game → 运行中状态，运行中不提供编辑或空的更多菜单', async () => {
    const seed = {
      games: [
        {
          gameId: 'game-seed-1',
          name: '雾谷纪行',
          programPath: P.program,
          poster: true,
          icon: true,
          roots: [{ rootId: 'root-seed-1', kind: 'DIRECTORY', path: P.saveDirectory }],
          saveState: 'LOCAL',
        },
      ],
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_1120 })
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行')
      const launch = page.locator('.btn-launch')
      checkEqual(await textOf(launch), '开始游戏', 'LOCAL 状态的主按钮为“开始游戏”')
      await launch.click()
      await waitFor(page, () => document.querySelector('.btn-launch')?.textContent?.includes('运行中') === true, undefined, '主按钮变为“运行中”')
      await waitForToast(page, '游戏已启动')
      check(await launch.isDisabled(), '运行中主按钮禁用')
      check((await page.locator('.hero-tags .tag-live').innerText()).includes('运行中'), '详情标签显示“运行中”')
      check((await page.locator('.game-item .run-note').innerText()).includes('运行中'), '左栏列表项保留“运行中”标识')
      let snap = await snapshot(page)
      const launchCall = snap.calls.find((call) => call.command === 'launch_game')
      check(
        !!launchCall && launchCall.input.gameId === 'game-seed-1' && typeof launchCall.input.requestId === 'string' && launchCall.input.requestId.length > 8,
        '点击主按钮调用 launch_game({gameId, requestId})',
      )
      check(snap.games[0].processState === 'RUNNING' && snap.running.includes('game-seed-1'), 'mock 中游戏进入 RUNNING')
      check((await page.locator('.detail-footer-left button').count()) === 0, '运行中不提供编辑 / 更换海报按钮（allowedActions 仅 RUNNING）')
      check((await page.locator('.more-wrap').count()) === 0, '运行中且无更多动作时不渲染“更多”按钮（避免空菜单）')
      await closeToast(page)
      await shot(page, '21-running-game-1120x720.png', VIEW_1120)
      await assertClean(issues, '启动运行场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: get_bootstrap failure -> fatal state -> retry
// ---------------------------------------------------------------------------

async function scenarioBootstrapFailure(browser) {
  await runScenario('读取失败：get_bootstrap 业务失败显示错误页，不创建空库；重试后恢复', async () => {
    const { context, page, issues } = await openPage(browser, {
      seed: {
        failNext: {
          get_bootstrap: {
            code: 'LIBRARY_IO',
            message: '无法读取本地游戏库文件，请检查磁盘或恢复备份',
            next: 'RETRY_OR_CHECK_DISK',
          },
        },
      },
      viewport: VIEW_1120,
    })
    try {
      await page.locator('.center-state-error').waitFor({ state: 'visible' })
      check((await page.locator('.center-state-error h1').innerText()).trim() === '无法读取本地游戏库', '读取失败显示“无法读取本地游戏库”')
      const errorText = await page.locator('.center-state-error').innerText()
      check(errorText.includes('无法读取本地游戏库文件') && errorText.includes('没有创建空库'), '错误页给出后端消息并说明不会创建空库')
      check((await page.locator('.empty-library').count()) === 0, '读取失败时不显示空库添加入口')
      await shot(page, '22-bootstrap-error-1120x720.png', VIEW_1120)
      await page.locator('.center-state-error').getByRole('button', { name: '重试读取' }).click()
      await page.locator('.empty-library').waitFor({ state: 'visible' })
      const snap = await snapshot(page)
      check(
        snap.calls.filter((call) => call.command === 'get_bootstrap').length === 2 && snap.games.length === 0,
        '点击“重试读取”再次调用 get_bootstrap 并进入空库',
      )
      check((await page.locator('.storage-chip').innerText()).includes('网盘：未连接'), '重试后顶栏仍为网盘未连接')
      await assertClean(issues, '读取失败场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: local save actions (backup → restore → clear → undo → errors)
// ---------------------------------------------------------------------------

const ACTION_GAME_SEED = {
  gameId: 'game-seed-1',
  name: '雾谷纪行',
  programPath: P.program,
  poster: true,
  icon: true,
  roots: [{ rootId: 'root-seed-1', kind: 'DIRECTORY', path: P.saveDirectory }],
  saveState: 'LOCAL',
}

function actionDialogLocators(page) {
  return {
    localDialog: page.locator('[data-testid="local-saves-dialog"]'),
    confirmDialog: page.locator('[data-testid="action-confirm"]'),
  }
}

async function scenarioLocalActions(browser) {
  await runScenario('本地存档：备份快照 → 恢复差异确认 → 清空取消/确认 → 撤销清空 → 错误/失败展示', async () => {
    const seed = { games: [ACTION_GAME_SEED], taskStepMs: 40 }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_1120 })
    const { localDialog, confirmDialog } = actionDialogLocators(page)
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行')

      // ---------- detail entry ----------
      const entry = page.locator('.local-saves-entry')
      await entry.waitFor({ state: 'visible' })
      await waitFor(
        page,
        () => (document.querySelector('.local-saves-entry-summary')?.textContent || '').includes('尚无本地快照'),
        undefined,
        '详情本地存档摘要读取完成（空快照）',
      )
      const entryText = await entry.innerText()
      check(entryText.includes('本地快照（仅本机，不是网盘）'), '详情本地存档区明确“本地快照（仅本机，不是网盘）”')
      check(
        entryText.includes('上传云备份只新增云端快照，不会删除本地存档'),
        '详情注明上传云备份只新增云端快照、不删除本地',
      )
      check(
        (await entry.locator('button').count()) === 1 && (await entry.locator('button').innerText()).trim() === '本地存档',
        '本地存档区只有一个次要“本地存档”入口',
      )
      check(
        !(await entry.locator('button').evaluate((el) => el.classList.contains('btn-primary'))),
        '本地存档入口不是主按钮样式',
      )
      check((await page.locator('.storage-chip').innerText()).includes('网盘：未连接'), '本地快照入口出现后网盘仍诚实显示未连接')
      let snap = await snapshot(page)
      check(
        snap.calls.some((call) => call.command === 'list_snapshots' && call.input.gameId === 'game-seed-1') &&
          snap.calls.some((call) => call.command === 'list_recovery_items' && call.input.gameId === 'game-seed-1'),
        '选中游戏后按 gameId 调用 list_snapshots 与 list_recovery_items',
      )

      await entry.locator('button').click()
      await localDialog.waitFor({ state: 'visible' })
      check(
        (await localDialog.getAttribute('role')) === 'dialog' && (await localDialog.getAttribute('aria-modal')) === 'true',
        '本地存档弹窗具备 dialog / aria-modal',
      )
      check((await localDialog.locator('#local-saves-title').innerText()).includes('雾谷纪行'), '本地存档弹窗标题带游戏名')
      checkEqual(
        (await localDialog.locator('.local-saves-scope').innerText()).trim(),
        '本地快照（仅本机，不是网盘）',
        '本地存档弹窗明确“本地快照（仅本机，不是网盘）”',
      )
      await localDialog.locator('[data-testid="snapshots-empty"]').waitFor({ state: 'visible' })
      check(
        (await localDialog.locator('[data-testid="snapshots-empty"]').innerText()).includes('还没有本地快照'),
        '本地快照空列表有明确空态',
      )
      check(
        (await localDialog.locator('[data-testid="recovery-empty"]').innerText()).includes('没有可撤销的清空恢复项'),
        '可撤销恢复项空列表有明确空态',
      )
      check(await localDialog.locator('[data-testid="cloud-backup"]').isDisabled(), '网盘未连接时上传云备份按钮禁用')
      check(
        (await localDialog.innerText()).includes('上传云备份只新增云端快照，不会删除本地存档；云端历史不会自动清空。'),
        '本地存档弹窗注明上传云备份不删除本地存档',
      )

      // ---------- BACKUP ----------
      await localDialog.locator('[data-testid="local-backup"]').click()
      await confirmDialog.waitFor({ state: 'visible' })
      const backupTitle = await confirmDialog.locator('#plan-confirm-title').innerText()
      check(backupTitle.includes('备份当前进度') && backupTitle.includes('雾谷纪行'), '备份确认弹窗展示动作名与游戏名')
      const backupText = await confirmDialog.innerText()
      check(backupText.includes('本机受管快照') && backupText.includes('不上传云端'), '备份确认展示后端计划说明（本机受管快照、不上传云端）')
      check((await confirmDialog.locator('.confirm-checks').count()) === 0, 'BACKUP 没有强制确认项（requiredConfirmations 为空）')
      check(!(await confirmDialog.locator('[data-testid="confirm-action"]').isDisabled()), 'BACKUP 无确认项时可以直接确认')
      await shot(page, '23-local-backup-confirm-1120x720.png', VIEW_1120)
      snap = await snapshot(page)
      const backupPlanCall = snap.calls.filter((call) => call.command === 'plan_action').slice(-1)[0]
      check(
        backupPlanCall?.input.gameId === 'game-seed-1' &&
          backupPlanCall?.input.action === 'BACKUP' &&
          !('snapshotId' in backupPlanCall.input) &&
          !('options' in backupPlanCall.input),
        'BACKUP 调用 planAction({gameId, action})，没有多余参数',
      )
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 1)
      await confirmDialog.waitFor({ state: 'detached' })
      await localDialog.waitFor({ state: 'detached' })
      check((await page.locator('.task-strip').count()) === 1, '提交后 TaskStrip 出现')
      await waitFor(
        page,
        () => document.querySelector('.task-strip-row[data-state="FINISHED"] .task-status')?.textContent?.trim() === '成功',
        undefined,
        'BACKUP 任务终态显示成功',
      )
      snap = await snapshot(page)
      const backupStartCall = snap.calls.filter((call) => call.command === 'start_action').slice(-1)[0]
      check(
        !!backupStartCall &&
          typeof backupStartCall.input.requestId === 'string' &&
          backupStartCall.input.requestId.length > 8 &&
          Array.isArray(backupStartCall.input.confirmations) &&
          backupStartCall.input.confirmations.length === 0 &&
          /^plan-/.test(String(backupStartCall.input.planId)),
        'BACKUP 的 startAction 带新 requestId、planId 与空 confirmations',
      )
      check((snap.snapshots['game-seed-1'] || []).length === 1, 'BACKUP 终态后 mock 中出现 1 个本地快照')
      check(snap.games[0].saveState === 'LOCAL', 'BACKUP 后备存状态仍为 LOCAL')
      const backupRow = page.locator('.task-strip-row').last()
      check((await backupRow.locator('.task-title').innerText()).trim() === '备份存档', 'TaskStrip 显示真实动作“备份存档”')
      check((await backupRow.innerText()).includes('已完成步骤：backup-snapshot-1'), 'TaskStrip 展示后端 result.completedSteps')
      await waitFor(
        page,
        () => (document.querySelector('.local-saves-entry-summary')?.textContent || '').includes('1 个本地快照'),
        undefined,
        '终态后详情本地存档摘要刷新为 1 个本地快照',
      )
      const snapshotsCallsAfterBackup = (await snapshot(page)).calls.filter((call) => call.command === 'list_snapshots').length
      check(snapshotsCallsAfterBackup >= 2, '终态后重新调用 listSnapshots 刷新快照列表')

      // ---------- snapshot list ----------
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="snapshot-item"]').waitFor({ state: 'visible' })
      const snapshotItem = localDialog.locator('[data-testid="snapshot-item"]').first()
      const snapshotItemText = await snapshotItem.innerText()
      check(snapshotItemText.includes('仅本机'), '快照项标注“仅本机”')
      check(snapshotItemText.includes('4.00 KiB') && snapshotItemText.includes('2 个文件'), '快照项展示大小与文件数')
      check(snapshotItemText.includes('2026-12-25'), '快照项展示创建时间（按系统时区）')
      await shot(page, '24-local-snapshots-1120x720.png', VIEW_1120)
      snap = await snapshot(page)
      const firstSnapshotId = snap.snapshots['game-seed-1'][0].snapshotId

      // ---------- RESTORE: diff preview + required confirmation ----------
      await snapshotItem.getByRole('button', { name: '恢复', exact: true }).click()
      await confirmDialog.waitFor({ state: 'visible' })
      const restoreTitle = await confirmDialog.locator('#plan-confirm-title').innerText()
      check(restoreTitle.includes('恢复本地快照') && restoreTitle.includes('雾谷纪行'), '恢复确认弹窗展示动作名与游戏名')
      const restorePreview = confirmDialog.locator('[data-testid="restore-preview"]')
      await restorePreview.waitFor({ state: 'visible' })
      const statTexts = (await restorePreview.locator('.restore-stat').allInnerTexts()).map((text) =>
        text.replace(/\s+/g, ' ').trim(),
      )
      checkEqual(statTexts.join('|'), '新建 1|替换 1|仅删除 1|相同 2', '恢复差异显示新建 / 替换 / 仅删除 / 相同数量')
      const restoreBytesText = (await restorePreview.locator('.restore-bytes').innerText()).replace(/\s+/g, ' ')
      check(
        restoreBytesText.includes('将写入 3.00 KiB') && restoreBytesText.includes('将删除 512 B'),
        '恢复差异显示写入与删除字节数',
      )
      check(
        (await restorePreview.locator('.restore-strategy').innerText()).includes('合并（保留快照外的文件）'),
        '恢复差异标明目录根合并策略（保留快照外文件）',
      )
      const restoreItems = await restorePreview.locator('[data-testid="restore-item"]').allInnerTexts()
      check(restoreItems.length === 3, '恢复差异逐项列出 3 个受影响文件')
      check(
        restoreItems[0].includes('新建') &&
          restoreItems[0].includes('new-progress.sav') &&
          restoreItems[1].includes('替换') &&
          restoreItems[1].includes('slot01.sav') &&
          restoreItems[1].includes('当前 1.00 KiB') &&
          restoreItems[2].includes('删除') &&
          restoreItems[2].includes('old-cache.tmp') &&
          restoreItems[2].includes('将删除 512 B'),
        '差异项展示动作、路径、当前/快照大小或将删除字节',
      )
      const replaceCheck = confirmDialog.locator('input[data-confirmation="REPLACE_LOCAL"]')
      check((await replaceCheck.count()) === 1, 'RESTORE 按 requiredConfirmations 提供 REPLACE_LOCAL checkbox')
      check(await confirmDialog.locator('[data-testid="confirm-action"]').isDisabled(), '未勾选 REPLACE_LOCAL 时不能提交恢复')
      await replaceCheck.check()
      check(!(await confirmDialog.locator('[data-testid="confirm-action"]').isDisabled()), '勾选 REPLACE_LOCAL 后确认按钮可用')
      await shot(page, '25-restore-preview-confirm-1120x720.png', VIEW_1120)
      snap = await snapshot(page)
      const restorePlanCall = snap.calls.filter((call) => call.command === 'plan_action').slice(-1)[0]
      check(
        restorePlanCall?.input.action === 'RESTORE' &&
          restorePlanCall?.input.snapshotId === firstSnapshotId &&
          restorePlanCall?.input.gameId === 'game-seed-1',
        '选择快照后调用 planAction({gameId, action:RESTORE, snapshotId})',
      )
      const listCallsBeforeRestore = snap.calls.filter((call) => call.command === 'list_snapshots').length
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 2)
      snap = await snapshot(page)
      const restoreStartCall = snap.calls.filter((call) => call.command === 'start_action').slice(-1)[0]
      check(
        !!restoreStartCall && JSON.stringify(restoreStartCall.input.confirmations) === '["REPLACE_LOCAL"]',
        'RESTORE 提交 confirmations 与计划完全一致（["REPLACE_LOCAL"]）',
      )
      check(
        snap.games[0].restoreCount === 1 && snap.games[0].saveState === 'LOCAL',
        'RESTORE 任务成功执行（mock restoreCount=1，saveState=LOCAL）',
      )
      await waitFor(
        page,
        (before) => window.__GAMEHUB_MOCK__.snapshot().calls.filter((call) => call.command === 'list_snapshots').length > before,
        listCallsBeforeRestore,
        'RESTORE 终态后重新读取快照列表',
      )
      const restoreRow = page.locator('.task-strip-row').last()
      check(
        (await restoreRow.locator('.task-title').innerText()).trim() === '恢复存档' &&
          (await restoreRow.locator('.task-status').innerText()).trim() === '成功',
        'TaskStrip 显示 RESTORE 成功终态',
      )

      // ---------- CLEAR_LOCAL: cancel must not call startAction ----------
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="snapshot-item"]').waitFor({ state: 'visible' })
      const startCallsBeforeClear = (await snapshot(page)).calls.filter((call) => call.command === 'start_action').length
      await localDialog.locator('[data-testid="local-clear"]').click()
      await confirmDialog.waitFor({ state: 'visible' })
      const clearTitle = await confirmDialog.locator('#plan-confirm-title').innerText()
      check(clearTitle.includes('清空本地进度') && clearTitle.includes('雾谷纪行'), '清空确认弹窗展示动作名与游戏名')
      const clearCallout = await confirmDialog.locator('[data-testid="clear-callout"]').innerText()
      check(
        clearCallout.includes('会清空本地存档') && clearCallout.includes('恢复副本') && clearCallout.includes('撤销清空'),
        '清空强确认说明会清空本地存档但保留可撤销恢复副本',
      )
      const clearCheck = confirmDialog.locator('input[data-confirmation="CLEAR_LOCAL"]')
      check((await clearCheck.count()) === 1, 'CLEAR_LOCAL 确认项有明确 checkbox')
      check(await confirmDialog.locator('[data-testid="confirm-action"]').isDisabled(), '未勾选 CLEAR_LOCAL 时不能提交清空')
      check(
        (await confirmDialog.locator('[data-testid="confirm-action"]').getAttribute('class') ?? '').includes('btn-danger'),
        '清空确认按钮使用危险样式',
      )
      await clearCheck.check()
      await shot(page, '26-clear-local-confirm-1120x720.png', VIEW_1120)
      await confirmDialog.getByRole('button', { name: '取消', exact: true }).click()
      await confirmDialog.waitFor({ state: 'detached' })
      check(await localDialog.isVisible(), '取消清空确认后回到本地存档弹窗')
      snap = await snapshot(page)
      checkEqual(
        snap.calls.filter((call) => call.command === 'start_action').length,
        startCallsBeforeClear,
        '取消清空确认没有调用 start_action',
      )
      check(
        snap.games[0].saveState === 'LOCAL' && (snap.recoveryItems['game-seed-1'] || []).length === 0,
        '取消清空后本地状态与恢复项未改变',
      )

      // ---------- CLEAR_LOCAL: confirm → recovery appears ----------
      await localDialog.locator('[data-testid="local-clear"]').click()
      await confirmDialog.waitFor({ state: 'visible' })
      await confirmDialog.locator('input[data-confirmation="CLEAR_LOCAL"]').check()
      snap = await snapshot(page)
      const recoveryListCallsBeforeClear = snap.calls.filter((call) => call.command === 'list_recovery_items').length
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 3)
      snap = await snapshot(page)
      const clearStartCall = snap.calls.filter((call) => call.command === 'start_action').slice(-1)[0]
      check(
        JSON.stringify(clearStartCall?.input.confirmations) === '["CLEAR_LOCAL"]',
        'CLEAR_LOCAL 提交 confirmations=["CLEAR_LOCAL"]',
      )
      check(snap.games[0].saveState === 'NEW_GAME', '清空成功后库状态持久化为 NEW_GAME')
      const clearedRecovery = (snap.recoveryItems['game-seed-1'] || []).filter((item) => item.status === 'AVAILABLE')
      check(clearedRecovery.length === 1, '清空成功后出现 1 个 AVAILABLE 恢复项')
      await waitFor(
        page,
        (before) => window.__GAMEHUB_MOCK__.snapshot().calls.filter((call) => call.command === 'list_recovery_items').length > before,
        recoveryListCallsBeforeClear,
        'CLEAR_LOCAL 终态后重新读取恢复项',
      )
      await waitFor(
        page,
        () => (document.querySelector('.local-saves-entry-summary')?.textContent || '').includes('可撤销清空'),
        undefined,
        '终态后详情摘要出现可撤销清空',
      )
      const clearRow = page.locator('.task-strip-row').last()
      check(
        (await clearRow.locator('.task-title').innerText()).trim() === '清空本地存档' &&
          (await clearRow.locator('.task-status').innerText()).trim() === '成功',
        'TaskStrip 显示 CLEAR_LOCAL 成功终态',
      )
      check((await clearRow.innerText()).includes('已完成步骤：clear-local-files-1'), 'CLEAR_LOCAL 结果展示后端步骤与保留项')
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="recovery-item"]').waitFor({ state: 'visible' })
      check((await localDialog.locator('[data-testid="snapshot-item"]').count()) === 1, '清空后已有本地快照仍在列表中')
      const recoveryItem = localDialog.locator('[data-testid="recovery-item"]').first()
      const recoveryText = await recoveryItem.innerText()
      check(
        recoveryText.includes('可撤销') && recoveryText.includes('4.00 KiB') && recoveryText.includes('2 个文件'),
        '恢复项展示状态、大小与文件数',
      )
      const undoButton = recoveryItem.getByRole('button', { name: '撤销清空', exact: true })
      check(!(await undoButton.isDisabled()), 'AVAILABLE 恢复项提供可用的“撤销清空”按钮')
      await shot(page, '27-recovery-available-1120x720.png', VIEW_1120)
      const recoveryId = clearedRecovery[0].recoveryId

      // ---------- UNDO_CLEAR ----------
      const listSnapshotsBeforeUndo = (await snapshot(page)).calls.filter((call) => call.command === 'list_snapshots').length
      await undoButton.click()
      await confirmDialog.waitFor({ state: 'visible' })
      const undoTitle = await confirmDialog.locator('#plan-confirm-title').innerText()
      check(undoTitle.includes('撤销清空') && undoTitle.includes('雾谷纪行'), '撤销清空确认弹窗展示动作名与游戏名')
      const undoConfirmText = await confirmDialog.innerText()
      check(undoConfirmText.includes('恢复包') && undoConfirmText.includes('写回 LOCAL'), '撤销清空确认展示将恢复文件并写回 LOCAL')
      check((await confirmDialog.locator('.confirm-checks').count()) === 0, 'UNDO_CLEAR 没有强制确认项，可直接确认')
      snap = await snapshot(page)
      const undoPlanCall = snap.calls.filter((call) => call.command === 'plan_action').slice(-1)[0]
      check(
        undoPlanCall?.input.action === 'UNDO_CLEAR' &&
          undoPlanCall?.input.options?.recoveryId === recoveryId &&
          Object.keys(undoPlanCall?.input.options || {}).join(',') === 'recoveryId',
        'UNDO_CLEAR 调用 planAction(options:{recoveryId})，不带多余选项',
      )
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 4)
      snap = await snapshot(page)
      check(snap.games[0].saveState === 'LOCAL', '撤销清空成功后 saveState 写回 LOCAL')
      check(snap.recoveryItems['game-seed-1'][0].status === 'UNDONE', '撤销清空后恢复项标记为 UNDONE')
      await waitFor(
        page,
        (before) => window.__GAMEHUB_MOCK__.snapshot().calls.filter((call) => call.command === 'list_snapshots').length > before,
        listSnapshotsBeforeUndo,
        'UNDO_CLEAR 终态后重新读取快照列表',
      )
      await waitFor(
        page,
        () => !(document.querySelector('.local-saves-entry-summary')?.textContent || '').includes('可撤销清空'),
        undefined,
        '撤销清空后详情摘要不再显示可撤销清空',
      )
      const undoRow = page.locator('.task-strip-row').last()
      check(
        (await undoRow.locator('.task-title').innerText()).trim() === '撤销清空' &&
          (await undoRow.locator('.task-status').innerText()).trim() === '成功',
        'TaskStrip 显示 UNDO_CLEAR 成功终态',
      )
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="recovery-empty"]').waitFor({ state: 'visible' })
      check((await localDialog.locator('[data-testid="recovery-item"]').count()) === 0, '撤销成功后默认恢复项列表为空（UNDONE 不再可撤销）')
      check((await localDialog.locator('[data-testid="snapshot-item"]').count()) === 1, '撤销清空不清除本地快照')

      // ---------- plan error: plain text, no confirm, no startAction ----------
      const startCallsBeforeErrors = (await snapshot(page)).calls.filter((call) => call.command === 'start_action').length
      await page.evaluate(() => {
        window.__GAMEHUB_MOCK__.failNext('plan_action', {
          code: 'SAVE_NOT_CONFIGURED',
          message: '<b>注入</b>：当前没有可备份的本地存档',
          next: 'EDIT_GAME',
        })
      })
      await localDialog.locator('[data-testid="local-backup"]').click()
      const actionError = localDialog.locator('.local-saves-action-error')
      await actionError.waitFor({ state: 'visible' })
      const actionErrorText = await actionError.locator('p').innerText()
      check(
        actionErrorText.includes('<b>注入</b>') && actionErrorText.includes('当前没有可备份的本地存档'),
        'planAction 业务错误以纯文本原样显示',
      )
      check(
        (await actionError.locator('p').evaluate((el) => el.children.length)) === 0 && (await actionError.locator('b').count()) === 0,
        'planAction 错误没有解析成 HTML（禁止 v-html）',
      )
      check((await confirmDialog.count()) === 0, 'planAction 失败时不弹确认框、不调用 startAction')
      snap = await snapshot(page)
      checkEqual(
        snap.calls.filter((call) => call.command === 'start_action').length,
        startCallsBeforeErrors,
        'planAction 失败后 start_action 次数未增加',
      )
      checkEqual(snap.businessErrors[snap.businessErrors.length - 1].code, 'SAVE_NOT_CONFIGURED', 'mock 返回注入的 planAction 业务错误')
      await shot(page, '28-local-action-error-1120x720.png', VIEW_1120)

      // ---------- task failure: FINISHED + error shows failed, no fake success ----------
      await page.evaluate(() => {
        window.__GAMEHUB_MOCK__.failTask('BACKUP', {
          code: 'BACKUP_FAILED',
          message: '打包本地快照失败（模拟）',
          next: 'RETRY',
        })
      })
      await localDialog.locator('[data-testid="local-backup"]').click()
      await confirmDialog.waitFor({ state: 'visible' })
      check((await localDialog.locator('.local-saves-action-error').count()) === 0, '重新预检成功后清除上一条动作错误')
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 5)
      await waitFor(
        page,
        () => {
          const rows = document.querySelectorAll('.task-strip-row')
          const last = rows[rows.length - 1]
          return !!last && last.getAttribute('data-outcome') === 'failed'
        },
        undefined,
        '失败的 BACKUP 任务终态显示失败',
      )
      const failedRow = page.locator('.task-strip-row').last()
      check((await failedRow.locator('.task-status').innerText()).trim() === '失败', '任务终态 error 显示“失败”而不是成功')
      check(
        (await failedRow.locator('.task-error').innerText()).includes('打包本地快照失败（模拟）'),
        'TaskStrip 展示后端任务错误消息',
      )
      check((await failedRow.locator('.task-error').evaluate((el) => el.children.length)) === 0, '任务错误以纯文本渲染')
      snap = await snapshot(page)
      check((snap.snapshots['game-seed-1'] || []).length === 1, '失败的 BACKUP 没有新增假快照')
      await page.locator('.detail-pane').evaluate((el) => {
        el.scrollTop = 0
      })
      await tick(page, 80)
      await shot(page, '29-task-failure-1120x720.png', VIEW_1120)
      check(snap.unexpectedErrors.length === 0, '本地存档流程没有 mock 未处理命令或契约违规')
      check(
        snap.calls.every((call) => call.argKeys.length === 1 && call.argKeys[0] === 'input'),
        '业务命令每次 invoke 仍只有一个 input 入参',
      )
      check(snap.eventListeners === 1, 'taskChanged 事件监听通过 @tauri-apps/api/event listen 注册')
      await assertClean(issues, '本地存档动作场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: RESTORE_AND_LAUNCH fails at launch → only launch retry, never replay restore
// ---------------------------------------------------------------------------

async function scenarioRestoreAndLaunchRetry(browser) {
  await runScenario('恢复并启动失败：显示“存档已恢复、游戏未启动”，仅重试启动且不重放恢复', async () => {
    const seed = {
      games: [ACTION_GAME_SEED],
      snapshots: [
        {
          snapshotId: 'snap-launch-1',
          gameId: 'game-seed-1',
          gameName: '雾谷纪行',
          createdAt: '2026-12-25T18:00:00+08:00',
          fileCount: 3,
          totalBytes: 3072,
        },
      ],
      actionOutcomes: { RESTORE_AND_LAUNCH: 'LAUNCH_FAILED' },
      taskStepMs: 30,
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_1120 })
    const { localDialog, confirmDialog } = actionDialogLocators(page)
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行')
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="snapshot-item"]').waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="snapshot-item"]').getByRole('button', { name: '恢复并启动', exact: true }).click()
      await confirmDialog.waitFor({ state: 'visible' })
      check(
        (await confirmDialog.locator('#plan-confirm-title').innerText()).includes('恢复并启动'),
        '确认弹窗展示动作“恢复并启动”与游戏名',
      )
      await confirmDialog.locator('[data-testid="restore-preview"]').waitFor({ state: 'visible' })
      await confirmDialog.locator('input[data-confirmation="REPLACE_LOCAL"]').check()
      let snap = await snapshot(page)
      const launchPlanCall = snap.calls.filter((call) => call.command === 'plan_action').slice(-1)[0]
      check(
        launchPlanCall?.input.action === 'RESTORE_AND_LAUNCH' && launchPlanCall?.input.snapshotId === 'snap-launch-1',
        '恢复并启动调用 planAction({action:RESTORE_AND_LAUNCH, snapshotId})',
      )
      check(snap.calls.filter((call) => call.command === 'plan_action' || call.command === 'start_action').length === 1, '确认前只发起一次 planAction，尚未 startAction')
      await confirmDialog.locator('[data-testid="confirm-action"]').click()
      await waitForFinishedTasks(page, 1)
      await waitFor(
        page,
        () => {
          const rows = document.querySelectorAll('.task-strip-row')
          const last = rows[rows.length - 1]
          return !!last && last.getAttribute('data-outcome') === 'partial'
        },
        undefined,
        '恢复并启动任务终态为部分完成',
      )
      snap = await snapshot(page)
      const row = page.locator('.task-strip-row').last()
      check((await row.locator('.task-status').innerText()).trim() === '部分完成', '恢复成功但启动失败显示“部分完成”')
      check((await row.locator('.task-error').innerText()).includes('游戏未启动'), 'TaskStrip 展示后端 LAUNCH_FAILED 消息')
      checkEqual(
        (await row.locator('[data-testid="launch-retry-note"]').innerText()).trim(),
        '存档已恢复、游戏未启动',
        '终态提示“存档已恢复、游戏未启动”',
      )
      check((await row.locator('.task-strip-actions button').count()) === 1 && (await row.locator('.task-strip-actions button').innerText()).trim() === '仅重试启动', '提供唯一的“仅重试启动”按钮')
      check(
        snap.games[0].restoreCount === 1 && snap.games[0].saveState === 'LOCAL' && snap.games[0].processState === 'STOPPED',
        '失败终态后存档已恢复（LOCAL/restoreCount=1）但游戏仍在 STOPPED',
      )
      await shot(page, '30-launch-failed-retry-1120x720.png', VIEW_1120)
      const beforeRetry = await snapshot(page)
      const startCallsBeforeRetry = beforeRetry.calls.filter((call) => call.command === 'start_action').length
      const planCallsBeforeRetry = beforeRetry.calls.filter((call) => call.command === 'plan_action').length

      await row.locator('.task-strip-actions button').click()
      await waitFor(
        page,
        () => window.__GAMEHUB_MOCK__.snapshot().games[0]?.processState === 'RUNNING',
        undefined,
        '仅重试启动后游戏进入 RUNNING',
      )
      await waitForToast(page, '游戏已启动（没有再次恢复存档）')
      await waitFor(
        page,
        () => document.querySelector('[data-testid="launch-retry-note"]')?.textContent?.trim() === '已仅重试启动',
        undefined,
        '仅重试启动成功后按钮消失',
      )
      snap = await snapshot(page)
      const launchCall = snap.calls.filter((call) => call.command === 'launch_game').slice(-1)[0]
      check(
        launchCall?.input.gameId === 'game-seed-1' &&
          typeof launchCall?.input.requestId === 'string' &&
          launchCall.input.requestId.length > 8,
        '“仅重试启动”调用 launchGame({gameId, requestId})',
      )
      checkEqual(
        snap.calls.filter((call) => call.command === 'start_action').length,
        startCallsBeforeRetry,
        '仅重试启动没有再次调用 startAction',
      )
      checkEqual(
        snap.calls.filter((call) => call.command === 'plan_action').length,
        planCallsBeforeRetry,
        '仅重试启动没有再次 planAction',
      )
      check(snap.games[0].restoreCount === 1, '仅重试启动没有重放恢复（restoreCount 仍为 1）')
      check((await page.locator('[data-testid="launch-retry-note"]').locator('..').locator('button').count()) === 0, '重试启动成功后不再提供重复启动按钮')
      await closeToast(page)
      await shot(page, '31-launch-retry-done-1120x720.png', VIEW_1120)
      await assertClean(issues, '恢复并启动重试场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: recovered (unfinished) tasks → resume / cancel / TASK_CANNOT_CANCEL
// ---------------------------------------------------------------------------

async function scenarioRecoveredTasks(browser) {
  await runScenario('重启后的保守任务：继续核对 / 取消（若允许），TASK_CANNOT_CANCEL 不谎报取消', async () => {
    const seed = {
      games: [ACTION_GAME_SEED],
      taskStepMs: 30,
      tasks: [
        {
          taskId: 'task-checking',
          requestId: 'request-checking',
          gameId: 'game-seed-1',
          action: 'BACKUP',
          state: 'CHECKING',
          seq: 5,
        },
        {
          taskId: 'task-waiting',
          requestId: 'request-waiting',
          gameId: 'game-seed-1',
          action: 'RESTORE',
          state: 'WAITING_USER',
          seq: 3,
        },
      ],
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_1120 })
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitFor(
        page,
        () => document.querySelectorAll('.task-strip-row').length === 2,
        undefined,
        'bootstrap 中恢复 2 个未结束任务到 TaskStrip',
      )
      const rows = page.locator('.task-strip-row')
      checkEqual(await rows.count(), 2, 'TaskStrip 展示 2 个未结束任务')
      const checkingRow = rows.filter({ hasText: '备份存档' })
      const waitingRow = rows.filter({ hasText: '恢复存档' })
      check((await checkingRow.getAttribute('data-state')) === 'CHECKING', 'CHECKING 任务保留真实状态')
      check((await waitingRow.getAttribute('data-state')) === 'WAITING_USER', 'WAITING_USER 任务保留真实状态')
      for (const row of [checkingRow, waitingRow]) {
        const labels = (await row.locator('.task-strip-actions button').allInnerTexts()).map((text) => text.trim())
        checkEqual(labels.join('|'), '继续核对|取消（若允许）', '保守任务提供显式“继续核对 / 取消（若允许）”按钮')
      }
      check((await snapshot(page)).calls.filter((call) => call.command === 'resume_task' || call.command === 'cancel_task').length === 0, '未点击前不自动 resumeTask / cancelTask')

      // WAITING_USER has unfinished intent: cancel must be refused, not faked.
      await waitingRow.getByRole('button', { name: '取消（若允许）', exact: true }).click()
      await waitFor(
        page,
        () => window.__GAMEHUB_MOCK__.snapshot().businessErrors.some((error) => error.code === 'TASK_CANNOT_CANCEL'),
        undefined,
        'WAITING_USER 任务取消返回 TASK_CANNOT_CANCEL',
      )
      await waitingRow.locator('.task-action-error').waitFor({ state: 'visible' })
      const cancelError = await waitingRow.locator('.task-action-error').innerText()
      check(cancelError.includes('不能安全取消') && cancelError.includes('先用 resumeTask 核对完成'), 'TASK_CANNOT_CANCEL 行内显示原因并引导继续核对')
      check((await waitingRow.getAttribute('data-state')) === 'WAITING_USER', 'TASK_CANNOT_CANCEL 后任务仍为 WAITING_USER')
      check((await waitingRow.getByRole('button', { name: '继续核对', exact: true }).count()) === 1, '取消被拒后仍可继续核对')
      let snap = await snapshot(page)
      check(snap.tasks.find((task) => task.taskId === 'task-waiting')?.state === 'WAITING_USER', 'mock 中任务没有被谎报为已取消')
      checkEqual(snap.calls.filter((call) => call.command === 'cancel_task').length, 1, '取消点击只调用一次 cancelTask')
      checkEqual(snap.calls.filter((call) => call.command === 'cancel_task')[0].input.taskId, 'task-waiting', 'cancelTask 传入 taskId')
      await shot(page, '32-recovered-task-cannot-cancel-1120x720.png', VIEW_1120)

      // Resume the WAITING_USER task: real events drive RUNNING → FINISHED.
      await waitingRow.getByRole('button', { name: '继续核对', exact: true }).click()
      await waitFor(
        page,
        () => window.__GAMEHUB_MOCK__.snapshot().tasks.find((task) => task.taskId === 'task-waiting')?.state === 'FINISHED',
        undefined,
        'resumeTask 后任务通过事件进入 FINISHED',
      )
      await waitFor(
        page,
        () => document.querySelectorAll('.task-strip-row')[1]?.getAttribute('data-outcome') === 'success',
        undefined,
        '继续核对后任务显示成功结果',
      )
      snap = await snapshot(page)
      checkEqual(snap.calls.filter((call) => call.command === 'resume_task').length, 1, '继续核对调用一次 resumeTask')
      checkEqual(snap.calls.filter((call) => call.command === 'resume_task')[0].input.taskId, 'task-waiting', 'resumeTask 传入 taskId')
      check((await waitingRow.locator('.task-strip-actions').count()) === 0, '终态后不再显示继续核对/取消按钮')
      check((await waitingRow.locator('.task-status').innerText()).trim() === '成功', '继续核对后的任务终态为成功')

      // CHECKING without open intent: cancel is allowed and finishes as TASK_CANCELLED.
      await checkingRow.getByRole('button', { name: '取消（若允许）', exact: true }).click()
      await waitFor(
        page,
        () => window.__GAMEHUB_MOCK__.snapshot().tasks.find((task) => task.taskId === 'task-checking')?.state === 'FINISHED',
        undefined,
        '可取消的 CHECKING 任务进入 FINISHED',
      )
      await waitFor(
        page,
        () => document.querySelectorAll('.task-strip-row')[0]?.getAttribute('data-outcome') === 'cancelled',
        undefined,
        '取消后的 CHECKING 任务显示已取消',
      )
      const cancelledRow = page.locator('.task-strip-row').first()
      check((await cancelledRow.locator('.task-status').innerText()).trim() === '已取消', '可安全取消的任务显示“已取消”')
      check((await cancelledRow.locator('.task-error').innerText()).includes('任务已取消'), '取消终态带有 TASK_CANCELLED 的说明')
      snap = await snapshot(page)
      checkEqual(snap.calls.filter((call) => call.command === 'cancel_task').length, 2, '第二次 cancelTask 成功受理')
      checkEqual(
        snap.tasks.find((task) => task.taskId === 'task-checking')?.error?.code,
        'TASK_CANCELLED',
        'CHECKING 任务终态 error.code=TASK_CANCELLED',
      )
      check(snap.unexpectedErrors.length === 0, '恢复任务流程没有 mock 未处理命令或契约违规')
      await assertClean(issues, '恢复任务场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// scenario: local-save dialogs at 900×600, Escape layering, load error + retry
// ---------------------------------------------------------------------------

async function scenarioLocalSavesMinWindow(browser) {
  await runScenario('最小窗口 900×600：本地存档弹窗 / 确认弹窗不溢出，Escape 分层关闭，加载失败可重试', async () => {
    const seed = {
      games: [ACTION_GAME_SEED],
      snapshots: [
        {
          snapshotId: 'snap-small-1',
          gameId: 'game-seed-1',
          gameName: '雾谷纪行',
          createdAt: '2026-12-25T18:00:00+08:00',
          fileCount: 3,
          totalBytes: 3072,
        },
      ],
      taskStepMs: 30,
    }
    const { context, page, issues } = await openPage(browser, { seed, viewport: VIEW_900 })
    const { localDialog, confirmDialog } = actionDialogLocators(page)
    try {
      await page.locator('.game-detail h1').waitFor({ state: 'visible' })
      await waitForDetailTitle(page, '雾谷纪行')
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      await localDialog.locator('[data-testid="snapshot-item"]').waitFor({ state: 'visible' })
      let box = await localDialog.boundingBox()
      check(
        box.x >= 0 && box.y >= 0 && box.x + box.width <= 900 && box.y + box.height <= 600,
        '900×600 下本地存档弹窗完整位于视口内',
      )
      let overflow = await localDialog.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth }))
      check(overflow.sw <= overflow.cw + 1, '900×600 下本地存档弹窗没有横向溢出')
      await assertNoPageOverflow(page, '900×600 本地存档弹窗')
      await shot(page, '33-local-saves-900x600.png', VIEW_900)

      await localDialog.locator('[data-testid="local-backup"]').click()
      await confirmDialog.waitFor({ state: 'visible' })
      box = await confirmDialog.boundingBox()
      check(
        box.x >= 0 && box.y >= 0 && box.x + box.width <= 900 && box.y + box.height <= 600,
        '900×600 下动作确认弹窗完整位于视口内',
      )
      overflow = await confirmDialog.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth }))
      check(overflow.sw <= overflow.cw + 1, '900×600 下动作确认弹窗没有横向溢出')
      await shot(page, '34-local-backup-confirm-900x600.png', VIEW_900)
      // Escape closes only the top-most plan confirmation; the local saves dialog stays.
      await page.keyboard.press('Escape')
      await confirmDialog.waitFor({ state: 'detached' })
      check(await localDialog.isVisible(), 'Escape 只关闭最上层确认弹窗，本地存档弹窗保留')
      await page.keyboard.press('Escape')
      await localDialog.waitFor({ state: 'detached' })
      checkEqual((await snapshot(page)).calls.filter((call) => call.command === 'start_action').length, 0, 'Escape 取消后没有调用 start_action')

      // List load failure → inline error + explicit retry (no fake empty state).
      await page.evaluate(() => {
        window.__GAMEHUB_MOCK__.failNext('list_snapshots', {
          code: 'SNAPSHOT_IO',
          message: '无法读取本地快照目录（模拟）',
          next: 'RETRY_OR_CHECK_DISK',
        })
      })
      await page.locator('.local-saves-entry button').click()
      await localDialog.waitFor({ state: 'visible' })
      const loadError = localDialog.locator('[data-testid="local-saves-error"]')
      await loadError.waitFor({ state: 'visible' })
      const loadErrorText = await loadError.innerText()
      check(
        loadErrorText.includes('本地快照读取失败') && loadErrorText.includes('无法读取本地快照目录（模拟）'),
        '本地存档列表读取失败显示错误文本',
      )
      checkEqual((await loadError.getByRole('button', { name: '重试', exact: true }).count()), 1, '列表读取失败提供显式“重试”按钮')
      checkEqual((await snapshot(page)).businessErrors.slice(-1)[0].code, 'SNAPSHOT_IO', 'mock 返回注入的列表读取业务错误')
      await shot(page, '35-local-saves-load-error-900x600.png', VIEW_900)
      await loadError.getByRole('button', { name: '重试', exact: true }).click()
      await loadError.waitFor({ state: 'detached' })
      await localDialog.locator('[data-testid="snapshot-item"]').waitFor({ state: 'visible' })
      check(
        (await localDialog.locator('[data-testid="snapshot-item"]').innerText()).includes('3.00 KiB'),
        '重试成功后恢复显示真实快照（3.00 KiB / 3 个文件）',
      )
      await assertNoPageOverflow(page, '900×600 本地存档重试后')
      await assertClean(issues, '900×600 本地存档场景')
    } finally {
      await context.close()
    }
  })
}

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

async function main() {
  if (!fs.existsSync(path.join(FIXTURES, 'poster.png'))) {
    throw new Error('缺少 tests/ui/fixtures/poster.png。先运行 fixtures/generate_fixtures.py 生成配图夹具。')
  }
  fs.mkdirSync(EVIDENCE, { recursive: true })
  for (const name of fs.readdirSync(EVIDENCE)) {
    if (/^\d{2}-.*\.png$/i.test(name)) fs.unlinkSync(path.join(EVIDENCE, name))
  }

  const edgePath = findEdge()
  console.log(`Edge executable: ${edgePath}`)

  let viteServer = null
  if (process.env.GAMEHUB_UI_BASE_URL) {
    baseUrl = process.env.GAMEHUB_UI_BASE_URL.replace(/\/?$/, '/')
    await verifyExternalServer(baseUrl)
    console.log(`Reusing external GameHub dev server: ${baseUrl}`)
  } else {
    const started = await startDevServer()
    viteServer = started.server
    baseUrl = started.url
    console.log(`Vite dev server: ${baseUrl}`)
  }

  const browser = await chromium.launch({
    executablePath: edgePath,
    headless: true,
    args: ['--disable-gpu', '--no-first-run', '--disable-extensions', '--force-device-scale-factor=1'],
  })
  console.log(`Headless Chromium (Edge): ${browser.version()}`)

  let failure = null
  try {
    await scenarioFallback(browser)
    await scenarioMainJourney(browser)
    await scenarioMinWindow(browser)
    await scenarioEditorErrors(browser)
    await scenarioLaunch(browser)
    await scenarioBootstrapFailure(browser)
    await scenarioLocalActions(browser)
    await scenarioRestoreAndLaunchRetry(browser)
    await scenarioRecoveredTasks(browser)
    await scenarioLocalSavesMinWindow(browser)
  } catch (error) {
    failure = error
  } finally {
    await browser.close()
    if (viteServer) {
      await viteServer.close()
      console.log('Vite dev server closed (self-started instance only).')
    }
    const report = {
      generatedAt: new Date().toISOString(),
      node: process.version,
      browser: 'Microsoft Edge headless via playwright-core',
      edgeExecutable: path.basename(edgePath),
      baseUrl,
      viewports: { main: VIEW_1120, minimum: VIEW_900 },
      checksPassed,
      scenarios: scenarioResults,
      screenshots,
      failure: failure ? String(failure?.stack || failure) : null,
    }
    fs.writeFileSync(path.join(EVIDENCE, 'run-report.json'), `${JSON.stringify(report, null, 2)}\n`)
    if (failure) {
      console.error(`\nUI QA FAILED after ${checksPassed} passing checks: ${failure.message}`)
      process.exitCode = 1
    } else {
      console.log(`\nUI QA PASSED: ${checksPassed} checks, ${scenarioResults.length} scenarios, ${screenshots.length} screenshots.`)
    }
  }
}

main().catch((error) => {
  console.error(error?.stack || error)
  process.exitCode = 1
})
