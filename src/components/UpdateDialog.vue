<script setup lang="ts">
import { computed } from 'vue'
import type { UpdateInfo } from '../state/updates'
import { latestInstallers } from '../state/updates'
import { formatBytes } from '../utils/format'

const props = defineProps<{
  open: boolean
  status: 'checking' | 'ready' | 'error'
  info: UpdateInfo | null
  error: string | null
}>()

const emit = defineEmits<{
  close: []
  retry: []
  open: [url: string]
}>()

const installers = computed(() => (props.info ? latestInstallers(props.info.release) : []))

function shortNotes(text: string): string {
  const cleaned = text.replace(/\r\n/g, '\n').trim()
  return cleaned.length > 1400 ? `${cleaned.slice(0, 1400)}…` : cleaned
}

function shortDate(value: string): string {
  if (!value) return ''
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return ''
  return date.toLocaleDateString('zh-CN')
}
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="modal-backdrop update-backdrop" @mousedown.self="emit('close')">
      <section class="update-dialog" role="dialog" aria-modal="true" aria-labelledby="update-title">
        <button class="icon-button update-close" type="button" aria-label="关闭更新窗口" @click="emit('close')">×</button>
        <div class="update-mark" aria-hidden="true">↑</div>
        <p class="eyebrow">GAMEHUB UPDATE</p>

        <template v-if="status === 'checking'">
          <h2 id="update-title">正在检查更新…</h2>
          <p class="update-copy">正在读取 GitHub 上最新的正式版本。</p>
        </template>

        <template v-else-if="status === 'error'">
          <h2 id="update-title">检查更新失败</h2>
          <p class="update-copy">{{ error || '暂时无法连接 GitHub，请稍后再试。' }}</p>
          <div class="update-actions">
            <button class="btn btn-primary" type="button" @click="emit('retry')">重试</button>
            <button class="btn btn-quiet-bordered" type="button" @click="emit('close')">关闭</button>
          </div>
        </template>

        <template v-else-if="info">
          <template v-if="info.hasUpdate">
            <h2 id="update-title">发现新版本 <span>v{{ info.latestVersion }}</span></h2>
            <p class="update-copy">当前 v{{ info.currentVersion }} → 最新 v{{ info.latestVersion }}<template v-if="shortDate(info.release.publishedAt)"> · {{ shortDate(info.release.publishedAt) }}</template></p>
            <div v-if="info.release.notes" class="update-notes">{{ shortNotes(info.release.notes) }}</div>
            <div v-if="installers.length" class="update-downloads">
              <button v-for="asset in installers" :key="asset.name" type="button" @click="emit('open', asset.downloadUrl)">
                <span>{{ asset.name }}</span><small>{{ formatBytes(asset.size) }}</small>
              </button>
            </div>
            <div class="update-actions">
              <button class="btn btn-primary" type="button" @click="emit('open', info.release.htmlUrl)">打开 GitHub Release</button>
              <button class="btn btn-quiet-bordered" type="button" @click="emit('close')">稍后</button>
            </div>
          </template>
          <template v-else>
            <h2 id="update-title">已是最新版本</h2>
            <p class="update-copy">当前 v{{ info.currentVersion }}，GitHub 最新正式版本 v{{ info.latestVersion }}。</p>
            <div class="update-actions">
              <button class="btn btn-quiet-bordered" type="button" @click="emit('close')">关闭</button>
            </div>
          </template>
        </template>
      </section>
    </div>
  </Teleport>
</template>
