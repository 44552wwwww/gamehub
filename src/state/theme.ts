export const themes = [
  { id: 'dark', label: '薄荷夜色' },
  { id: 'light', label: '缤纷白' },
  { id: 'paper', label: '黑白手绘' },
] as const
export const layouts = [
  { id: 'cinema', label: '横排影院' },
  { id: 'cards', label: '轻快卡片' },
  { id: 'focus', label: '沉浸焦点' },
] as const
export type AppTheme = typeof themes[number]['id']
export type ScreenLayout = typeof layouts[number]['id']

export const THEME_STORAGE_KEY = 'gamehub.theme'
const screenThemeKey = 'gamehub.bigPicture.theme'
const layoutKey = 'gamehub.bigPicture.layout'

function storage(): Storage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

function readChoice<Choice extends string>(key: string, choices: readonly { id: Choice }[]): Choice {
  try {
    const saved = storage()?.getItem(key)
    return (choices.find(choice => choice.id === saved) ?? choices[0]!).id
  } catch {
    return choices[0]!.id
  }
}

export const readTheme = (): AppTheme => readChoice(THEME_STORAGE_KEY, themes)
export const readScreenTheme = (): AppTheme => readChoice(screenThemeKey, themes)
export const readLayout = (): ScreenLayout => readChoice(layoutKey, layouts)

export function applyTheme(theme: AppTheme): void {
  if (typeof document === 'undefined') return
  const base = theme === 'dark' ? 'dark' : 'light'
  document.documentElement.dataset.theme = base
  document.documentElement.dataset.palette = theme
  document.documentElement.style.colorScheme = base
}

function persist(key: string, value: string): void {
  try {
    storage()?.setItem(key, value)
  } catch {
    return
  }
}

export const persistTheme = (theme: AppTheme): void => persist(THEME_STORAGE_KEY, theme)
export const persistScreenTheme = (theme: AppTheme): void => persist(screenThemeKey, theme)
export const persistLayout = (layout: ScreenLayout): void => persist(layoutKey, layout)

export function initializeTheme(): AppTheme {
  const theme = readTheme()
  applyTheme(theme)
  return theme
}
