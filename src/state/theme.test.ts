// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest'
import { THEME_STORAGE_KEY, applyTheme, initializeTheme, persistTheme, readTheme, themes, layouts,
  readScreenTheme, readLayout, persistScreenTheme, persistLayout } from './theme'

afterEach(() => {
  vi.restoreAllMocks()
  localStorage.clear()
  delete document.documentElement.dataset.theme
  delete document.documentElement.dataset.palette
  document.documentElement.style.colorScheme = ''
})

describe('theme preference', () => {
  it('桌面与大屏分别记忆，旧浅色只对应缤纷白', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'light')
    expect(themes.map(choice => choice.label)).toEqual(['薄荷夜色', '缤纷白', '黑白手绘'])
    expect(readScreenTheme()).toBe('dark')
    expect(readLayout()).toBe('cinema')
    for (const layout of layouts) {
      for (const theme of themes) {
        persistLayout(layout.id)
        persistScreenTheme(theme.id)
        expect([readLayout(), readScreenTheme(), initializeTheme()]).toEqual([layout.id, theme.id, 'light'])
      }
    }
    persistTheme('paper')
    expect(initializeTheme()).toBe('paper')
    expect(document.documentElement.dataset.palette).toBe('paper')
  })

  it('偏好读写受限时使用默认值，当前页面仍可切换', () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => { throw new Error('denied') })
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => { throw new Error('denied') })
    persistLayout('focus')
    expect(readLayout()).toBe('cinema')
    applyTheme('paper')
    expect(document.documentElement.dataset.palette).toBe('paper')
  })
  it('defaults to dark and round-trips the light preference', () => {
    expect(readTheme()).toBe('dark')
    persistTheme('light')
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light')
    expect(readTheme()).toBe('light')
    expect(initializeTheme()).toBe('light')
    expect(document.documentElement.dataset.theme).toBe('light')
    expect(document.documentElement.style.colorScheme).toBe('light')
  })

  it('applies both themes to the document root and ignores unknown saved values', () => {
    localStorage.setItem(THEME_STORAGE_KEY, 'sepia')
    expect(readTheme()).toBe('dark')
    applyTheme('light')
    expect(document.documentElement.dataset.theme).toBe('light')
    applyTheme('dark')
    expect(document.documentElement.dataset.theme).toBe('dark')
  })
})
