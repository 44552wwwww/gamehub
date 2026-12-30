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
export type UiSoundPresetId = 'switch' | 'retro' | 'harbor' | 'starlight' | 'ps5' | 'custom'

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
  { kind: 'move', label: '焦点移动', hint: '按钮和选项' },
  { kind: 'game', label: '游戏切换', hint: '浏览游戏封面' },
  { kind: 'page', label: '页面切换', hint: '顶部导航、本地与云端存档' },
  { kind: 'confirm', label: '确认 / 打开', hint: '打开面板或确认操作' },
  { kind: 'back', label: '返回 / 关闭', hint: '关闭面板或取消操作' },
  { kind: 'launch', label: '启动游戏', hint: '开始游戏' },
  { kind: 'success', label: '备份成功', hint: '本地或云端备份完成' },
  { kind: 'failure', label: '操作失败', hint: '启动、备份或恢复失败' },
]

function legacySet(move: string, confirm: string, back: string, launch: string, success = 'bing', failure = 'error'): UiSoundSelection {
  return { move, game: move, page: move, confirm, back, launch, success, failure }
}

function originalSet(series: 'harbor' | 'starlight'): UiSoundSelection {
  return Object.fromEntries(UI_SOUND_ACTIONS.map(({ kind }) => [kind, `${series}-${kind}`]))
}

export const DEFAULT_UI_SOUNDS = originalSet('harbor')

export const PS5_UI_SOUNDS: UiSoundSelection = {
  move: 'ps5-move', game: 'ps5-menu-in', page: 'ps5-page', confirm: 'ps5-activate',
  back: 'ps5-close', launch: 'ps5-open', success: 'ps5-success', failure: 'ps5-edge',
}

export interface UiSoundPreset {
  id: Exclude<UiSoundPresetId, 'custom'>
  label: string
  hint: string
  selection: UiSoundSelection
}

export const UI_SOUND_PRESETS: ReadonlyArray<UiSoundPreset> = [
  { id: 'harbor', label: '雾港', hint: '温润、低沉的空间回响', selection: DEFAULT_UI_SOUNDS },
  { id: 'ps5', label: 'PS5 系统', hint: '轻盈短促的主机系统提示音', selection: PS5_UI_SOUNDS },
  { id: 'switch', label: 'Switch 清脆', hint: '短促明亮，适合快速浏览', selection: {
    move: 'tick', game: 'select', page: 'enter & back', confirm: 'thisone', back: 'nock',
    launch: 'turnon', success: 'bing', failure: 'error',
  } },
  { id: 'retro', label: '复古街机', hint: '节奏鲜明，复古动感', selection: {
    move: 'klick', game: 'turnoff', page: 'border', confirm: 'enter & back', back: 'nock',
    launch: 'jig1', success: 'jig0', failure: 'error',
  } },
  { id: 'starlight', label: '星澜', hint: '清亮、空灵的长尾泛音', selection: originalSet('starlight') },
]

const STORAGE_KEY = 'gamehub.uiSoundSelection.v1'
const PRESET_STORAGE_KEY = 'gamehub.uiSoundPreset.v1'
const CUSTOM_STORAGE_KEY = 'gamehub.uiSoundCustom.v1'
const PROFILES_KEY = 'gamehub.uiSoundProfiles.v2'

