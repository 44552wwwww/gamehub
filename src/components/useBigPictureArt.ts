import { computed, onScopeDispose, shallowReactive, shallowRef, watch, watchEffect, type Ref } from 'vue'
import * as ipc from '../ipc/client'
import type { GameDetail, GameMediaView, GameSummary } from '../ipc/contracts'

export type BigPictureGame = Pick<GameSummary,
  'gameId' | 'name' | 'iconUrl' | 'installState' | 'processState' | 'saveState' | 'cloudState' |
  'cloudLatestBackupAt' | 'primaryAction' | 'allowedActions' | 'playtimeSeconds' | 'lastPlayedAt'
> & Partial<Pick<GameDetail, 'programPath' | 'posterUrl' | 'posterFocus'>>

// The IPC returns full data URLs. Keep only the rail and adjacent games in memory.
export function useBigPictureArt(nearby: Ref<BigPictureGame[]>, selected: Ref<BigPictureGame | null>, discover = true) {
  const media = shallowReactive(new Map<string, GameMediaView | null>())
  const loading = new Set<string>()
  const attempted = new Set<string>()
  const decoded = shallowReactive(new Map<string, HTMLImageElement | null>())
  const pending = new Set<string>()
  let disposed = false
  onScopeDispose(() => { disposed = true })

  watch(nearby, (games) => {
    const ids = new Set(games.map(game => game.gameId))
    for (const id of media.keys()) if (!ids.has(id)) media.delete(id)
    for (const { gameId } of games) {
      if (media.has(gameId) || loading.has(gameId)) continue
      loading.add(gameId)
      void ipc.getGameMedia({ gameId }).catch(() => null).then(result => {
        loading.delete(gameId)
        if (!disposed && nearby.value.some(game => game.gameId === gameId)) media.set(gameId, result)
      })
    }
  }, { immediate: true })

  // Give local reads priority. Remote discovery runs only after the user settles on a game.
  watchEffect((onCleanup) => {
    const { gameId, programPath } = selected.value ?? {}
    if (!discover || !gameId || !programPath || attempted.has(gameId)) return
    const art = media.get(gameId)
    if (!art || art.backdropUrl || art.coverUrl || art.posterUrl || art.logoUrl) return
    const timer = setTimeout(async () => {
      attempted.add(gameId)
      try {
        const { selected: match } = await ipc.lookupGameRule({ programPath })
        if (disposed || !match?.steamId) return
        if (selected.value?.gameId !== gameId) {
          attempted.delete(gameId)
          return
        }
        const result = await ipc.fetchGameMedia({ gameId, steamId: match.steamId })
        if (!disposed && media.has(gameId)) media.set(gameId, result)
      } catch { /* Local posters remain usable offline. */ }
    }, 650)
    onCleanup(() => clearTimeout(timer))
  })

  // Hold decoded images for the current window. Failed images advance to the next
  // candidate instead of ever exposing a broken image in the scene.
  const wanted = computed(() => {
    const urls = new Set<string>()
    for (const game of nearby.value) {
      const art = media.get(game.gameId)
      for (const url of [art?.backdropUrl, art?.coverUrl, art?.logoUrl, game.posterUrl, art?.posterUrl, game.iconUrl]) {
        if (url) urls.add(url)
      }
    }
    return urls
  })
  watch(wanted, urls => {
    for (const url of decoded.keys()) if (!urls.has(url)) decoded.delete(url)
    for (const url of urls) {
      if (pending.has(url) || decoded.has(url)) continue
      pending.add(url)
      const image = new Image()
      image.src = url
      void image.decode().then(() => image, () => null).then(result => {
        pending.delete(url)
        if (!disposed && wanted.value.has(url)) decoded.set(url, result)
      })
    }
  }, { immediate: true })

  function ready(url?: string | null) {
    return url && decoded.get(url) ? url : undefined
  }
  function cover(game: BigPictureGame) {
    const art = media.get(game.gameId)
    return ready(art?.coverUrl) ?? ready(game.posterUrl) ?? ready(art?.posterUrl) ?? ready(art?.backdropUrl)
  }
  const logo = computed(() => ready(media.get(selected.value?.gameId ?? '')?.logoUrl))
  const icon = computed(() => ready(selected.value?.iconUrl))
  const backdrop = shallowRef({ url: '', position: 'center' })
  watchEffect(() => {
    const game = selected.value
    const art = game && media.get(game.gameId)
    const backgrounds = discover ? [art?.backdropUrl, game?.posterUrl] : [game?.posterUrl, art?.backdropUrl]
    const url = [...backgrounds, art?.posterUrl, art?.coverUrl]
      .find(src => src && decoded.get(src) !== null)
    if (url && !ready(url)) return
    if (game && !url && !media.has(game.gameId)) return
    const focus = game?.posterFocus
    const position = focus && url === game?.posterUrl ? `${focus.x * 100}% ${focus.y * 100}%` : 'center'
    backdrop.value = { url: url || '', position }
  })
  return { logo, icon, backdrop, cover }
}
