<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue'
import * as ipc from '../ipc/client'
import GuideHint from './GuideHint.vue'
import type {
  ArtworkMode,
  ArtworkPreview,
  ArtworkSlot,
  GameDetail,
  GameRuleMatch,
  SuggestedRoot,
  GameMediaView,
  LocalSelection,
  PickPurpose,
  RootKind,
  SaveGameInput,
} from '../ipc/contracts'

const props = defineProps<{
  game: GameDetail | null
  startArtwork?: boolean
  dropPath?: string
  guided?: boolean
}>()

const emit = defineEmits<{
  saved: [gameId: string]
  mediaPending: [gameId: string, downloaded: Promise<unknown>]
  cancel: []
  skip: []
}>()

interface EditableRoot {
  automatic?: boolean
  key: string
  rootId: string | null
  kind: RootKind
  path: string
  fileName: string
  selectionId: string | null
}

const editId = ref<string | null>(null)
const name = ref(props.game?.name ?? '')
const nameTouched = ref(Boolean(props.game))
const program = ref<{ selectionId: string | null; path: string; fileName: string } | null>(
  props.game
    ? {
        selectionId: null,
        path: props.game.programPath,
        fileName: props.game.programPath.split(/[\\/]/).pop() ?? props.game.programPath,
      }
    : null,
)
const roots = ref<EditableRoot[]>(
  (props.game?.roots ?? []).map((root) => ({
    key: root.rootId,
    rootId: root.rootId,
    kind: root.kind,
    path: root.path,
    fileName: root.path.split(/[\\/]/).pop() ?? root.path,
    selectionId: null,
  })),
)
const poster = reactive<{ mode: ArtworkMode; preview: ArtworkPreview | null }>({
  mode: 'KEEP',
  preview: null,
})
const icon = reactive<{ mode: ArtworkMode; preview: ArtworkPreview | null }>({
  mode: 'KEEP',
  preview: null,
})
const cinemaSlots = [
  { key: 'BACKDROP', title: '游戏背景', url: 'backdropUrl' },
  { key: 'COVER', title: '横版封面', url: 'coverUrl' },
  { key: 'LOGO', title: '透明标题 Logo · PNG', url: 'logoUrl' },
] as const
const draftArt = () => ({ mode: 'KEEP' as ArtworkMode, preview: null as ArtworkPreview | null })
const artwork = reactive({ POSTER: poster, ICON: icon, BACKDROP: draftArt(), COVER: draftArt(), LOGO: draftArt() })
const media = ref<GameMediaView | null>(null)
const suggestions = ref<SuggestedRoot[]>([])
const remainingSuggestions = computed(() => suggestions.value.filter(item => !roots.value.some(root => root.path.toLowerCase() === item.path.toLowerCase())))
const showArtwork = ref(false)
function toggleArtwork() {
  showArtwork.value = !showArtwork.value
  if (showArtwork.value && props.game && !media.value) {
    void ipc.getGameMedia({gameId: props.game.gameId}).then(result => { media.value = result }).catch(() => {})
  }
}
function artworkChoice(slot: ArtworkSlot) {
  const draft = artwork[slot]
  return {mode: draft.mode, previewId: draft.mode === 'REPLACE' ? draft.preview?.previewId ?? null : null}
}
const ruleLookup = ref<{ selected: GameRuleMatch | null; candidates: GameRuleMatch[] } | null>(null)
const ruleNotice = ref<string | null>(null)
const matchedSteamId = ref<number | null>(null)
const posterFocus = reactive({
  x: props.game?.posterFocus.x ?? 0.5,
  y: props.game?.posterFocus.y ?? 0.5,
})
const busy = ref<string | null>(null)
const error = ref<string | null>(null)
const finished = ref(false)
const dragging = ref(false)
let dragStart: { x: number; y: number; baseX: number; baseY: number; width: number; height: number } | null = null