const soundNames: Record<string, string> = {
  'harbor-move': '雾港 · 轻触', 'harbor-game': '雾港 · 拨动', 'harbor-page': '雾港 · 潮涌',
  'harbor-confirm': '雾港 · 确认', 'harbor-back': '雾港 · 返回', 'harbor-launch': '雾港 · 启动',
  'harbor-success': '雾港 · 归航', 'harbor-failure': '雾港 · 低鸣',
  'starlight-move': '星澜 · 轻触', 'starlight-game': '星澜 · 星跳', 'starlight-page': '星澜 · 掠空',
  'starlight-confirm': '星澜 · 确认', 'starlight-back': '星澜 · 返回', 'starlight-launch': '星澜 · 启动',
  'starlight-success': '星澜 · 星辉', 'starlight-failure': '星澜 · 沉音',
  'ps5-move': 'PS5 · 移动', 'ps5-page': 'PS5 · 切页', 'ps5-activate': 'PS5 · 确认',
  'ps5-close': 'PS5 · 关闭', 'ps5-open': 'PS5 · 打开', 'ps5-menu-in': 'PS5 · 菜单滑入',
  'ps5-menu-out': 'PS5 · 菜单滑出', 'ps5-success': 'PS5 · 成功', 'ps5-toast': 'PS5 · 提示',
  'ps5-bumper': 'PS5 · 轻碰', 'ps5-edge': 'PS5 · 到头', 'ps5-toggle-on': 'PS5 · 开关开',
  'ps5-toggle-off': 'PS5 · 开关关', 'ps5-slider-up': 'PS5 · 加', 'ps5-slider-down': 'PS5 · 减',
  tick: '轻滴', select: '短点选', 'enter & back': '进退轻响', klick: '按键轻击', nock: '短叩',
  border: '边界轻碰', thisone: '选中提示', turnon: '开机短音', turnoff: '关机短音', error: '错误提示',
  bing: '清脆双铃', dada0: '低音双响', dada1: '明快双响', dada2: '上行双响', dada3: '下行双响',
  dodo: '低音律动', jig0: '跳步短拍', jig1: '跳步上行', home: '主页渐起', icons: '图标连音',
  album: '相册快门', controller: '手柄连接', eshop: '商店提示', eshopintro: '商店序曲', loading: '加载循环',
  news: '资讯双音', 'popup+runtitle': '弹窗启动', settings: '设置连击', standby: '待机提示', user: '用户切换',
}

