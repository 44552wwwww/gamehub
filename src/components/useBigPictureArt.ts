import { computed, inject, onScopeDispose, provide, shallowReactive, shallowRef, watch, watchEffect, type Ref } from 'vue'
import * as ipc from '../ipc/client'
import type { GameDetail, GameMediaView, GameSummary } from '../ipc/contracts'
import { prefersReducedMotion } from './useMotion'

export type BigPictureGame = Pick<GameSummary,
  'gameId' | 'name' | 'iconUrl' | 'installState' | 'processState' | 'saveState' | 'cloudState' |
  'cloudLatestBackupAt' | 'primaryAction' | 'allowedActions' | 'playtimeSeconds' | 'lastPlayedAt'
> & Partial<Pick<GameDetail, 'programPath' | 'posterUrl' | 'posterFocus' | 'revision'>>

type ArtSlot = Ref<GameMediaView | null | undefined>

function createArtCache() {
  const entries = new Map<string, { revision?: number; result: ArtSlot }>()
  const views = new Set<Map<string, ArtSlot>>()
  function createView() {
    const view = shallowReactive(new Map<string, ArtSlot>())
    views.add(view)
    onScopeDispose(() => views.delete(view))
    return view
  }

  function read({ gameId, revision }: BigPictureGame) {
    const cached = entries.get(gameId)
    if (cached && cached.revision === revision) {
      entries.delete(gameId)
      entries.set(gameId, cached)
      return cached.result
    }
    const result = shallowRef<GameMediaView | null>()
    entries.set(gameId, { revision, result })
    void ipc.getGameMedia({ gameId }).then(art => {
      result.value = art
    }).catch(() => {
      if (entries.get(gameId)?.result === result) entries.delete(gameId)
      result.value = null
    })
    if (entries.size > 8) {
      for (const id of entries.keys()) {
        if ([...views].some(view => view.has(id))) continue
        entries.delete(id)
        break
      }
    }
    return result
  }
  return { createView, read, invalidate: (gameId: string) => entries.delete(gameId) }
}

const artCacheKey = Symbol('game-art')
export function provideArtCache() {
  const cache = createArtCache()
  provide(artCacheKey, cache)
  return cache
}