const title = computed(() => (props.game ? '编辑游戏' : '添加游戏'))
const submitting = computed(() => busy.value === 'save')
const ready = computed(() => editId.value !== null && !busy.value)
const guideStep = computed(() => {
  if (!props.guided || showArtwork.value || error.value) return null
  if (!program.value) return 'program'
  if (busy.value === 'program') return 'matching'
  return roots.value.length ? 'save' : 'manual'
})
const posterUrl = computed(() => {
  if (poster.mode === 'REPLACE') return poster.preview?.dataUrl ?? null
  if (poster.mode === 'RESET') return null
  return props.game?.posterUrl ?? null
})
const iconUrl = computed(() => {
  if (icon.mode === 'REPLACE') return icon.preview?.dataUrl ?? null
  if (icon.mode === 'RESET') return null
  return props.game?.iconUrl ?? null
})
const hasPoster = computed(() => Boolean(posterUrl.value))
const posterPreviewStyle = computed(() =>
  posterUrl.value
    ? {
        backgroundImage: `url(${posterUrl.value})`,
        // 让拖动调整的可见区域在预览中立即可见，而不是保存后才生效。
        backgroundPosition: `${Math.round(posterFocus.x * 100)}% ${Math.round(posterFocus.y * 100)}%`,
      }
    : undefined,
)
const iconLetter = computed(() => Array.from(name.value.trim())[0] ?? 'G')

function uid(prefix: string): string {
  const random =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID()
      : `${Date.now()}-${Math.random().toString(36).slice(2)}`
  return `${prefix}-${random}`
}

function messageOf(cause: unknown): string {
  return ipc.errorText(cause)
}

async function acceptProgram(selection: LocalSelection, nameHint?: string): Promise<void> {
  program.value = {
    selectionId: selection.selectionId,
    path: selection.path,
    fileName: selection.fileName,
  }
  roots.value = roots.value.filter(root => !root.automatic)
  suggestions.value = []
  ruleLookup.value = null
  ruleNotice.value = null
  matchedSteamId.value = null
  let applied = false
  try {
    const lookup = await ipc.lookupGameRule({ programPath: selection.path })
    ruleLookup.value = lookup
    if (lookup.selected) {
      await applyRuleMatch(lookup.selected)
      applied = true
    }
  } catch {
    // Offline recognition is an optional helper; manual setup always remains available.
  }
  if (!nameTouched.value) {
    if (!applied) {
      const hint = nameHint?.trim()
      const stem = hint || selection.fileName.replace(/\.(exe|lnk)$/i, '')
      name.value = Array.from(stem).slice(0, 80).join('')
    }
  }
  if (!applied || !suggestions.value.length) {
    try {
      const candidates = await ipc.discoverSaveCandidates({ programPath: selection.path, gameName: name.value })
      if (!suggestions.value.length) suggestions.value = candidates.slice(0, 3)
    } catch {
      // Candidate search is only a suggestion; it must never block manually adding roots.
    }
  }
}

async function pickProgram(): Promise<void> {
  if (!editId.value || busy.value) return
  error.value = null
  busy.value = 'program'
  try {
    const result = await ipc.pickLocal({ editId: editId.value, purpose: 'PROGRAM' })
    if (!result.selection) return
    await acceptProgram(result.selection)
  } catch (cause) {
    error.value = messageOf(cause)
  } finally {
    busy.value = null
  }
}

async function applyRuleMatch(match: GameRuleMatch): Promise<void> {
  if (!editId.value) return
  matchedSteamId.value = match.steamId
  if (!nameTouched.value) name.value = Array.from(match.name).slice(0, 80).join('')
  roots.value = roots.value.filter(root => !root.automatic)
  suggestions.value = match.saveRoots.slice(0, 3)
  if (!roots.value.length && match.saveRoots.length === 1 && match.saveRoots[0]) {
    await registerRoot(match.saveRoots[0], true)
  }
  ruleNotice.value = `已识别为 ${match.name}` + (roots.value.some(root => root.automatic) ? '，已自动填入存档位置' : '')
}

async function registerRoot(suggested: SuggestedRoot, automatic = false) {
  if (!editId.value || (!automatic && busy.value)) return
  if (!automatic) busy.value = 'root'
  try {
    const selection = await ipc.registerSuggestedRoot({ editId: editId.value, ...suggested })
    roots.value.push({key: uid('draft-root'), rootId: null, kind: suggested.kind, path: selection.path,
      fileName: selection.fileName, selectionId: selection.selectionId, automatic})
  } catch (cause) {
    error.value = messageOf(cause)
  } finally {
    if (!automatic) busy.value = null
  }
}

