export interface UpdateAsset {
  name: string
  size: number
  downloadUrl: string
}

export interface UpdateRelease {
  tagName: string
  version: string
  name: string
  notes: string
  htmlUrl: string
  publishedAt: string
  assets: UpdateAsset[]
}

export interface UpdateInfo {
  currentVersion: string
  latestVersion: string
  hasUpdate: boolean
  release: UpdateRelease
}

interface GithubRelease {
  tag_name?: string
  name?: string
  body?: string
  html_url?: string
  published_at?: string
  draft?: boolean
  prerelease?: boolean
  assets?: Array<{ name?: string; size?: number; browser_download_url?: string }>
}

export function cleanVersion(value: string): string {
  return value.trim().replace(/^v/i, '').split(/[+\s]/)[0] ?? ''
}

/** Numeric semver comparison; enough for GameHub's x.y.z release tags. */
export function compareVersions(left: string, right: string): number {
  const a = cleanVersion(left).split('-')[0]?.split('.').map((part) => Number(part) || 0) ?? []
  const b = cleanVersion(right).split('-')[0]?.split('.').map((part) => Number(part) || 0) ?? []
  const length = Math.max(a.length, b.length)
  for (let index = 0; index < length; index += 1) {
    const diff = (a[index] ?? 0) - (b[index] ?? 0)
    if (diff !== 0) return diff > 0 ? 1 : -1
  }
  return 0
}

export function latestInstallers(release: UpdateRelease): UpdateAsset[] {
  return release.assets.filter((asset) => {
    const lower = asset.name.toLowerCase()
    return (lower.endsWith('.exe') && lower.includes('setup')) || lower.endsWith('.msi')
  })
}

export async function checkForUpdates(currentVersion: string): Promise<UpdateInfo> {
  const controller = new AbortController()
  const timeout = setTimeout(() => controller.abort(), 12000)
  try {
    const response = await fetch('https://api.github.com/repos/44552wwwww/gamehub/releases/latest', {
      headers: { Accept: 'application/vnd.github+json' },
      signal: controller.signal,
    })
    if (!response.ok) throw new Error(`GitHub 返回 ${response.status}`)
    const raw = (await response.json()) as GithubRelease
    if (!raw.tag_name || !raw.html_url) throw new Error('GitHub Release 数据不完整')
    const release: UpdateRelease = {
      tagName: raw.tag_name,
      version: cleanVersion(raw.tag_name),
      name: raw.name ?? raw.tag_name,
      notes: (raw.body ?? '').trim(),
      htmlUrl: raw.html_url,
      publishedAt: raw.published_at ?? '',
      assets: (raw.assets ?? [])
        .filter((asset) => asset.name && asset.browser_download_url)
        .map((asset) => ({
          name: asset.name!,
          size: asset.size ?? 0,
          downloadUrl: asset.browser_download_url!,
        })),
    }
    return {
      currentVersion,
      latestVersion: release.version,
      hasUpdate: compareVersions(release.version, currentVersion) > 0,
      release,
    }
  } finally {
    clearTimeout(timeout)
  }
}
