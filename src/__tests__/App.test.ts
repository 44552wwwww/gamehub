// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import App from '../App.vue'
import GameEditor from '../components/GameEditor.vue'
import type { Bootstrap, GameDetail, GameSummary, StorageStatus, TaskView } from '../ipc/contracts'
import { formatDateTime } from '../utils/format'

const host = vi.hoisted(() => ({
  onCloseRequested: vi.fn(), minimize: vi.fn(async () => {}), unminimize: vi.fn(async () => {}),
  setFocus: vi.fn(async () => {}), setFullscreen: vi.fn(async () => {}), destroy: vi.fn(async () => {}),
}))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: () => host }))

vi.mock('../ipc/client', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../ipc/client')>()
  return {
    ...actual,
    getBootstrap: vi.fn(),
    getProcessStatuses: vi.fn(),
    prepareAutoBackup: vi.fn(),
    lookupGameRule: vi.fn(),
    registerSuggestedRoot: vi.fn(),
    fetchGameMedia: vi.fn(),
    getGame: vi.fn(),
    beginEdit: vi.fn(),
    cancelEdit: vi.fn(),
    pickLocal: vi.fn(),
    previewArtwork: vi.fn(),
    saveGame: vi.fn(),
    unlinkGame: vi.fn(),
    launchGame: vi.fn(),
    terminateGame: vi.fn(),
    openLocation: vi.fn(),
    listSnapshots: vi.fn(),
    listSnapshotMarks: vi.fn(async () => []),
    setSnapshotMark: vi.fn(),
    listCloudSnapshots: vi.fn(),
    listRecoveryItems: vi.fn(),
    planAction: vi.fn(),
    startAction: vi.fn(),
    resumeTask: vi.fn(),
    cancelTask: vi.fn(),
    getRequest: vi.fn(),
    getTask: vi.fn(),
    createAutoBackupAfterExit: vi.fn(),
    listAutoBackupQueue: vi.fn(),
    attachAutoBackupTask: vi.fn(),
  }
})

vi.mock('../ipc/events', () => ({
  listenTaskChanged: vi.fn(async () => () => {}),
}))

import * as ipc from '../ipc/client'

const STORAGE: StorageStatus = {
  state: 'DISCONNECTED',
  provider: null,
  message: '未连接网盘',
  connectedAt: null,
}

const GAME_ID = 'game-1'

function summary(name: string, revision = 1): GameSummary {
  return {
    gameId: GAME_ID,
    revision,
    name,
    iconId: null,
    iconUrl: null,
    installState: 'INSTALLED',
    processState: 'STOPPED',
    saveState: 'LOCAL',
    cloudState: 'DISCONNECTED',
    allowedActions: ['LAUNCH', 'EDIT', 'UNLINK', 'CHANGE_POSTER', 'CHANGE_ICON', 'OPEN_LOCATION'],
    primaryAction: 'LAUNCH',
    rulesVersion: 1,
  }
}

function detail(name: string, revision = 1): GameDetail {
  return {
    ...summary(name, revision),
    programPath: 'D:\\GameHubFixtures\\Games\\FogValley\\FogValley.exe',
    roots: [{ rootId: 'root-1', kind: 'DIRECTORY', path: 'D:\\GameHubFixtures\\SaveData\\FogValley' }],
    posterId: null,
    posterUrl: null,
    posterFocus: { x: 0.5, y: 0.5 },
    createdAt: '2026-12-25T19:00:00+08:00',
    updatedAt: '2026-12-25T19:00:00+08:00',
  }
}

function bootstrap(games: GameSummary[]): Bootstrap {
  return { schemaVersion: '1.0', games, storage: STORAGE, tasks: [] }
}

async function settle(): Promise<void> {
  await flushPromises()
  await nextTick()
  await flushPromises()
  await nextTick()
}

beforeEach(() => {
  vi.resetAllMocks()
  host.onCloseRequested.mockResolvedValue(() => {})
  vi.mocked(ipc.listSnapshots).mockResolvedValue({ snapshots: [] })
  vi.mocked(ipc.listRecoveryItems).mockResolvedValue({ items: [] })
  vi.mocked(ipc.listAutoBackupQueue).mockResolvedValue({ currentBindingId: null, pending: [] })
  vi.mocked(ipc.getRequest).mockRejectedValue(new ipc.IpcBusinessError({
    code: 'REQUEST_NOT_FOUND', message: '未受理', next: 'REFRESH', taskId: null,
  }))
  vi.mocked(ipc.createAutoBackupAfterExit).mockResolvedValue({ enabled: false, changed: false, snapshotId: null, pending: null })
})

