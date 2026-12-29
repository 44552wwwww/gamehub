// @vitest-environment jsdom
import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import type { GameDetail, StorageStatus } from '../ipc/contracts'
import LocalSaveDialog from './LocalSaveDialog.vue'

const game: GameDetail = {
  gameId: 'g-cloud', revision: 1, name: '云备份测试', iconId: null, iconUrl: null,
  installState: 'INSTALLED', processState: 'STOPPED', saveState: 'LOCAL', cloudState: 'AVAILABLE',
  allowedActions: ['LAUNCH', 'BACKUP', 'CLOUD_BACKUP', 'RESTORE'], primaryAction: 'LAUNCH', rulesVersion: 1,
  programPath: 'C:\\Games\\test.exe', roots: [], posterId: null, posterUrl: null,
  posterFocus: { x: 0.5, y: 0.5 }, createdAt: '', updatedAt: '',
}
const connected: StorageStatus = { state: 'CONNECTED', provider: '本机 OpenList / WebDAV', message: '已连接', connectedAt: '2026-12-25T22:00:00+08:00' }
function mountDialog() {
  return mount(LocalSaveDialog, {
    props: { game, snapshots: [], recoveryItems: [], loading: false, loaded: true, error: null, storage: connected, cloudSnapshots: [], cloudLoading: false, cloudLoaded: true, cloudError: null },
    global: { stubs: { Teleport: true } },
  })
}

describe('LocalSaveDialog cloud backup', () => {
  it('限流未加载时不误报没有备份，解除后可手动刷新', async () => {
    const wrapper = mountDialog()
    await wrapper.setProps({ cloudLoaded: false, cloudWait: '网盘限流，8 秒后重试' })
    expect(wrapper.text()).toContain('8 秒后重试')
    expect(wrapper.text()).not.toContain('还没有云端备份')
    expect(wrapper.get('[data-testid="cloud-refresh"]').attributes('disabled')).toBeDefined()
    await wrapper.setProps({ cloudWait: '' })
    await wrapper.get('[data-testid="cloud-refresh"]').trigger('click')
    expect(wrapper.emitted('retryCloud')).toHaveLength(1)
    await wrapper.setProps({ cloudLoaded: true })
    expect(wrapper.text()).toContain('还没有云端备份')
    wrapper.unmount()
  })

  it('记住同一游戏同一绑定的版本，换网盘后不沿用旧选择', async () => {
    const wrapper = mountDialog()
    const versions = ['new', 'old'].map(snapshotId => ({
      gameId: game.gameId, gameName: game.name, bindingId: 'account', snapshotId, parentId: null,
      createdAt: '2026-12-25T11:20:00Z', source: 'CLOUD' as const, fileCount: 1, totalBytes: 1,
      archiveSize: 9, manifestSha256: 'manifest', archiveSha256: 'archive',
    }))
    await wrapper.setProps({ cloudSnapshots: versions })
    await wrapper.get('[title=old]').trigger('click')
    await wrapper.setProps({ cloudSnapshots: [...versions] })
    expect(wrapper.get('[aria-pressed=true].version-option').attributes('title')).toBe('old')
    await wrapper.setProps({ cloudSnapshots: versions.map(item => ({ ...item, bindingId: 'other' })) })
    expect(wrapper.get('[aria-pressed=true].version-option').attributes('title')).toBe('new')
    await wrapper.setProps({ cloudSnapshots: versions })
    expect(wrapper.get('[aria-pressed=true].version-option').attributes('title')).toBe('old')
    wrapper.unmount()
  })

  it('上传云备份保留本地存档，不提供上传并释放', async () => {
    const wrapper = mountDialog()
    const button = wrapper.find('[data-testid="cloud-backup"]')
    expect(button.exists()).toBe(true)
    expect(button.text()).toBe('上传云备份')
    expect(button.attributes('title')).toContain('保留本地存档')
    expect(button.attributes('disabled')).toBeUndefined()
    expect(wrapper.find('[data-testid="local-offload"]').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('上传并释放')
    await button.trigger('click')
    expect(wrapper.emitted('cloudBackup')).toBeTruthy()
    wrapper.unmount()
  })

  it('keeps 上传云备份 disabled when CLOUD_BACKUP is not allowed by backend policy', () => {
    const wrapper = mount(LocalSaveDialog, {
      props: { game: { ...game, allowedActions: ['LAUNCH', 'BACKUP'] }, snapshots: [], recoveryItems: [], loading: false, loaded: true, error: null, storage: connected, cloudSnapshots: [], cloudLoading: false, cloudLoaded: true, cloudError: null },
      global: { stubs: { Teleport: true } },
    })
    expect(wrapper.find('[data-testid="cloud-backup"]').attributes('disabled')).toBeDefined()
    wrapper.unmount()
  })
  it('requires explicit confirmation for the selected cloud version', async () => {
    const wrapper = mountDialog()
    await wrapper.setProps({cloudSnapshots:[{gameId:game.gameId,gameName:game.name,snapshotId:'snap-auto-version',bindingId:'account',parentId:null,createdAt:'2026-12-25T11:20:00Z',source:'CLOUD',fileCount:1,totalBytes:1,archiveSize:9,manifestSha256:'manifest',archiveSha256:'archive'}]})
    const row=wrapper.get('[data-testid="cloud-snapshot-item"]')
    await row.get('.danger-text').trigger('click')
    expect(wrapper.emitted('deleteCloud')).toBeUndefined()
    expect(wrapper.get('[data-testid=cloud-snapshot-item]').text()).toContain('确认删除')
    await wrapper.get('[role=alert] .danger-text').trigger('click')
    expect(wrapper.emitted('deleteCloud')).toEqual([['snap-auto-version']])
    wrapper.unmount()
  })
})
