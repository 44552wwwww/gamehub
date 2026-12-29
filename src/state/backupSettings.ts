import { reactive, type InjectionKey } from 'vue'
import * as ipc from '../ipc/client'

export const backupSettingsKey: InjectionKey<ReturnType<typeof createBackupSettings>> = Symbol('backupSettings')

export function createBackupSettings() {
  const settings = new Map<string, ReturnType<typeof createSetting>>()
  return (gameId: string) => {
    const existing = settings.get(gameId)
    if (existing) return existing
    const setting = createSetting(gameId)
    settings.set(gameId, setting)
    return setting
  }
}

function createSetting(gameId: string) {
  const state = reactive({ enabled: false, loaded: false, busy: false, error: '' })
  async function update(toggle = false) {
    if (state.busy || toggle !== state.loaded) return
    state.busy = true
    state.error = ''
    try {
      const result = toggle
        ? await ipc.setAutoBackup({ gameId, enabled: !state.enabled })
        : await ipc.getAutoBackup({ gameId })
      state.enabled = result.enabled
      state.loaded = true
    } catch (error) {
      state.error = ipc.errorText(error)
    } finally {
      state.busy = false
    }
  }
  return { state, load: () => update(), toggle: () => update(true) }
}