afterEach(() => {
  document.body.innerHTML = ''
})

it('两款游戏同时待核对时，下一款的错误不会覆盖当前提示，逐笔查询原请求', async () => {
  const games = [summary('雾岭'), { ...summary('长夜'), gameId: 'game-2' }]
  vi.mocked(ipc.getBootstrap).mockResolvedValue(bootstrap(games))
  vi.mocked(ipc.getGame).mockResolvedValue({ game: detail('雾岭') })
  localStorage.setItem('gamehub.pendingReceipts', JSON.stringify(games.map(({ gameId }) => ({
    gameId, requestId: `request-${gameId}`, planId: `plan-${gameId}`,
  }))))
  vi.mocked(ipc.getRequest).mockRejectedValueOnce(new Error('第一笔超时')).mockRejectedValueOnce(new Error('第二笔断线'))
    .mockRejectedValue(new ipc.IpcBusinessError({ code: 'REQUEST_NOT_FOUND', message: '未受理', next: 'REPLAN', taskId: null }))
  const wrapper = mount(App, { attachTo: document.body, global: { stubs: { Transition: true } } })
  await settle()
  const first = wrapper.get('.toast').text()
  await wrapper.get('.toast button').trigger('click')
  await settle()
  const second = wrapper.get('.toast').text()
  await wrapper.get('.toast button').trigger('click')
  await settle()
  expect(localStorage.getItem('gamehub.pendingReceipts')).toBe('[]')
  wrapper.unmount()
  expect(first).toContain('雾岭')
  expect(first).toContain('第一笔超时')
  expect(first).not.toContain('第二笔断线')
  expect(second).toContain('长夜')
  expect(second).toContain('第二笔断线')
  expect(ipc.startAction).not.toHaveBeenCalled()
})

