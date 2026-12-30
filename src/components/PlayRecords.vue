<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import * as ipc from '../ipc/client'
import type { PlayHistory } from '../ipc/contracts'
import { localDay, periods, playStats, type Period, type PlayRow } from '../state/playHistory'
import { formatPlaytime } from '../utils/format'
import type { BigPictureGame } from './useBigPictureArt'
import { edgeFeedback } from './useMotion'

const props = defineProps<{
  games: BigPictureGame[]
  glyphs?: { a: string; b: string; y: string; prev: string }
  cover?: (game: BigPictureGame) => string | null | undefined
  blocked?: boolean
}>()
const emit = defineEmits<{
  back: []
  header: []
  game: [id: string]
  sound: [kind: 'move' | 'confirm' | 'back' | 'page']
}>()
const root = ref<HTMLElement>()
const history = shallowRef<PlayHistory>({})
const period = ref<Period>(7)
const detail = ref('')
const ranked = ref(false)
const expanded = ref(false)
const loading = ref(true)
const error = ref('')
const today = ref(new Date())
const single = computed(() => props.games.find(game => game.gameId === detail.value))
const stats = computed(() => playStats(single.value ? [single.value] : props.games, history.value, period.value, today.value))
const rows = computed(() => {
  if (single.value || expanded.value) return stats.value.sessions
  if (ranked.value) return stats.value.ranking
  return props.glyphs ? stats.value.recent : stats.value.recent.slice(0, 4)
})
const first = computed(() => stats.value.ranking[0])
const dayFormat = new Intl.DateTimeFormat('zh-CN', { month: 'long', day: 'numeric' })
const fullDate = new Intl.DateTimeFormat('zh-CN', { year: 'numeric', month: 'numeric', day: 'numeric' })
const clock = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
const weekday = new Intl.DateTimeFormat('zh-CN', { weekday: 'short' })
const dayLabel = (time: number) => time === localDay(today.value) ? '今天' : time === localDay(today.value, -1) ? '昨天'
  : new Date(time).getFullYear() !== today.value.getFullYear() && !period.value ? fullDate.format(time)
    : period.value === 7 ? weekday.format(time) : dayFormat.format(time)
const dateRange = computed(() => period.value
  ? `${dayFormat.format(localDay(today.value, 1 - period.value))} – ${dayFormat.format(today.value)}` : '累计游玩')
const bars = computed(() => period.value ? stats.value.days.map(day => ({
  label: period.value === 30 && day.time !== localDay(today.value) ? `${new Date(day.time).getDate()}日` : dayLabel(day.time),
  seconds: day.seconds, title: dayFormat.format(day.time),
})) : stats.value.ranking.slice(0, 7).map(row => ({
  label: row.game.name, seconds: row.seconds, title: row.game.name,
})))
const ceiling = computed(() => {
  const peak = Math.max(1, ...bars.value.map(bar => bar.seconds))
  const step = peak > 7200 ? 3600 : peak > 1200 ? 600 : peak > 120 ? 60 : 1
  return Math.ceil(peak / 4 / step) * step * 4
})
function shortTime(seconds: number) {
  if (!seconds) return '–'
  if (seconds < 60) return `${seconds}秒`
  return `${Math.floor(seconds / 3600)}:${String(Math.floor(seconds / 60) % 60).padStart(2, '0')}`
}
function tick(seconds: number) {
  return seconds % 3600 === 0 ? `${seconds / 3600}h` : seconds % 60 === 0 ? `${seconds / 60}m` : `${seconds}s`
}
function stamp(row: PlayRow) {
  if (row.end === null) return '仅有累计时长'
  const end = `${dayLabel(localDay(new Date(row.end)))} ${clock.format(row.end)}`
  if (row.start === null || (props.glyphs && !single.value)) return end
  const startDay = localDay(new Date(row.start))
  return startDay === localDay(new Date(row.end))
    ? `${dayLabel(startDay)}　${clock.format(row.start)} – ${clock.format(row.end)}`
    : `${dayLabel(startDay)} ${clock.format(row.start)} – ${end}`
}
const image = (game: BigPictureGame) => props.cover?.(game) || game.posterUrl || game.iconUrl || undefined
let generation = 0
let initialized = false
let focusIndex = 0
let previousIndex = 0
const controls = () => Array.from(root.value?.querySelectorAll<HTMLButtonElement>('[data-play-control]') ?? [])
function focus(index = focusIndex) {
  if (!props.glyphs || props.blocked) return
  const buttons = controls()
  focusIndex = Math.max(0, Math.min(index, buttons.length - 1))
  const target = buttons[focusIndex] ?? root.value?.querySelector<HTMLButtonElement>('[aria-pressed=true]')
  target?.focus({ preventScroll: true })
  target?.scrollIntoView?.({ block: 'nearest' })
}
async function load() {
  const token = ++generation
  loading.value = true
  error.value = ''
  let timeout: ReturnType<typeof setTimeout> | undefined
  try {
    const result = await Promise.race([ipc.getPlayHistory(), new Promise<never>((_, reject) => {
      timeout = setTimeout(() => reject(new Error('读取游戏记录超时')), 10000)
    })])
    if (token !== generation) return
    if (!result || typeof result !== 'object' || Array.isArray(result)) throw new Error('游戏记录格式异常')
    history.value = result
    if (!initialized && !stats.value.total && props.games.some(game => game.playtimeSeconds || game.lastPlayedAt)) period.value = 0
    initialized = true
  } catch (reason) {
    if (token === generation) error.value = ipc.errorText(reason)
  } finally {
    clearTimeout(timeout)
    if (token === generation) {
      loading.value = false
      await nextTick()
      if (token === generation && !document.activeElement?.closest('.bp-header')) focus()
    }
  }
}
watch(() => JSON.stringify(props.games.map(game => [game.gameId, game.lastPlayedAt, game.playtimeSeconds])), () => {
  if (!single.value) detail.value = ''
  void load()
}, { immediate: true })
const timer = setInterval(() => {
  const now = new Date()
  if (localDay(now) !== localDay(today.value)) today.value = now
}, 30000)
onBeforeUnmount(() => { generation++; clearInterval(timer) })

