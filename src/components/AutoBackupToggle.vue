<script setup lang="ts">
import { computed, inject, watch } from 'vue'
import UiIcon from './UiIcon.vue'
import { backupSettingsKey, createBackupSettings } from '../state/backupSettings'
import { autoBackupStatus } from '../state/autoBackupStatus'

const props = defineProps<{ gameId: string; connected?: boolean; controller?: boolean }>()
const settings = inject(backupSettingsKey, createBackupSettings, true)
const setting = computed(() => settings(props.gameId))
const enabled = computed(() => setting.value.state.enabled)
const loaded = computed(() => setting.value.state.loaded)
const busy = computed(() => setting.value.state.busy)
const error = computed(() => setting.value.state.error)
const status = computed(() => autoBackupStatus[props.gameId] ?? '')
const toggle = () => setting.value.toggle()
const load = () => setting.value.load()
watch(setting, load, { immediate: true })
</script>

<template>
  <button v-if="controller && loaded" type="button" role="switch" :aria-checked="enabled" :disabled="busy" @click="toggle">
    退出时自动备份 {{ status || error || (connected ? '' : '· 网盘未连接') }}<strong>{{ enabled ? '已开启' : '已关闭' }}</strong>
  </button>
  <label v-else-if="loaded" class="auto-backup-toggle" :class="{ 'is-on': enabled, 'is-busy': busy }">
    <UiIcon name="saved" />
    <input type="checkbox" role="switch" :aria-checked="enabled" :checked="enabled" :disabled="busy" @click.prevent="toggle" />
    <span class="auto-backup-copy">
      <strong>退出时自动备份</strong>
      <small v-if="error">{{ error }}</small>
      <small v-else-if="status">{{ status }}</small>
      <small v-else-if="!connected">本地备份，连接网盘后可补传</small>
      <small v-else>退出后先本地备份，再上传网盘</small>
    </span>
    <i class="auto-backup-switch" aria-hidden="true"><b></b></i>
  </label>
  <button v-else-if="error" type="button" class="text-button" @click="load">{{ error }} · 重试</button>
</template>
