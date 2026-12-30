<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { EmbeddedOpenListInfo, StorageBindingView, StorageStatus } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import CloudRecoveryPanel from './CloudRecoveryPanel.vue'

const props = defineProps<{
  open: boolean
  storage: StorageStatus
  backupGame?: string
  canBackup?: boolean
}>()

const emit = defineEmits<{
  close: []
  changed: []
  adopted: [gameId: string]
  backup: []
}>()

const working = ref(false)
const adopting = ref(false)
const embeddedBusy = ref(false)
const busy = computed(() => working.value || embeddedBusy.value || adopting.value)
const error = ref<string | null>(null)
const view = ref<StorageBindingView | null>(null)
const label = ref('')
const baseUrl = ref('')
const testPrefix = ref('')
const username = ref('')
const password = ref('')
const embedded = ref<EmbeddedOpenListInfo | null>(null)
const embeddedError = ref<string | null>(null)
const recovering = ref(false)
const verifiedHere = ref(false)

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
const statusMessage = computed(() => view.value?.message ??
  (verifiedHere.value && connected.value ? '本次连接验证通过。' : props.storage.message))
const activeLabel = computed(() => view.value?.label ?? props.storage.provider ?? '本机 OpenList / WebDAV')
const canRecheck = computed(() => state.value === 'CONNECTED' || state.value === 'ERROR' || state.value === 'NEEDS_AUTH')
const embeddedPrimaryLabel = computed(() =>
  embeddedBusy.value ? '正在启动 OpenList…'
    : state.value === 'NEEDS_AUTH' ? '重新授权夸克' : '连接夸克')

watch(
  () => props.open,
  () => {
    recovering.value = false
    verifiedHere.value = false
    error.value = null
    view.value = null
    password.value = ''
    embedded.value = null
    embeddedError.value = null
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
  verifiedHere.value = false
  error.value = null
  if (!baseUrl.value.trim() || !testPrefix.value.trim() || !username.value.trim() || !password.value) {
    error.value = '请填写回环 WebDAV 地址、专用测试前缀、用户名和密码'
    return
  }
  working.value = true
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
    working.value = false
  }
}

async function recheck(): Promise<void> {
  if (busy.value) return
  verifiedHere.value = false
  working.value = true
  error.value = null
  try {
    const result = await ipc.checkStorage({})
    view.value = result
    emit('changed')
  } catch (cause) {
    view.value = null
    error.value = friendlyError(cause)
    emit('changed')
  } finally {
    working.value = false
  }
}

async function disconnect(): Promise<void> {
  if (busy.value) return
  verifiedHere.value = false
  working.value = true
  error.value = null
  try {
    await ipc.disconnectStorage({})
    recovering.value = false
    embedded.value = null
    view.value = null
    emit('changed')
  } catch (cause) {
    view.value = null
    error.value = friendlyError(cause)
    emit('changed')
  } finally {
    working.value = false
  }
}

async function startEmbedded(): Promise<void> {
  if (busy.value) return
  embeddedBusy.value = true
  embeddedError.value = null
  try {
    const info = await ipc.startEmbeddedOpenList()
    embedded.value = info
    // 直接打开内置授权页，无需用户手填 WebDAV 参数。
    const opened = await ipc.openEmbeddedOpenList()
    embedded.value = opened
  } catch (cause) {
    embeddedError.value = `内置 OpenList：${ipc.errorText(cause)}`
  } finally {
    embeddedBusy.value = false
  }
}

async function reopenEmbedded(): Promise<void> {
  if (busy.value) return
  embeddedBusy.value = true
  embeddedError.value = null
  try {
    embedded.value = await ipc.openEmbeddedOpenList()
  } catch (cause) {
    embeddedError.value = `打开内置 OpenList 页面失败：${ipc.errorText(cause)}`
  } finally {
    embeddedBusy.value = false
  }
}

