// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest'
import {
  DEFAULT_UI_SOUNDS,
  PS5_UI_SOUNDS,
  UI_SOUND_PRESETS,
  UI_SOUND_ACTIONS,
  loadUiSoundProfile,
  loadUiSoundSelection,
  normalizeUiSounds,
  saveUiSoundProfile,
  uiSoundLibrary,
  uiSoundUrlForAction,
} from './uiSounds'

describe('configurable UI sounds', () => {
  beforeEach(() => localStorage.clear())

  it('bundles the full switch library and has a valid default for every registered action', () => {
    expect(uiSoundLibrary).toHaveLength(61)
    for (const series of ['harbor', 'starlight']) {
      for (const action of UI_SOUND_ACTIONS) {
        expect(uiSoundLibrary.some(option => option.id === `${series}-${action.kind}`)).toBe(true)
      }
    }
    for (const action of UI_SOUND_ACTIONS) {
      expect(uiSoundLibrary.some(option => option.id === PS5_UI_SOUNDS[action.kind])).toBe(true)
    }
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
    saveUiSoundProfile('custom', picked)
    const stored = loadUiSoundSelection()
    for (const [kind, id] of Object.entries(picked)) expect(stored[kind]).toBe(id)
    expect(stored.game).toBe('home')
    expect(stored.page).toBe('home')
  })

  it('persists a selected preset and restores a fully custom profile', () => {
    const switchPreset = UI_SOUND_PRESETS.find(preset => preset.id === 'switch')!
    saveUiSoundProfile(switchPreset.id, switchPreset.selection)
    expect(loadUiSoundProfile()).toEqual({ presetId: 'switch', selection: switchPreset.selection })

    const custom = { ...switchPreset.selection, move: 'home' }
    saveUiSoundProfile('custom', custom)
    expect(loadUiSoundProfile()).toEqual({ presetId: 'custom', selection: custom })
  })
})