async function chooseRuleCandidate(match: GameRuleMatch): Promise<void> {
  if (busy.value) return
  busy.value = 'program'
  try {
    await applyRuleMatch(match)
  } finally {
    busy.value = null
  }
}

async function addRoot(kind: RootKind): Promise<void> {
  if (!editId.value || busy.value) return
  error.value = null
  busy.value = 'root'
  try {
    const purpose: PickPurpose = kind === 'DIRECTORY' ? 'SAVE_DIRECTORY' : 'SAVE_FILE'
    const result = await ipc.pickLocal({ editId: editId.value, purpose })
    const selection = result.selection
    if (!selection) return
    if (roots.value.some((root) => root.path.toLowerCase() === selection.path.toLowerCase())) {
      error.value = '这个位置已经在当前存档规则里，不需要重复添加'
      return
    }
    roots.value.push({
      key: uid('draft-root'),
      rootId: null,
      kind,
      path: selection.path,
      fileName: selection.fileName,
      selectionId: selection.selectionId,
    })
  } catch (cause) {
    error.value = messageOf(cause)
  } finally {
    busy.value = null
  }
}

function removeRoot(key: string): void {
  // 只修改当前编辑草稿；保存之前不会触碰任何已登记位置。
  roots.value = roots.value.filter((root) => root.key !== key)
}

async function chooseArtwork(slot: ArtworkSlot): Promise<void> {
  if (!editId.value || busy.value) return
  error.value = null
  busy.value = slot
  try {
    const picked = await ipc.pickLocal({ editId: editId.value, purpose: slot })
    if (!picked.selection) return
    // 只有后端完整解码并生成预览后才替换草稿；失败或取消保留旧图。
    const preview = await ipc.previewArtwork({
      editId: editId.value,
      selectionId: picked.selection.selectionId,
    })
    if (preview.slot !== slot) {
      error.value = '配图用途与当前编辑项不一致，已保留原图'
      return
    }
    const draft = artwork[slot]
    draft.preview = preview
    draft.mode = 'REPLACE'
  } catch (cause) {
    error.value = messageOf(cause)
  } finally {
    busy.value = null
  }
}

function resetArtwork(slot: ArtworkSlot): void {
  const draft = artwork[slot]
  draft.mode = 'RESET'
  draft.preview = null
}

function beginPosterDrag(event: PointerEvent): void {
  if (!hasPoster.value || event.button !== 0) return
  const target = event.currentTarget as HTMLElement | null
  if (!target) return
  target.setPointerCapture(event.pointerId)
  dragStart = {
    x: event.clientX,
    y: event.clientY,
    baseX: posterFocus.x,
    baseY: posterFocus.y,
    width: Math.max(target.clientWidth, 1),
    height: Math.max(target.clientHeight, 1),
  }
  dragging.value = true
}

function movePosterDrag(event: PointerEvent): void {
  if (!dragStart) return
  const clamp = (value: number): number => Math.min(1, Math.max(0, value))
  posterFocus.x = clamp(dragStart.baseX - ((event.clientX - dragStart.x) / dragStart.width) * 1.4)
  posterFocus.y = clamp(dragStart.baseY - ((event.clientY - dragStart.y) / dragStart.height) * 1.4)
}

function endPosterDrag(event?: PointerEvent): void {
  if (event) {
    const target = event.currentTarget as HTMLElement | null
    if (target?.hasPointerCapture(event.pointerId)) target.releasePointerCapture(event.pointerId)
  }
  dragStart = null
  dragging.value = false
}

function resetPosterFocus(): void {
  posterFocus.x = 0.5
  posterFocus.y = 0.5
}

