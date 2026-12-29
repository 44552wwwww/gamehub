// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest'
import {
  DEFAULT_UI_SOUNDS,
  UI_SOUND_ACTIONS,
  loadUiSoundSelection,
  normalizeUiSounds,
  saveUiSoundSelection,
  uiSoundLibrary,
  uiSoundUrlForAction,
} from './uiSounds'

describe('configurable UI sounds', () => {
  beforeEach(() => localStorage.clear())

  it('bundles the full switch library and has a valid default for every registered action', () => {
    expect(uiSoundLibrary).toHaveLength(30)
    for (const action of UI_SOUND_ACTIONS) {
      expect(uiSoundLibrary.some(option => option.id === DEFAULT_UI_SOUNDS[action.kind])).toBe(true)
      expect(uiSoundUrlForAction(action.kind, DEFAULT_UI_SOUNDS)).not.toBe('')
    }
  })

  it('falls back invalid values and preserves mappings for future action ids', () => {
    const normalized = normalizeUiSounds({
      move: 'select',
      back: 'missing-file',
      confirm: 42,
      futureAction: 'home',
      invalidFutureAction: 'nope',
    })
    expect(normalized.move).toBe('select')
    expect(normalized.back).toBe(DEFAULT_UI_SOUNDS.back)
    expect(normalized.confirm).toBe(DEFAULT_UI_SOUNDS.confirm)
    expect(normalized.futureAction).toBe('home')
    expect(normalized.invalidFutureAction).toBeUndefined()
    expect(normalized.launch).toBe(DEFAULT_UI_SOUNDS.launch)
  })

  it('persists each action independently across reloads', () => {
    const picked = {
      move: 'home',
      confirm: 'turnon',
      back: 'error',
      launch: 'loading',
      futureAction: 'news',
    }
    expect(saveUiSoundSelection(picked)).toEqual({ ...picked })
    expect(loadUiSoundSelection()).toEqual({ ...picked })
  })
})
