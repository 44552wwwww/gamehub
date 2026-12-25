import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import type { TaskChangedEvent } from './contracts'

export type TaskChangedHandler = (event: TaskChangedEvent) => void

/**
 * 唯一的 `taskChanged` 订阅出口；组件不直接 import `@tauri-apps/api/event`。
 * 事件只携带任务事实，按 taskId + seq 合并由 `state/tasks.ts` 负责；
 * 返回的取消订阅函数应在组件卸载时调用。
 */
export function listenTaskChanged(handler: TaskChangedHandler): Promise<UnlistenFn> {
  return listen<TaskChangedEvent>('taskChanged', (event) => {
    handler(event.payload)
  })
}
