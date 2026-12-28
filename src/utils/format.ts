export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B'
  if (bytes < 1024) return `${Math.floor(bytes)} B`
  const units = ['KiB', 'MiB', 'GiB', 'TiB']
  let value = bytes
  let unit = 'B'
  for (const candidate of units) {
    value /= 1024
    unit = candidate
    if (value < 1024) break
  }
  return `${value >= 100 ? value.toFixed(0) : value.toFixed(2)} ${unit}`
}

export function progressPercent(completedBytes: number, totalBytes: number): number | null {
  if (!Number.isFinite(totalBytes) || totalBytes <= 0) return null
  const ratio = Math.min(1, Math.max(0, completedBytes / totalBytes))
  return Math.round(ratio * 100)
}

/**
 * 按本机系统时区展示带时区的 ISO 8601 时间（快照 / 恢复项创建时间）。
 * 无法解析时原样返回，不显示一个编造的日期。
 */
export function formatDateTime(value: string): string {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return value
  const two = (part: number) => String(part).padStart(2, '0')
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}`
}

export function formatPlaytime(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds))
  if (safe < 60) return safe > 0 ? `${safe} 秒` : '尚无记录'
  const hours = Math.floor(safe / 3600)
  const minutes = Math.floor((safe % 3600) / 60)
  if (hours > 0) return minutes > 0 ? `${hours} 小时 ${minutes} 分钟` : `${hours} 小时`
  return `${minutes} 分钟`
}

export function cloudSource(id: string): string {
  if (id.startsWith('snap-auto-')) return '退出自动备份'
  if (id.startsWith('snap-manual-')) return '手动备份'
  return '云端备份'
}
