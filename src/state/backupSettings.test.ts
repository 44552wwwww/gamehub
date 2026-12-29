import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('../ipc/client', () => ({
  getAutoBackup: vi.fn(),
  setAutoBackup: vi.fn(),
  errorText: (error: unknown) => (error instanceof Error ? error.message : String(error)),
}))

import * as ipc from '../ipc/client'
import { createBackupSettings } from './backupSettings'

const getAutoBackup = vi.mocked(ipc.getAutoBackup)
const setAutoBackup = vi.mocked(ipc.setAutoBackup)

beforeEach(() => {
  vi.clearAllMocks()
  getAutoBackup.mockResolvedValue({ enabled: false, lastSuccessAt: null })
  setAutoBackup.mockResolvedValue({ enabled: true, lastSuccessAt: null })
})

describe('backupSettings 共享开关状态', () => {
  it('同一游戏复用同一份状态，不同游戏各自独立', () => {
    const settings = createBackupSettings()
    expect(settings('g1')).toBe(settings('g1'))
    expect(settings('g1')).not.toBe(settings('g2'))
    expect(settings('g1').state).toMatchObject({ enabled: false, loaded: false, busy: false, error: '' })
  })

  it('load 读取后端值并标记已加载', async () => {
    getAutoBackup.mockResolvedValue({ enabled: true, lastSuccessAt: '2026-12-25T21:00:00+08:00' })
    const setting = createBackupSettings()('g1')
    await setting.load()
    expect(getAutoBackup).toHaveBeenCalledWith({ gameId: 'g1' })
    expect(setting.state).toMatchObject({ enabled: true, loaded: true, busy: false, error: '' })
  })

  it('未加载完成前不接受切换，避免把默认值写回后端', async () => {
    const setting = createBackupSettings()('g1')
    await setting.toggle()
    expect(setAutoBackup).not.toHaveBeenCalled()
    expect(setting.state).toMatchObject({ enabled: false, loaded: false })
  })

  it('加载后切换取反，并采用后端返回的最终值', async () => {
    const setting = createBackupSettings()('g1')
    await setting.load()
    await setting.toggle()
    expect(setAutoBackup).toHaveBeenCalledWith({ gameId: 'g1', enabled: true })
    expect(setting.state).toMatchObject({ enabled: true, busy: false, error: '' })
  })

  it('请求进行中重复点击只发一次请求', async () => {
    let resolve!: (value: { enabled: boolean; lastSuccessAt: string | null }) => void
    setAutoBackup.mockReturnValue(new Promise(resolveLater => { resolve = resolveLater }))
    const setting = createBackupSettings()('g1')
    await setting.load()
    const first = setting.toggle()
    expect(setting.state.busy).toBe(true)
    await setting.toggle()
    expect(setAutoBackup).toHaveBeenCalledTimes(1)
    resolve({ enabled: true, lastSuccessAt: null })
    await first
    expect(setting.state).toMatchObject({ enabled: true, busy: false })
  })

  it('切换失败时保留原值并记录错误', async () => {
    const setting = createBackupSettings()('g1')
    await setting.load()
    setAutoBackup.mockRejectedValue(new Error('网盘限流，请稍后重试'))
    await setting.toggle()
    expect(setting.state).toMatchObject({ enabled: false, busy: false, error: '网盘限流，请稍后重试' })
  })

  it('读取失败时不标记已加载，可再次重试', async () => {
    getAutoBackup.mockRejectedValueOnce(new Error('任务服务不可用'))
    const setting = createBackupSettings()('g1')
    await setting.load()
    expect(setting.state).toMatchObject({ loaded: false, error: '任务服务不可用' })
    await setting.load()
    expect(setting.state).toMatchObject({ loaded: true, error: '' })
  })
})