async function save(): Promise<void> {
  if (!editId.value || busy.value) return
  error.value = null
  const trimmedName = name.value.trim()
  const nameLength = Array.from(trimmedName).length
  if (nameLength < 1 || nameLength > 80) {
    showArtwork.value = false
    error.value = '游戏名称去掉首尾空白后需要 1～80 个字符'
    return
  }
  if (!program.value) {
    showArtwork.value = false
    error.value = '请先选择本机的游戏程序（.exe）'
    return
  }

  const input: SaveGameInput = {
    editId: editId.value,
    gameId: props.game?.gameId ?? null,
    expectedRevision: props.game?.revision ?? 0,
    name: trimmedName,
    programSelectionId: program.value.selectionId,
    roots: roots.value.map((root) => ({
      rootId: root.rootId,
      kind: root.kind,
      selectionId: root.selectionId,
    })),
    appearance: {
      expectedRevision: props.game?.revision ?? 0,
      poster: artworkChoice('POSTER'),
      icon: artworkChoice('ICON'),
      backdrop: artworkChoice('BACKDROP'),
      cover: artworkChoice('COVER'),
      logo: artworkChoice('LOGO'),
      posterFocus: { x: posterFocus.x, y: posterFocus.y },
    },
  }

  busy.value = 'save'
  try {
    const result = await ipc.saveGame(input)
    const download = matchedSteamId.value
      ? ipc.fetchGameMedia({ gameId: result.game.gameId, steamId: matchedSteamId.value }).catch(() => {})
      : undefined
    finished.value = true
    if (download) emit('mediaPending', result.game.gameId, download)
    emit('saved', result.game.gameId)
  } catch (cause) {
    error.value = messageOf(cause)
  } finally {
    busy.value = null
  }
}

async function cancel(): Promise<void> {
  if (submitting.value) return
  const current = editId.value
  editId.value = null
  finished.value = true
  if (current) {
    try {
      await ipc.cancelEdit({ editId: current })
    } catch {
      // 取消只丢弃本次草稿；即使后端清理失败，也不能改动已保存的游戏。
    }
  }
  emit('cancel')
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key === 'Escape' && !submitting.value) void cancel()
}

onMounted(async () => {
  if (props.startArtwork) toggleArtwork()
  window.addEventListener('keydown', onKeydown)
  try {
    const draft = await ipc.beginEdit({ gameId: props.game?.gameId ?? null })
    editId.value = draft.editId
    if (props.dropPath && !props.game) {
      try {
        const hint = props.dropPath.split(/[\\/]/).pop()?.replace(/\.(exe|lnk)$/i, '') ?? ''
        const selection = await ipc.registerProgramPath({ editId: draft.editId, path: props.dropPath })
        await acceptProgram(selection, hint)
      } catch (cause) {
        error.value = messageOf(cause)
      }
    }
  } catch (cause) {
    error.value = messageOf(cause)
  }
})

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown)
  const leaked = editId.value
  if (leaked && !finished.value) {
    void ipc.cancelEdit({ editId: leaked }).catch(() => undefined)
  }
})
</script>

