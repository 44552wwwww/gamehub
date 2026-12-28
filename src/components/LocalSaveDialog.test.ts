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
  it('offers 上传云备份（保留本地） and no longer offers OFFLOAD', async () => {
    const wrapper = mountDialog()
    const button = wrapper.find('[data-testid="cloud-backup"]')
    expect(button.exists()).toBe(true)
    expect(button.text()).toContain('上传云备份（保留本地）')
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
