// @vitest-environment jsdom
import { flushPromises, mount } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { GameDetail, PlanActionResult, TaskView } from '../ipc/contracts'
import DeleteGameDialog from './DeleteGameDialog.vue'

const mocks = vi.hoisted(() => ({
  planAction: vi.fn(),
  startAction: vi.fn(),
  pickDeleteTarget: vi.fn(),
  createRequestId: vi.fn(() => 'request-delete-1'),
  errorText: vi.fn((error: unknown) => String(error)),
}))
vi.mock('../ipc/client', () => ({
  IpcBusinessError: class IpcBusinessError extends Error { code = 'X'; next = 'RETRY'; taskId = null },
  planAction: mocks.planAction,
  startAction: mocks.startAction,
  pickDeleteTarget: mocks.pickDeleteTarget,
  createRequestId: mocks.createRequestId,
  errorText: mocks.errorText,
}))

const game: GameDetail = {
  gameId: 'game-delete-ui', revision: 1, name: '删除测试游戏', iconId: null, iconUrl: null,
  installState: 'INSTALLED', processState: 'STOPPED', saveState: 'LOCAL', cloudState: 'NO_BACKUP',
  allowedActions: ['LAUNCH', 'DELETE_GAME'], primaryAction: 'LAUNCH', rulesVersion: 1,
  programPath: 'D:\\Games\\DeleteMe\\game.exe', roots: [{ rootId: 'root-1', kind: 'DIRECTORY', path: 'D:\\Games\\DeleteMe\\save' }],
  posterId: null, posterUrl: null, posterFocus: { x: 0.5, y: 0.5 }, createdAt: '', updatedAt: '',
}
function plan(withCloud: boolean): PlanActionResult {
  return {
    planId: 'plan-delete-1', gameId: game.gameId, action: 'DELETE_GAME', bindingId: null, snapshotId: null,
    options: { mode: 'PORTABLE' }, optionsDigest: 'a', requestFingerprint: 'b', targetFingerprint: 'c',
    requiredConfirmations: withCloud ? ['DELETE_GAME'] : ['DELETE_GAME', 'DELETE_WITHOUT_CLOUD_BACKUP'],
    allowedCleanup: [], createdAt: '', expiresAt: '2099-01-01T00:00:00Z', message: '删除计划',
    restorePreview: null, snapshot: null, recovery: null,
    deletePreview: {
      mode: 'PORTABLE', installDirectory: 'D:\\Games\\DeleteMe', uninstallerPath: null, programPath: game.programPath,
      installCandidates: [{ path: 'D:\\Games\\DeleteMe\\game.exe', size: 2048, scope: 'INSTALL', modifiedAt: null }],
      saveCandidates: [{ path: 'D:\\Games\\DeleteMe\\save\\slot.dat', size: 512, scope: 'SAVE', modifiedAt: null, rootId: 'root-1' }],
      totalFiles: 2, totalBytes: 2560, hasCloudBackup: withCloud, cloudBackupSnapshotCount: withCloud ? 1 : 0,
      requiredConfirmations: withCloud ? ['DELETE_GAME'] : ['DELETE_GAME', 'DELETE_WITHOUT_CLOUD_BACKUP'],
      blockers: [], warnings: withCloud ? [] : [
        { code: 'NO_CONFIRMED_CLOUD_BACKUP', message: '没有已确认的云备份' },
        { code: 'LINKS_SKIPPED_IN_INFORMATIONAL_PREVIEW', message: '已跳过符号链接' },
      ],
      candidateDigest: 'd', rootsDigest: 'e', installHandledBy: 'GAMEHUB',
    },
  }
}
const taskFixture = { taskId: 'task-delete-1', requestId: 'request-delete-1', gameId: game.gameId, action: 'DELETE_GAME', state: 'ACCEPTED', seq: 1, bindingId: null, snapshotId: null, progress: null, error: null, result: null } as unknown as TaskView

afterEach(() => vi.clearAllMocks())

