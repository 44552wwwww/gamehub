<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import UiIcon from './UiIcon.vue'
import { useSelectionMotion } from './useMotion'
import { formatPlaytime } from '../utils/format'
import type { GameSummary, TaskView } from '../ipc/contracts'

const props = defineProps<{
  games: GameSummary[]
  selectedId: string | null
  tasks: TaskView[]
}>()

const emit = defineEmits<{
  add: []
  recover: []
  select: [gameId: string]
  edit: [gameId: string]
  changeIcon: [gameId: string]
}>()

const list = useSelectionMotion(() => props.selectedId)
const menu = ref<{ gameId: string; x: number; y: number } | null>(null)
const menuGame = computed(() => props.games.find((game) => game.gameId === menu.value?.gameId) ?? null)

const GLYPHS = ['◆', '●', '▲', '■', '★', '✦']
/** 已保存图标通常带 50% 透明留白；测量内容边界后在列表里放大到铺满，而不是改坏源图。 */
const iconFit = reactive<Record<string, { src: string; scale: number }>>({})

function iconStyle(gameId: string): Record<string, string> | undefined {
  const fit = iconFit[gameId]
  return fit ? { transform: `scale(${fit.scale})` } : undefined
}

function fitIcon(gameId: string, event: Event): void {
  const img = event.target as HTMLImageElement
  if (!img.naturalWidth || !img.naturalHeight) return
  const existing = iconFit[gameId]
  if (existing && existing.src === img.src) return
  try {
    const probe = 96
    const width = Math.max(1, Math.round(img.naturalWidth * Math.min(1, probe / img.naturalWidth)))
    const height = Math.max(1, Math.round(img.naturalHeight * Math.min(1, probe / img.naturalHeight)))
    const canvas = document.createElement('canvas')
    canvas.width = width
    canvas.height = height
    const ctx = canvas.getContext('2d', { willReadFrequently: true })
    if (!ctx) return
    ctx.drawImage(img, 0, 0, width, height)
    const pixels = ctx.getImageData(0, 0, width, height).data
    let minX = width
    let minY = height
    let maxX = -1
    let maxY = -1
    for (let y = 0; y < height; y += 1) {
      for (let x = 0; x < width; x += 1) {
        if ((pixels[(y * width + x) * 4 + 3] ?? 0) > 20) {
          if (x < minX) minX = x
          if (x > maxX) maxX = x
          if (y < minY) minY = y
          if (y > maxY) maxY = y
        }
      }
    }
    if (maxX < minX || maxY < minY) return
    const contentRatio = Math.max((maxX - minX + 1) / width, (maxY - minY + 1) / height)
    const scale = Math.min(3, Math.max(1, 1 / contentRatio))
    iconFit[gameId] = { src: img.src, scale: Math.round(scale * 1000) / 1000 }
  } catch {
    // Opaque/unreadable images already fill the box; leave their normal fit untouched.
  }
}

function glyph(game: GameSummary): string {
  let sum = 0
  for (const char of game.gameId) sum = (sum + (char.codePointAt(0) ?? 0)) % 997
  return GLYPHS[sum % GLYPHS.length] ?? '◆'
}

function hasTask(gameId: string): boolean {
  return props.tasks.some((task) => task.gameId === gameId && task.state !== 'FINISHED')
}

function openMenu(event: MouseEvent, gameId: string): void {
  event.preventDefault()
  if (!props.games.find(game => game.gameId === gameId)?.allowedActions.includes('EDIT')) return
  const width = 190
  const height = 128
  menu.value = {
    gameId,
    x: Math.min(event.clientX, window.innerWidth - width - 8),
    y: Math.min(event.clientY, window.innerHeight - height - 8),
  }
}

function choose(action: 'edit' | 'icon'): void {
  const gameId = menu.value?.gameId
  menu.value = null
  if (!gameId) return
  if (action === 'edit') emit('edit', gameId)
  else emit('changeIcon', gameId)
}

function closeMenu(): void {
  menu.value = null
}

function onKey(event: KeyboardEvent): void {
  if (event.key === 'Escape') closeMenu()
}

onMounted(() => {
  window.addEventListener('click', closeMenu)
  window.addEventListener('keydown', onKey)
})
onBeforeUnmount(() => {
  window.removeEventListener('click', closeMenu)
  window.removeEventListener('keydown', onKey)
})
</script>

<template>
  <aside class="game-list" aria-label="我的游戏">
    <div class="list-heading">
      <span>我的游戏</span>
      <span class="count-badge">{{ games.length }}</span>
    </div>
    <div ref="list" class="list-scroll">
      <button
        v-for="game in games"
        :key="game.gameId"
        class="game-item"
        :class="{ selected: game.gameId === selectedId }"
        type="button"
        :aria-current="game.gameId === selectedId ? 'true' : undefined"
        @click="emit('select', game.gameId)"
        :title="game.name"
        @contextmenu="openMenu($event, game.gameId)"
      >
        <span v-if="game.gameId === selectedId" class="selection-indicator" aria-hidden="true"></span>
        <span class="game-icon">
          <img
            v-if="game.iconUrl"
            :src="game.iconUrl"
            alt=""
            draggable="false"
            :style="iconStyle(game.gameId)"
            @load="fitIcon(game.gameId, $event)"
          />
          <span v-else class="glyph" aria-hidden="true">{{ glyph(game) }}</span>
        </span>
        <span class="game-item-copy">
          <span class="game-item-name">{{ game.name }}</span>
          <span v-if="game.processState === 'RUNNING'" class="run-note"><i></i>运行中</span>
          <span v-else-if="game.processState === 'UNKNOWN'" class="run-note warn">运行状态待确认</span>
          <span v-else-if="game.installState === 'MISSING'" class="run-note warn">程序缺失</span>
          <small v-else>{{ formatPlaytime(game.playtimeSeconds ?? 0) }}</small>
        </span>
        <span v-if="hasTask(game.gameId)" class="task-pulse" title="该游戏有进行中的任务" aria-label="有进行中的任务"></span>
        <UiIcon v-else-if="game.cloudState === 'AVAILABLE'" name="saved" class="library-cloud" />
      </button>
    </div>
    <div class="library-actions">
      <button class="btn" type="button" data-testid="add-game" @click="emit('add')"><UiIcon name="plus" />添加游戏</button>
      <button class="btn btn-quiet" type="button" @click="emit('recover')"><UiIcon name="cloud" />从网盘找回</button>
    </div>

    <Teleport to="body">
      <div
        v-if="menu && menuGame"
        class="context-menu"
        role="menu"
        :style="{ left: `${menu.x}px`, top: `${menu.y}px` }"
        @click.stop
      >
        <button v-if="menuGame.allowedActions.includes('CHANGE_ICON')" type="button" role="menuitem" @click="choose('icon')">更换图标</button>
        <button type="button" role="menuitem" @click="choose('edit')">编辑游戏</button>
      </div>
    </Teleport>
  </aside>
</template>
