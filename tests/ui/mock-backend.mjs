/**
 * Browser-side stand-in for the Tauri IPC boundary (test only).
 *
 * `createMockBackend` is passed to `page.addInitScript(fn, arg)`, so the
 * function is serialized into the page and MUST stay self-contained (no
 * imports / outer references). It installs `window.__TAURI_INTERNALS__.invoke`
 * which is exactly what @tauri-apps/api v2 `invoke()` calls:
 *
 *   // node_modules/@tauri-apps/api/core.js
 *   async function invoke(cmd, args = {}, options) {
 *     return window.__TAURI_INTERNALS__.invoke(cmd, args, options)
 *   }
 *
 * All state lives in the page's JS memory for the lifetime of that page.
 * Nothing here is imported by production code and no real program, file
 * dialog, storage provider or network request is ever touched.
 */
export function createMockBackend(arg) {
  'use strict'

  var seed = arg && arg.seed ? arg.seed : {}
  var assets = (arg && arg.assets) || {}
  var NOW = '2026-12-25T19:30:00+08:00'
  var seq = 0

  function clone(value) {
    return value === undefined ? undefined : JSON.parse(JSON.stringify(value))
  }

  function nextId(prefix) {
    seq += 1
    return prefix + '-' + seq
  }

  function apiError(code, message, next) {
    return { ok: false, error: { code: code, message: message, next: next, taskId: null } }
  }

  function ok(data) {
    return { ok: true, data: data }
  }

  function lower(value) {
    return String(value || '').replace(/\//g, '\\').toLowerCase()
  }

  function normalize(value) {
    return lower(value).replace(/\\+$/, '')
  }

  function isSameOrAncestor(directory, filePath) {
    var d = normalize(directory)
    var f = normalize(filePath)
    return f === d || f.indexOf(d + '\\') === 0
  }

  function fileStem(value) {
    var parts = String(value || '').split(/[\\/]/)
    return parts[parts.length - 1] || ''
  }

  function makeRoots(list) {
    return (list || []).map(function (root, index) {
      return {
        rootId: root.rootId || 'root-seed-' + (index + 1),
        kind: root.kind || 'DIRECTORY',
        path: root.path || 'D:\\GameHubFixtures\\SaveData\\Seed' + (index + 1),
      }
    })
  }

  function makeRecord(partial, index) {
    var roots = makeRoots(partial.roots)
    return {
      gameId: partial.gameId || 'game-seed-' + (index + 1),
      revision: partial.revision || 1,
      name: partial.name || '未命名游戏 ' + (index + 1),
      programPath: partial.programPath || 'D:\\GameHubFixtures\\Games\\Seed' + (index + 1) + '\\Seed' + (index + 1) + '.exe',
      roots: roots,
      posterUrl: partial.poster === 'alt' ? assets.posterAltUrl : partial.poster ? assets.posterUrl : null,
      iconUrl: partial.icon === 'alt' ? assets.iconAltUrl : partial.icon ? assets.iconUrl : null,
      posterFocus: partial.posterFocus ? { x: partial.posterFocus.x, y: partial.posterFocus.y } : { x: 0.5, y: 0.5 },
      createdAt: partial.createdAt || NOW,
      updatedAt: partial.updatedAt || NOW,
      installState: partial.installState || 'INSTALLED',
      processState: partial.processState || 'STOPPED',
      saveState: partial.saveState || (roots.length ? 'LOCAL' : 'NOT_CONFIGURED'),
      cloudState: 'DISCONNECTED',
      rulesVersion: partial.rulesVersion != null ? partial.rulesVersion : roots.length ? 1 : 0,
    }
  }

  var EXTRA_ACTIONS = ['EDIT', 'UNLINK', 'CHANGE_POSTER', 'CHANGE_ICON', 'OPEN_LOCATION']

  function policyOf(game) {
    if (game.processState === 'RUNNING') {
      return { primaryAction: 'RUNNING', allowedActions: ['RUNNING'] }
    }
    if (game.installState === 'MISSING') {
      return { primaryAction: 'RELINK', allowedActions: ['RELINK'].concat(EXTRA_ACTIONS) }
    }
    var primary = 'LAUNCH_ONLY'
    if (game.saveState === 'LOCAL') primary = 'LAUNCH'
    else if (game.saveState === 'NEW_GAME') primary = 'START_NEW'
    else if (game.saveState === 'UNKNOWN') primary = 'CHECK_PATH'
    else if (game.saveState === 'OFFLOADED' || game.saveState === 'MISSING') primary = 'CONNECT_STORAGE'
    // storage is disconnected throughout this first-slice mock, so no
    // cloud-only actions (BACKUP/OFFLOAD/RESTORE/...) are ever advertised.
    var primaryAsAction = primary === 'LAUNCH' ? 'LAUNCH' : primary === 'LAUNCH_ONLY' ? 'LAUNCH_ONLY' : primary
    return { primaryAction: primary, allowedActions: [primaryAsAction].concat(EXTRA_ACTIONS) }
  }

  function summaryOf(game) {
    var policy = policyOf(game)
    return {
      gameId: game.gameId,
      revision: game.revision,
      name: game.name,
      iconId: game.iconUrl ? 'asset-icon-' + game.gameId : null,
      iconUrl: game.iconUrl,
      installState: game.installState,
      processState: game.processState,
      saveState: game.saveState,
      cloudState: game.cloudState,
      allowedActions: policy.allowedActions,
      primaryAction: policy.primaryAction,
      rulesVersion: game.rulesVersion,
    }
  }

  function detailOf(game) {
    var summary = summaryOf(game)
    return {
      gameId: summary.gameId,
      revision: summary.revision,
      name: summary.name,
      iconId: summary.iconId,
      iconUrl: summary.iconUrl,
      installState: summary.installState,
      processState: summary.processState,
      saveState: summary.saveState,
      cloudState: summary.cloudState,
      allowedActions: summary.allowedActions,
      primaryAction: summary.primaryAction,
      rulesVersion: summary.rulesVersion,
      programPath: game.programPath,
      roots: clone(game.roots),
      posterId: game.posterUrl ? 'asset-poster-' + game.gameId : null,
      posterUrl: game.posterUrl,
      posterFocus: { x: game.posterFocus.x, y: game.posterFocus.y },
      createdAt: game.createdAt,
      updatedAt: game.updatedAt,
    }
  }

  function findGame(gameId) {
    for (var i = 0; i < state.games.length; i += 1) {
      if (state.games[i].gameId === gameId) return state.games[i]
    }
    return null
  }

  var state = {
    games: (seed.games || []).map(makeRecord),
    storage: seed.storage || {
      state: 'DISCONNECTED',
      provider: null,
      message: '未连接网盘',
      connectedAt: null,
    },
    tasks: [],
    edits: {},
    running: {},
    calls: [],
    savedInputs: [],
    businessErrors: [],
    unexpectedErrors: [],
    failNext: clone(seed.failNext) || {},
    pickOverrides: clone(seed.pickOverrides) || {},
    cancelNextPick: null,
    defaults: {
      program: seed.defaultProgram || { path: 'D:\\GameHubFixtures\\Games\\FogValley\\FogValley.exe' },
      saveDirectory: { path: 'D:\\GameHubFixtures\\SaveData\\FogValley' },
      saveFile: { path: 'D:\\GameHubFixtures\\SaveData\\FogValley\\slot01.sav' },
      poster: { path: 'D:\\GameHubFixtures\\Artwork\\fog-valley-poster.png' },
      posterAlt: { path: 'D:\\GameHubFixtures\\Artwork\\fog-valley-poster-alt.png' },
      icon: { path: 'D:\\GameHubFixtures\\Artwork\\fog-valley-icon.png' },
      iconAlt: { path: 'D:\\GameHubFixtures\\Artwork\\fog-valley-icon-alt.png' },
    },
  }

  function pickFor(purpose) {
    var base = state.defaults[purpose === 'PROGRAM' ? 'program' : purpose === 'SAVE_DIRECTORY' ? 'saveDirectory' : purpose === 'SAVE_FILE' ? 'saveFile' : purpose === 'POSTER' ? 'poster' : 'icon']
    var override = state.pickOverrides[purpose]
    var merged = override ? Object.assign({}, base, override) : Object.assign({}, base)
    return { path: merged.path, fileName: merged.fileName || fileStem(merged.path) }
  }

  function draftExpired() {
    return apiError('DRAFT_EXPIRED', '这次编辑草稿已经失效，请重新打开编辑窗口后再试', 'REOPEN_EDITOR')
  }

  function handleSave(input) {
    var session = state.edits[input.editId]
    if (!session) return draftExpired()
    if ((session.gameId || null) !== (input.gameId || null)) return draftExpired()

    var trimmed = String(input.name == null ? '' : input.name).trim()
    var nameLength = Array.from(trimmed).length
    if (nameLength < 1 || nameLength > 80) {
      return apiError('INVALID_NAME', '游戏名称去掉首尾空白后需要 1～80 个字符', 'EDIT_NAME')
    }

    var existing = input.gameId ? findGame(input.gameId) : null
    if (input.gameId && !existing) return apiError('GAME_NOT_FOUND', '要保存的游戏已不在本机登记中', 'REFRESH_LIBRARY')
    var appearance = input.appearance || {}
    if (existing) {
      if (existing.processState === 'RUNNING') {
        return apiError('GAME_RUNNING', '游戏正在运行，退出游戏后再编辑登记', 'WAIT_OR_EXIT')
      }
      if (existing.revision !== input.expectedRevision || appearance.expectedRevision !== input.expectedRevision) {
        return apiError('REVISION_CONFLICT', '这款游戏的登记已被更新；请重新打开编辑窗口，当前修改尚未保存', 'RELOAD_GAME')
      }
    } else if (input.expectedRevision !== 0 || appearance.expectedRevision !== 0) {
      return apiError('REVISION_CONFLICT', '新游戏的初始修订号必须为 0；请重新打开编辑窗口', 'REOPEN_EDITOR')
    }

    var programPath
    if (input.programSelectionId) {
      var programSelection = session.selections[input.programSelectionId]
      if (!programSelection) return apiError('SELECTION_INVALID', '游戏程序的选择凭据无效或已经失效，请重新选择', 'REPICK')
      if (programSelection.purpose !== 'PROGRAM') return apiError('PROGRAM_SELECTION_INVALID', '所选文件不是通过“选择程序”选定的', 'REPICK')
      programPath = programSelection.path
    } else if (existing) {
      programPath = existing.programPath
    } else {
      return apiError('INVALID_PROGRAM', '首次添加游戏必须选择本机普通 .exe 程序', 'CHOOSE_PROGRAM')
    }
    if (!/\.exe$/i.test(programPath)) return apiError('INVALID_PROGRAM', '请选择普通的 Windows .exe 程序', 'CHOOSE_PROGRAM')

    for (var gi = 0; gi < state.games.length; gi += 1) {
      var other = state.games[gi]
      if (other.gameId === input.gameId) continue
      if (lower(other.programPath) === lower(programPath)) {
        return apiError('PROGRAM_ALREADY_REGISTERED', '这个程序已登记为“' + other.name + '”。无需重复添加，可以直接编辑原记录', 'OPEN_EXISTING_GAME')
      }
    }

    var nextRoots = []
    var rootInputs = input.roots || []
    for (var ri = 0; ri < rootInputs.length; ri += 1) {
      var rootInput = rootInputs[ri]
      if (rootInput.rootId) {
        if (rootInput.selectionId) return apiError('ROOT_INPUT_INVALID', '保留已登记位置时不能再附带新的文件选择凭据', 'REOPEN_EDITOR')
        var oldRoot = existing ? existing.roots.find(function (r) { return r.rootId === rootInput.rootId }) : null
        if (!oldRoot) return apiError('ROOT_UNKNOWN', '提交了不属于这款游戏的存档位置标识', 'REOPEN_EDITOR')
        if (oldRoot.kind !== rootInput.kind) return apiError('ROOT_INPUT_INVALID', '保留的存档位置类型不能变化，请移除后重新选择', 'REOPEN_EDITOR')
        if (nextRoots.some(function (r) { return r.rootId === oldRoot.rootId })) {
          return apiError('ROOT_DUPLICATE', '同一个存档位置被重复提交', 'ADJUST_ROOTS')
        }
        nextRoots.push({ rootId: oldRoot.rootId, kind: oldRoot.kind, path: oldRoot.path })
        continue
      }
      if (!rootInput.selectionId) return apiError('ROOT_SELECTION_REQUIRED', '新增存档位置需要先通过本机文件选择器选定', 'REPICK')
      var rootSelection = session.selections[rootInput.selectionId]
      if (!rootSelection) return apiError('SELECTION_INVALID', '存档位置的选择凭据无效或已经失效，请重新选择', 'REPICK')
      var expectedPurpose = rootInput.kind === 'DIRECTORY' ? 'SAVE_DIRECTORY' : 'SAVE_FILE'
      if (rootSelection.purpose !== expectedPurpose) {
        return apiError('ROOT_SELECTION_INVALID', '选择的文件类型与登记方式不一致，请重新选择目录或文件', 'REPICK')
      }
      if (rootInput.kind === 'DIRECTORY' && isSameOrAncestor(rootSelection.path, programPath)) {
        return apiError('ROOT_MIXED_DIRECTORY', '这个目录包含游戏程序，属于安装或混合目录；请选择该游戏专用的存档子目录', 'CHOOSE_SAVE_SUBDIR')
      }
      if (rootInput.kind === 'FILE' && lower(rootSelection.path) === lower(programPath)) {
        return apiError('ROOT_INVALID', '不能把游戏程序本身登记成存档文件', 'CHOOSE_ANOTHER')
      }
      if (nextRoots.some(function (r) { return lower(r.path) === lower(rootSelection.path) })) {
        return apiError('ROOT_OVERLAP', '本次提交的存档位置之间存在相同或包含关系，不能重叠登记', 'ADJUST_ROOTS')
      }
      nextRoots.push({ rootId: nextId('root'), kind: rootInput.kind, path: rootSelection.path })
    }

    function planArtwork(choice, slot, oldUrl) {
      choice = choice || { mode: 'KEEP', previewId: null }
      if (choice.mode === 'KEEP') return { value: oldUrl }
      if (choice.mode === 'RESET') return { value: null }
      if (choice.mode !== 'REPLACE') return { error: apiError('ARTWORK_PREVIEW_REQUIRED', '保存替换配图前需要先成功预览', 'REPICK') }
      if (!choice.previewId) return { error: apiError('ARTWORK_PREVIEW_REQUIRED', '保存替换配图前需要先成功预览', 'REPICK') }
      var preview = session.previews[choice.previewId]
      if (!preview) return { error: apiError('ARTWORK_PREVIEW_INVALID', '配图预览已失效，请重新选择图片；原配图没有被改动', 'REPICK') }
      if (preview.slot !== slot) return { error: apiError('ARTWORK_SLOT_MISMATCH', '海报和图标不能混用同一个预览凭据', 'REPICK') }
      return { value: preview.dataUrl }
    }

    var posterPlan = planArtwork(appearance.poster, 'POSTER', existing ? existing.posterUrl : null)
    if (posterPlan.error) return posterPlan.error
    var iconPlan = planArtwork(appearance.icon, 'ICON', existing ? existing.iconUrl : null)
    if (iconPlan.error) return iconPlan.error

    var oldSignature = existing
      ? JSON.stringify(existing.roots.map(function (r) { return [r.kind, normalize(r.path)] }))
      : ''
    var newSignature = JSON.stringify(nextRoots.map(function (r) { return [r.kind, normalize(r.path)] }))
    var rulesVersion = existing
      ? oldSignature === newSignature ? existing.rulesVersion : existing.rulesVersion + 1
      : nextRoots.length
        ? 1
        : 0

    var saveState
    if (!nextRoots.length) saveState = 'NOT_CONFIGURED'
    else if (!existing) saveState = 'LOCAL'
    else if (['NOT_CONFIGURED', 'UNKNOWN', 'MISSING'].indexOf(existing.saveState) >= 0) saveState = 'LOCAL'
    else saveState = existing.saveState

    var focusInput = appearance.posterFocus || { x: 0.5, y: 0.5 }
    function clamp(value) {
      return typeof value === 'number' && isFinite(value) ? Math.min(1, Math.max(0, value)) : 0.5
    }

    var stored = {
      gameId: existing ? existing.gameId : nextId('game'),
      revision: existing ? existing.revision + 1 : 1,
      name: trimmed,
      programPath: programPath,
      roots: nextRoots,
      posterUrl: posterPlan.value,
      iconUrl: iconPlan.value,
      posterFocus: { x: clamp(focusInput.x), y: clamp(focusInput.y) },
      createdAt: existing ? existing.createdAt : NOW,
      updatedAt: NOW,
      installState: 'INSTALLED',
      processState: 'STOPPED',
      saveState: saveState,
      cloudState: 'DISCONNECTED',
      rulesVersion: rulesVersion,
    }

    if (existing) {
      state.games[state.games.indexOf(existing)] = stored
    } else {
      state.games.push(stored)
    }
    delete state.edits[input.editId]
    state.savedInputs.push(clone(input))
    return ok({ game: detailOf(stored) })
  }

  function handle(command, input) {
    switch (command) {
      case 'get_bootstrap':
        return ok({ schemaVersion: '1.0', games: state.games.map(summaryOf), storage: clone(state.storage), tasks: clone(state.tasks) })
      case 'list_games':
        return ok({ games: state.games.map(summaryOf) })
      case 'get_game': {
        var game = findGame(input.gameId)
        if (!game) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        return ok({ game: detailOf(game) })
      }
      case 'begin_edit': {
        if (input.gameId && !findGame(input.gameId)) {
          return apiError('GAME_NOT_FOUND', '要编辑的游戏已不在本机登记中', 'REFRESH_LIBRARY')
        }
        var editId = nextId('draft')
        state.edits[editId] = { gameId: input.gameId || null, selections: {}, previews: {} }
        return ok({ editId: editId })
      }
      case 'cancel_edit': {
        var existed = Object.prototype.hasOwnProperty.call(state.edits, input.editId)
        delete state.edits[input.editId]
        return ok({ cancelled: existed })
      }
      case 'pick_local': {
        var pickSession = state.edits[input.editId]
        if (!pickSession) return draftExpired()
        if (state.cancelNextPick === '*' || state.cancelNextPick === input.purpose) {
          state.cancelNextPick = null
          return ok({ selection: null })
        }
        var pick = pickFor(input.purpose)
        var selectionId = nextId('selection')
        var selection = { selectionId: selectionId, path: pick.path, fileName: pick.fileName, purpose: input.purpose }
        pickSession.selections[selectionId] = selection
        return ok({ selection: clone(selection) })
      }
      case 'preview_artwork': {
        var previewSession = state.edits[input.editId]
        if (!previewSession) return draftExpired()
        var picked = previewSession.selections[input.selectionId]
        if (!picked) return apiError('SELECTION_INVALID', '这张配图的选择凭据无效或已经失效，请重新选择', 'REPICK')
        var slot = picked.purpose === 'POSTER' ? 'POSTER' : picked.purpose === 'ICON' ? 'ICON' : null
        if (!slot) return apiError('ARTWORK_SELECTION_INVALID', '当前选中的文件不是配图用途，请重新选择图片', 'REPICK')
        var alt = /alt/i.test(picked.fileName)
        var dataUrl = slot === 'POSTER' ? (alt ? assets.posterAltUrl : assets.posterUrl) : (alt ? assets.iconAltUrl : assets.iconUrl)
        if (!dataUrl) return apiError('ARTWORK_UNSUPPORTED_FORMAT', '这张图片无法解码为受支持的配图格式', 'REPICK')
        var previewId = nextId('preview')
        var preview = {
          previewId: previewId,
          slot: slot,
          dataUrl: dataUrl,
          width: slot === 'POSTER' ? 1280 : 256,
          height: slot === 'POSTER' ? 720 : 256,
          fileName: picked.fileName,
          byteLength: Math.round(dataUrl.length * 0.75),
        }
        Object.keys(previewSession.previews).forEach(function (key) {
          if (previewSession.previews[key].slot === slot) delete previewSession.previews[key]
        })
        previewSession.previews[previewId] = preview
        return ok(clone(preview))
      }
      case 'save_game':
        return handleSave(input)
      case 'unlink_game': {
        var unlinkIndex = state.games.findIndex(function (g) { return g.gameId === input.gameId })
        if (unlinkIndex < 0) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        if (state.games[unlinkIndex].processState === 'RUNNING') {
          return apiError('GAME_RUNNING', '游戏正在运行，退出后才能把登记移出列表', 'WAIT_OR_EXIT')
        }
        state.games.splice(unlinkIndex, 1)
        Object.keys(state.edits).forEach(function (key) {
          if (state.edits[key].gameId === input.gameId) delete state.edits[key]
        })
        return ok({ gameId: input.gameId, unlinked: true })
      }
      case 'launch_game': {
        var launchGame = findGame(input.gameId)
        if (!launchGame) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        if (launchGame.processState === 'RUNNING') return apiError('GAME_RUNNING', '游戏已经在运行中', 'WAIT_OR_EXIT')
        if (launchGame.installState === 'MISSING') return apiError('GAME_MISSING', '找不到已登记的游戏程序，请重新关联本机程序', 'RELINK_PROGRAM')
        launchGame.processState = 'RUNNING'
        state.running[launchGame.gameId] = true
        return ok({ gameId: launchGame.gameId, launched: true, pid: 4242, processState: 'RUNNING' })
      }
      case 'open_location': {
        var locationGame = findGame(input.gameId)
        if (!locationGame) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        return ok({ opened: true })
      }
      default:
        return null
    }
  }

  async function invoke(command, args) {
    var argKeys = args && typeof args === 'object' ? Object.keys(args) : []
    var input = args && typeof args === 'object' ? args.input : undefined
    var callRecord = { command: command, argKeys: argKeys, input: clone(input) }
    state.calls.push(callRecord)

    if (argKeys.length !== 1 || argKeys[0] !== 'input') {
      var argumentError = new Error('mock IPC contract violation: expected exactly { input } for ' + command + ', got ' + JSON.stringify(argKeys))
      state.unexpectedErrors.push(String(argumentError))
      throw argumentError
    }

    // one-shot injected business failure (for error-path tests)
    if (state.failNext[command]) {
      var injected = state.failNext[command]
      delete state.failNext[command]
      var injectedError = apiError(injected.code || 'INJECTED_FAILURE', injected.message || '注入的业务失败', injected.next || 'RETRY')
      state.businessErrors.push({ command: command, code: injectedError.error.code, message: injectedError.error.message })
      return injectedError
    }

    var response
    try {
      response = handle(command, input)
    } catch (cause) {
      state.unexpectedErrors.push(String(cause && cause.stack ? cause.stack : cause))
      throw cause
    }
    if (response === null) {
      var unknown = new Error('mock IPC has no handler for command: ' + command)
      state.unexpectedErrors.push(String(unknown))
      throw unknown
    }
    if (response && response.ok === false) {
      state.businessErrors.push({ command: command, code: response.error.code, message: response.error.message })
    }
    return response
  }

  window.__TAURI_INTERNALS__ = { invoke: invoke, metadata: { currentWebview: { label: 'main', windowLabel: 'main' } } }

  window.__GAMEHUB_MOCK__ = {
    version: 1,
    /** Read-only-ish state helper for assertions (data URLs are redacted). */
    snapshot: function () {
      return clone({
        games: state.games.map(function (g) {
          var copy = Object.assign({}, g)
          copy.posterUrl = g.posterUrl ? '[data-url:' + g.posterUrl.length + ']' : null
          copy.iconUrl = g.iconUrl ? '[data-url:' + g.iconUrl.length + ']' : null
          return copy
        }),
        storage: state.storage,
        tasks: state.tasks,
        calls: state.calls,
        savedInputs: state.savedInputs,
        businessErrors: state.businessErrors,
        unexpectedErrors: state.unexpectedErrors,
        edits: Object.keys(state.edits),
        running: Object.keys(state.running),
      })
    },
    /** Shape of the last artwork previews currently held by a draft, without data URLs. */
    draftPreviews: function () {
      var result = {}
      Object.keys(state.edits).forEach(function (editId) {
        var previews = state.edits[editId].previews
        result[editId] = Object.keys(previews).map(function (id) {
          return { previewId: id, slot: previews[id].slot, fileName: previews[id].fileName }
        })
      })
      return result
    },
    setPick: function (purpose, pick) {
      state.pickOverrides[purpose] = { path: pick.path, fileName: pick.fileName || fileStem(pick.path) }
    },
    clearPicks: function () {
      state.pickOverrides = {}
    },
    cancelNextPick: function (purpose) {
      state.cancelNextPick = purpose || '*'
    },
    failNext: function (command, error) {
      state.failNext[command] = error || {}
    },
    finishProcess: function (gameId) {
      var g = findGame(gameId)
      if (g) g.processState = 'STOPPED'
      delete state.running[gameId]
    },
    randomUUID: function () {
      return nextId('uuid')
    },
  }
}
