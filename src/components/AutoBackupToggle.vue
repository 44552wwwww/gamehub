<script setup lang="ts">
import { ref, watch } from 'vue'
import * as ipc from '../ipc/client'

const props = defineProps<{ gameId: string }>()
const enabled = ref(false)
const busy = ref(false)
const loaded = ref(false)
const lastSuccessAt = ref<string | null>(null)
const error = ref<string | null>(null)

let request = 0
async function load(): Promise<void> {
  const current = ++request
  loaded.value = false
  error.value = null
  busy.value = false
  try {
    const result = await ipc.getAutoBackup({ gameId: props.gameId })
    if (current !== request) return
    enabled.value = result.enabled
    lastSuccessAt.value = result.lastSuccessAt
    loaded.value = true
  } catch (cause) {
    if (current === request) error.value = ipc.errorText(cause)
  }
}

async function toggle(): Promise<void> {
  if (busy.value || !loaded.value) return
  const current = ++request
  busy.value = true
  error.value = null
  try {
    const next = await ipc.setAutoBackup({ gameId: props.gameId, enabled: !enabled.value })
    if (current !== request) return
    enabled.value = next.enabled
    lastSuccessAt.value = next.lastSuccessAt
  } catch (cause) {
    if (current === request) error.value = ipc.errorText(cause)
  } finally {
    if (current === request) busy.value = false
  }
}

watch(() => props.gameId, load, { immediate: true })
</script>

<template>
  <label v-if="loaded" class="auto-backup-toggle" :class="{ 'is-on': enabled, 'is-busy': busy }">
    <input type="checkbox" :checked="enabled" :disabled="busy" @click.prevent="toggle" />
    <span class="auto-backup-copy">
      <strong>退出后自动云备份</strong>
      <small v-if="error">{{ error }}</small>
      <small v-else-if="enabled">游戏退出后检查存档变化，有新进度才上传云端</small>
      <small v-else>开启后，游戏退出时将自动备份变更的存档</small>
    </span>
    <i class="auto-backup-switch" aria-hidden="true"><b></b></i>
  </label>
  <button v-else-if="error" type="button" class="text-button" @click="load">{{ error }} · 重试</button>
</template>