<template>
  <Teleport to="body">
    <div class="modal-backdrop" @mousedown.self="cancel">
      <section class="editor-modal" :data-guide="guideStep" role="dialog" aria-modal="true" aria-labelledby="editor-title">
        <header class="editor-head">
          <div>
            <h2 id="editor-title">{{ title }}</h2>
          </div>
          <button class="icon-button" type="button" aria-label="取消并关闭" :disabled="submitting" @click="cancel">×</button>
        </header>

        <nav class="desktop-tabs" aria-label="游戏信息">
          <button type="button" :aria-pressed="!showArtwork" @click="showArtwork = false">基本信息</button>
          <button type="button" class="artwork-toggle" :aria-pressed="showArtwork" @click="!showArtwork && toggleArtwork()">海报与图标</button>
        </nav>
        <GuideHint v-if="guideStep" :step="guideStep" @skip="emit('skip')" />
        <form class="editor-form" novalidate @submit.prevent="save">
          <div :key="String(showArtwork)" class="editor-scroll">
            <div v-if="error" class="form-error" role="alert">
              <span aria-hidden="true">!</span>
              <p>{{ error }}</p>
            </div>
            <div v-if="!editId && !error" class="form-note" role="status">正在加载…</div>

            <section v-show="!showArtwork" class="editor-section">
              <div class="field-label">游戏程序</div>
              <div class="path-picker">
                <div class="picked-value" :class="{ empty: !program }">
                  <span class="picked-icon" aria-hidden="true">EXE</span>
                  <span class="picked-copy">
                    <strong>{{ program?.fileName ?? '尚未选择游戏程序' }}</strong>
                    <span v-if="program" :title="program.path">{{ program.path }}</span>
                    <span v-else>选择游戏启动程序（.exe）</span>
                  </span>
                </div>
                <button class="btn btn-secondary" type="button" :disabled="!ready" @click="pickProgram">
                  {{ busy === 'program' ? '正在打开…' : program ? '更换程序' : '选择程序' }}
                </button>
              </div>
              <div v-if="ruleNotice" class="rule-assist rule-assist-hit" role="status">{{ ruleNotice }}</div>
              <div v-else-if="ruleLookup && !ruleLookup.selected && ruleLookup.candidates.length > 0" class="rule-assist">
                <span>选择匹配的游戏以自动填入信息</span>
                <div class="rule-candidates">
                  <button v-for="candidate in ruleLookup.candidates" :key="candidate.name" type="button" :disabled="Boolean(busy)" @click="chooseRuleCandidate(candidate)">
                    {{ candidate.name }}<small v-if="candidate.saveRoots.length">{{ candidate.saveRoots.length }} 个存档位置</small>
                  </button>
                </div>
              </div>
              <label class="field-label" for="game-name">显示名称</label>
              <input
                id="game-name"
                v-model="name"
                class="text-input"
                type="text"
                autocomplete="off"
                placeholder="例如：雾谷纪行"
                :aria-invalid="name.trim().length > 80 ? 'true' : undefined"
                @input="nameTouched = true"
              />
              <div class="field-hint">
                <span>最多 80 个字</span>
                <span :class="{ 'over-limit': Array.from(name.trim()).length > 80 }">{{ Array.from(name.trim()).length }} / 80</span>
              </div>

            </section>

            <section v-show="!showArtwork" class="editor-section">
              <div class="section-title">
                <div>
                  <h3>存档位置</h3>
                </div>
              </div>
              <div v-if="roots.length" class="root-draft-list">
                <div v-for="root in roots" :key="root.key" class="root-draft-row">
                  <span class="root-kind" :class="`kind-${root.kind.toLowerCase()}`">
                    {{ root.kind === 'DIRECTORY' ? '目录' : '文件' }}
                  </span>
                  <span class="root-draft-copy">
                    <strong>{{ root.fileName }}</strong>
                    <span :title="root.path">{{ root.path }}</span>
                  </span>
                  <span v-if="root.rootId" class="keep-tag">已登记</span>
                  <button class="text-button danger-text" type="button" @click="removeRoot(root.key)">移除</button>
                </div>
              </div>
              <div v-else class="roots-empty">
                <strong>暂不管理存档</strong>
                <span>可稍后添加存档位置。</span>
              </div>
              <div v-if="remainingSuggestions.length" class="rule-assist">
                <span>请选择要管理的存档位置</span>
                <div class="rule-candidates">
                  <button v-for="item in remainingSuggestions" :key="item.path" type="button" :disabled="!ready" @click="registerRoot(item)">{{ item.path }}</button>
                </div>
              </div>
              <div class="root-add-row">
                <button class="btn btn-quiet-bordered" type="button" :disabled="!ready" @click="addRoot('DIRECTORY')">
                  <span aria-hidden="true">＋</span> 添加存档目录
                </button>
                <button class="btn btn-quiet-bordered" type="button" :disabled="!ready" @click="addRoot('FILE')">
                  <span aria-hidden="true">＋</span> 添加存档文件
                </button>
              </div>
              <p class="rule-note">
                只选这个游戏专用的存档位置，不要选整个游戏安装目录。
              </p>
            </section>

            <section v-if="showArtwork" class="editor-section">
              <div v-show="showArtwork" class="artwork-grid">
                <div class="artwork-card">
                  <div class="artwork-card-head">
                    <div>
                      <strong>详情海报</strong>
                      <span>PNG / JPEG / 静态 WebP · 文件不超过 20 MiB</span>
                    </div>
                    <button
                      class="text-button"
                      type="button"
                      :disabled="!ready || !posterUrl"
                      @click="resetArtwork('POSTER')"
                    >
                      恢复默认
                    </button>
                  </div>
                  <div
                    class="poster-drop"
                    :class="{ draggable: hasPoster, dragging }"
                    :style="posterPreviewStyle"
                    @pointerdown="beginPosterDrag"
                    @pointermove="movePosterDrag"
                    @pointerup="endPosterDrag"
                    @pointercancel="endPosterDrag"
                  >
                    <div v-if="!posterUrl" class="artwork-fallback poster-fallback">
                      <span>{{ iconLetter }}</span>
                      <p>暂无海报，使用默认封面</p>
                    </div>
                    <template v-else>
                      <span class="drag-hint">拖动图片调整位置</span>
                    </template>
                  </div>
                  <div class="artwork-actions">
                    <button class="btn btn-secondary btn-small" type="button" :disabled="!ready" @click="chooseArtwork('POSTER')">
                      {{ busy === 'POSTER' ? '正在读取预览…' : posterUrl ? '更换海报' : '选择海报' }}
                    </button>
                    <button class="text-button" type="button" :disabled="!ready || (posterFocus.x === 0.5 && posterFocus.y === 0.5)" @click="resetPosterFocus">
                      居中可见区域
                    </button>
                    <span v-if="poster.mode === 'REPLACE'" class="draft-badge">待保存新图</span>
                    <span v-else-if="poster.mode === 'RESET'" class="draft-badge reset">保存后恢复默认</span>
                  </div>
                </div>

                <div class="artwork-card">
                  <div class="artwork-card-head">
                    <div>
                      <strong>列表图标</strong>
                      <span>PNG / JPEG / 静态 WebP / ICO · 保留透明背景</span>
                    </div>
                    <button
                      class="text-button"
                      type="button"
                      :disabled="!ready || !iconUrl"
                      @click="resetArtwork('ICON')"
                    >
                      恢复默认
                    </button>
                  </div>
                  <div class="icon-stage">
                    <div class="icon-preview checkerboard">
                      <img v-if="iconUrl" :src="iconUrl" alt="图标预览" draggable="false" />
                      <span v-else>{{ iconLetter }}</span>
                    </div>
                    <div class="icon-stage-copy">
                      <strong>游戏列表预览</strong>
                      <p>建议使用方形图片，支持透明背景。</p>
                    </div>
                  </div>
                  <div class="artwork-actions">
                    <button class="btn btn-secondary btn-small" type="button" :disabled="!ready" @click="chooseArtwork('ICON')">
                      {{ busy === 'ICON' ? '正在读取预览…' : iconUrl ? '更换图标' : '选择图标' }}
                    </button>
                    <span v-if="icon.mode === 'REPLACE'" class="draft-badge">待保存新图</span>
                    <span v-else-if="icon.mode === 'RESET'" class="draft-badge reset">保存后恢复默认</span>
                  </div>
                </div>
              </div>
              <div v-if="showArtwork" class="cinema-slots">
                <div v-for="slot in cinemaSlots" :key="slot.key" class="artwork-card">
                  <strong>{{ slot.title }}</strong>
                  <img v-if="artwork[slot.key].mode !== 'RESET' && (artwork[slot.key].preview || media?.[slot.url])" :src="artwork[slot.key].preview?.dataUrl ?? media?.[slot.url] ?? undefined" :alt="slot.title" />
                  <small v-else>使用默认素材</small>
                  <div class="artwork-actions">
                    <button type="button" class="btn btn-secondary btn-small" :disabled="!ready" @click="chooseArtwork(slot.key)">选择图片</button>
                    <button type="button" class="text-button" :disabled="!ready || artwork[slot.key].mode === 'RESET' || !(artwork[slot.key].preview || media?.[slot.url])" @click="resetArtwork(slot.key)">恢复默认</button>
                  </div>
                </div>
              </div>
              <p v-show="showArtwork" class="rule-note">配图仅保存在本机。</p>
            </section>
          </div>

          <footer class="editor-footer">
            <div class="editor-footer-actions">
              <button class="btn btn-quiet-bordered" type="button" :disabled="submitting" @click="cancel">取消</button>
              <button class="btn btn-primary" type="submit" :disabled="!ready">
                {{ submitting ? '正在保存…' : game ? '保存修改' : '保存游戏' }}
              </button>
            </div>
          </footer>
        </form>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.cinema-slots { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 12px; margin-top: 12px; }
.cinema-slots img, .cinema-slots small { display: grid; width: 100%; height: 86px; object-fit: contain; place-items: center; background: #101820; color: #bbb; border-radius: 8px; }
.rule-candidates button { overflow-wrap: anywhere; text-align: left; }
</style>
