export const DISMISSED_TASKS_STORAGE_KEY = 'gamehub.dismissedTasks'
const MAX_DISMISSED = 200

function storage(): Storage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

/** Only finished task history rows are dismissible; task data itself stays in the job log. */
export function readDismissedTaskIds(): Set<string> {
  try {
    const raw = storage()?.getItem(DISMISSED_TASKS_STORAGE_KEY)
    if (!raw) return new Set()
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return new Set()
    return new Set(parsed.filter((item): item is string => typeof item === 'string').slice(-MAX_DISMISSED))
  } catch {
    return new Set()
  }
}

export function persistDismissedTaskIds(ids: ReadonlySet<string>): void {
  try {
    storage()?.setItem(DISMISSED_TASKS_STORAGE_KEY, JSON.stringify([...ids].slice(-MAX_DISMISSED)))
  } catch {
    // Dismissal is a UI convenience; restricted storage must not break tasks.
  }
}
