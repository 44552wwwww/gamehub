export type AppTheme = 'dark' | 'light'

export const THEME_STORAGE_KEY = 'gamehub.theme'

function storage(): Storage | null {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}

/** Stored preference; first launch defaults to the original dark theme. */
export function readTheme(): AppTheme {
  try {
    return storage()?.getItem(THEME_STORAGE_KEY) === 'light' ? 'light' : 'dark'
  } catch {
    return 'dark'
  }
}

export function applyTheme(theme: AppTheme): void {
  if (typeof document === 'undefined') return
  document.documentElement.dataset.theme = theme
  document.documentElement.style.colorScheme = theme
}

export function persistTheme(theme: AppTheme): void {
  try {
    storage()?.setItem(THEME_STORAGE_KEY, theme)
  } catch {
    // Private/restricted WebView storage must not prevent theme switching for this session.
  }
}

export function initializeTheme(): AppTheme {
  const theme = readTheme()
  applyTheme(theme)
  return theme
}
