<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import type { EmbeddedOpenListInfo, StorageBindingView, StorageStatus } from '../ipc/contracts'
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
const embedded = ref<EmbeddedOpenListInfo | null>(null)
const embeddedError = ref<string | null>(null)
const embeddedBusy = ref(false)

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

async function startEmbedded(): Promise<void> {
  if (embeddedBusy.value) return
  embeddedBusy.value = true
  embeddedError.value = null
  try {
    const info = await ipc.startEmbeddedOpenList()
    embedded.value = info
    // Open the bundled OpenList UI immediately so the user only needs to complete
    // Quark's own authorization there; no manual WebDAV fields are required.
    const opened = await ipc.openEmbeddedOpenList()
    embedded.value = opened
  } catch (cause) {
    embeddedError.value = `内置 OpenList：${ipc.errorText(cause)}`
  } finally {
    embeddedBusy.value = false
  }
}

async function reopenEmbedded(): Promise<void> {
  if (embeddedBusy.value) return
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
  if (embeddedBusy.value) return
  embeddedBusy.value = true
  embeddedError.value = null
  try {
    const info = await ipc.finishEmbeddedOpenList()
    embedded.value = info
    if (info.phase === 'CONNECTED') emit('changed')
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
            <p class="rule-note">在游戏详情的“本地存档”中可上传云备份（保留本地）、查看云端快照或恢复。首次上传和恢复会先在应用数据缓存里完整校验；上传云备份不会删除本地存档。</p>
            <CloudRecoveryPanel @adopted="(gameId) => emit('adopted', gameId)" />
          </template>

          <template v-if="!connected">
            <section class="embedded-connect" data-testid="embedded-connect" aria-labelledby="embedded-connect-title">
              <h3 id="embedded-connect-title">一键连接夸克（推荐）</h3>
              <p class="storage-copy">
                GameHub 已内置 OpenList，不用另外安装，也不用填写地址、前缀或 WebDAV 用户名密码。点击后自动启动本机回环服务并打开配置页；你只需在 OpenList 页面里按提示完成你本人的夸克授权并添加一个正常存储，再回来点自动连接。
              </p>
              <button class="btn btn-primary" type="button" :disabled="embeddedBusy" data-testid="embedded-start" @click="startEmbedded">
                {{ embeddedBusy ? '正在启动本机内置 OpenList…' : embedded ? '重新打开内置 OpenList 配置页' : '一键启动内置 OpenList 并打开授权页' }}
              </button>
              <p class="rule-note">内置 OpenList v4.2.10（未经修改，AGPL-3.0）；许可与对应源码获取方式见安装包内 openlist/LICENSE、THIRD_PARTY_NOTICES.md 和 https://github.com/OpenListTeam/OpenList 。</p>
              <p v-if="embeddedError" class="form-error embedded-error" role="alert">{{ embeddedError }}</p>
              <div v-if="embedded" class="embedded-info" data-testid="embedded-info">
                <p><strong>内置 OpenList 已在本机回环运行</strong>：<code>{{ embedded.uiUrl }}</code>（仅 127.0.0.1，不对外网开放）</p>
                <p v-if="embedded.phase !== 'CONNECTED'" class="embedded-steps">
                  在打开的 OpenList 页面用下面的本机管理员账号登录，然后添加并启用你的夸克存储（驱动、令牌/扫码都按你的 OpenList 授权方式完成）。保存后回到这里点“我已完成，自动连接”。
                </p>
                <p class="embedded-credentials">
                  本机管理账号：<code>{{ embedded.adminUsername }}</code><br />
                  本机管理密码：<code data-testid="embedded-admin-password">{{ embedded.adminPassword }}</code><br />
                  <small>仅用于这台电脑的内置 OpenList 页面；由 DPAPI 保存在本机，不进入安装包或云端。</small>
                </p>
                <div v-if="embedded.phase !== 'CONNECTED'" class="embedded-actions">
                  <button class="btn btn-secondary btn-small" type="button" :disabled="embeddedBusy" data-testid="embedded-reopen" @click="reopenEmbedded">重新打开 OpenList 配置页</button>
                  <button class="btn btn-primary btn-small" type="button" :disabled="embeddedBusy" data-testid="embedded-finish" @click="finishEmbedded">
                    {{ embeddedBusy ? '正在检测并自动配置…' : '我已完成，自动连接' }}
                  </button>
                </div>
              </div>
            </section>
          </template>

          <details v-if="!connected" class="storage-manual">
            <summary>我已经有自己的 OpenList / WebDAV（高级手动连接）</summary>
          <form class="storage-form" data-testid="storage-connect-form" @submit.prevent="connect">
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
          </details>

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
