import { reactive } from 'vue'

/** Shared display-only state read by both desktop and big-picture auto backup toggles. */
export const autoBackupStatus = reactive<Record<string, string>>({})

export function setAutoBackupStatus(gameId: string, status: string | null): void {
  if (status) autoBackupStatus[gameId] = status
  else delete autoBackupStatus[gameId]
}
