<script setup lang="ts">
import { computed } from 'vue'
import type { TaskView } from '../ipc/contracts'
import { formatBytes, progressPercent } from '../utils/format'

const props = defineProps<{
  tasks: TaskView[]
}>()

const ACTION_TEXT: Record<string, string> = {
  BACKUP: '备份存档',
  OFFLOAD: '上传并释放空间',
  RESTORE: '恢复存档',
  RESTORE_AND_LAUNCH: '恢复并启动',
  CLEAR_LOCAL: '清空本地存档',
  UNDO_CLEAR: '撤销清空',
  UNINSTALL: '卸载与清理',
}

const STATE_TEXT: Record<string, string> = {
  ACCEPTED: '已受理，等待开始',
  RUNNING: '正在执行',
  CHECKING: '正在核对结果',
  WAITING_USER: '等待你确认',
  ROLLING_BACK: '正在回滚',
  FINISHED: '已结束',
}

const rows = computed(() =>
  props.tasks.map((task) => {
    const total = task.progress?.totalBytes ?? 0
    const completed = task.progress?.completedBytes ?? 0
    return {
      task,
      title: ACTION_TEXT[task.action] ?? task.action,
      status: STATE_TEXT[task.state] ?? task.state,
      percent: progressPercent(completed, total),
      byteText: total > 0 ? `${formatBytes(completed)} / ${formatBytes(total)}` : '总量待确认',
    }
  }),
)
</script>

<template>
  <div class="task-strip" aria-label="进行中的任务">
    <div v-for="row in rows" :key="row.task.taskId" class="task-strip-row">
      <span class="task-spinner" aria-hidden="true"></span>
      <div class="task-strip-main">
        <div class="task-strip-line">
          <strong>{{ row.title }}</strong>
          <span>{{ row.status }}<template v-if="row.task.progress?.phase"> · {{ row.task.progress.phase }}</template></span>
          <span v-if="row.percent !== null" class="task-percent">{{ row.percent }}%</span>
        </div>
        <div class="task-strip-line secondary">
          <span>{{ row.byteText }}</span>
          <span v-if="row.task.error" class="task-error">{{ row.task.error.message }}</span>
        </div>
      </div>
    </div>
  </div>
</template>
