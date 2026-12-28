<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'
import * as ipc from '../ipc/client'

const props = defineProps<{ gameId: string }>()
const enabled = ref(false)
const busy = ref(false)
const loaded = ref(false)
const lastSuccessAt = ref<string | null>(null)
const error = ref<string | null>(null)

async function load(): Promise<void> {
  try {
    const result = await ipc.getAutoBackup({ gameId: props.gameId })
    enabled.value = result.enabled
    lastSuccessAt.value = result.lastSuccessAt
    loaded.value = true
  } catch {
    loaded.value = false
  }
}

async function toggle(): Promise<void> {
  if (busy.value || !loaded.value) return
  busy.value = true
  error.value = null
  try {
    const next = await ipc.setAutoBackup({ gameId: props.gameId, enabled: !enabled.value })
    enabled.value = next.enabled
    lastSuccessAt.value = next.lastSuccessAt
  } catch (cause) {
    error.value = ipc.errorText(cause)
  } finally {
    busy.value = false
  }
}

watch(() => props.gameId, () => void load())
onMounted(() => void load())
</script>

<template>
  <label v-if="loaded" class="auto-backup-toggle" :class="{ 'is-on': enabled, 'is-busy': busy }">
    <input type="checkbox" :checked="enabled" :disabled="busy" @change="toggle" />
    <span class="auto-backup-copy">
      <strong>退出后自动云备份</strong>
      <small v-if="error">{{ error }}</small>
      <small v-else-if="enabled">游戏退出后检查存档变化，有新进度才上传云端</small>
      <small v-else>开启后，手动备份会多一层自动保护</small>
    </span>
    <i class="auto-backup-switch" aria-hidden="true"><b></b></i>
  </label>
</template>
