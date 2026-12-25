// @vitest-environment jsdom
import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import type { TaskView } from '../ipc/contracts'
import TaskStrip from './TaskStrip.vue'

function task(overrides: Partial<TaskView> & { taskId: string }): TaskView {
  return {
    requestId: `req-${overrides.taskId}`, gameId: 'g1', bindingId: null, snapshotId: null,
    action: 'CLOUD_BACKUP', state: 'RUNNING', seq: 1, progress: null, error: null, result: null,
    ...overrides,
  } as TaskView
}

describe('TaskStrip finished-task dismissal', () => {
  it('offers dismiss only on finished history rows and emits that task id', async () => {
    const finished = task({ taskId: 'task-failed-old', state: 'FINISHED', error: { code: 'STEP_OUTCOME_UNKNOWN', message: '旧的失败任务', next: 'REPLAN', taskId: 'task-failed-old' } })
    const running = task({ taskId: 'task-running-new', state: 'RUNNING' })
    const waiting = task({ taskId: 'task-waiting', state: 'WAITING_USER', error: { code: 'CLOUD_RATE_LIMITED', message: '等待', next: 'RETRY_TASK', taskId: 'task-waiting' } })
    const wrapper = mount(TaskStrip, { props: { tasks: [finished, running, waiting] } })
    const dismiss = wrapper.findAll('[data-testid="task-dismiss"]')
    expect(dismiss).toHaveLength(1)
    expect(dismiss[0]?.attributes('aria-label')).toContain('关闭任务提示')
    await dismiss[0]?.trigger('click')
    expect(wrapper.emitted('dismiss')?.[0]).toEqual(['task-failed-old'])
    expect(wrapper.text()).toContain('旧的失败任务')
    wrapper.unmount()
  })
})
