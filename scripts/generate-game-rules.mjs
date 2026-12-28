#!/usr/bin/env node
/**
 * Build a compact, offline, Windows-only game recognition table from the
 * official Ludusavi manifest (MIT-licensed data project, not Ludusavi itself).
 *
 * Usage:
 *   node scripts/generate-game-rules.mjs <manifest.yaml> [source-commit]
 */
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { parse } from 'yaml'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const input = process.argv[2]
const commit = process.argv[3] ?? ''
if (!input) {
  console.error('Usage: node scripts/generate-game-rules.mjs <manifest.yaml> [source-commit]')
  process.exit(1)
}

const raw = parse(fs.readFileSync(input, 'utf8'))
if (!raw || typeof raw !== 'object') throw new Error('Invalid Ludusavi manifest')

function isWindowsWhen(when) {
  if (!when) return true
  const list = Array.isArray(when) ? when : [when]
  return list.some((item) => !item?.os || item.os === 'windows' || (Array.isArray(item.os) && item.os.includes('windows')))
}

function executableFromLaunch(template) {
  const value = String(template).replaceAll('\\', '/')
  const last = value.split('/').pop() ?? ''
  return last.toLowerCase().endsWith('.exe') && !last.includes('<') && !last.includes('*') ? last : null
}

const games = []
let skippedNonWindows = 0

for (const [name, rule] of Object.entries(raw)) {
  if (!rule || typeof rule !== 'object') continue
  const savePaths = []
  for (const [template, config] of Object.entries(rule.files ?? {})) {
    if (!config || !Array.isArray(config.tags) || !config.tags.includes('save')) continue
    if (!isWindowsWhen(config.when)) {
      skippedNonWindows += 1
      continue
    }
    const value = String(template).replaceAll('\\', '/')
    if (!value.includes('<')) continue
    savePaths.push(value)
  }

  const executables = new Set()
  const launchPaths = new Set()
  for (const [template, conditions] of Object.entries(rule.launch ?? {})) {
    const exe = executableFromLaunch(template)
    if (!exe) continue
    const list = Array.isArray(conditions) ? conditions : [conditions]
    if (list.some((entry) => isWindowsWhen(entry?.when))) {
      executables.add(exe)
      const normalized = String(template).replaceAll('\\', '/')
      if (normalized.startsWith('<base>/')) launchPaths.add(normalized.slice('<base>/'.length))
    }
  }

  const installDirs = Object.keys(rule.installDir ?? {}).filter((value) => value && !value.includes('<'))
  const steamId = Number.isInteger(rule.steam?.id) ? rule.steam.id : null
  if (!savePaths.length && !executables.size) continue

  games.push({
    name,
    steamId,
    installDirs,
    executables: [...executables],
    launchPaths: [...launchPaths],
    savePaths: [...new Set(savePaths)],
  })
}

games.sort((left, right) => left.name.localeCompare(right.name, 'en'))
const output = {
  schemaVersion: 1,
  source: 'https://github.com/mtkennerly/ludusavi-manifest',
  sourceCommit: commit,
  license: 'MIT (manifest data); rules converted from PCGamingWiki / Steam metadata',
  generatedAt: new Date().toISOString(),
  windowsOnly: true,
  games,
}

const target = path.join(root, 'src-tauri', 'resources', 'game-rules.json')
fs.mkdirSync(path.dirname(target), { recursive: true })
fs.writeFileSync(target, JSON.stringify(output))
console.log(
  JSON.stringify({
    games: games.length,
    withSavePaths: games.filter((game) => game.savePaths.length > 0).length,
    withExecutables: games.filter((game) => game.executables.length > 0).length,
    withSteamId: games.filter((game) => game.steamId).length,
    skippedNonWindows,
    output: target,
    bytes: fs.statSync(target).size,
  }),
)
