<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import type { GameSummary, TaskView } from '../ipc/contracts'

const props = defineProps<{
  games: GameSummary[]
  selectedId: string | null
  tasks: TaskView[]
}>()

const emit = defineEmits<{
  select: [gameId: string]
  edit: [gameId: string]
  changeIcon: [gameId: string]
}>()

const menu = ref<{ gameId: string; x: number; y: number } | null>(null)
const menuGame = computed(() => props.games.find((game) => game.gameId === menu.value?.gameId) ?? null)

const GLYPHS = ['◆', '●', '▲', '■', '★', '✦']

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
  const width = 158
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
    <div class="list-scroll">
      <button
        v-for="game in games"
        :key="game.gameId"
        class="game-item"
        :class="{ selected: game.gameId === selectedId }"
        type="button"
        :aria-current="game.gameId === selectedId ? 'true' : undefined"
        @click="emit('select', game.gameId)"
        @contextmenu="openMenu($event, game.gameId)"
      >
        <span class="game-icon">
          <img v-if="game.iconUrl" :src="game.iconUrl" alt="" draggable="false" />
          <span v-else class="glyph" aria-hidden="true">{{ glyph(game) }}</span>
        </span>
        <span class="game-item-copy">
          <span class="game-item-name">{{ game.name }}</span>
          <span v-if="game.processState === 'RUNNING'" class="run-note"><i></i>运行中</span>
          <span v-else-if="game.processState === 'UNKNOWN'" class="run-note warn">运行状态待确认</span>
          <span v-else-if="game.installState === 'MISSING'" class="run-note warn">程序缺失</span>
        </span>
        <span v-if="hasTask(game.gameId)" class="task-pulse" title="该游戏有进行中的任务" aria-label="有进行中的任务"></span>
      </button>
    </div>
    <p class="list-hint">右键游戏可更换图标</p>

    <Teleport to="body">
      <div
        v-if="menu && menuGame"
        class="context-menu"
        role="menu"
        :style="{ left: `${menu.x}px`, top: `${menu.y}px` }"
        @click.stop
      >
        <button type="button" role="menuitem" @click="choose('icon')">更换图标</button>
        <button type="button" role="menuitem" @click="choose('edit')">编辑游戏</button>
      </div>
    </Teleport>
  </aside>
</template>