function changePeriod(value?: Period) {
  if (value === undefined || value === period.value) return
  initialized = true
  period.value = value
  expanded.value = false
  emit('sound', 'page')
  nextTick(() => focus(0))
}
function inspect(game: BigPictureGame) {
  previousIndex = focusIndex
  detail.value = game.gameId
  emit('sound', 'confirm')
  nextTick(() => focus(0))
}
function back() {
  if (!single.value) return emit('back')
  detail.value = ''
  emit('sound', 'back')
  nextTick(() => focus(previousIndex))
}
function toggleRank() {
  if (single.value || loading.value || error.value) return
  ranked.value = !ranked.value
  emit('sound', 'page')
  nextTick(() => focus(0))
}
function handleAction(action: string) {
  if (props.blocked) return
  const buttons = controls()
  const current = buttons.findIndex(button => button === document.activeElement)
  if (action === 'back') back()
  else if (action === 'edit') toggleRank()
  else if (action === 'left' || action === 'right' || action === 'period-prev' || action === 'period-next') {
    changePeriod(periods[periods.indexOf(period.value) + (action === 'left' || action === 'period-prev' ? -1 : 1)])
  } else if (action === 'activate') {
    if (single.value && stats.value.ranking.length && !error.value && !loading.value) emit('game', single.value.gameId)
    else if (current >= 0) buttons[current]?.click()
    else focus()
  } else if (action === 'up' || action === 'down') {
    if (action === 'up' && current <= 0) emit('header')
    else if (action === 'down' && current === buttons.length - 1) edgeFeedback('down')
    else focus(current + (action === 'up' ? -1 : 1))
    if (document.activeElement !== buttons[current]) emit('sound', 'move')
  }
}
defineExpose({ handleAction, focus })
</script>

