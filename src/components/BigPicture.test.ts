// @vitest-environment jsdom
import { enableAutoUnmount, flushPromises, mount, TeleportStub } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import * as ipc from '../ipc/client'
import { loadUiSoundProfile, uiSoundOption, uiSoundOptions } from '../state/uiSounds'
import BigPicture from './BigPicture.vue'
import type { BigPictureGame } from './useBigPictureArt'

const controller = vi.hoisted(() => ({ send: (_action: string) => {} }))
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_event: string, callback: (event: { payload: { action: string } }) => void) => {
    controller.send = action => callback({ payload: { action } })
    return () => {}
  },
}))
vi.mock('../ipc/client', () => ({ getGameMedia: vi.fn(), currentGamepad: vi.fn(async () => ''),
  getAutoBackup: vi.fn(async () => ({ enabled: false, lastSuccessAt: null })),
  listSnapshotMarks: vi.fn(async () => []), setSnapshotMark: vi.fn(),
  getPlayHistory: vi.fn(async () => ({})),
  errorText: (error: unknown) => error instanceof Error ? error.message : String(error) }))
enableAutoUnmount(afterEach)
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks() })

function game(id: number): BigPictureGame {
  return {
    gameId: String(id), name: `游戏 ${id}`, iconUrl: `icon-${id}`, installState: 'INSTALLED',
    primaryAction: 'LAUNCH', allowedActions: ['LAUNCH'],
    processState: 'STOPPED', saveState: 'LOCAL', cloudState: 'AVAILABLE', playtimeSeconds: 312120,
  }
}
function media(id: string) {
  return {
    steamId: null, fetchedAt: null, backdropUrl: `bg-${id}`, logoUrl: `logo-${id}`,
    coverUrl: `cover-${id}`, posterUrl: null,
  }
}
function scene(games: BigPictureGame[], initialGameId = games[0]?.gameId) {
  return mount(BigPicture, {
    attachTo: document.body,
    props: { games, initialGameId, cloudConnected: true },
    global: { stubs: { Teleport: TeleportStub } },
  })
}
async function key(key: string) {
  window.dispatchEvent(new KeyboardEvent('keydown', { key }))
  await nextTick()
}
const decode = vi.fn<(src: string) => Promise<void>>()
beforeEach(() => {
  vi.spyOn(document, 'hasFocus').mockReturnValue(true)
  vi.mocked(ipc.getGameMedia).mockReset().mockImplementation(async ({ gameId }) => media(gameId))
  decode.mockReset().mockResolvedValue(undefined)
  vi.stubGlobal('Image', class {
    src = ''
    decode() { return decode(this.src) }
  })
})

