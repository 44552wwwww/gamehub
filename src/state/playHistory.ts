import type { PlayHistory } from '../ipc/contracts'
import type { BigPictureGame } from '../components/useBigPictureArt'

export const periods = [7, 30, 0] as const
export type Period = typeof periods[number]
export interface PlayRow {
  game: BigPictureGame
  start: number | null
  end: number | null
  seconds: number
}

function instant(value?: string | null) {
  if (!value || !/(Z|[+-]\d\d:\d\d)$/i.test(value)) return null
  const time = Date.parse(value)
  return Number.isFinite(time) ? time : null
}

export function localDay(date: Date, offset = 0) {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate() + offset).getTime()
}

export function playStats(games: BigPictureGame[], history: PlayHistory, period: Period, today: Date) {
  const dates = Array.from({ length: period + 1 }, (_, index) => localDay(today, index + 1 - period))
  const days = dates.slice(0, -1).map(time => ({ time, seconds: 0 }))
  const sessions: PlayRow[] = []
  const ranking: PlayRow[] = []
  let legacy = false
  for (const game of games) {
    let recorded = 0
    let last = instant(game.lastPlayedAt)
    const entries = history[game.gameId]
    for (const entry of Array.isArray(entries) ? entries : []) {
      const start = instant(entry?.startedAt)
      const end = instant(entry?.endedAt)
      if (start === null || end === null || end - start < 1000) continue
      const seconds = Math.floor((end - start) / 1000)
      if (period && (end <= dates[0]! || start >= dates[period]!)) continue
      const elapsed = (time: number) => Math.max(0, Math.min(seconds, Math.floor((time - start) / 1000)))
      const included = period ? elapsed(dates[period]!) - elapsed(dates[0]!) : seconds
      if (!included) continue
      recorded += included
      last = Math.max(last ?? end, end)
      sessions.push({ game, start, end, seconds })
      days.forEach((day, index) => { day.seconds += elapsed(dates[index + 1]!) - elapsed(day.time) })
    }
    const seconds = period ? recorded : Math.max(recorded, game.playtimeSeconds ?? 0)
    if (!period && seconds > recorded) legacy = true
    if (seconds || (!period && last !== null)) ranking.push({ game, seconds, start: null, end: last })
  }
  const recentFirst = (left: PlayRow, right: PlayRow) => (right.end ?? 0) - (left.end ?? 0)
  sessions.sort(recentFirst)
  ranking.sort((left, right) => right.seconds - left.seconds || recentFirst(left, right))
  const recent = new Map<string, PlayRow>()
  for (const row of sessions) if (!recent.has(row.game.gameId)) recent.set(row.game.gameId, row)
  for (const row of ranking) if (!recent.has(row.game.gameId)) recent.set(row.game.gameId, row)
  return {
    days, sessions, ranking, legacy, recent: [...recent.values()].sort(recentFirst),
    total: ranking.reduce((sum, row) => sum + row.seconds, 0),
  }
}