const soundModules = import.meta.glob('../assets/sounds/{switch,original,ps5}/*.wav', {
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

const soundOrder = Object.keys(soundNames)
export const uiSoundLibrary: UiSoundOption[] = Object.entries(soundModules)
  .map(([path, value]) => {
    const id = path.split('/').pop()?.replace(/\.wav$/i, '') ?? ''
    return { id, name: soundNames[id] ?? id, url: moduleUrl(value) }
  })
  .filter(option => option.id && option.url)
  .sort((left, right) => soundOrder.indexOf(left.id) - soundOrder.indexOf(right.id))

export const uiSoundOptions: UiSoundOption[] = [{ id: 'none', name: '无', url: '' }, ...uiSoundLibrary]

const firstLibraryId = uiSoundLibrary[0]?.id ?? ''

export function isKnownUiSound(id: unknown): id is string {
  return typeof id === 'string' && uiSoundOption(id) !== null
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
  if (next.move && next.confirm && next.back && next.launch) {
    const inherited = legacySet(next.move, next.confirm, next.back, next.launch)
    for (const [kind, id] of Object.entries(inherited)) {
      if (!(kind in saved)) next[kind] = id
    }
  }
  for (const action of UI_SOUND_ACTIONS) {
    if (!isKnownUiSound(next[action.kind])) next[action.kind] = fallbackFor(action.kind)
  }
  return next
}

function sameSelection(left: UiSoundSelection, right: UiSoundSelection): boolean {
  return UI_SOUND_ACTIONS.every(action => left[action.kind] === right[action.kind])
}

interface Profiles {
  active: UiSoundPresetId
  selections: Partial<Record<UiSoundPresetId, UiSoundSelection>>
  customBase?: UiSoundSelection
  retiredSelection?: UiSoundSelection
}

function readSetting(key: string): unknown {
  try {
    const raw = localStorage.getItem(key)
    return raw && key !== PRESET_STORAGE_KEY ? JSON.parse(raw) : raw
  } catch {
    return null
  }
}

function validSelection(value: unknown): value is UiSoundSelection {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return false
  const saved = value as Record<string, unknown>
  return ['move', 'confirm', 'back', 'launch'].every(kind => isKnownUiSound(saved[kind])) &&
    UI_SOUND_ACTIONS.every(({ kind }) => !(kind in saved) || isKnownUiSound(saved[kind]))
}

const legacyPresets = {
  harbor: legacySet('harbor-move', 'harbor-confirm', 'harbor-back', 'harbor-launch', 'harbor-confirm', 'harbor-back'),
  starlight: legacySet('starlight-move', 'starlight-confirm', 'starlight-back', 'starlight-launch', 'starlight-confirm', 'starlight-back'),
  switch: legacySet('tick', 'bing', 'nock', 'turnon'),
  retro: legacySet('klick', 'dada1', 'enter & back', 'jig1'),
  ps5: PS5_UI_SOUNDS,
}

function readProfiles(): Profiles {
  const saved = readSetting(PROFILES_KEY) as Partial<Profiles> | null
  if (saved?.selections && (saved.active === 'custom' || UI_SOUND_PRESETS.some(item => item.id === saved.active))) {
    const selections: Profiles['selections'] = {}
    for (const id of [...UI_SOUND_PRESETS.map(item => item.id), 'custom' as const]) {
      const value = saved.selections[id]
      if (validSelection(value)) selections[id] = normalizeUiSounds(value)
    }
    return { active: saved.active!, selections, customBase: validSelection(saved.customBase) ? saved.customBase : undefined }
  }
  const selection = normalizeUiSounds(readSetting(STORAGE_KEY))
  const previous = readSetting(PRESET_STORAGE_KEY)
  const custom = readSetting(CUSTOM_STORAGE_KEY)
  const matched = previous === 'custom' ? undefined : UI_SOUND_PRESETS.find(item =>
    sameSelection(selection, item.selection) || sameSelection(selection, legacyPresets[item.id]))
  const selections: Profiles['selections'] = {}
  if (validSelection(custom)) selections.custom = normalizeUiSounds(custom)
  if (!matched && (previous !== 'default' || !selections.custom)) selections.custom = selection
  return { active: matched?.id ?? 'custom', selections, customBase: selections.custom,
    retiredSelection: !matched && previous === 'default' ? selection : undefined }
}

export function defaultPresetSounds(id: UiSoundPresetId): UiSoundSelection {
  if (id === 'custom') return readProfiles().customBase ?? DEFAULT_UI_SOUNDS
  return UI_SOUND_PRESETS.find(preset => preset.id === id)?.selection ?? DEFAULT_UI_SOUNDS
}

function presetSounds(profiles: Profiles, id: UiSoundPresetId): UiSoundSelection {
  if (profiles.selections[id]) return profiles.selections[id]
  if (id === 'custom' && profiles.active !== 'custom') return presetSounds(profiles, profiles.active)
  return defaultPresetSounds(id)
}

export function loadPresetSounds(id: UiSoundPresetId): UiSoundSelection {
  return presetSounds(readProfiles(), id)
}

export function loadUiSoundProfile(): { presetId: UiSoundPresetId; selection: UiSoundSelection } {
  const profiles = readProfiles()
  return { presetId: profiles.active, selection: profiles.retiredSelection ?? presetSounds(profiles, profiles.active) }
}

export function loadUiSoundSelection(): UiSoundSelection {
  return loadUiSoundProfile().selection
}

export function saveUiSoundProfile(presetId: UiSoundPresetId, selection: UiSoundSelection): UiSoundSelection {
  const profiles = readProfiles()
  delete profiles.retiredSelection
  const normalized = normalizeUiSounds(selection)
  if (presetId === 'custom' && !profiles.customBase) profiles.customBase = normalized
  profiles.active = presetId
  profiles.selections[presetId] = normalized
  try {
    localStorage.setItem(PROFILES_KEY, JSON.stringify(profiles))
  } catch {
    return normalized
  }
  return normalized
}

export function uiSoundOption(id: string): UiSoundOption | null {
  return uiSoundOptions.find(option => option.id === id) ?? null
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