describe('大屏音效弹窗', () => {
  afterEach(() => {
    for (const key of ['gamehub.uiSoundSelection.v1', 'gamehub.uiSoundPreset.v1',
      'gamehub.uiSoundCustom.v1', 'gamehub.uiSoundProfiles.v2']) localStorage.removeItem(key)
  })

  async function openSounds() {
    const view = scene([game(0), game(1)])
    await view.setProps({ layout: 'cinema' })
    await view.get('.bp-appearance').trigger('click')
    await flushPromises()
    await view.get('[data-sound-settings]').trigger('click')
    await flushPromises()
    return view
  }

  it('左右立即试听并保存，旧试听结束不打断新声音，返回只关闭音效层', async () => {
    const play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined)
    const pause = vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => {})
    const view = await openSounds()
    expect(view.find('.ui-sound-dialog select').exists()).toBe(false)
    expect(document.activeElement).toBe(view.get('.ui-sound-preset.is-selected').element)
    controller.send('right')
    controller.send('activate')
    await nextTick()
    const preset = loadUiSoundProfile()
    expect(preset.presetId).toBe('switch')
    controller.send('down')
    controller.send('right')
    await nextTick()
    const custom = loadUiSoundProfile()
    expect(custom.presetId).toBe('switch')
    expect(custom.selection.move).not.toBe(preset.selection.move)
    expect(view.get('.ui-sound-picker').text()).toContain(uiSoundOption(custom.selection.move!)!.name)
    controller.send('left')
    await nextTick()
    expect(loadUiSoundProfile().selection).toEqual(preset.selection)
    expect(play).toHaveBeenCalledTimes(2)
    expect(pause).toHaveBeenCalledTimes(1)
    const previous = play.mock.contexts[0] as HTMLAudioElement
    previous.dispatchEvent(new Event('ended'))
    expect(view.get('.ui-sound-row.is-playing').attributes('data-sound-row')).toBe('move')
    for (const action of ['start', 'tab-next', 'edit', 'backup']) controller.send(action)
    await nextTick()
    expect(view.get('.bp-panel h2').text()).toBe('外观与音效')
    expect(view.emitted('launch')).toBeUndefined()
    controller.send('back')
    await flushPromises()
    expect(view.find('.ui-sound-dialog').exists()).toBe(false)
    expect(document.activeElement).toBe(view.get('[data-sound-settings]').element)
    expect(pause).toHaveBeenCalledTimes(3)
  })

  it('键盘可循环切换全部素材，试听失败不回滚选择或触发底层操作', async () => {
    const play = vi.spyOn(HTMLMediaElement.prototype, 'play').mockRejectedValue(new Error('无法播放'))
    vi.spyOn(HTMLMediaElement.prototype, 'pause').mockImplementation(() => {})
    const view = await openSounds()
    await key('Tab')
    const initial = loadUiSoundProfile().selection
    const visited = new Set<string>()
    for (let step = 0; step < uiSoundOptions.length; step++) {
      await key('ArrowLeft')
      await flushPromises()
      visited.add(loadUiSoundProfile().selection.move!)
      expect(view.find('.ui-sound-row.is-playing').exists()).toBe(false)
    }
    // One full lap covers every option and lands back on the starting sound; the
    // library keeps the preset it was editing instead of flipping to 自定义.
    expect(visited).toEqual(new Set(uiSoundOptions.map(option => option.id)))
    expect(loadUiSoundProfile()).toEqual({ presetId: 'harbor', selection: initial })
    expect(play).toHaveBeenCalledTimes(uiSoundOptions.filter(option => option.url).length)
    await key('ArrowUp')
    await key('ArrowUp')
    expect(document.activeElement?.textContent).toBe('完成')
    await key('ArrowLeft')
    await key('Enter')
    expect(loadUiSoundProfile().presetId).toBe('harbor')
    await key('Escape')
    await flushPromises()
    expect(document.activeElement).toBe(view.get('[data-sound-settings]').element)
    expect(view.emitted('close')).toBeUndefined()
  })
})