describe('DeleteGameDialog', () => {
  it('picks a dedicated directory, shows read-only candidates, requires no-cloud warning confirmation, and starts DELETE_GAME', async () => {
    mocks.pickDeleteTarget.mockResolvedValue({ path: 'D:\\Games\\DeleteMe' })
    mocks.planAction.mockResolvedValue(plan(false))
    mocks.startAction.mockResolvedValue({ task: taskFixture, requestId: 'request-delete-1', originalRequestId: 'request-delete-1', created: true })
    const wrapper = mount(DeleteGameDialog, { props: { game }, global: { stubs: { Teleport: true } } })
    expect(wrapper.text()).toContain('将删除游戏本体、本地登记的存档文件')
    expect(wrapper.text()).toContain('保留云端备份、本地快照和清空前副本')
    await wrapper.find('[data-testid="delete-pick-install"]').trigger('click')
    await flushPromises()
    expect(mocks.pickDeleteTarget).toHaveBeenCalledWith({ kind: 'INSTALL_DIRECTORY' })
    expect(wrapper.find('[data-testid="delete-install-directory"]').text()).toContain('DeleteMe')
    await wrapper.find('[data-testid="delete-generate-preview"]').trigger('click')
    await flushPromises()
    expect(mocks.planAction).toHaveBeenCalledWith({ gameId: game.gameId, action: 'DELETE_GAME', options: { mode: 'PORTABLE', installDirectory: 'D:\\Games\\DeleteMe' } })
    expect(wrapper.find('[data-testid="delete-preview"]').text()).toContain('未确认')
    expect(wrapper.find('[data-testid="delete-no-cloud-warning"]').text()).toContain('若没有其他备份')
    expect(wrapper.text()).not.toContain('没有已确认的云备份')
    expect(wrapper.text()).toContain('已跳过符号链接')
    expect(wrapper.find('[data-testid="delete-install-candidates"]').text()).toContain('game.exe')
    expect(wrapper.find('[data-testid="delete-save-candidates"]').text()).toContain('slot.dat')
    const confirm = wrapper.find('[data-testid="delete-game-confirm"]')
    expect(confirm.attributes('disabled')).toBeDefined()
    await wrapper.find('[data-confirmation="DELETE_GAME"]').setValue(true)
    await wrapper.find('[data-confirmation="DELETE_WITHOUT_CLOUD_BACKUP"]').setValue(true)
    await wrapper.find('[data-testid="delete-game-confirm"]').trigger('click')
    await flushPromises()
    expect(mocks.startAction).toHaveBeenCalledWith({ planId: 'plan-delete-1', requestId: 'request-delete-1', confirmations: ['DELETE_GAME', 'DELETE_WITHOUT_CLOUD_BACKUP'] })
    expect(wrapper.emitted('started')?.[0]?.[0]).toMatchObject({ taskId: 'task-delete-1' })
    expect(wrapper.emitted('close')).toBeTruthy()
    wrapper.unmount()
  })

  it('supports official uninstaller mode and only needs DELETE_GAME when cloud backup exists', async () => {
    mocks.pickDeleteTarget.mockResolvedValue({ path: 'D:\\Games\\DeleteMe\\unins000.exe' })
    mocks.planAction.mockResolvedValue({ ...plan(true), deletePreview: { ...plan(true).deletePreview!, mode: 'OFFICIAL', installDirectory: null, uninstallerPath: 'D:\\Games\\DeleteMe\\unins000.exe', installHandledBy: 'OFFICIAL_UNINSTALLER' } })
    mocks.startAction.mockResolvedValue({ task: { ...taskFixture, action: 'DELETE_GAME' }, requestId: 'request-delete-1', originalRequestId: 'request-delete-1', created: true })
    const wrapper = mount(DeleteGameDialog, { props: { game }, global: { stubs: { Teleport: true } } })
    await wrapper.find('[data-testid="delete-mode-official"]').setValue(true)
    await wrapper.find('[data-testid="delete-pick-uninstaller"]').trigger('click')
    await flushPromises()
    await wrapper.find('[data-testid="delete-generate-preview"]').trigger('click')
    await flushPromises()
    expect(mocks.planAction).toHaveBeenCalledWith({ gameId: game.gameId, action: 'DELETE_GAME', options: { mode: 'OFFICIAL', uninstallerPath: 'D:\\Games\\DeleteMe\\unins000.exe' } })
    expect(wrapper.find('[data-testid="delete-preview"]').text()).toContain('由官方卸载程序处理')
    expect(wrapper.find('[data-confirmation="DELETE_GAME"]').exists()).toBe(true)
    expect(wrapper.find('[data-confirmation="DELETE_WITHOUT_CLOUD_BACKUP"]').exists()).toBe(false)
    await wrapper.find('[data-confirmation="DELETE_GAME"]').setValue(true)
    await wrapper.find('[data-testid="delete-game-confirm"]').trigger('click')
    await flushPromises()
    expect(mocks.startAction).toHaveBeenCalledWith({ planId: 'plan-delete-1', requestId: 'request-delete-1', confirmations: ['DELETE_GAME'] })
    wrapper.unmount()
  })
})