async function finishEmbedded(): Promise<void> {
  if (busy.value) return
  embeddedBusy.value = true
  embeddedError.value = null
  try {
    const info = await ipc.finishEmbeddedOpenList()
    if (info.phase === 'CONNECTED') {
      verifiedHere.value = true
      view.value = null
      embedded.value = null
      emit('changed')
    } else {
      embeddedError.value = info.message || '尚未完成授权，请在 OpenList 中保存后重试。'
    }
  } catch (cause) {
    embeddedError.value = ipc.errorText(cause)
  } finally {
    embeddedBusy.value = false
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
            <h2 id="storage-title">{{ connected ? '云备份与找回' : '连接网盘' }}</h2>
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
            <p class="storage-copy">当前连接：<strong>{{ activeLabel }}</strong></p>
            <section v-if="backupGame && !recovering" class="embedded-connect" data-testid="first-backup">
              <h3>备份「{{ backupGame }}」</h3>
              <p class="storage-copy">退出游戏时，存档有变化就会自动备份。{{ canBackup ? '已有进度？也可以现在备份。' : '' }}</p>
              <div class="embedded-actions">
                <button v-if="canBackup && storage.state === 'CONNECTED'" class="btn btn-primary" type="button" :disabled="busy" @click="emit('backup')">立即备份</button>
                <button class="btn btn-secondary" type="button" :disabled="busy" @click="emit('close')">返回游戏</button>
                <button class="btn btn-quiet" type="button" :disabled="busy" @click="recovering = true">从网盘找回</button>
              </div>
            </section>
            <CloudRecoveryPanel v-else-if="!working && !embeddedBusy" :key="view?.bindingId ?? storage.connectedAt ?? 'current'"
              @adopting="adopting = $event" @adopted="(gameId) => { adopting = false; emit('adopted', gameId) }" />
          </template>

          <template v-if="!connected">
            <section class="embedded-connect" data-testid="embedded-connect" aria-labelledby="embedded-connect-title">
              <h3 id="embedded-connect-title">夸克网盘</h3>
              <ol class="connect-steps">
                <li :aria-current="!embedded ? 'step' : undefined">打开本机 OpenList</li>
                <li :aria-current="embedded ? 'step' : undefined">授权并保存夸克网盘</li>
                <li>返回这里确认连接</li>
              </ol>
              <p v-if="!embedded" class="storage-copy">将在浏览器中打开授权页。{{ state === 'NEEDS_AUTH' ? '原授权已过期，请重新授权。' : '不连接网盘也可以在本机备份。' }}</p>
              <button v-if="!embedded" class="btn btn-primary" type="button" :disabled="busy" data-testid="embedded-start" @click="startEmbedded">
                {{ embeddedPrimaryLabel }}
              </button>
              <details class="rule-note"><summary>开源组件与许可</summary>内置 OpenList v4.2.10（未经修改，AGPL-3.0）；许可与对应源码获取方式见安装包内 openlist/LICENSE、THIRD_PARTY_NOTICES.md 和 https://github.com/OpenListTeam/OpenList 。</details>
              <p v-if="embeddedError" class="form-error embedded-error" role="alert">{{ embeddedError }}</p>
              <div v-if="embedded" class="embedded-info" data-testid="embedded-info">
                <p><strong>OpenList 本机地址</strong>：<code>{{ embedded.uiUrl }}</code></p>
                <p class="embedded-steps">
                  用下方账号登录 OpenList，在「存储」中添加并启用夸克网盘，保存后返回这里。
                </p>
                <p class="embedded-credentials">
                  本机管理账号：<code>{{ embedded.adminUsername }}</code><br />
                  本机管理密码：<code data-testid="embedded-admin-password">{{ embedded.adminPassword }}</code><br />
                  <small>仅用于本机 OpenList，密码在本机加密保存。</small>
                </p>
                <div class="embedded-actions">
                  <button class="btn btn-secondary btn-small" type="button" :disabled="busy" data-testid="embedded-reopen" @click="reopenEmbedded">重新打开授权页</button>
                  <button class="btn btn-primary btn-small" type="button" :disabled="busy" data-testid="embedded-finish" @click="finishEmbedded">
                    {{ embeddedBusy ? '正在连接…' : '已保存，确认连接' }}
                  </button>
                </div>
              </div>
            </section>
          </template>

          <details v-if="!connected" class="storage-manual">
            <summary>高级设置（端口 / WebDAV）</summary>
          <form class="storage-form" data-testid="storage-connect-form" @submit.prevent="connect">
            <p class="storage-copy">仅支持本机地址，例如 <code>http://127.0.0.1:5244/dav</code>。请先在网盘中创建测试目录。</p>
            <label class="field-label" for="storage-label">显示名称（可选）</label>
            <input id="storage-label" v-model="label" class="text-input" type="text" autocomplete="off" maxlength="64" placeholder="例如：本机 OpenList · 夸克" />

            <label class="field-label" for="storage-base-url">本机 WebDAV 地址</label>
            <input id="storage-base-url" v-model="baseUrl" class="text-input" type="url" autocomplete="off" spellcheck="false" placeholder="http://127.0.0.1:5244/dav" required />

            <label class="field-label" for="storage-prefix">测试目录</label>
            <input id="storage-prefix" v-model="testPrefix" class="text-input" type="text" autocomplete="off" spellcheck="false" placeholder="已在连接器中创建的目录，例如 runs" required />

            <label class="field-label" for="storage-username">WebDAV 用户名</label>
            <input id="storage-username" v-model="username" class="text-input" type="text" autocomplete="off" spellcheck="false" required />

            <label class="field-label" for="storage-password">WebDAV 密码</label>
            <input id="storage-password" v-model="password" class="text-input" type="password" autocomplete="new-password" required />

            <button class="btn btn-primary" type="submit" :disabled="busy" data-testid="storage-connect">
              {{ working ? '正在验证…' : '连接并验证' }}
            </button>
            <p class="rule-note">验证时仅读取目录，不上传存档。</p>
          </form>
          </details>

          <div class="action-dialog-actions">
            <button v-if="!connected" class="btn btn-quiet-bordered" type="button" :disabled="busy" @click="emit('close')">暂时跳过</button>
            <button v-if="canRecheck" class="btn btn-quiet-bordered" type="button" :disabled="busy" data-testid="storage-recheck" @click="recheck">重新检查连接</button>
            <button v-if="connected" class="btn btn-quiet-bordered" type="button" :disabled="busy" data-testid="storage-disconnect" @click="disconnect">断开网盘绑定</button>
          </div>
        </div>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.connect-steps { display: flex; flex-wrap: wrap; gap: 8px 16px; list-style-position: inside; padding: 0; margin: 4px 0; color: var(--muted); font-size: 13px; }
.connect-steps [aria-current] { color: var(--green); font-weight: 650; }
.embedded-connect h3 { overflow-wrap: anywhere; }
</style>
