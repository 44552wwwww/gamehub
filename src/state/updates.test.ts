import { describe, expect, it } from 'vitest'
import { cleanVersion, compareVersions, latestInstallers, type UpdateRelease } from './updates'

describe('update version helpers', () => {
  it('normalizes release tags', () => {
    expect(cleanVersion('v0.6.6')).toBe('0.6.6')
    expect(cleanVersion('V1.2.3+build')).toBe('1.2.3')
  })

  it('compares numeric versions without string-order mistakes', () => {
    expect(compareVersions('v0.10.0', '0.9.9')).toBe(1)
    expect(compareVersions('0.6.6', '0.6.6')).toBe(0)
    expect(compareVersions('v0.6.5', 'v0.6.6')).toBe(-1)
  })

  it('offers only runnable installers, not the bare portable exe', () => {
    const release: UpdateRelease = {
      tagName: 'v0.6.6',
      version: '0.6.6',
      name: 'GameHub 0.6.6',
      notes: '',
      htmlUrl: 'https://github.com/44552wwwww/gamehub/releases/tag/v0.6.6',
      publishedAt: '',
      assets: [
        { name: 'GameHub_0.6.6_x64-setup.exe', size: 1, downloadUrl: 'https://example/setup' },
        { name: 'GameHub_0.6.6_x64_en-US.msi', size: 1, downloadUrl: 'https://example/msi' },
        { name: 'gamehub.exe', size: 1, downloadUrl: 'https://example/exe' },
        { name: 'SHA256SUMS.txt', size: 1, downloadUrl: 'https://example/sums' },
      ],
    }
    expect(latestInstallers(release).map((asset) => asset.name)).toEqual([
      'GameHub_0.6.6_x64-setup.exe',
      'GameHub_0.6.6_x64_en-US.msi',
    ])
  })
})
