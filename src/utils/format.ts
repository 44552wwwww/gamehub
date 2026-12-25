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