describe('大屏影院主页', () => {
  it('手柄下移只聚焦按钮，弹窗返回原位，上移回到原游戏', async () => {
    const view = scene([game(0), game(1)])
    await view.setProps({ layout: 'cards', theme: 'paper' })
    const send = async (action: string) => { controller.send(action); await flushPromises() }
    await send('right')
    await send('down')
    expect(document.activeElement?.textContent).toBe('全部游戏')
    expect(view.find('.bp-panel').exists()).toBe(false)
    await send('activate')
    await send('back')
    expect(document.activeElement?.textContent).toBe('全部游戏')
    expect(view.findAll('.bp-quick button').map(button => button.text())).toEqual(['全部游戏', '游戏详情', '存档管理', '外观与音效'])
    await send('right')
    await send('right')
    await send('right')
    expect(document.activeElement?.textContent).toBe('外观与音效')
    await send('activate')
    expect(view.get('.bp-panel h2').text()).toBe('外观与音效')
    await send('down')
    await send('activate')
    expect(view.emitted('update:layout')).toEqual([['focus']])
    await send('back')
    expect(view.get('.bp-game-card.is-active').attributes('title')).toBe('游戏 1')
    expect(view.emitted('launch')).toBeUndefined()
    await send('down')
    await send('up')
    await send('activate')
    expect(view.emitted('launch')).toEqual([['1']])
  })

  it('handles controller input while the launcher is in the background', async () => {
    vi.spyOn(document, 'hasFocus').mockReturnValue(false)
    const view = scene([game(0), game(1)])
    await view.setProps({ layout: 'cinema' })
    await flushPromises()
    controller.send('right')
    await nextTick()
    expect(view.get('.bp-game-card.is-active').attributes('title')).toBe(game(1).name)
    expect(view.emitted('launch')).toBeUndefined()
  })

  it.each(['cinema', 'focus'] as const)('%s 操作区只在启动和外观间循环，返回后不误启动', async layout => {
    const view = scene([game(0)])
    await view.setProps({ layout })
    await flushPromises()
    expect(view.findAll('.bp-actions button')).toHaveLength(3)
    await key(layout === 'cinema' ? 'ArrowUp' : 'ArrowDown')
    expect(document.activeElement).toBe(view.get('.bp-action').element)
    await key('ArrowRight')
    expect(document.activeElement?.getAttribute('aria-label')).toBe('外观与音效')
    await key('Enter')
    await flushPromises()
    expect(view.get('.bp-panel h2').text()).toBe('外观与音效')
    await key('Escape')
    await flushPromises()
    expect(document.activeElement?.getAttribute('aria-label')).toBe('外观与音效')
    await key('ArrowRight')
    expect(document.activeElement).toBe(view.get('.bp-all').element)
    await key('ArrowLeft')
    expect(document.activeElement?.getAttribute('aria-label')).toBe('外观与音效')
    await key('ArrowLeft')
    expect(document.activeElement).toBe(view.get('.bp-action').element)
    expect(view.emitted('launch')).toBeUndefined()
  })

  it('不可启动时直接聚焦外观，手柄 Y 仍能从更多选项进入外观并逐级返回', async () => {
    const view = scene([{ ...game(0), allowedActions: [] }])
    await flushPromises()
    await key('ArrowUp')
    await key('ArrowLeft')
    expect(document.activeElement?.getAttribute('aria-label')).toBe('外观与音效')
    controller.send('edit')
    await flushPromises()
    expect(view.get('.bp-panel h2').text()).toBe('更多选项')
    await key('Enter')
    await flushPromises()
    await view.get('[data-theme-option="paper"]').trigger('click')
    expect(view.emitted('update:theme')).toEqual([['paper']])
    await key('Escape')
    await flushPromises()
    expect(document.activeElement?.textContent).toContain('外观与音效')
    await key('Escape')
    await key('ArrowDown')
    expect(view.emitted('launch')).toBeUndefined()
  })
  it('顶部只显示设备状态和任务入口，角标只统计未完成任务和待核对请求', async () => {
    const view = scene([game(0)])
    await flushPromises()
    expect(view.find('.bp-tools img').exists()).toBe(false)
    expect(decode).not.toHaveBeenCalledWith('icon-0')
    expect(view.get('.bp-task-link').text()).toContain('☰')
    expect(view.get('.bp-task-link').text()).toContain('后台任务')
    expect(view.find('.bp-task-link strong').exists()).toBe(false)
    await view.setProps({ unresolved: [{ gameId: '0', name: '游戏 0' }] })
    expect(view.get('.bp-task-link strong').text()).toBe('1')
    await key('t')
    expect(view.get('.bp-panel button').text()).toContain('核对结果')
    await key('Enter')
    expect(view.emitted('reconcile')).toEqual([['0']])
    await key('Escape')
    await view.setProps({ unresolved: [] })
    expect(view.find('.bp-task-link strong').exists()).toBe(false)
  })
  it('rebinds pages after an interrupted saves view and returns to the original page', async () => {
    const current = { ...game(0), allowedActions: ['BACKUP' as const] }
    const view = scene([current, { ...game(1), processState: 'UNKNOWN' }])
    await view.setProps({ localSavesGame: current, cloudWait: '限流', localSavesView: {
      snapshots: [], recoveryItems: [], loading: false, loaded: true, error: null,
      cloudSnapshots: [], cloudLoading: false, cloudLoaded: true, cloudError: null,
    } })
    await flushPromises()
    const send = async (action: string) => { controller.send(action); await flushPromises() }
    await send('tab-next')
    expect(view.get('.play-records').text()).toContain('游戏记录')
    await send('down')
    expect(document.activeElement?.textContent).toContain('游戏 1')
    await send('start')
    expect(view.get('.bp-panel').text()).toContain('后台任务')
    await send('back')
    expect(view.find('.play-records').exists()).toBe(true)
    expect(document.activeElement?.textContent).toContain('游戏 1')
    await send('tab-next')
    expect(view.findAll('.bp-nav button')).toHaveLength(3)
    expect(view.get('.bp-nav [aria-current]').text()).toBe('存档管理')
    expect(view.emitted('loadCloud')).toBeUndefined()
    await view.setProps({ locked: true, operation: '检查中' })
    await send('left')
    await send('tab-prev')
    expect(view.get('.bp-page-tabs [aria-pressed=true]').text()).toContain('云端')
    await view.setProps({ locked: false, operation: '' })
    await send('left')
    await send('activate')
    expect(view.emitted('backupLocal')).toHaveLength(1)
    await send('back')
    await send('back')
    await send('activate')
    expect(view.emitted('close')).toBeUndefined()
  })

  it('preloads the selected neighborhood beyond the first twelve and wraps without losing selection', async () => {
    const view = scene(Array.from({ length: 18 }, (_, i) => game(i)), '17')
    await flushPromises()
    expect(view.findAll('.bp-game-card')).toHaveLength(5)
    expect(view.get('.is-active img').attributes('src')).toBe('cover-17')
    expect(view.get('.bp-logo').attributes('src')).toBe('logo-17')
    expect(view.find('.bp-tools img').exists()).toBe(false)
    expect(view.get('.bp-subtitle').text()).toContain('86 小时 42 分钟')
    expect(view.get('.bp-subtitle').text()).toContain('有云备份')
    expect(decode).toHaveBeenCalledWith('bg-0')
    expect(decode).toHaveBeenCalledWith('cover-16')
    expect(ipc.getGameMedia).toHaveBeenCalledTimes(6)
    await key('ArrowRight')
    await key('Enter')
    expect(view.emitted('launch')).toEqual([['0']])
    expect(view.get('.is-active').attributes('aria-label')).toBe('选择 游戏 0')
  })

  it('keeps the last decoded backdrop until ready and ignores late decodes after another switch', async () => {
    let finish!: () => void
    decode.mockImplementation(src => src === 'bg-1' ? new Promise(resolve => { finish = resolve }) : Promise.resolve())
    const view = scene([game(0), game(1), game(2)])
    await flushPromises()
    const background = () => view.get('.bp-backdrop img').attributes('src')
    await key('ArrowRight')
    expect(background()).toBe('bg-0')
    await key('ArrowRight')
    expect(background()).toBe('bg-2')
    finish()
    await flushPromises()
    expect(background()).toBe('bg-2')
    expect(view.get('.bp-logo').attributes('src')).toBe('logo-2')
  })

  it('falls back to the user poster, crop focus and name, then handles an empty library', async () => {
    decode.mockImplementation(src => src === 'poster' ? Promise.resolve() : Promise.reject(new Error('bad image')))
    const view = scene([{ ...game(3), posterUrl: 'poster', posterFocus: { x: .1, y: .75 }, cloudState: 'NO_BACKUP' }])
    await flushPromises()
    expect(view.get('.bp-backdrop img').attributes('style')).toContain('10% 75%')
    expect(view.get('.bp-game-card img').attributes('src')).toBe('poster')
    expect(view.get('.bp-title').text()).toBe('游戏 3')
    expect(view.get('.bp-subtitle').text()).toContain('暂无云备份')
    await view.setProps({ games: [] })
    expect(view.text()).toContain('游戏库是空的')
    await key('Enter')
    expect(view.emitted('launch')).toBeUndefined()
    expect(view.emitted('close')).toHaveLength(1)
    await key('Escape')
    expect(view.emitted('close')).toHaveLength(2)
  })

  it('uses backend action policy and does not imply sync or invent a play record', async () => {
    const base = { ...game(1), playtimeSeconds: 0, lastPlayedAt: null }
    const view = scene([{ ...base, primaryAction: 'CHECK_PATH', allowedActions: ['CHECK_PATH'] }])
    expect(view.find('.bp-nav').text()).toContain('游戏记录')
    expect(view.get('.bp-rail-head').text()).toBe('游戏库')
    expect(view.text()).not.toContain('已同步')
    expect(view.get('.bp-action').text()).toContain('返回桌面检查路径')
    await key('Enter')
    expect(view.emitted('close')).toEqual([['1', 'edit']])
    await view.setProps({ games: [{ ...base, allowedActions: [] }], cloudConnected: false })
    expect(view.get('.bp-subtitle').text()).toContain('网盘未连接')
    await key('Enter')
    await view.setProps({ games: [{ ...base, primaryAction: 'RESTORE_AND_LAUNCH', allowedActions: ['RESTORE_AND_LAUNCH'] }], cloudConnected: true })
    await key('Enter')
    expect(view.emitted('launch')).toBeUndefined()
    expect(view.emitted('openLocalSaves')).toEqual([['1']])
  })

  it('opens the requested save tab and only enables permitted backups', async () => {
    const current = game(3)
    const view = scene([current])
    await view.setProps({
      localSavesGame: current,
      localSavesView: {
        snapshots: [], recoveryItems: [], loading: false, loaded: true, error: null,
        cloudSnapshots: [], cloudLoading: false, cloudLoaded: true, cloudError: null,
      },
    })
    await key('x')
    expect(view.get('.bp-save-row').text()).toContain('上传云备份')
    await key('Enter')
    expect(view.emitted('uploadCloud')).toBeUndefined()
    await view.setProps({ localSavesGame: { ...current, allowedActions: ['CLOUD_BACKUP'] } })
    await key('Enter')
    expect(view.emitted('uploadCloud')).toHaveLength(1)
    await key('ArrowLeft')
    await key('Enter')
    expect(view.emitted('backupLocal')).toBeUndefined()
  })

  it('opens the full library separately from saves, supports controller actions and honors running games', async () => {
    const view = scene([game(0), { ...game(1), lastPlayedAt: '2026-12-01T10:00:00Z' }])
    await flushPromises()
    await view.get('.bp-all').trigger('click')
    expect(view.emitted('openLocalSaves')).toBeUndefined()
    await flushPromises()
    expect(view.get('.bp-panel button').text()).toContain('游戏 1')
    expect(document.activeElement).toBe(view.get('.bp-panel [aria-current=true]').element)
    expect(document.activeElement?.textContent).toContain('游戏 0')
    controller.send('up')
    expect(document.activeElement).toBe(view.get('.bp-panel button').element)
    controller.send('activate')
    await nextTick()
    controller.send('activate')
    expect(view.emitted('launch')).toEqual([['1']])
    await view.setProps({ games: [{ ...game(1), processState: 'RUNNING' }] })
    controller.send('backup')
    expect(view.emitted('openLocalSaves')).toEqual([['1']])
  })
  it('compares actual playtime and returns to the selected game without launching it', async () => {
    const view = scene([{ ...game(1), playtimeSeconds: 900 }, { ...game(2), playtimeSeconds: 3600 }, { ...game(3), playtimeSeconds: 0 }])
    await view.findAll('.bp-nav button')[1]!.trigger('click')
    await flushPromises()
    const records = view.get('.play-records')
    expect(records.get('.records-metrics').text()).toContain('1小时15分钟')
    expect(records.get('.records-metrics').text()).toContain('2款')
    expect(view.findAll('.records-item strong').map(item => item.text())).toEqual(['1 小时', '15 分钟'])
    expect(view.findAll('.records-item small').map(item => item.text())).toEqual(['仅有累计时长', '仅有累计时长'])
    await key('Escape')
    await flushPromises()
    expect(view.get('.is-active').attributes('aria-label')).toBe('选择 游戏 1')
    expect(view.emitted('launch')).toBeUndefined()
  })
  it('Xbox 无线手柄显示菜单键和 LB/RB，不误判为 PlayStation', async () => {
    vi.mocked(ipc.currentGamepad).mockResolvedValueOnce('Xbox Wireless Controller')
    const view = scene([game(0)])
    await flushPromises()
    expect(view.get('.bp-task-link').text()).toContain('☰')
    expect(view.get('.bp-nav').text()).toContain('LB')
    expect(view.get('.bp-nav').text()).toContain('RB')
  })

  it('云端读取出错后，限流期间显示倒计时，不重复发起请求', async () => {
    const current = game(0)
    const view = scene([current])
    await flushPromises()
    await view.setProps({ localSavesGame: current, cloudWait: '网盘限流，9 秒后重试', localSavesView: {
      snapshots: [], recoveryItems: [], loading: false, loaded: true, error: null,
      cloudSnapshots: [], cloudLoading: false, cloudLoaded: false, cloudError: '旧的读取错误',
    } })
    await key('x')
    await flushPromises()
    expect(view.get('.bp-save-info').text()).toContain('9 秒后重试')
    expect(view.emitted('loadCloud')).toBeUndefined()
    const saves = view.get('.bp-saves').element
    await view.setProps({ cloudWait: '网盘限流，8 秒后重试' })
    expect(view.get('.bp-saves').element === saves).toBe(true)
    await view.setProps({ cloudWait: '' })
    expect(view.get('.bp-save-info').text()).toContain('旧的读取错误')
    expect(view.emitted('loadCloud')).toBeUndefined()
  })

  it('uses connected PlayStation glyphs before input and exposes verification recovery', async () => {
    vi.mocked(ipc.currentGamepad).mockResolvedValueOnce('PlayStation · DualSense')
    const view = scene([game(3)])
    await flushPromises()
    expect(view.get('.bp-hints').text()).toContain('□')
    expect(view.get('.bp-task-link').text()).toContain('Options')
    expect(view.get('.bp-nav').text()).toContain('L1')
    await view.setProps({tasks:[{taskId:'pending',requestId:'req',gameId:'3',bindingId:'account',snapshotId:'s',action:'CLOUD_BACKUP',state:'WAITING_USER',seq:1,progress:null,error:null,result:null}]})
    expect(view.get('.bp-task-link strong').text()).toBe('1')
    expect(view.get('.bp-taskbar').text()).toContain('Options')
    expect(view.get('.bp-subtitle').text()).not.toContain('云备份中')
    controller.send('start')
    await flushPromises()
    expect(view.get('.bp-panel button').text()).toContain('继续核对')
    controller.send('activate')
    expect(view.emitted('resume')).toEqual([['pending']])
  })
})
