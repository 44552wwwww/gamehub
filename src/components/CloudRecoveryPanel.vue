<script setup lang="ts">
import { onBeforeUnmount, ref } from 'vue'
import type { CloudGameCandidate, CloudGameInfo } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import { formatBytes, formatDateTime } from '../utils/format'

const emit = defineEmits<{
  adopted: [gameId: string]
  adopting: [busy: boolean]
}>()

const candidates = ref<CloudGameCandidate[] | null>(null)
const inspected = ref<CloudGameInfo | null>(null)
const loading = ref(false)
const inspectingId = ref<string | null>(null)
const busyGameId = ref<string | null>(null)
const error = ref<string | null>(null)
const notice = ref<string | null>(null)
let disposed = false
onBeforeUnmount(() => { disposed = true })

async function loadCandidates(): Promise<void> {
  if (loading.value || inspectingId.value || busyGameId.value) return
  loading.value = true
  candidates.value = null
  error.value = null
  notice.value = null
  inspected.value = null
  try {
    const result = await ipc.listCloudGameCandidates({})
    candidates.value = result.candidates
    if (!result.candidates.length) {
      notice.value = result.rootPresent
        ? '未找到游戏备份，请先上传存档。'
        : '当前目录中没有 GameHub 备份。'
    }
  } catch (cause) {
    error.value = `读取游戏列表失败：${ipc.errorText(cause)}`
  } finally {
    loading.value = false
  }
}

/** 用户选中后才验证这个游戏；不读取其他游戏目录或 manifest。 */
async function inspectCandidate(candidate: CloudGameCandidate): Promise<void> {
  if (loading.value || inspectingId.value || busyGameId.value) return
  inspectingId.value = candidate.gameId
  error.value = null
  notice.value = null
  try {
    const result = await ipc.inspectCloudGame({
      bindingId: candidate.bindingId,
      gameId: candidate.gameId,
    })
    if (result.gameId !== candidate.gameId || result.bindingId !== candidate.bindingId) throw new Error('网盘或游戏已变化，请刷新')
    inspected.value = result
  } catch (cause) {
    inspected.value = null
    error.value = `读取备份失败：${ipc.errorText(cause)}`
  } finally {
    inspectingId.value = null
  }
}

function backToCandidates(): void {
  inspected.value = null
  error.value = null
  notice.value = null
}

/** 让用户选择本机程序和每个云端根对应的本机目标，然后登记并保留云端 gameId/rootId。 */
async function recover(): Promise<void> {
  const game = inspected.value
  if (busyGameId.value || !game) return
  busyGameId.value = game.gameId
  emit('adopting', true)
  error.value = null
  notice.value = null
  let editId: string | null = null
  try {
    editId = (await ipc.beginEdit({ gameId: null })).editId
    const program = await ipc.pickLocal({ editId, purpose: 'PROGRAM' })
    if (!program.selection) {
      await ipc.cancelEdit({ editId })
      editId = null
      return
    }
    const rootSelections: { rootId: string; selectionId: string }[] = []
    for (const root of game.roots) {
      const picked = await ipc.pickLocal({
        editId,
        purpose: root.kind === 'file' ? 'SAVE_FILE' : 'SAVE_DIRECTORY',
      })
      if (!picked.selection) {
        await ipc.cancelEdit({ editId })
        editId = null
        return
      }
      rootSelections.push({ rootId: root.rootId, selectionId: picked.selection.selectionId })
    }
    if (disposed) return
    const adopted = await ipc.adoptCloudGame({
      editId,
      bindingId: game.bindingId,
      gameId: game.gameId,
      snapshotId: game.latestSnapshotId,
      programSelectionId: program.selection.selectionId,
      rootSelections,
    })
    editId = null
    emit('adopted', adopted.gameId)
  } catch (cause) {
    error.value = `关联游戏失败：${ipc.errorText(cause)}`
  } finally {
    if (editId) {
      try {
        await ipc.cancelEdit({ editId })
      } catch {
        // Draft cleanup is best-effort; the backend expires drafts with the process.
      }
    }
    busyGameId.value = null
    emit('adopting', false)
  }
}
</script>

<template>
  <section class="cloud-recovery-panel" data-testid="cloud-recovery-panel" aria-labelledby="cloud-recovery-title">
    <div class="local-saves-section-head">
      <h3 id="cloud-recovery-title">找回云端游戏</h3>
      <button class="btn btn-secondary btn-small" type="button" :disabled="loading || Boolean(inspectingId) || Boolean(busyGameId)" data-testid="cloud-scan-games" @click="loadCandidates">
        {{ loading ? '正在读取…' : candidates === null ? '读取云端游戏' : '刷新' }}
      </button>
    </div>
    <p v-if="inspected" class="local-saves-copy">关联时依次选择游戏程序和存档位置，不会覆盖本地存档。</p>
    <div v-if="error" class="form-error local-saves-error" role="alert">
      <span aria-hidden="true">!</span><p>{{ error }}</p>
    </div>
    <p v-if="notice" class="local-saves-empty">{{ notice }}</p>
    <ul v-if="!inspected && candidates && candidates.length" class="snapshot-list cloud-game-list">
      <li v-for="candidate in candidates" :key="candidate.gameId" class="snapshot-item cloud-game-item" data-testid="cloud-game-item">
        <div class="snapshot-main">
          <div class="snapshot-line">
            <strong>{{ candidate.gameName }}</strong>
          </div>
        </div>
        <div class="snapshot-actions">
          <button class="btn btn-primary btn-small" type="button" :disabled="Boolean(inspectingId) || Boolean(busyGameId)" data-testid="cloud-inspect-game" @click="inspectCandidate(candidate)">
            {{ inspectingId === candidate.gameId ? '正在读取…' : '查看备份' }}
          </button>
        </div>
      </li>
    </ul>
    <template v-if="inspected">
      <div class="snapshot-item cloud-game-item">
        <div class="snapshot-main">
          <div class="snapshot-line">
            <strong>{{ inspected.gameName }}</strong>
            <span class="snapshot-badge">{{ inspected.snapshotCount }} 个版本</span>
          </div>
          <p class="snapshot-meta">
            最新 {{ formatDateTime(inspected.latestCreatedAt) }} · {{ formatBytes(inspected.latestTotalBytes) }} 存档 / 归档 {{ formatBytes(inspected.latestArchiveSize) }}
          </p>
          <p class="snapshot-meta">{{ formatBytes(inspected.totalBytes) }} 云端占用 · {{ inspected.roots.length }} 个存档位置</p>
        </div>
      </div>
      <ul class="snapshot-list">
        <li v-for="snapshot in inspected.snapshots" :key="snapshot.snapshotId" class="snapshot-item">
          <div class="snapshot-main">
            <strong>{{ formatDateTime(snapshot.createdAt) }}</strong>
            <p class="snapshot-meta">{{ formatBytes(snapshot.totalBytes) }} · {{ snapshot.fileCount }} 个文件 · 归档 {{ formatBytes(snapshot.archiveSize) }}</p>
          </div>
        </li>
      </ul>
      <div class="cloud-recovery-actions">
        <button class="btn btn-quiet-bordered btn-small" type="button" :disabled="Boolean(busyGameId)" @click="backToCandidates">返回</button>
        <button class="btn btn-primary btn-small" type="button" :disabled="Boolean(busyGameId)" data-testid="cloud-adopt-game" @click="recover">
          {{ busyGameId ? '正在选择本机路径…' : '关联本机游戏…' }}
        </button>
      </div>
    </template>
  </section>
</template>
