import { describe, expect, it, vi } from 'vitest'
import type { Bootstrap, CloudSnapshotInfo, GameDetail, GameSummary, ListCloudSnapshotsResult, StorageStatus } from '../ipc/contracts'
import { createLibraryStore } from './library'

const CONNECTED: StorageStatus = {
  state: 'CONNECTED', provider: '本机 OpenList / WebDAV', message: '已连接', connectedAt: '2026-12-25T21:00:00+08:00',
}
const SUMMARY: GameSummary = {
  gameId: 'g1', revision: 1, name: 'Cloud fixture', iconId: null, iconUrl: null,
  installState: 'INSTALLED', processState: 'STOPPED', saveState: 'LOCAL', cloudState: 'AVAILABLE',
  allowedActions: ['LAUNCH', 'BACKUP', 'CLOUD_BACKUP', 'RESTORE'], primaryAction: 'LAUNCH', rulesVersion: 1,
}
const DETAIL: GameDetail = {
  ...SUMMARY, programPath: 'C:\\Games\\fixture.exe', roots: [], posterId: null, posterUrl: null,
  posterFocus: { x: 0.5, y: 0.5 }, createdAt: '', updatedAt: '',
}
function bootstrap(storage: StorageStatus): Bootstrap { return { schemaVersion: '1.0', games: [SUMMARY], storage, tasks: [] } }
function snapshot(id: string): CloudSnapshotInfo {
  return { snapshotId: id, gameId: 'g1', gameName: 'Cloud fixture', parentId: null, createdAt: '2026-12-25T21:00:00+08:00', fileCount: 2, totalBytes: 100, archiveSize: 80, manifestSha256: 'a'.repeat(64), archiveSha256: 'b'.repeat(64), bindingId: 'binding-1', source: 'CLOUD' }
}
function response(id: string): ListCloudSnapshotsResult {
  return { bindingId: 'binding-1', directoryPresent: true, snapshots: [snapshot(id)], warnings: [], listedAt: '2026-12-25T21:00:00+08:00' }
}

describe('cloud snapshot UI state', () => {
  it('loads connected cloud snapshots and caches them until forced', async () => {
    const listCloudSnapshots = vi.fn(async () => response('snap-1'))
    const store = createLibraryStore({ getBootstrap: async () => bootstrap(CONNECTED), getGame: async () => ({ game: DETAIL }), listCloudSnapshots })
    await store.load()
    await store.loadCloudSnapshots('g1')
    expect(listCloudSnapshots).toHaveBeenCalledTimes(1)
    expect(store.state.cloudSnapshotsByGame.g1?.map((s) => s.snapshotId)).toEqual(['snap-1'])
    expect(store.state.cloudSnapshotsLoadedByGame.g1).toBe(true)
    expect(store.state.cloudSnapshotsErrorByGame.g1).toBeNull()
    await store.loadCloudSnapshots('g1')
    expect(listCloudSnapshots).toHaveBeenCalledTimes(1)
    await store.loadCloudSnapshots('g1', true)
    expect(listCloudSnapshots).toHaveBeenCalledTimes(2)
  })

  it('keeps the previous cloud list and exposes an error when refresh fails', async () => {
    const listCloudSnapshots = vi.fn()
      .mockResolvedValueOnce(response('snap-1'))
      .mockRejectedValueOnce(new Error('rate limited'))
    const store = createLibraryStore({ getBootstrap: async () => bootstrap(CONNECTED), getGame: async () => ({ game: DETAIL }), listCloudSnapshots })
    await store.load()
    await store.loadCloudSnapshots('g1')
    await store.loadCloudSnapshots('g1', true)
    expect(store.state.cloudSnapshotsByGame.g1?.map((s) => s.snapshotId)).toEqual(['snap-1'])
    expect(store.state.cloudSnapshotsErrorByGame.g1).toContain('rate limited')
    expect(store.state.cloudSnapshotsLoadingByGame.g1).toBe(false)
  })

  it('never calls the cloud command while disconnected and clears cached cloud snapshots', async () => {
    const listCloudSnapshots = vi.fn(async () => response('snap-1'))
    const store = createLibraryStore({ getBootstrap: async () => bootstrap({ ...CONNECTED, state: 'DISCONNECTED' }), getGame: async () => ({ game: DETAIL }), listCloudSnapshots })
    await store.load()
    await store.loadCloudSnapshots('g1')
    expect(listCloudSnapshots).not.toHaveBeenCalled()
    expect(store.state.cloudSnapshotsByGame.g1).toBeUndefined()
  })
  it('expires at five minutes and merges simultaneous manual and automatic refreshes', async () => {
    const now = vi.spyOn(Date, 'now').mockReturnValue(1000)
    try {
      const listCloudSnapshots = vi.fn(async () => response('s'))
      const store = createLibraryStore({ getBootstrap: async () => bootstrap(CONNECTED), getGame: async () => ({game: DETAIL}), listCloudSnapshots })
      await store.load()
      await store.loadCloudSnapshots('g1')
      now.mockReturnValue(300999)
      await store.loadCloudSnapshots('g1')
      expect(listCloudSnapshots).toHaveBeenCalledTimes(1)
      now.mockReturnValue(301000)
      await Promise.all([store.loadCloudSnapshots('g1'),store.loadCloudSnapshots('g1', true),store.loadCloudSnapshots('g1', true)])
      expect(listCloudSnapshots).toHaveBeenCalledTimes(2)
    } finally { now.mockRestore() }
  })

  it('drops the first in-flight response after changing accounts', async () => {
    let resolve!: (r:ListCloudSnapshotsResult) => void
    const store = createLibraryStore({ getBootstrap: async () => bootstrap(CONNECTED), getGame: async () => ({game: DETAIL}), listCloudSnapshots: () => new Promise(r => { resolve = r }) })
    await store.load()
    const pending = store.loadCloudSnapshots('g1')
    store.clearCloudSnapshots()
    resolve(response('previous-account'))
    await pending
    expect(store.state.cloudSnapshotsByGame).toEqual({})
    expect(store.state.snapshotsByScope).toEqual({})
    expect(store.state.cloudSnapshotsLoadingByGame).toEqual({})
  })
})
