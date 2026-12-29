// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('../ipc/client', () => ({
  getAutoBackup: vi.fn(),
  setAutoBackup: vi.fn(),
  errorText: (error: unknown) => (error instanceof Error ? error.message : String(error)),
}))

import * as ipc from '../ipc/client'
import { backupSettingsKey, createBackupSettings } from '../state/backupSettings'
import AutoBackupToggle from './AutoBackupToggle.vue'

const getAutoBackup = vi.mocked(ipc.getAutoBackup)
const setAutoBackup = vi.mocked(ipc.setAutoBackup)

beforeEach(() => {
  vi.clearAllMocks()
  getAutoBackup.mockResolvedValue({ enabled: false, lastSuccessAt: null })
  setAutoBackup.mockResolvedValue({ enabled: true, lastSuccessAt: null })
})

function mountWith(provider: ReturnType<typeof createBackupSettings>, gameId: string, extra: Record<string, unknown> = {}) {
  return mount(AutoBackupToggle, {
    props: { gameId, connected: true, ...extra },
    global: { provide: { [backupSettingsKey as symbol]: provider } },
  })
}

describe('AutoBackupToggle 共享开关', () => {
  it('同一游戏的两个开关共享状态，切换后一起变化', async () => {
    const provider = createBackupSettings()
    const first = mountWith(provider, 'g1')
    const second = mountWith(provider, 'g1')
    await flushPromises()
    expect(first.get('input[role="switch"]').attributes('aria-checked')).toBe('false')

    await first.get('input[role="switch"]').trigger('click')
    await flushPromises()
    expect(setAutoBackup).toHaveBeenCalledTimes(1)
    expect(second.get('input[role="switch"]').attributes('aria-checked')).toBe('true')
    first.unmount()
    second.unmount()
  })

  it('大屏控制器变体以 role=switch 按钮展示当前状态', async () => {
    const provider = createBackupSettings()
    const wrapper = mountWith(provider, 'g1', { controller: true })
    await flushPromises()
    const button = wrapper.get('button[role="switch"]')
    expect(button.text()).toContain('已关闭')
    await button.trigger('click')
    await flushPromises()
    expect(button.text()).toContain('已开启')
    wrapper.unmount()
  })

  it('读取失败时显示重试入口，点击后重新读取', async () => {
    getAutoBackup.mockRejectedValueOnce(new Error('任务服务不可用'))
    const provider = createBackupSettings()
    const wrapper = mountWith(provider, 'g1')
    await flushPromises()
    const retry = wrapper.get('button.text-button')
    expect(retry.text()).toContain('任务服务不可用')

    await retry.trigger('click')
    await flushPromises()
    expect(wrapper.find('input[role="switch"]').exists()).toBe(true)
    wrapper.unmount()
  })
})