export function useBigPictureArt(
  nearby: Ref<BigPictureGame[]>, selected: Ref<BigPictureGame | null>, scene?: Ref<'home' | 'saves' | 'hidden'>,
) {
  const cache = inject(artCacheKey, createArtCache, true)
  const media = cache.createView()
  const attempted = new Set<string>()
  const decoded = shallowReactive(new Map<string, HTMLImageElement | null>())
  const pending = new Set<string>()
  let disposed = false
  onScopeDispose(() => { disposed = true })

  watch(nearby, (games) => {
    const ids = new Set(games.map(game => game.gameId))
    for (const id of media.keys()) if (!ids.has(id)) media.delete(id)
    for (const game of games) media.set(game.gameId, cache.read(game))
  }, { immediate: true })

  // Give local reads priority. Remote discovery runs only after the user settles on a game.
  watchEffect((onCleanup) => {
    const { gameId, programPath } = selected.value ?? {}
    if (!scene || !gameId || !programPath || attempted.has(gameId)) return
    const slot = media.get(gameId)
    const art = slot?.value
    if (!slot || !art || art.backdropUrl || art.coverUrl || art.posterUrl || art.logoUrl) return
    const timer = setTimeout(async () => {
      attempted.add(gameId)
      try {
        const { selected: match } = await ipc.lookupGameRule({ programPath })
        if (disposed || !match?.steamId) return
        if (selected.value?.gameId !== gameId || media.get(gameId) !== slot) {
          attempted.delete(gameId)
          return
        }
        const result = await ipc.fetchGameMedia({ gameId, steamId: match.steamId })
        if (slot.value === art) slot.value = result
      } catch { /* Local posters remain usable offline. */ }
    }, 650)
    onCleanup(() => clearTimeout(timer))
  })

  // Hold decoded images for the current window. Failed images advance to the next
  // candidate instead of ever exposing a broken image in the scene.
  const wanted = computed(() => {
    const urls = new Set<string>()
    for (const [index, game] of nearby.value.entries()) {
      const art = media.get(game.gameId)?.value
      const covers = [art?.coverUrl, game.posterUrl, art?.posterUrl, art?.backdropUrl]
      const includeFirst = (sources: Array<string | null | undefined>) => {
        for (const url of sources) {
          if (!url) continue
          urls.add(url)
          if (decoded.get(url) !== null) break
        }
      }
      if (index < 3 && scene?.value !== 'hidden') {
        const backgrounds = scene ? [art?.backdropUrl, game.posterUrl] : [game.posterUrl, art?.backdropUrl]
        includeFirst([...backgrounds, art?.posterUrl, art?.coverUrl])
        if (art?.logoUrl) urls.add(art.logoUrl)
      }
      if (scene) includeFirst(covers)
    }
    return urls
  })
  function decodeNext() {
    if (disposed) return
    const urls = wanted.value
    for (const url of decoded.keys()) if (!urls.has(url)) decoded.delete(url)
    for (const url of urls) {
      if (pending.size >= 3) break
      if (pending.has(url) || decoded.has(url)) continue
      pending.add(url)
      const image = new Image()
      image.src = url
      void image.decode().then(() => image, () => null).then(result => {
        pending.delete(url)
        if (!disposed && wanted.value.has(url)) decoded.set(url, result)
        decodeNext()
      })
    }
  }
  watch(wanted, decodeNext, { immediate: true })

  function ready(url?: string | null) {
    return url && decoded.get(url) ? url : undefined
  }
  function cover(game: BigPictureGame) {
    const art = media.get(game.gameId)?.value
    return ready(art?.coverUrl) ?? ready(game.posterUrl) ?? ready(art?.posterUrl) ?? ready(art?.backdropUrl)
  }
  const logo = computed(() => ready(media.get(selected.value?.gameId ?? '')?.value?.logoUrl))
  const backdrop = shallowRef({ url: '', position: 'center', id: 0, gameId: '' })
  const previous = shallowRef<typeof backdrop.value>()
  let lastChange = -Infinity
  const browsing = shallowRef(false)
  watch(() => selected.value?.gameId, (id, previousId, onCleanup) => {
    const now = performance.now()
    browsing.value = !!id && !!previousId && now - lastChange < 200 && (browsing.value || !!previous.value)
      && !prefersReducedMotion()
    lastChange = now
    if (!browsing.value) return
    const timer = setTimeout(() => { browsing.value = false }, 185)
    onCleanup(() => clearTimeout(timer))
  })
  let fadeTimer: ReturnType<typeof setTimeout> | undefined
  onScopeDispose(() => clearTimeout(fadeTimer))
  watchEffect(() => {
    if (scene?.value === 'hidden' || (scene?.value !== 'saves' && browsing.value)) return
    const game = selected.value
    const art = game && media.get(game.gameId)?.value
    const backgrounds = scene ? [art?.backdropUrl, game?.posterUrl] : [game?.posterUrl, art?.backdropUrl]
    const url = [...backgrounds, art?.posterUrl, art?.coverUrl]
      .find(src => src && decoded.get(src) !== null)
    if (url && !ready(url)) return
    if (game && !url && art === undefined) return
    const focus = game?.posterFocus
    const position = focus && url === game?.posterUrl ? `${focus.x * 100}% ${focus.y * 100}%` : 'center'
    const next = url || ''
    const gameId = game?.gameId ?? ''
    if (backdrop.value.url === next && backdrop.value.position === position) {
      if (backdrop.value.gameId !== gameId) backdrop.value = { ...backdrop.value, gameId }
      return
    }
    clearTimeout(fadeTimer)
    previous.value = game && backdrop.value.url && !prefersReducedMotion() ? backdrop.value : undefined
    backdrop.value = { url: next, position, gameId, id: backdrop.value.id + 1 }
    if (previous.value) fadeTimer = setTimeout(() => { previous.value = undefined }, 300)
  })
  const layers = computed(() => {
    if (scene?.value === 'saves') return backdrop.value.gameId === selected.value?.gameId ? [backdrop.value] : []
    return previous.value ? [backdrop.value, previous.value] : [backdrop.value]
  })
  return { logo, layers, cover }
}