<template>
  <main ref="root" class="play-records" :class="{ 'records-tv': glyphs, 'records-single': single }" :inert="blocked" aria-label="游戏记录">
    <div class="records-heading">
      <button v-if="single" class="records-link" @click="back">返回记录</button>
      <h1>{{ single?.name ?? '游戏记录' }}</h1><span>{{ dateRange }}</span>
      <div class="records-period" aria-label="统计范围">
        <kbd v-if="glyphs">{{ glyphs.prev === 'L1' ? 'L2' : 'LT' }}</kbd>
        <button v-for="value in periods" :key="value" :aria-pressed="period === value" @click="changePeriod(value)">{{ value ? `近 ${value} 天` : '全部' }}</button>
        <kbd v-if="glyphs">{{ glyphs.prev === 'L1' ? 'R2' : 'RT' }}</kbd>
      </div>
    </div>
    <div v-if="loading || error" class="records-status" role="status">
      {{ error || '正在读取游戏记录…' }}
      <button v-if="error" data-play-control @click="load">重新读取</button>
    </div>
    <div v-else-if="!first" class="records-status bp-no-play">
      <strong>{{ period ? '这段时间还没有游玩记录' : '暂无游戏记录' }}</strong>
      <span>从 GameHub 启动并退出游戏后，这里会显示游玩时长。</span>
      <button v-if="period" data-play-control @click="changePeriod(0)">查看全部时长</button>
    </div>
    <div v-else class="records-body">
      <section class="records-summary">
        <div class="records-overview">
          <div class="records-metrics">
            <div><small>游玩时长</small><strong><template v-if="stats.total >= 3600">{{ Math.floor(stats.total / 3600) }}<sub>小时</sub></template>{{ stats.total < 60 ? stats.total : Math.floor(stats.total / 60) % 60 }}<sub>{{ stats.total < 60 ? '秒' : '分钟' }}</sub></strong></div>
            <div v-if="!single"><small>玩过的游戏</small><strong>{{ stats.ranking.length }}<sub>款</sub></strong></div>
            <div><small>{{ stats.legacy ? '已记录次数' : '游玩次数' }}</small><strong>{{ stats.legacy && !stats.sessions.length ? '–' : stats.sessions.length }}<sub>次</sub></strong></div>
          </div>
          <button v-if="!glyphs && !single" class="records-best" @click="inspect(first.game)">
            <img v-if="image(first.game)" :src="image(first.game)" alt=""><span><small>玩得最多</small><b>{{ first.game.name }}</b></span><strong>{{ formatPlaytime(first.seconds) }}</strong>
          </button>
          <small v-if="stats.legacy" class="records-legacy">升级前的时长已计入累计，不计入次数。</small>
        </div>
        <div class="records-graph" :class="{ dense: period === 30, daily: period }" role="img" :aria-label="period ? '每日游玩时长' : '累计时长排行'">
          <div v-for="level in [4,3,2,1,0]" :key="level" class="records-line" :style="{ bottom: `${level * 25}%` }"><span>{{ tick(ceiling * level / 4) }}</span></div>
          <div v-for="(bar,index) in bars" :key="index" class="records-day" :title="`${bar.title} · ${bar.seconds ? formatPlaytime(bar.seconds) : '未游玩'}`">
            <i :style="{ height: `${100 * bar.seconds / ceiling}%` }"><em v-if="period !== 30">{{ shortTime(bar.seconds) }}</em></i>
            <span v-if="period !== 30 || index % 5 === 0 || index === 29">{{ bar.label }}</span>
          </div>
        </div>
      </section>
      <section class="records-list">
        <h2>{{ single || expanded ? '游玩明细' : ranked ? '时长排行' : '最近游玩' }}
          <button v-if="single" class="records-link" data-play-control @click="emit('game', single.gameId)">前往游戏</button>
          <button v-else-if="!glyphs && stats.sessions.length" class="records-link" @click="expanded = !expanded">{{ expanded ? '收起' : '查看全部' }}</button>
          <small v-else>{{ ranked || !stats.sessions.length ? '总时长' : '单次时长' }}</small>
        </h2>
        <div class="records-scroll">
          <p v-if="!rows.length">只有累计时长，暂无单次游玩明细。</p>
          <component :is="single ? 'div' : 'button'" v-for="(row,index) in rows" :key="`${row.game.gameId}-${index}`"
            class="records-item" :data-play-control="glyphs ? '' : undefined" :tabindex="single && glyphs ? 0 : undefined"
            @focus="focusIndex = index + (single ? 1 : 0)" @click="!single && inspect(row.game)">
            <img v-if="image(row.game)" :src="image(row.game)" alt="" loading="lazy"><i v-else>{{ row.game.name.slice(0, 1) }}</i>
            <b>{{ row.game.name }}</b><small>{{ stamp(row) }}</small>
            <strong>{{ !ranked && !single && !row.start && stats.sessions.length ? '累计 ' : '' }}{{ formatPlaytime(row.seconds) }}</strong>
          </component>
        </div>
      </section>
      <section v-if="!glyphs && !single" class="records-ranking">
        <h2>时长排行<small>共 {{ stats.ranking.length }} 款游戏</small></h2>
        <div class="records-scroll">
          <button v-for="row in stats.ranking" :key="row.game.gameId" class="records-rank" @click="inspect(row.game)">
            <b>{{ row.game.name }}</b><i><em :style="{ width: `${row.seconds * 100 / Math.max(first.seconds,1)}%` }" /></i><span>{{ formatPlaytime(row.seconds) }}</span>
          </button>
        </div>
      </section>
    </div>
    <footer v-if="glyphs" class="records-footer">
      <button v-if="!single && first && !error && !loading" @click="toggleRank"><i>{{ glyphs.y }}</i>{{ ranked ? '最近游玩' : '时长排行' }}</button>
      <button @click="back"><i>{{ glyphs.b }}</i>{{ single ? '返回记录' : '返回游戏' }}</button>
      <button v-if="first && !error && !loading" @click="single ? emit('game',single.gameId) : controls()[focusIndex]?.click()"><i>{{ glyphs.a }}</i>{{ single ? '前往游戏' : '查看详情' }}</button>
    </footer>
  </main>
</template>

<style src="./playRecords.css"></style>
