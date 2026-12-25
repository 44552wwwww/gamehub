// @vitest-environment jsdom
import { afterEach, describe, expect, it } from 'vitest'
import { DISMISSED_TASKS_STORAGE_KEY, persistDismissedTaskIds, readDismissedTaskIds } from './dismissedTasks'

afterEach(() => localStorage.clear())

describe('dismissed task history', () => {
  it('persists finished task ids and ignores malformed storage', () => {
    const ids = new Set(['task-a', 'task-b'])
    persistDismissedTaskIds(ids)
    expect(JSON.parse(localStorage.getItem(DISMISSED_TASKS_STORAGE_KEY) ?? '[]')).toEqual(['task-a', 'task-b'])
    expect([...readDismissedTaskIds()]).toEqual(['task-a', 'task-b'])
    localStorage.setItem(DISMISSED_TASKS_STORAGE_KEY, '{bad json')
    expect(readDismissedTaskIds().size).toBe(0)
    localStorage.setItem(DISMISSED_TASKS_STORAGE_KEY, JSON.stringify([1, 'ok', null]))
    expect([...readDismissedTaskIds()]).toEqual(['ok'])
  })
})
