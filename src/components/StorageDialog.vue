<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { StorageBindingView, StorageStatus } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import CloudRecoveryPanel from './CloudRecoveryPanel.vue'

const props = defineProps<{
  open: boolean
  storage: StorageStatus
}>()

const emit = defineEmits<{
  close: []
  changed: []
  adopted: [gameId: string]
}>()

const busy = ref(false)
const error = ref<string | null>(null)
const view = ref<StorageBindingView | null>(null)
const label = ref('')
const baseUrl = ref('')
const testPrefix = ref('')
const username = ref('')
const password = ref('')

const connected = computed(() => (view.value ? view.value.connected : props.storage.state === 'CONNECTED'))
const state = computed(() => {
  if (view.value) return view.value.connected ? 'CONNECTED' : 'DISCONNECTED'
  return props.storage.state
})
const stateLabel = computed(() => {
  switch (state.value) {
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
const statusMessage = computed(() => view.value?.message ?? props.storage.message)
const activeLabel = computed(() => view.value?.label ?? props.storage.provider ?? '本机 OpenList / WebDAV')
const canRecheck = computed(() => state.value === 'CONNECTED' || state.value === 'ERROR' || state.value === 'NEEDS_AUTH')

watch(
  () => props.open,
  (open) => {
    if (!open) return
    error.value = null
    view.value = null
    password.value = ''
  },
)

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && props.open && !busy.value) emit('close')
}

function friendlyError(cause: unknown): string {
  return ipc.errorText(cause)
}

async function connect(): Promise<void> {
  if (busy.value) return
  error.value = null
  if (!baseUrl.value.trim() || !testPrefix.value.trim() || !username.value.trim() || !password.value) {
    error.value = '请填写回环 WebDAV 地址、专用测试前缀、用户名和密码'
    return
  }
  busy.value = true
  const secret = password.value
  try {
    const result = await ipc.connectStorage({
      baseUrl: baseUrl.value.trim(),
      testPrefix: testPrefix.value.trim(),
      username: username.value.trim(),
      password: secret,
      label: label.value.trim() || null,
    })
    view.value = result
    emit('changed')
  } catch (cause) {
    error.value = friendlyError(cause)
  } finally {
    password.value = ''
    busy.value = false
  }
}

async function recheck(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    const result = await ipc.checkStorage({})
    view.value = result
    emit('changed')
  } catch (cause) {
    error.value = friendlyError(cause)
    emit('changed')
  } finally {
    busy.value = false
  }
}

async function disconnect(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    await ipc.disconnectStorage({})
    view.value = null
    emit('changed')
  } catch (cause) {
    error.value = friendlyError(cause)
  } finally {
    busy.value = false
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="modal-backdrop" @mousedown.self="!busy && emit('close')">
      <section class="storage-dialog" role="dialog" aria-modal="true" aria-labelledby="storage-title">
        <header class="editor-head">
          <div>
            <p class="eyebrow">云端存档</p>
            <h2 id="storage-title">{{ connected ? '网盘连接与找回' : '连接网盘' }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="关闭" :disabled="busy" @click="emit('close')">×</button>
        </header>
        <div class="storage-scroll">
          <div class="storage-status-card" :class="`is-${state.toLowerCase()}`" data-testid="storage-status-card">
            <span class="status-dot" aria-hidden="true"></span>
            <div>
              <strong>{{ stateLabel }}</strong>
              <p>{{ statusMessage }}</p>
            </div>
          </div>

          <div v-if="error" class="form-error storage-error" role="alert">
            <span aria-hidden="true">!</span>
            <p>{{ error }}</p>
          </div>

          <template v-if="connected">
            <p class="storage-copy">
              当前绑定：<strong>{{ activeLabel }}</strong>。网盘操作只经本机回环 WebDAV；密码保存在 Windows DPAPI 当前用户密文里，不会显示在界面、日志或安装包中。
            </p>
            <p class="rule-note">在游戏详情的“本地存档”中可查看云端快照、上传并释放本地副本或恢复。首次上传和恢复会先在应用数据缓存里完整校验，再改动存档。</p>
            <CloudRecoveryPanel @adopted="(gameId) => emit('adopted', gameId)" />
          </template>

          <form v-else class="storage-form" data-testid="storage-connect-form" @submit.prevent="connect">
            <p class="storage-copy">只接受本机回环地址（例如 <code>http://127.0.0.1:5244/dav</code>）。测试前缀必须已由你本人在连接器里创建；GameHub 不会登录你的夸克账号或读取浏览器凭证。</p>
            <label class="field-label" for="storage-label">显示名称（可选）</label>
            <input id="storage-label" v-model="label" class="text-input" type="text" autocomplete="off" maxlength="64" placeholder="例如：本机 OpenList · 夸克" />

            <label class="field-label" for="storage-base-url">回环 WebDAV 地址</label>
            <input id="storage-base-url" v-model="baseUrl" class="text-input" type="url" autocomplete="off" spellcheck="false" placeholder="http://127.0.0.1:5244/dav" required />

            <label class="field-label" for="storage-prefix">专用测试前缀</label>
            <input id="storage-prefix" v-model="testPrefix" class="text-input" type="text" autocomplete="off" spellcheck="false" placeholder="已在连接器中创建的目录，例如 runs" required />

            <label class="field-label" for="storage-username">WebDAV 用户名</label>
            <input id="storage-username" v-model="username" class="text-input" type="text" autocomplete="off" spellcheck="false" required />

            <label class="field-label" for="storage-password">WebDAV 密码</label>
            <input id="storage-password" v-model="password" class="text-input" type="password" autocomplete="new-password" required />

            <button class="btn btn-primary" type="submit" :disabled="busy" data-testid="storage-connect">
              {{ busy ? '正在验证回环连接…' : '连接并验证' }}
            </button>
            <p class="rule-note">点击连接时只做一次只读 PROPFIND 探针，不创建目录、不上传存档。连接失败不会保存为已连接。</p>
          </form>

          <div class="action-dialog-actions">
            <button v-if="!connected" class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('close')">关闭</button>
            <button v-if="canRecheck" class="btn btn-quiet-bordered" type="button" :disabled="busy" data-testid="storage-recheck" @click="recheck">重新检查连接</button>
            <button v-if="connected" class="btn btn-quiet-bordered" type="button" :disabled="busy" data-testid="storage-disconnect" @click="disconnect">断开网盘绑定</button>
            <button class="btn btn-primary" type="button" :disabled="busy" @click="emit('close')">知道了</button>
          </div>
        </div>
      </section>
    </div>
  </Teleport>
</template>
