// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import type { StorageStatus } from '../ipc/contracts'
import StorageDialog from './StorageDialog.vue'

const mocks = vi.hoisted(() => ({ connectStorage: vi.fn(), checkStorage: vi.fn(), disconnectStorage: vi.fn(), listCloudGames: vi.fn(), startEmbeddedOpenList: vi.fn(), openEmbeddedOpenList: vi.fn(), finishEmbeddedOpenList: vi.fn(), errorText: vi.fn((e: unknown) => String(e)) }))
vi.mock('../ipc/client', () => ({
  connectStorage: mocks.connectStorage,
  checkStorage: mocks.checkStorage,
  disconnectStorage: mocks.disconnectStorage,
  listCloudGames: mocks.listCloudGames,
  startEmbeddedOpenList: mocks.startEmbeddedOpenList,
  openEmbeddedOpenList: mocks.openEmbeddedOpenList,
  finishEmbeddedOpenList: mocks.finishEmbeddedOpenList,
  beginEdit: vi.fn(), pickLocal: vi.fn(), adoptCloudGame: vi.fn(), cancelEdit: vi.fn(),
  errorText: mocks.errorText,
}))
const DISCONNECTED: StorageStatus = { state: 'DISCONNECTED', provider: null, message: '未连接网盘', connectedAt: null }

describe('StorageDialog', () => {
  it('submits the loopback connection form, clears the password and announces the change', async () => {
    mocks.connectStorage.mockResolvedValue({ bindingId: 'binding-1', label: '本机 OpenList', baseUrl: 'http://127.0.0.1:5244/dav', testPrefix: 'runs', provider: '本机 OpenList / WebDAV', providerId: 'webdav-loopback', connected: true, verifiedAt: '2026-12-25T21:00:00+08:00', message: '已验证' })
    const wrapper = mount(StorageDialog, { props: { open: true, storage: DISCONNECTED }, global: { stubs: { Teleport: true } } })
    await wrapper.find('#storage-label').setValue('本机 OpenList')
    await wrapper.find('#storage-base-url').setValue('http://127.0.0.1:5244/dav')
    await wrapper.find('#storage-prefix').setValue('runs')
    await wrapper.find('#storage-username').setValue('tester')
    await wrapper.find('#storage-password').setValue('one-time-secret')
    await wrapper.find('[data-testid="storage-connect-form"]').trigger('submit')
    await flushPromises()
    expect(mocks.connectStorage).toHaveBeenCalledWith({ baseUrl: 'http://127.0.0.1:5244/dav', testPrefix: 'runs', username: 'tester', password: 'one-time-secret', label: '本机 OpenList' })
    expect(wrapper.find('#storage-password').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('one-time-secret')
    expect(wrapper.emitted('changed')).toBeTruthy()
    expect(wrapper.text()).toContain('已连接')
    wrapper.unmount()
  })

  it('does not call connect for an incomplete form and shows an inline error', async () => {
    mocks.connectStorage.mockClear()
    const wrapper = mount(StorageDialog, { props: { open: true, storage: DISCONNECTED }, global: { stubs: { Teleport: true } } })
    await wrapper.find('[data-testid="storage-connect-form"]').trigger('submit')
    expect(mocks.connectStorage).not.toHaveBeenCalled()
    expect(wrapper.find('[role="alert"]').text()).toContain('请填写')
    wrapper.unmount()
  })

  it('starts the bundled OpenList, opens its UI, then finishes with zero manual WebDAV fields', async () => {
    const running = { phase: 'RUNNING', port: 16349, baseUrl: 'http://127.0.0.1:16349/dav', uiUrl: 'http://127.0.0.1:16349/', adminUsername: 'admin', adminPassword: 'local-generated-secret', bindingId: null, message: '内置 OpenList 已启动' }
    const connected = { ...running, phase: 'CONNECTED', adminPassword: '', bindingId: 'binding-embedded-1', message: '已自动配置并通过真实回环连接检查' }
    mocks.startEmbeddedOpenList.mockResolvedValue(running)
    mocks.openEmbeddedOpenList.mockResolvedValue(running)
    mocks.finishEmbeddedOpenList.mockResolvedValue(connected)
    const wrapper = mount(StorageDialog, { props: { open: true, storage: DISCONNECTED }, global: { stubs: { Teleport: true } } })
    await wrapper.find('[data-testid="embedded-start"]').trigger('click')
    await flushPromises()
    expect(mocks.startEmbeddedOpenList).toHaveBeenCalledTimes(1)
    expect(mocks.openEmbeddedOpenList).toHaveBeenCalledTimes(1)
    expect(wrapper.find('[data-testid="embedded-info"]').text()).toContain('16349')
    expect(wrapper.find('[data-testid="embedded-admin-password"]').text()).toBe('local-generated-secret')
    await wrapper.find('[data-testid="embedded-finish"]').trigger('click')
    await flushPromises()
    expect(mocks.finishEmbeddedOpenList).toHaveBeenCalledTimes(1)
    expect(wrapper.emitted('changed')).toBeTruthy()
    wrapper.unmount()
  })
})
