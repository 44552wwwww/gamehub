<script setup lang="ts">
import { ref } from 'vue'
import type { CloudGameInfo, CloudRootInfo } from '../ipc/contracts'
import * as ipc from '../ipc/client'
import { formatBytes, formatDateTime } from '../utils/format'

const emit = defineEmits<{
  adopted: [gameId: string]
}>()

const games = ref<CloudGameInfo[] | null>(null)
const loading = ref(false)
const busyGameId = ref<string | null>(null)
const error = ref<string | null>(null)
const notice = ref<string | null>(null)

function rootLabel(root: CloudRootInfo): string {
  return root.kind === 'directory' ? '目录根' : '单文件根'
}

async function loadGames(): Promise<void> {
  if (loading.value) return
  loading.value = true
  error.value = null
  notice.value = null
  try {
    const result = await ipc.listCloudGames({})
    games.value = result.games
    if (!result.games.length) {
      notice.value = result.rootPresent
        ? '网盘绑定目录中还没有结构完整的 GameHub 快照。请先在已登记游戏里“上传云备份（保留本地）”，或选择有备份的账号。'
        : '网盘绑定目录中还没有 GameHub 快照；不会创建任何远端目录。'
    }
  } catch (cause) {
    error.value = `读取云端游戏失败：${ipc.errorText(cause)}`
  } finally {
    loading.value = false
  }
}

/** 让用户选择本机程序和每个云端根对应的本机目标，然后登记并保留云端 gameId/rootId。 */
async function recover(game: CloudGameInfo): Promise<void> {
  if (busyGameId.value) return
  busyGameId.value = game.gameId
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
    error.value = `找回登记失败：${ipc.errorText(cause)}`
  } finally {
    if (editId) {
      try {
        await ipc.cancelEdit({ editId })
      } catch {
        // Draft cleanup is best-effort; the backend expires drafts with the process.
      }
    }
    busyGameId.value = null
  }
}
</script>

<template>
  <section class="cloud-recovery-panel" data-testid="cloud-recovery-panel" aria-labelledby="cloud-recovery-title">
    <div class="local-saves-section-head">
      <h3 id="cloud-recovery-title">从网盘找回游戏</h3>
      <button class="btn btn-secondary btn-small" type="button" :disabled="loading || Boolean(busyGameId)" data-testid="cloud-scan-games" @click="loadGames">
        {{ loading ? '正在扫描云端完整备份…' : games === null ? '扫描云端完整备份' : '重新扫描' }}
      </button>
    </div>
    <p class="local-saves-copy">
      只列出同时有合法 manifest.json 和大小匹配的 save.zip 的云端游戏。找回时请分别选择本机游戏程序与每个云端根的本机目标；不会使用旧设备的绝对路径。
    </p>
    <div v-if="error" class="form-error local-saves-error" role="alert">
      <span aria-hidden="true">!</span><p>{{ error }}</p>
    </div>
    <p v-if="notice" class="local-saves-empty">{{ notice }}</p>
    <ul v-if="games && games.length" class="snapshot-list cloud-game-list">
      <li v-for="game in games" :key="game.gameId" class="snapshot-item cloud-game-item" data-testid="cloud-game-item">
        <div class="snapshot-main">
          <div class="snapshot-line">
            <strong>{{ game.gameName }}</strong>
            <span class="snapshot-badge">云端 · {{ game.snapshotCount }} 个完整版本</span>
          </div>
          <p class="snapshot-meta">
            最新 {{ formatDateTime(game.latestCreatedAt) }} · {{ formatBytes(game.latestTotalBytes) }} 存档 / 归档 {{ formatBytes(game.latestArchiveSize) }}
          </p>
          <p class="snapshot-id">云端根：{{ game.roots.map((root) => `${rootLabel(root)} ${root.rootId}`).join('；') }}</p>
        </div>
        <div class="snapshot-actions">
          <button class="btn btn-primary btn-small" type="button" :disabled="Boolean(busyGameId)" data-testid="cloud-adopt-game" @click="recover(game)">
            {{ busyGameId === game.gameId ? '正在等待本机路径…' : '找回此游戏…' }}
          </button>
        </div>
      </li>
    </ul>
  </section>
</template>
