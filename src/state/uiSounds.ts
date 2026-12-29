/**
 * Extensible UI sound registry.
 *
 * To add a new sound action later: add an entry to `UI_SOUND_ACTIONS` and a
 * matching default in `DEFAULT_UI_SOUNDS`, then call `sound('your-action-id')`
 * from BigPicture.vue. The settings dialog, persistence and preload pick it up
 * automatically. Only the big-picture component calls sound(); desktop has no
 * automatic UI sounds.
 */
export type UiSoundKind = string
export type UiSoundSelection = Record<string, string>

export interface UiSoundAction {
  kind: UiSoundKind
  label: string
  hint: string
}

export interface UiSoundOption {
  id: string
  name: string
  url: string
}

export const UI_SOUND_ACTIONS: ReadonlyArray<UiSoundAction> = [
  { kind: 'move', label: '移动 / 焦点', hint: '切换游戏、移动按钮/焦点' },
  { kind: 'confirm', label: '确认 / 打开', hint: '打开面板、存档、确认操作' },
  { kind: 'back', label: '返回 / 关闭', hint: '关闭面板、取消、返回' },
  { kind: 'launch', label: '启动游戏', hint: '大屏中开始游戏的主操作' },
]

export const DEFAULT_UI_SOUNDS: UiSoundSelection = {
  move: 'tick',
  confirm: 'select',
  back: 'enter & back',
  launch: 'turnon',
}

const STORAGE_KEY = 'gamehub.uiSoundSelection.v1'

const soundModules = import.meta.glob('../assets/sounds/switch/*.wav', {
  eager: true,
  query: '?url',
  import: 'default',
}) as Record<string, unknown>

function moduleUrl(value: unknown): string {
  if (typeof value === 'string') return value
  if (value && typeof value === 'object' && 'default' in value) {
    const inner = (value as { default?: unknown }).default
    if (typeof inner === 'string') return inner
  }
  return ''
}

/** The bundled sound library: all WAVs shipped in `assets/sounds/switch/`. */
export const uiSoundLibrary: UiSoundOption[] = Object.entries(soundModules)
  .map(([path, value]) => {
    const name = path.split('/').pop()?.replace(/\.wav$/i, '') ?? ''
    return { id: name, name, url: moduleUrl(value) }
  })
  .filter(option => option.id && option.url)
  .sort((left, right) => left.id.localeCompare(right.id, 'en', { sensitivity: 'base', numeric: true }))

const firstLibraryId = uiSoundLibrary[0]?.id ?? ''

export function isKnownUiSound(id: unknown): id is string {
  return typeof id === 'string' && uiSoundLibrary.some(option => option.id === id)
}

function fallbackFor(action: UiSoundKind): string {
  return isKnownUiSound(DEFAULT_UI_SOUNDS[action])
    ? DEFAULT_UI_SOUNDS[action]
    : firstLibraryId
}

/**
 * Keep every registered action mapped to a valid library sound. Unknown
 * action keys are preserved when their value is valid so a newer profile
 * does not lose choices when opened by an older build.
 */
export function normalizeUiSounds(value: unknown): UiSoundSelection {
  const saved = value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : {}
  const next: UiSoundSelection = {}
  for (const [action, id] of Object.entries(saved)) {
    if (isKnownUiSound(id)) next[action] = id
  }
  for (const action of UI_SOUND_ACTIONS) {
    if (!isKnownUiSound(next[action.kind])) next[action.kind] = fallbackFor(action.kind)
  }
  return next
}

export function loadUiSoundSelection(): UiSoundSelection {
  try {
    return normalizeUiSounds(JSON.parse(localStorage.getItem(STORAGE_KEY) ?? 'null'))
  } catch {
    return normalizeUiSounds(null)
  }
}

export function saveUiSoundSelection(selection: UiSoundSelection): UiSoundSelection {
  const normalized = normalizeUiSounds(selection)
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(normalized))
  } catch {
    // Private mode/storage failures should not make the settings dialog unusable.
  }
  return normalized
}

export function uiSoundOption(id: string): UiSoundOption | null {
  return uiSoundLibrary.find(option => option.id === id) ?? null
}

/** Resolve an action slot to its currently selected, bundled audio URL. */
export function uiSoundUrlForAction(action: UiSoundKind, selection: UiSoundSelection): string {
  return uiSoundOption(selection[action] ?? '')?.url
    ?? uiSoundOption(fallbackFor(action))?.url
    ?? uiSoundLibrary[0]?.url
    ?? ''
}

export function uiSoundUrl(action: UiSoundKind): string {
  return uiSoundUrlForAction(action, loadUiSoundSelection())
}
