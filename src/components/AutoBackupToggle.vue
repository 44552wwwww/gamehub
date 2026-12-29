<script setup lang="ts">
import { computed, inject, watch } from 'vue'
import UiIcon from './UiIcon.vue'
import { backupSettingsKey, createBackupSettings } from '../state/backupSettings'

const props = defineProps<{ gameId: string; connected?: boolean; controller?: boolean }>()
const settings = inject(backupSettingsKey, createBackupSettings, true)
const setting = computed(() => settings(props.gameId))
const enabled = computed(() => setting.value.state.enabled)
const loaded = computed(() => setting.value.state.loaded)
const busy = computed(() => setting.value.state.busy)
const error = computed(() => setting.value.state.error)
const toggle = () => setting.value.toggle()
const load = () => setting.value.load()
watch(setting, load, { immediate: true })
</script>

<template>
  <button v-if="controller && loaded" type="button" role="switch" :aria-checked="enabled" :disabled="busy" @click="toggle">
    退出时自动备份 {{ error || (connected ? '' : '· 网盘未连接') }}<strong>{{ enabled ? '已开启' : '已关闭' }}</strong>
  </button>
  <label v-else-if="loaded" class="auto-backup-toggle" :class="{ 'is-on': enabled, 'is-busy': busy }">
    <UiIcon name="saved" />
    <input type="checkbox" role="switch" :aria-checked="enabled" :checked="enabled" :disabled="busy" @click.prevent="toggle" />
    <span class="auto-backup-copy">
      <strong>退出时自动备份</strong>
      <small v-if="error">{{ error }}</small>
      <small v-else-if="!connected">需连接网盘后才能上传</small>
      <small v-else>仅在存档变化时上传</small>
    </span>
    <i class="auto-backup-switch" aria-hidden="true"><b></b></i>
  </label>
  <button v-else-if="error" type="button" class="text-button" @click="load">{{ error }} · 重试</button>
</template>
