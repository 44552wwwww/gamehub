// @vitest-environment jsdom
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { nextTick } from 'vue'
import * as ipc from '../ipc/client'
import BigPicture from './BigPicture.vue'
import type { BigPictureGame } from './useBigPictureArt'

const controller = vi.hoisted(() => ({ send: (_action: string) => {} }))
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (_event: string, callback: (event: { payload: { action: string } }) => void) => {
    controller.send = action => callback({ payload: { action } })
    return () => {}
  },
}))
vi.mock('../ipc/client', () => ({ getGameMedia: vi.fn(), currentGamepad: vi.fn(async () => '') }))
enableAutoUnmount(afterEach)
afterEach(() => vi.unstubAllGlobals())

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
    global: { stubs: { Teleport: true } },
  })
}
async function key(key: string) {
  window.dispatchEvent(new KeyboardEvent('keydown', { key }))
  await nextTick()
}
const decode = vi.fn<(src: string) => Promise<void>>()
beforeEach(() => {
  vi.mocked(ipc.getGameMedia).mockReset().mockImplementation(async ({ gameId }) => media(gameId))
  decode.mockReset().mockResolvedValue(undefined)
  vi.stubGlobal('Image', class {
    src = ''
    decode() { return decode(this.src) }
  })
})

describe('大屏影院主页', () => {
  it('preloads the selected neighborhood beyond the first twelve and wraps without losing selection', async () => {
    const view = scene(Array.from({ length: 18 }, (_, i) => game(i)), '17')
    await flushPromises()
    expect(view.findAll('.bp-game-card')).toHaveLength(5)
    expect(view.get('.is-active img').attributes('src')).toBe('cover-17')
    expect(view.get('.bp-logo').attributes('src')).toBe('logo-17')
    expect(view.get('.bp-icon').attributes('src')).toBe('icon-17')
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
    expect(view.get('.bp-rail-head h2').text()).toBe('游戏库')
    expect(view.text()).not.toContain('已同步')
    expect(view.get('.bp-action').attributes('disabled')).toBeDefined()
    await key('Enter')
    await view.setProps({ games: [{ ...base, allowedActions: [] }], cloudConnected: false })
    expect(view.get('.bp-subtitle').text()).toContain('云盘未连接')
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
    expect(view.emitted('openLocalSaves')).toBeUndefined()
    await view.setProps({ games: [game(1)] })
    controller.send('backup')
    expect(view.emitted('openLocalSaves')).toEqual([['1']])
  })
  it('compares actual playtime and returns to the selected game without launching it', async () => {
    const view = scene([{ ...game(1), playtimeSeconds: 900 }, { ...game(2), playtimeSeconds: 3600 }, { ...game(3), playtimeSeconds: 0 }])
    await view.get('.bp-nav button').trigger('click')
    expect(view.get('.bp-panel-head').text()).toContain('1 小时 15 分钟')
    expect(view.findAll('.bp-bar i').map(bar => bar.attributes('style'))).toEqual(['transform: scaleX(1);', 'transform: scaleX(0.25);'])
    await key('Escape')
    expect(view.get('.is-active').attributes('aria-label')).toBe('选择 游戏 1')
    expect(view.emitted('launch')).toBeUndefined()
  })
  it('uses connected PlayStation glyphs before input and exposes verification recovery', async () => {
    vi.mocked(ipc.currentGamepad).mockResolvedValueOnce('PlayStation · DualSense')
    const view = scene([game(3)])
    await flushPromises()
    expect(view.get('.bp-hints').text()).toContain('□')
    await view.setProps({tasks:[{taskId:'pending',requestId:'req',gameId:'3',bindingId:'account',snapshotId:'s',action:'CLOUD_BACKUP',state:'WAITING_USER',seq:1,progress:null,error:null,result:null}]})
    controller.send('edit')
    await flushPromises()
    expect(view.get('.bp-panel button').text()).toContain('继续核对')
    controller.send('activate')
    expect(view.emitted('resume')).toEqual([['pending']])
  })
})