describe('自动快照补传', () => {
  const pending = { gameId: GAME_ID, snapshotId: 'snap-auto-1', bindingId: 'binding', requestId: 'req', taskId: null }
  const task: TaskView = { ...pending, taskId: 'task', action: 'CLOUD_BACKUP', state: 'RUNNING', seq: 1,
    error: null, progress: null, result: null }
  const plan: Awaited<ReturnType<typeof ipc.planAction>> = {
    gameId: GAME_ID, bindingId: 'binding', snapshotId: 'snap-auto-1', action: 'CLOUD_BACKUP', planId: 'plan',
    requiredConfirmations: [], options: { automatic: true, localSnapshotId: 'snap-auto-1' }, optionsDigest: 'digest',
    requestFingerprint: 'request', targetFingerprint: 'target', allowedCleanup: [], createdAt: '2026-12-29T00:00:00Z',
    expiresAt: '2026-12-29T00:05:00Z', message: '', snapshot: null, restorePreview: null, recovery: null,
  }
  beforeEach(() => {
    vi.mocked(ipc.getBootstrap).mockResolvedValue({ ...bootstrap([summary('演示')]),
      storage: { ...STORAGE, state: 'CONNECTED' } })
    vi.mocked(ipc.getGame).mockResolvedValue({ game: detail('演示') })
    vi.mocked(ipc.listAutoBackupQueue).mockResolvedValue({ currentBindingId: 'binding', pending: [pending] })
    vi.mocked(ipc.planAction).mockResolvedValue(plan)
    vi.mocked(ipc.startAction).mockResolvedValue({ created: true, requestId: 'req', originalRequestId: 'req', task })
  })

  it('连接后复用快照和持久请求号，写回受理任务，不再打包', async () => {
    const wrapper = mount(App)
    await settle()
    expect(ipc.planAction).toHaveBeenCalledWith({ gameId: GAME_ID, bindingId: 'binding', action: 'CLOUD_BACKUP',
      options: { automatic: true, localSnapshotId: 'snap-auto-1' } })
    expect(ipc.startAction).toHaveBeenCalledWith({ requestId: 'req', planId: 'plan', confirmations: [] })
    expect(ipc.attachAutoBackupTask).toHaveBeenCalledWith({ gameId: GAME_ID, snapshotId: 'snap-auto-1', requestId: 'req', taskId: 'task' })
    expect(ipc.createAutoBackupAfterExit).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it.each(['查询超时', '绑定不符', '快照不符', '无效快照', '队列不属于当前绑定'])('%s 时不提交', async reason => {
    if (reason === '查询超时') vi.mocked(ipc.getRequest).mockRejectedValue(new Error(reason))
    if (reason === '无效快照') vi.mocked(ipc.planAction).mockRejectedValue(new Error(reason))
    if (reason === '队列不属于当前绑定') {
      vi.mocked(ipc.listAutoBackupQueue).mockResolvedValue({ currentBindingId: 'other', pending: [pending] })
    }
    if (reason === '绑定不符' || reason === '快照不符') {
      const mismatch = reason === '绑定不符' ? { bindingId: 'other' } : { snapshotId: 'other' }
      vi.mocked(ipc.planAction).mockResolvedValue({ ...plan, ...mismatch })
    }
    const wrapper = mount(App)
    await settle()
    expect(ipc.startAction).not.toHaveBeenCalled()
    expect(ipc.attachAutoBackupTask).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('受理后任务号未写回，重启先查原请求，只恢复已有任务', async () => {
    vi.mocked(ipc.getRequest).mockResolvedValue({ ...plan, taskId: 'task', requestId: 'req', originalRequestId: 'req',
      fingerprint: 'digest', options: {}, acceptedAt: '2026-12-29T00:00:00Z' })
    vi.mocked(ipc.getTask).mockResolvedValue({ ...task, state: 'WAITING_USER' })
    vi.mocked(ipc.resumeTask).mockResolvedValue({ ...task, seq: 2 })
    const wrapper = mount(App)
    await settle()
    expect(ipc.getRequest).toHaveBeenCalledWith({ requestId: 'req' })
    expect(ipc.resumeTask).toHaveBeenCalledWith({ taskId: 'task' })
    expect(ipc.planAction).not.toHaveBeenCalled()
    expect(ipc.startAction).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})

it('桌面连续点击只发起一次启动，成功后按运行中状态更新', async () => {
  vi.mocked(ipc.getBootstrap).mockResolvedValue(bootstrap([summary('演示')]))
  vi.mocked(ipc.getGame).mockResolvedValue({ game: detail('演示') })
  let finish!: () => void
  vi.mocked(ipc.launchGame).mockImplementation(() => new Promise(resolve => {
    finish = () => resolve({ gameId: GAME_ID, launched: true, pid: 42, processState: 'RUNNING' })
  }))
  const wrapper = mount(App, { attachTo: document.body })
  await settle()
  const button = wrapper.get('.btn-launch')
  await Promise.all([button.trigger('click'), button.trigger('click'), button.trigger('click')])
  expect(ipc.launchGame).toHaveBeenCalledTimes(1)
  vi.mocked(ipc.getGame).mockResolvedValue({ game: { ...detail('演示'), processState: 'RUNNING', primaryAction: 'RUNNING' } })
  finish()
  await settle()
  expect(wrapper.get('.btn-launch').text()).toContain('结束游戏')
  expect(wrapper.get('.btn-launch').attributes('disabled')).toBeUndefined()
  vi.mocked(ipc.terminateGame).mockResolvedValue({ gameId: GAME_ID, stopped: true, processState: 'STOPPED' })
  await wrapper.get('.btn-launch').trigger('click')
  await settle()
  expect(ipc.terminateGame).toHaveBeenCalledWith({ gameId: GAME_ID, requestId: expect.any(String) })
  wrapper.unmount()
})

describe('App 空库与纯文本渲染', () => {
  it('空库只显示添加入口：主区域只有“添加游戏”，顶栏显示找回 / 网盘未连接', async () => {
    vi.mocked(ipc.getBootstrap).mockResolvedValue(bootstrap([]))
    const wrapper = mount(App, { attachTo: document.body })
    await settle()

    expect(wrapper.find('.empty-library').exists()).toBe(true)
    const mainButtons = wrapper.findAll('.empty-library .empty-card button')
    expect(mainButtons).toHaveLength(1)
    expect(mainButtons[0]!.text()).toContain('添加游戏')
    expect(wrapper.find('.empty-library').text()).not.toContain('从网盘找回')
    expect(wrapper.find('.empty-library').text()).not.toContain('上传')
    expect(wrapper.find('.game-list').exists()).toBe(false)
    expect(wrapper.find('.game-detail').exists()).toBe(false)

    const topbar = wrapper.find('.topbar').text()
    expect(topbar).not.toContain('添加游戏')
    expect(topbar).toContain('从网盘找回')
    expect(wrapper.find('.storage-chip').text()).toContain('网盘：未连接')
    expect(wrapper.find('.storage-chip').classes()).toContain('is-disconnected')

    expect(ipc.getBootstrap).toHaveBeenCalledTimes(1)
    expect(ipc.getGame).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('业务失败后编辑器不关闭，错误文案按纯文本节点渲染（不解析 HTML）', async () => {
    vi.mocked(ipc.beginEdit).mockResolvedValue({ editId: 'draft-1' })
    // 卸载时 beforeUnmount 会尝试清理未完成的草稿；给 mock 一个正常的 Promise。
    vi.mocked(ipc.cancelEdit).mockResolvedValue({ cancelled: true })
    vi.mocked(ipc.pickLocal).mockImplementation(async (input) => ({
      selection: {
        selectionId: 'selection-program',
        path: 'D:\\GameHubFixtures\\Games\\Duplicate\\Duplicate.exe',
        fileName: 'Duplicate.exe',
        purpose: input.purpose,
      },
    }))
    const message = '<img src=x onerror="window.__gamehubXss=1">这个程序已登记为“旧港来信”。无需重复添加，可以直接编辑原记录'
    vi.mocked(ipc.saveGame).mockRejectedValue(
      new ipc.IpcBusinessError({
        code: 'PROGRAM_ALREADY_REGISTERED',
        message,
        next: 'OPEN_EXISTING_GAME',
        taskId: null,
      }),
    )

    const wrapper = mount(GameEditor, { props: { game: null }, attachTo: document.body })
    await settle()
    expect(document.querySelector('.editor-modal')).not.toBeNull()

    const pickButton = document.querySelector('.path-picker button') as HTMLButtonElement
    expect(pickButton.disabled).toBe(false)
    pickButton.click()
    await settle()
    const nameInput = document.querySelector('#game-name') as HTMLInputElement
    expect(nameInput.value).toBe('Duplicate')
    nameInput.value = '重复测试游戏'
    nameInput.dispatchEvent(new Event('input', { bubbles: true }))
    await nextTick()

    const form = document.querySelector('.editor-form') as HTMLFormElement
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    await settle()

    expect(ipc.saveGame).toHaveBeenCalledTimes(1)
    const errorParagraph = document.querySelector('.form-error p')
    expect(errorParagraph).not.toBeNull()
    expect(errorParagraph!.textContent).toBe(message)
    expect(errorParagraph!.children).toHaveLength(0)
    expect(document.querySelector('.form-error img')).toBeNull()
    expect((window as unknown as Record<string, unknown>).__gamehubXss).toBeUndefined()

    // 业务失败没有关闭编辑器，也保留了用户输入。
    expect(document.querySelector('.editor-modal')).not.toBeNull()
    expect((document.querySelector('#game-name') as HTMLInputElement).value).toBe('重复测试游戏')
    expect(document.querySelector('.editor-footer .btn-primary')?.textContent).toContain('保存游戏')
    expect((document.querySelector('.form-error') as HTMLElement).getAttribute('role')).toBe('alert')
    wrapper.unmount()
  })

  it('编辑保存后强制刷新详情：标题与列表都显示新名称（回归旧详情缓存）', async () => {
    let saved = false
    vi.mocked(ipc.getBootstrap).mockImplementation(async () =>
      bootstrap([saved ? summary('雾谷纪行：重制版', 2) : summary('雾谷纪行')]),
    )
    vi.mocked(ipc.getGame).mockImplementation(async () => ({
      game: saved ? detail('雾谷纪行：重制版', 2) : detail('雾谷纪行'),
    }))
    vi.mocked(ipc.beginEdit).mockResolvedValue({ editId: 'draft-edit' })
    vi.mocked(ipc.cancelEdit).mockResolvedValue({ cancelled: true })
    vi.mocked(ipc.saveGame).mockImplementation(async () => {
      saved = true
      return { game: detail('雾谷纪行：重制版', 2) }
    })

    const wrapper = mount(App, { attachTo: document.body })
    await settle()
    expect(wrapper.find('.game-detail h1').text()).toBe('雾谷纪行')

    await wrapper.get('.desktop-more').trigger('click')
    const editButton = document.querySelector<HTMLButtonElement>('.more-menu button')
    expect(editButton).toBeDefined()
    editButton!.click()
    await settle()
    expect(document.querySelector('.editor-modal')).not.toBeNull()

    const nameInput = document.querySelector('#game-name') as HTMLInputElement
    expect(nameInput.value).toBe('雾谷纪行')
    nameInput.value = '雾谷纪行：重制版'
    nameInput.dispatchEvent(new Event('input', { bubbles: true }))
    await nextTick()
    const form = document.querySelector('.editor-form') as HTMLFormElement
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
    await settle()
    await settle()

    expect(ipc.saveGame).toHaveBeenCalledTimes(1)
    expect(wrapper.find('.game-detail h1').text()).toBe('雾谷纪行：重制版')
    expect(wrapper.find('.game-item-name').text()).toBe('雾谷纪行：重制版')
    // 初次读取 1 次 + 保存后强制刷新 1 次；旧详情缓存不能让界面停在旧值。
    expect(ipc.getGame).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })
})

describe('任务提示归属当前游戏', () => {
  it('只显示当前选中游戏的已结束任务，切到别的游戏隐藏该成功提示，游戏列表仍标记其他游戏的运行中任务', async () => {
    const game1 = summary('游戏一')
    const game2 = { ...summary('游戏二'), gameId: 'game-2' }
    const boot = bootstrap([game1, game2])
    const finished: TaskView = {
      taskId: 'task-cloud-ok-game-1', requestId: 'req-finished', gameId: 'game-1', bindingId: null, snapshotId: null,
      action: 'CLOUD_BACKUP', state: 'FINISHED', seq: 5, progress: null, error: null,
      result: { completedSteps: ['cloud-backup-package-1', 'cloud-backup-upload-1', 'cloud-backup-readback-1'], retainedItems: [], failedItems: [], removedBytes: 0, restoredFiles: 0, launchState: '' },
    }
    const runningOther: TaskView = {
      taskId: 'task-running-game-2', requestId: 'req-running', gameId: 'game-2', bindingId: null, snapshotId: null,
      action: 'CLOUD_BACKUP', state: 'RUNNING', seq: 3, progress: null, error: null, result: null,
    }
    boot.tasks = [finished, runningOther]
    vi.mocked(ipc.getBootstrap).mockResolvedValue(boot)
    vi.mocked(ipc.getGame).mockImplementation(async (input) => ({
      game: { ...detail(input.gameId === 'game-2' ? '游戏二' : '游戏一'), gameId: input.gameId },
    }))
    const wrapper = mount(App, { attachTo: document.body })
    await settle()
    expect(wrapper.find('.game-detail h1').text()).toBe('游戏一')
    expect(wrapper.find('.task-strip').exists()).toBe(true)
    expect(wrapper.get('.task-strip .task-title').text()).toBe('云备份')
    // Other game's running task is marked on its game-list card while game 1 is selected.
    expect(wrapper.findAll('.game-item')[1]!.find('.task-pulse').exists()).toBe(true)

    await wrapper.findAll('.game-item')[1]!.trigger('click')
    await settle()
    expect(wrapper.find('.game-detail h1').text()).toBe('游戏二')
    // Game 1's finished success row is hidden. Game 2's own running task may show here.
    expect(wrapper.findAll('.task-strip-row')).toHaveLength(1)
    expect(wrapper.find('.task-strip-row').attributes('data-state')).toBe('RUNNING')

    await wrapper.findAll('.game-item')[0]!.trigger('click')
    await settle()
    expect(wrapper.find('.task-strip').exists()).toBe(true)
    expect(wrapper.findAll('.task-strip-row')).toHaveLength(1)
    expect(wrapper.find('.task-strip-row').attributes('data-state')).toBe('FINISHED')
    wrapper.unmount()
  })
})

describe('详情状态卡与上传反馈', () => {
  it('显示最近一次云备份时间，并用当前上传任务显示传输状态与不确定进度动画', async () => {
    const game = { ...summary('有云备份的游戏'), cloudState: 'AVAILABLE' as const, cloudLatestBackupAt: '2026-12-25T23:11:17+08:00' }
    const boot = bootstrap([game])
    const running: TaskView = {
      taskId: 'task-cloud-running', requestId: 'req-cloud-running', gameId: GAME_ID, bindingId: null, snapshotId: null,
      action: 'CLOUD_BACKUP', state: 'RUNNING', seq: 3, progress: { phase: 'UPLOADING', completedBytes: 0, totalBytes: 0 }, error: null, result: null,
    }
    boot.tasks = [running]
    vi.mocked(ipc.getBootstrap).mockResolvedValue(boot)
    vi.mocked(ipc.getGame).mockResolvedValue({
      game: { ...detail('有云备份的游戏'), cloudState: 'AVAILABLE', cloudLatestBackupAt: '2026-12-25T23:11:17+08:00' },
    })
    const wrapper = mount(App, { attachTo: document.body })
    await settle()
    // Compare against the same formatter so the assertion does not depend on the host time zone.
    expect(wrapper.find('[data-testid="backup-time"]').text()).toBe(formatDateTime('2026-12-25T23:11:17+08:00'))
    expect(wrapper.find('[data-testid="backup-time"]').element.parentElement?.textContent).toContain('最近已校验')
    expect(wrapper.get('.task-strip .task-status').text()).toBe('上传中')
    expect(wrapper.text().match(/上传中/g)).toHaveLength(1)
    expect(wrapper.text()).not.toContain('正在上传存档到云端')
    expect(wrapper.find('.task-progress-track').classes()).toContain('is-indeterminate')
    expect(wrapper.find('.task-progress-track').attributes('role')).toBe('progressbar')
    wrapper.unmount()
  })
})


describe('退出备份与添加游戏', () => {
  it('系统关闭遇到运行中的游戏时可取消或确认，卸载时解除监听', async () => {
    const stop = vi.fn()
    host.onCloseRequested.mockResolvedValue(stop)
    const game = { ...detail('演示'), processState: 'RUNNING' as const }
    vi.mocked(ipc.getBootstrap).mockResolvedValue(bootstrap([game]))
    vi.mocked(ipc.getGame).mockResolvedValue({ game })
    const wrapper = mount(App, { attachTo: document.body })
    try {
      await settle()
      const request = host.onCloseRequested.mock.calls[0]![0]
      const preventDefault = vi.fn()
      request({ preventDefault })
      await settle()
      expect(preventDefault).toHaveBeenCalledOnce()
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await settle()
      expect(host.destroy).not.toHaveBeenCalled()
      request({ preventDefault })
      await settle()
      document.querySelector<HTMLButtonElement>('.exit-prompt .btn-primary')!.click()
      expect(host.destroy).toHaveBeenCalledOnce()
    } finally { wrapper.unmount() }
    expect(stop).toHaveBeenCalledOnce()
  })

  it.each(['CLOUD_BACKUP', 'RESTORE_AND_LAUNCH'])('任务结束刷新正确的窗口或已打开列表 %s', async action => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] })
    const active: TaskView = { taskId: 'task', gameId: GAME_ID, requestId: 'req', bindingId: 'b', snapshotId: 's',
      action, state: 'RUNNING', seq: 1, error: null, progress: null, result: null }
    vi.mocked(ipc.getBootstrap).mockResolvedValue({ ...bootstrap([summary('演示')]), tasks: [active],
      storage: { ...STORAGE, state: 'CONNECTED', provider: 'WebDAV' } })
    vi.mocked(ipc.getGame).mockResolvedValue({ game: detail('演示') })
    vi.mocked(ipc.listCloudSnapshots).mockResolvedValue({ bindingId: 'b', snapshots: [], warnings: [], directoryPresent: true, listedAt: '' })
    const launch = action === 'RESTORE_AND_LAUNCH'
    vi.mocked(ipc.getTask).mockResolvedValue({ ...active, seq: 2, state: 'FINISHED', result: {
      completedSteps: ['ok'], failedItems: [], retainedItems: [], removedBytes: 0, restoredFiles: 0, launchState: launch ? 'LAUNCHED' : '',
    } })
    const wrapper = mount(App, { attachTo: document.body })
    try {
      await settle()
      if (launch) {
        await wrapper.get('[data-testid=open-big-picture]').trigger('click')
        vi.mocked(ipc.getGame).mockResolvedValue({ game: { ...detail('演示'), processState: 'RUNNING' } })
      } else {
        await wrapper.get('[data-testid=open-big-picture]').trigger('click')
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'x' }))
        await settle()
        expect(ipc.listCloudSnapshots).toHaveBeenCalledOnce()
      }
      await vi.advanceTimersByTimeAsync(5000)
      await settle()
      if (launch) {
        expect(host.minimize).toHaveBeenCalledOnce()
        vi.mocked(ipc.getProcessStatuses).mockResolvedValue({ games: [{ gameId: GAME_ID, processState: 'STOPPED', playtimeSeconds: 7, lastPlayedAt: null }] })
        vi.mocked(ipc.getGame).mockResolvedValue({ game: detail('演示') })
        await vi.advanceTimersByTimeAsync(2000)
        expect(host.setFocus).toHaveBeenCalledOnce()
      } else expect(ipc.listCloudSnapshots).toHaveBeenCalledTimes(2)
    } finally { wrapper.unmount(); vi.useRealTimers() }
  })

  it.each(['WAITING_USER', 'CHECKING', 'RUNNING'] as const)('其他游戏的云任务 %s 只在执行期间阻塞退出备份', async state => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] })
    const game = { ...detail('游戏一'), processState: 'RUNNING' as const }
    const task: TaskView = { taskId: 'task', gameId: 'other', requestId: 'req', bindingId: 'b', snapshotId: 's',
      action: 'CLOUD_BACKUP', state, seq: 1, error: null, progress: null, result: null }
    vi.mocked(ipc.getBootstrap).mockResolvedValue({ ...bootstrap([game, { ...summary('游戏二'), gameId: 'other' }]), tasks: [task] })
    vi.mocked(ipc.getGame).mockResolvedValueOnce({ game }).mockResolvedValue({ game: detail('游戏一') })
    vi.mocked(ipc.getProcessStatuses).mockResolvedValue({ games: [{ gameId: GAME_ID, processState: 'STOPPED', playtimeSeconds: 7, lastPlayedAt: null }] })
    vi.mocked(ipc.createAutoBackupAfterExit).mockResolvedValue({ enabled: false, changed: false, snapshotId: null, pending: null })
    const wrapper = mount(App)
    try {
      await settle()
      await vi.advanceTimersByTimeAsync(2000)
      expect(ipc.createAutoBackupAfterExit).not.toHaveBeenCalled()
      await vi.advanceTimersByTimeAsync(3000)
      expect(ipc.createAutoBackupAfterExit).toHaveBeenCalledTimes(state === 'RUNNING' ? 0 : 1)
      expect(ipc.startAction).not.toHaveBeenCalled()
    } finally { wrapper.unmount(); vi.useRealTimers() }
  })

  it.each([true, false])('稳定运行只轮询轻量状态，确认退出后仅在没有额外确认项时上传 %s', async (safe) => {
    vi.useFakeTimers({toFake:['setInterval','clearInterval','setTimeout','clearTimeout']})
    let status: GameSummary['processState'] = 'RUNNING'
    vi.mocked(ipc.getBootstrap).mockResolvedValue({ ...bootstrap([{...summary('demo'),processState:status}]),
      storage: { ...STORAGE, state: 'CONNECTED', provider: 'WebDAV' } })
    vi.mocked(ipc.getGame).mockImplementation(async () => ({game:{...detail('demo'),processState:status}}))
    vi.mocked(ipc.getProcessStatuses).mockImplementation(async () => ({games:[{gameId:GAME_ID,processState:status,playtimeSeconds:90,lastPlayedAt:null}]}))
    vi.mocked(ipc.createAutoBackupAfterExit).mockResolvedValue({enabled:true,changed:true,snapshotId:'snap-auto-1',pending:{gameId:GAME_ID,snapshotId:'snap-auto-1',bindingId:'binding',requestId:'req',taskId:null}})
    vi.mocked(ipc.planAction).mockResolvedValue({gameId:GAME_ID,planId:'plan',action:'CLOUD_BACKUP',bindingId:'binding',snapshotId:'snap-auto-1',requiredConfirmations:safe ? [] : ['REPLACE_LOCAL']} as Awaited<ReturnType<typeof ipc.planAction>>)
    vi.mocked(ipc.startAction).mockResolvedValue({created:true,requestId:'req',originalRequestId:'req',task:{taskId:'t1',gameId:GAME_ID,requestId:'req',bindingId:'binding',snapshotId:'snap-auto-1',action:'CLOUD_BACKUP',state:'RUNNING',seq:1,error:null,progress:null,result:null}})
    const wrapper=mount(App)
    try {
      await settle()
      await vi.advanceTimersByTimeAsync(6000)
      expect(ipc.getProcessStatuses).toHaveBeenCalledTimes(3)
      expect(ipc.getGame).toHaveBeenCalledTimes(1)
      status='UNKNOWN'
      await vi.advanceTimersByTimeAsync(2000)
      expect(ipc.createAutoBackupAfterExit).not.toHaveBeenCalled()
      status='STOPPED'
      await vi.advanceTimersByTimeAsync(4000)
      await vi.advanceTimersByTimeAsync(3000)
      expect(ipc.createAutoBackupAfterExit).toHaveBeenCalledTimes(1)
      expect(ipc.planAction).toHaveBeenCalledWith({gameId:GAME_ID,action:'CLOUD_BACKUP',bindingId:'binding',options:{automatic:true,localSnapshotId:'snap-auto-1'}})
      expect(ipc.startAction).toHaveBeenCalledTimes(safe ? 1 : 0)
    } finally { wrapper.unmount(); vi.useRealTimers() }
  })

  it('更换 EXE 移除旧自动推荐，多用户存档等待选择，入库不等待下载', async () => {
    vi.mocked(ipc.beginEdit).mockResolvedValue({editId:'edit'})
    vi.mocked(ipc.pickLocal).mockResolvedValue({selection:{selectionId:'exe',purpose:'PROGRAM',path:'D:/game.exe',fileName:'game.exe'}})
    vi.mocked(ipc.registerSuggestedRoot).mockImplementation(async input => ({selectionId:'suggested',purpose:'SAVE_DIRECTORY',fileName:'slot',path:input.path}))
    const match = {name:'game',steamId:1,score:100,installDirs:[],executables:[],saveRoots:[{path:'D:/saves/old',kind:'DIRECTORY' as const}]}
    vi.mocked(ipc.lookupGameRule).mockResolvedValueOnce({selected:match,candidates:[]}).mockResolvedValueOnce({selected:{...match,name:'new',steamId:2,saveRoots:['1','2'].map(id => ({path:'D:/saves/'+id,kind:'DIRECTORY'}))},candidates:[]})
    vi.mocked(ipc.saveGame).mockResolvedValue({game:detail('new')})
    vi.mocked(ipc.fetchGameMedia).mockReturnValue(new Promise(()=>{}))
    const wrapper=mount(GameEditor,{props:{game:null},global:{stubs:{Teleport:true}}})
    await settle()
    await wrapper.get('.path-picker button').trigger('click')
    await settle()
    expect(wrapper.text()).toContain('D:/saves/old')
    await wrapper.get('.path-picker button').trigger('click')
    await settle()
    expect(wrapper.text()).not.toContain('D:/saves/old')
    expect(wrapper.findAll('.rule-candidates button')).toHaveLength(2)
    await wrapper.get('.editor-form').trigger('submit')
    await settle()
    expect(ipc.saveGame).toHaveBeenCalledWith(expect.objectContaining({name:'new',roots:[]}))
    expect(ipc.fetchGameMedia).toHaveBeenCalledWith({gameId:GAME_ID,steamId:2})
    expect(wrapper.emitted('saved')).toEqual([[GAME_ID]])
    wrapper.unmount()
  })
})
