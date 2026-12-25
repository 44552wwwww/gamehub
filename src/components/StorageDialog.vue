<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from 'vue'
import type { StorageStatus } from '../ipc/contracts'

const props = defineProps<{
  open: boolean
  storage: StorageStatus
}>()

const emit = defineEmits<{
  close: []
}>()

const connected = computed(() => props.storage.state === 'CONNECTED')
const stateLabel = computed(() => {
  switch (props.storage.state) {
    case 'CONNECTED':
      return '已连接'
    case 'NEEDS_AUTH':
      return '需要重新授权'
    case 'ERROR':
      return '连接异常'
    default:
      return '未连接'
  }
})

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && props.open) emit('close')
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="modal-backdrop" @mousedown.self="emit('close')">
      <section class="storage-dialog" role="dialog" aria-modal="true" aria-labelledby="storage-title">
        <header class="editor-head">
          <div>
            <p class="eyebrow">云端存档</p>
            <h2 id="storage-title">{{ connected ? '从网盘找回' : '网盘尚未连接' }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭" @click="emit('close')">×</button>
        </header>
        <div class="storage-status-card" :class="`is-${storage.state.toLowerCase()}`">
          <span class="status-dot" aria-hidden="true"></span>
          <div>
            <strong>{{ stateLabel }}</strong>
            <p>{{ storage.message }}</p>
          </div>
        </div>
        <template v-if="!connected">
          <p class="storage-copy">云端列表与恢复尚未启用。当前版本不会上传存档、列出不存在的快照，也不会把其他网盘显示为可用。</p>
          <div class="storage-next">
            <strong>接入前需要完成的真实网盘验证</strong>
            <ol>
              <li>你本人在本机配置好 OpenList / WebDAV 回环连接器，并提供专用测试前缀。</li>
              <li>分别验证小文件与 2 GiB 文件的写入、独立回读、重启重连和下载校验。</li>
              <li>只有实测能力达标，才会在此显示已连接并开放上传、找回与释放空间。</li>
            </ol>
          </div>
          <p class="rule-note">不需要把网盘密码、Cookie 或连接器配置发到聊天里，也不会写入安装包。</p>
        </template>
        <template v-else>
          <p class="storage-copy">已连接 {{ storage.provider }}。云端版本列表将在网盘适配完成后显示；当前窗口不会自动上传或恢复任何内容。</p>
        </template>
        <div class="action-dialog-actions">
          <button class="btn btn-primary" type="button" @click="emit('close')">知道了</button>
        </div>
      </section>
    </div>
  </Teleport>
</template>
