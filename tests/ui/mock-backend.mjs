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

  function apiError(code, message, next, taskId) {
    return { ok: false, error: { code: code, message: message, next: next, taskId: taskId || null } }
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

  function repeat(character, count) {
    return new Array(count + 1).join(character)
  }

  function sameStringSet(left, right) {
    var a = (left || []).slice().sort()
    var b = (right || []).slice().sort()
    if (a.length !== b.length) return false
    for (var i = 0; i < a.length; i += 1) {
      if (a[i] !== b[i]) return false
    }
    return true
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
    var primaryAsAction = primary === 'LAUNCH' ? 'LAUNCH' : primary === 'LAUNCH_ONLY' ? 'LAUNCH_ONLY' : primary
    var allowed = [primaryAsAction].concat(EXTRA_ACTIONS)
    // 本地动作不依赖网盘（与 Rust compute_policy 相同）。OFFLOAD 仍不出现：
    // 这个替身从未连接真实网盘，也不返回任何云端快照。
    if (game.saveState === 'LOCAL' || game.saveState === 'NEW_GAME') {
      allowed.push('BACKUP', 'CLEAR_LOCAL')
    }
    if ((state.snapshots[game.gameId] || []).length > 0) allowed.push('RESTORE')
    if (
      (state.recovery[game.gameId] || []).some(function (item) { return item.status === 'AVAILABLE' }) &&
      (game.saveState === 'LOCAL' || game.saveState === 'NEW_GAME')
    ) {
      allowed.push('UNDO_CLEAR')
    }
    var deduped = []
    allowed.forEach(function (action) {
      if (deduped.indexOf(action) < 0) deduped.push(action)
    })
    return { primaryAction: primary, allowedActions: deduped }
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

  var seededTasks = (seed.tasks || []).map(function (task, index) {
    return {
      taskId: task.taskId || 'task-seed-' + (index + 1),
      requestId: task.requestId || 'request-seed-' + (index + 1),
      gameId: task.gameId || 'game-seed-1',
      bindingId: null,
      snapshotId: task.snapshotId || null,
      action: task.action || 'BACKUP',
      state: task.state || 'CHECKING',
      seq: task.seq != null ? task.seq : 1,
      progress: task.progress || null,
      error: task.error || null,
      result: task.result || null,
    }
  })

  var state = {
    games: (seed.games || []).map(makeRecord),
    storage: seed.storage || {
      state: 'DISCONNECTED',
      provider: null,
      message: '未连接网盘',
      connectedAt: null,
    },
    tasks: seededTasks,
    snapshots: {},
    recovery: {},
    plans: {},
    requests: {},
    taskPlans: {},
    eventListeners: [],
    callbacks: {},
    callbackSeq: 0,
    actionOutcomes: clone(seed.actionOutcomes) || {},
    taskFailures: clone(seed.taskFailures) || {},
    taskStepMs: seed.taskStepMs != null ? seed.taskStepMs : 40,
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

  ;(seed.snapshots || []).forEach(function (snapshot, index) {
    var owner = findGame(snapshot.gameId)
    var entry = {
      snapshotId: snapshot.snapshotId || 'snap-seed-' + (index + 1),
      gameId: snapshot.gameId,
      gameName: snapshot.gameName || (owner ? owner.name : '未命名游戏'),
      createdAt: snapshot.createdAt || NOW,
      parentId: snapshot.parentId || null,
      fileCount: snapshot.fileCount != null ? snapshot.fileCount : 4,
      totalBytes: snapshot.totalBytes != null ? snapshot.totalBytes : 8192,
      manifestSha256: snapshot.manifestSha256 || repeat('a', 64),
      archiveSha256: snapshot.archiveSha256 || repeat('b', 64),
      source: 'LOCAL',
    }
    if (!state.snapshots[entry.gameId]) state.snapshots[entry.gameId] = []
    state.snapshots[entry.gameId].push(entry)
  })

  ;(seed.recoveryItems || seed.recovery || []).forEach(function (item, index) {
    var entry = {
      recoveryId: item.recoveryId || 'ghrec-seed-' + (index + 1),
      gameId: item.gameId,
      taskId: item.taskId || null,
      createdAt: item.createdAt || NOW,
      totalBytes: item.totalBytes != null ? item.totalBytes : 4096,
      fileCount: item.fileCount != null ? item.fileCount : 3,
      status: item.status || 'AVAILABLE',
    }
    if (!state.recovery[entry.gameId]) state.recovery[entry.gameId] = []
    state.recovery[entry.gameId].push(entry)
  })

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

  // ---------------------------------------------------------------------------
  // Local save actions, plans, tasks and taskChanged events (test stand-in only)
  // ---------------------------------------------------------------------------

  function findTask(taskId) {
    for (var ti = 0; ti < state.tasks.length; ti += 1) {
      if (state.tasks[ti].taskId === taskId) return state.tasks[ti]
    }
    return null
  }

  function findActiveTask() {
    for (var ai = 0; ai < state.tasks.length; ai += 1) {
      if (state.tasks[ai].state !== 'FINISHED') return state.tasks[ai]
    }
    return null
  }

  function findSnapshot(gameId, snapshotId) {
    var list = state.snapshots[gameId] || []
    for (var si = 0; si < list.length; si += 1) {
      if (list[si].snapshotId === snapshotId) return list[si]
    }
    return null
  }

  function mockStats(game) {
    var roots = game.roots || []
    return {
      fileCount: game.mockFileCount != null ? game.mockFileCount : roots.length ? roots.length + 1 : 0,
      totalBytes: game.mockTotalBytes != null ? game.mockTotalBytes : roots.length ? roots.length * 4096 : 0,
    }
  }

  function hashOf(character) {
    return repeat(character, 64)
  }

  /** Deterministic restore diff: one CREATE, one REPLACE, one DELETE, two unchanged files. */
  function makeRestorePreview(game, snapshot) {
    var root = game.roots[0] || { rootId: 'root-seed-1', kind: 'DIRECTORY', path: 'D:\\GameHubFixtures\\SaveData\\' + game.name }
    var base = String(root.path || '').replace(/[\\/]+$/, '')
    var separator = base.indexOf('/') >= 0 && base.indexOf('\\') < 0 ? '/' : '\\'
    function target(name) {
      return base + separator + name
    }
    return {
      snapshotId: snapshot.snapshotId,
      manifestSha256: snapshot.manifestSha256,
      defaultStrategy: 'MERGE',
      targets: [{ rootId: root.rootId, path: root.path, directoryStrategy: 'MERGE' }],
      items: [
        {
          index: 0,
          rootId: root.rootId,
          path: 'new-progress.sav',
          archivePath: 'new-progress.sav',
          action: 'CREATE',
          target: target('new-progress.sav'),
          staged: 'mock-staging/new-progress.sav',
          snapshotSize: 1024,
          snapshotSha256: hashOf('c'),
          currentSize: null,
          currentSha256: null,
        },
        {
          index: 1,
          rootId: root.rootId,
          path: 'slot01.sav',
          archivePath: 'slot01.sav',
          action: 'REPLACE',
          target: target('slot01.sav'),
          staged: 'mock-staging/slot01.sav',
          snapshotSize: 2048,
          snapshotSha256: hashOf('d'),
          currentSize: 1024,
          currentSha256: hashOf('e'),
        },
        {
          index: 2,
          rootId: root.rootId,
          path: 'old-cache.tmp',
          archivePath: 'old-cache.tmp',
          action: 'DELETE',
          target: target('old-cache.tmp'),
          staged: null,
          snapshotSize: null,
          snapshotSha256: null,
          currentSize: 512,
          currentSha256: hashOf('f'),
        },
      ],
      unchangedFiles: 2,
      unchangedBytes: 2048,
      createFiles: 1,
      replaceFiles: 1,
      deleteFiles: 1,
      restoreBytes: 3072,
      deleteBytes: 512,
    }
  }

  function createPlan(game, action, snapshotId, options, confirmations, message, extra) {
    var planId = nextId('plan')
    var plan = {
      planId: planId,
      gameId: game.gameId,
      action: action,
      bindingId: null,
      snapshotId: snapshotId || null,
      options: clone(options || {}),
      optionsDigest: 'options-digest-' + planId,
      requestFingerprint: 'request-fingerprint-' + planId,
      targetFingerprint: 'target-fingerprint-' + planId,
      requiredConfirmations: (confirmations || []).slice(),
      allowedCleanup: [],
      createdAt: NOW,
      expiresAt: '2099-12-31T23:59:59+08:00',
    }
    var view = Object.assign({}, plan, {
      message: message,
      restorePreview: extra && extra.restorePreview ? clone(extra.restorePreview) : null,
      snapshot: extra && extra.snapshot ? clone(extra.snapshot) : null,
      recovery: extra && extra.recovery ? clone(extra.recovery) : null,
    })
    state.plans[planId] = { view: clone(view), taskId: null }
    return clone(view)
  }

  function disabledActionError(action) {
    if (action === 'OFFLOAD') {
      return apiError(
        'CLOUD_NOT_CONNECTED',
        'OFFLOAD 需要真实网盘连接并完成独立回读校验；当前没有已连接的可信网盘，未创建计划、未删除任何文件。可先使用本地 BACKUP。',
        'CONNECT_STORAGE',
      )
    }
    return apiError(
      'UNINSTALL_NOT_AUTHORIZED',
      '真实卸载与残留清理尚未启用且未获得单独授权；没有调用卸载器，也没有删除任何文件。请使用 Windows 卸载入口或只读卸载计划。',
      'OPEN_UNINSTALLER',
    )
  }

  function localProgressError(game, operation) {
    if (game.saveState === 'OFFLOADED' || game.saveState === 'MISSING') {
      return apiError(
        'SAVE_OFFLOADED',
        '本地进度状态为仅云端/缺失，不能直接' + operation + '；请先恢复或重新核对本地存档',
        'RESTORE_FROM_CLOUD',
      )
    }
    if (game.saveState === 'UNKNOWN') {
      return apiError('SAVE_STATE_UNKNOWN', '本地进度状态尚未核对，不能直接' + operation + '；请先检查存档位置', 'CHECK_PATH')
    }
    if (game.saveState === 'NOT_CONFIGURED' || !game.roots.length) {
      return apiError('SAVE_NOT_CONFIGURED', '尚未登记这个游戏的存档位置，无法进行本地存档操作', 'EDIT_GAME')
    }
    return null
  }

  function emitToWindow(eventName, payload) {
    state.eventListeners.slice().forEach(function (listener) {
      if (listener.event !== eventName) return
      var handler = state.callbacks[listener.handler]
      if (typeof handler !== 'function') return
      setTimeout(function () {
        // 监听可能在定时器触发前被取消（组件卸载）。
        if (typeof state.callbacks[listener.handler] !== 'function') return
        state.callbacks[listener.handler]({ event: eventName, id: listener.handler, payload: clone(payload) })
      }, 0)
    })
  }

  function taskEvent(task) {
    var event = clone(task)
    event.recoverableErrorCode = task.state === 'FINISHED' ? null : task.error ? task.error.code : null
    return event
  }

  function emitTask(task) {
    emitToWindow('taskChanged', taskEvent(task))
  }

  function emptyResult() {
    return {
      completedSteps: [],
      retainedItems: [],
      failedItems: [],
      removedBytes: 0,
      restoredFiles: 0,
      launchState: '',
    }
  }

  function scheduleTask(task) {
    var stepMs = state.taskStepMs
    setTimeout(function () {
      if (task.state !== 'ACCEPTED') return
      task.state = 'RUNNING'
      task.seq += 1
      emitTask(task)
      setTimeout(function () {
        finishMockTask(task)
      }, stepMs * 4)
    }, stepMs)
  }

  function finishMockTask(task) {
    if (task.state === 'FINISHED') return
    var game = findGame(task.gameId)
    var planEntry = state.taskPlans[task.taskId] || null
    var plan = planEntry ? planEntry.view : null
    var action = task.action
    var result = emptyResult()
    var error = null
    var failure = state.taskFailures[action]
    if (failure) {
      delete state.taskFailures[action]
      error = {
        code: failure.code || 'TASK_FAILED',
        message: failure.message || '任务执行失败',
        next: failure.next || 'RETRY',
        taskId: task.taskId,
      }
      result.failedItems = [action]
    } else if (action === 'BACKUP' && game) {
      var stats = mockStats(game)
      var snapshotId = plan && plan.options && plan.options.snapshotId ? plan.options.snapshotId : nextId('snap')
      var created = {
        snapshotId: snapshotId,
        gameId: game.gameId,
        gameName: game.name,
        createdAt: NOW,
        parentId: null,
        fileCount: stats.fileCount,
        totalBytes: stats.totalBytes,
        manifestSha256: hashOf('1'),
        archiveSha256: hashOf('2'),
        source: 'LOCAL',
      }
      if (!state.snapshots[game.gameId]) state.snapshots[game.gameId] = []
      state.snapshots[game.gameId].unshift(created)
      if (game.saveState === 'NEW_GAME') game.saveState = 'LOCAL'
      result.completedSteps = ['backup-snapshot-1']
      result.retainedItems = [snapshotId]
    } else if ((action === 'RESTORE' || action === 'RESTORE_AND_LAUNCH') && game) {
      var preview = plan && plan.restorePreview ? plan.restorePreview : null
      game.restoreCount = (game.restoreCount || 0) + 1
      game.saveState = 'LOCAL'
      result.completedSteps = ['restore-files-1']
      result.restoredFiles = preview ? preview.createFiles + preview.replaceFiles : 1
      if (action === 'RESTORE_AND_LAUNCH') {
        if (state.actionOutcomes[action] === 'LAUNCH_FAILED') {
          error = {
            code: 'LAUNCH_FAILED',
            message:
              '存档进度已恢复（local），但游戏未启动（模拟启动失败）；不会再次恢复存档，仅可重试启动：调用 launchGame',
            next: 'RETRY_LAUNCH_ONLY',
            taskId: task.taskId,
          }
          result.failedItems = ['LAUNCH']
          result.launchState = 'NOT_LAUNCHED'
        } else {
          result.completedSteps.push('launch-game-1')
          result.launchState = 'LAUNCHED'
          game.processState = 'RUNNING'
          state.running[game.gameId] = true
        }
      }
    } else if (action === 'CLEAR_LOCAL' && game) {
      var clearStats = mockStats(game)
      var recoveryId = nextId('ghrec')
      var recoveryItem = {
        recoveryId: recoveryId,
        gameId: game.gameId,
        taskId: task.taskId,
        createdAt: NOW,
        totalBytes: clearStats.totalBytes,
        fileCount: clearStats.fileCount,
        status: 'AVAILABLE',
      }
      if (!state.recovery[game.gameId]) state.recovery[game.gameId] = []
      state.recovery[game.gameId].unshift(recoveryItem)
      game.saveState = 'NEW_GAME'
      result.completedSteps = ['clear-local-files-1']
      result.retainedItems = [recoveryId]
      result.removedBytes = clearStats.totalBytes
    } else if (action === 'UNDO_CLEAR' && game) {
      var undoRecoveryId = plan && plan.options && plan.options.recoveryId ? plan.options.recoveryId : null
      var undoItem = null
      ;(state.recovery[game.gameId] || []).forEach(function (item) {
        if (item.recoveryId === undoRecoveryId) undoItem = item
      })
      if (undoItem) undoItem.status = 'UNDONE'
      game.saveState = 'LOCAL'
      result.completedSteps = ['undo-clear-restore-1']
      result.restoredFiles = undoItem ? undoItem.fileCount : 0
      if (undoItem) result.retainedItems = [undoItem.recoveryId]
    } else {
      error = {
        code: 'TASK_FAILED',
        message: '替身没有该动作的执行结果：' + action,
        next: 'REVIEW_RESULT',
        taskId: task.taskId,
      }
      result.failedItems = [action]
    }
    task.state = 'FINISHED'
    task.seq += 1
    task.error = error
    task.result = result
    task.progress = null
    emitTask(task)
  }

  function handlePlanAction(input) {
    var game = findGame(input.gameId)
    if (!game) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
    var action = String(input.action || '').toUpperCase()
    if (action === 'OFFLOAD' || action === 'UNINSTALL') return disabledActionError(action)
    if (['BACKUP', 'RESTORE', 'RESTORE_AND_LAUNCH', 'CLEAR_LOCAL', 'UNDO_CLEAR'].indexOf(action) < 0) {
      return apiError('INVALID_JOB_INPUT', '不支持的动作：' + input.action, 'FIX_INPUT')
    }
    if (game.processState === 'RUNNING') {
      return apiError('GAME_RUNNING', '游戏正在运行，退出游戏后才能开始存档动作', 'WAIT_OR_EXIT')
    }
    var active = findActiveTask()
    if (active) {
      return apiError(
        'TASK_BUSY',
        '已有未完成任务 ' + active.taskId + '，请等待它结束（首版同一时间只执行一个重任务）',
        'WAIT_OR_VIEW_TASK',
        active.taskId,
      )
    }
    var options = input.options && typeof input.options === 'object' ? input.options : {}

    if (action === 'BACKUP') {
      var blocked = localProgressError(game, '备份本地存档')
      if (blocked) return blocked
      var backupStats = mockStats(game)
      var proposedSnapshotId = nextId('snap')
      return ok(
        createPlan(
          game,
          'BACKUP',
          null,
          { snapshotId: proposedSnapshotId, localOnly: true, rootsDigest: 'roots-' + game.gameId },
          [],
          '将把当前 ' +
            backupStats.fileCount +
            ' 个存档文件（' +
            backupStats.totalBytes +
            ' 字节）打包为本机受管快照（本地快照，不上传云端）；确认后开始',
          null,
        ),
      )
    }

    if (action === 'RESTORE' || action === 'RESTORE_AND_LAUNCH') {
      var snapshotId = input.snapshotId != null ? String(input.snapshotId).trim() : ''
      if (!snapshotId) return apiError('SNAPSHOT_REQUIRED', '从本地快照恢复需要先选择一个 snapshotId', 'CHOOSE_SNAPSHOT')
      var snapshot = findSnapshot(game.gameId, snapshotId)
      if (!snapshot) return apiError('SNAPSHOT_NOT_FOUND', '找不到所选本地快照，请刷新本地存档列表后重新选择', 'REFRESH_SNAPSHOTS')
      if (!game.roots.length) {
        return apiError('SAVE_NOT_CONFIGURED', '尚未登记这个游戏的存档位置，无法进行本地存档操作', 'EDIT_GAME')
      }
      if (action === 'RESTORE_AND_LAUNCH' && game.installState === 'MISSING') {
        return apiError(
          'GAME_MISSING',
          '找不到可启动的已登记程序，无法生成“恢复并启动”计划；可以先只做 RESTORE，或重新关联程序',
          'RELINK_PROGRAM',
        )
      }
      var preview = makeRestorePreview(game, snapshot)
      var previewId = nextId('preview')
      var restoreMessage =
        '差异预览已生成：新建 ' +
        preview.createFiles +
        '、替换 ' +
        preview.replaceFiles +
        '、只删除 ' +
        preview.deleteFiles +
        ' 个快照外文件（本次不删除其它文件），' +
        preview.unchangedFiles +
        ' 个文件相同；确认后才写入本地存档'
      return ok(
        createPlan(
          game,
          action,
          snapshotId,
          { previewId: previewId, previewDigest: 'preview-digest-' + previewId },
          ['REPLACE_LOCAL'],
          restoreMessage,
          { restorePreview: preview, snapshot: snapshot },
        ),
      )
    }

    if (action === 'CLEAR_LOCAL') {
      var clearBlocked = localProgressError(game, '清空本地存档')
      if (clearBlocked) return clearBlocked
      var clearStats = mockStats(game)
      return ok(
        createPlan(
          game,
          'CLEAR_LOCAL',
          null,
          { rootsDigest: 'roots-' + game.gameId },
          ['CLEAR_LOCAL'],
          '将先把 ' +
            clearStats.fileCount +
            ' 个文件（' +
            clearStats.totalBytes +
            ' 字节）备份到本机可撤销恢复区并校验，然后才清空登记存档；确认后开始',
          null,
        ),
      )
    }

    var undoBlocked = localProgressError(game, '撤销清空')
    if (undoBlocked) return undoBlocked
    var recoveryId = options.recoveryId != null ? String(options.recoveryId).trim() : ''
    if (!recoveryId) {
      return apiError('RECOVERY_ID_REQUIRED', '撤销清空需要提供 options.recoveryId（来自 listRecoveryItems）', 'LIST_RECOVERY')
    }
    var recoveryItem = null
    ;(state.recovery[game.gameId] || []).forEach(function (item) {
      if (item.recoveryId === recoveryId) recoveryItem = item
    })
    if (!recoveryItem) return apiError('RECOVERY_NOT_FOUND', '找不到可撤销的清空恢复项，请刷新列表', 'LIST_RECOVERY')
    if (recoveryItem.status !== 'AVAILABLE') {
      return apiError('RECOVERY_ALREADY_USED', '这条清空恢复项已经撤销过，不能再次使用', 'REFRESH_RECOVERY')
    }
    return ok(
      createPlan(
        game,
        'UNDO_CLEAR',
        null,
        { recoveryId: recoveryId },
        [],
        '将用清空前的恢复包恢复 ' +
          recoveryItem.fileCount +
          ' 个文件（' +
          recoveryItem.totalBytes +
          ' 字节），并把本地进度状态写回 LOCAL；确认后开始',
        { recovery: recoveryItem },
      ),
    )
  }

  function handleStartAction(input) {
    if (!input || typeof input !== 'object') return apiError('INVALID_JOB_INPUT', 'start_action 缺少输入', 'FIX_INPUT')
    var entry = state.plans[input.planId]
    if (!entry) return apiError('PLAN_NOT_FOUND', '计划 ' + input.planId + ' 不存在，请重新预检', 'REPLAN')
    var plan = entry.view
    if (plan.action === 'OFFLOAD' || plan.action === 'UNINSTALL') return disabledActionError(plan.action)
    var requestId = String(input.requestId || '')
    if (!requestId) return apiError('INVALID_JOB_INPUT', 'requestId 不能为空', 'FIX_INPUT')
    var existingRequest = state.requests[requestId]
    if (existingRequest) {
      if (existingRequest.planId !== plan.planId) {
        return apiError(
          'REQUEST_CONFLICT',
          'requestId ' +
            requestId +
            ' 已用于另一组参数（原计划 ' +
            existingRequest.planId +
            '）；改参必须使用新的 requestId',
          'NEW_REQUEST_ID',
          existingRequest.taskId,
        )
      }
      var replayTask = findTask(existingRequest.taskId)
      return ok({
        task: clone(replayTask),
        requestId: requestId,
        originalRequestId: replayTask.requestId,
        created: false,
      })
    }
    var given = Array.isArray(input.confirmations) ? input.confirmations : []
    if (!sameStringSet(plan.requiredConfirmations, given)) {
      return apiError(
        'CONFIRMATIONS_MISMATCH',
        '确认项与计划不一致（需要 ' + (plan.requiredConfirmations.join('、') || '（无）') + '）；请按当前预检重新确认',
        'RECONFIRM',
      )
    }
    if (entry.taskId) {
      var samePlanTask = findTask(entry.taskId)
      state.requests[requestId] = { planId: plan.planId, taskId: samePlanTask.taskId }
      return ok({
        task: clone(samePlanTask),
        requestId: requestId,
        originalRequestId: samePlanTask.requestId,
        created: false,
      })
    }
    var active = findActiveTask()
    if (active) {
      return apiError(
        'TASK_BUSY',
        '已有未完成任务 ' + active.taskId + '，请等待它结束（首版同一时间只执行一个重任务）',
        'WAIT_OR_VIEW_TASK',
        active.taskId,
      )
    }
    var game = findGame(plan.gameId)
    if (!game) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
    if (game.processState === 'RUNNING') {
      return apiError('GAME_RUNNING', '游戏正在运行，退出游戏后才能开始这个动作', 'WAIT_OR_EXIT')
    }
    var task = {
      taskId: nextId('task'),
      requestId: requestId,
      gameId: plan.gameId,
      bindingId: null,
      snapshotId: plan.snapshotId || null,
      action: plan.action,
      state: 'ACCEPTED',
      seq: 1,
      progress: null,
      error: null,
      result: null,
    }
    state.tasks.push(task)
    state.requests[requestId] = { planId: plan.planId, taskId: task.taskId }
    entry.taskId = task.taskId
    state.taskPlans[task.taskId] = entry
    emitTask(task)
    scheduleTask(task)
    return ok({ task: clone(task), requestId: requestId, originalRequestId: requestId, created: true })
  }

  function finishResumedTask(task) {
    if (task.state === 'FINISHED') return
    var result = emptyResult()
    var stepByAction = {
      BACKUP: 'backup-snapshot-1',
      RESTORE: 'restore-files-1',
      RESTORE_AND_LAUNCH: 'restore-files-1',
      CLEAR_LOCAL: 'clear-local-files-1',
      UNDO_CLEAR: 'undo-clear-restore-1',
      OFFLOAD: 'offload-1',
      UNINSTALL: 'uninstall-1',
    }
    result.completedSteps = [stepByAction[task.action] || String(task.action).toLowerCase() + '-resumed']
    if (task.action === 'RESTORE_AND_LAUNCH') {
      result.completedSteps.push('launch-game-1')
      result.launchState = 'LAUNCHED'
      var resumedGame = findGame(task.gameId)
      if (resumedGame) {
        resumedGame.processState = 'RUNNING'
        state.running[resumedGame.gameId] = true
      }
    }
    task.state = 'FINISHED'
    task.seq += 1
    task.error = null
    task.result = result
    task.progress = null
    emitTask(task)
  }

  function handleResumeTask(input) {
    var task = findTask(input.taskId)
    if (!task) return apiError('TASK_NOT_FOUND', '找不到任务 ' + input.taskId + '，请刷新任务列表', 'REFRESH')
    if (task.state === 'FINISHED') {
      return apiError('TASK_STATE_CONFLICT', '任务已经结束，无需恢复核对', 'REFRESH', task.taskId)
    }
    if (task.state !== 'CHECKING' && task.state !== 'WAITING_USER') {
      return apiError(
        'TASK_STATE_CONFLICT',
        '任务仍在执行中，无需恢复核对；请等待任务事件',
        'WAIT_OR_VIEW_TASK',
        task.taskId,
      )
    }
    var accepted = clone(task)
    setTimeout(function () {
      if (task.state === 'FINISHED') return
      task.state = 'RUNNING'
      task.seq += 1
      task.error = null
      emitTask(task)
      setTimeout(function () {
        finishResumedTask(task)
      }, state.taskStepMs * 4)
    }, 0)
    return ok(accepted)
  }

  function handleCancelTask(input) {
    var task = findTask(input.taskId)
    if (!task) return apiError('TASK_NOT_FOUND', '找不到任务 ' + input.taskId + '，请刷新任务列表', 'REFRESH')
    if (task.state === 'FINISHED') {
      return apiError('TASK_STATE_CONFLICT', '任务已经完成，不能再取消', 'REFRESH', task.taskId)
    }
    if (task.state !== 'CHECKING') {
      var cannotMessage =
        task.state === 'WAITING_USER'
          ? '任务有待回滚内容或已完成但未写回的本地状态，不能取消；请先用 resumeTask 核对完成'
          : '任务正在执行（可能已有步骤在写入文件），不能安全取消；请等待步骤结果'
      return apiError('TASK_CANNOT_CANCEL', cannotMessage, 'WAIT_OR_VIEW_TASK', task.taskId)
    }
    task.state = 'FINISHED'
    task.seq += 1
    task.progress = null
    task.error = { code: 'TASK_CANCELLED', message: '任务已取消', next: 'REVIEW_RESULT', taskId: task.taskId }
    task.result = emptyResult()
    emitTask(task)
    return ok(clone(task))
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
      case 'get_task': {
        var singleTask = findTask(input.taskId)
        if (!singleTask) return apiError('TASK_NOT_FOUND', '找不到任务 ' + input.taskId + '，请刷新任务列表', 'REFRESH')
        return ok(clone(singleTask))
      }
      case 'get_request': {
        var requestRecord = state.requests[input.requestId]
        if (!requestRecord) {
          return apiError('REQUEST_NOT_FOUND', '找不到请求 ' + input.requestId + '，请重新查询任务', 'REFRESH')
        }
        var requestTask = findTask(requestRecord.taskId)
        var requestPlan = state.plans[requestRecord.planId]
        return ok({
          requestId: input.requestId,
          planId: requestRecord.planId,
          taskId: requestRecord.taskId,
          originalRequestId: requestTask ? requestTask.requestId : input.requestId,
          fingerprint: requestPlan ? requestPlan.view.requestFingerprint : '',
          gameId: requestTask ? requestTask.gameId : '',
          action: requestTask ? requestTask.action : '',
          bindingId: null,
          snapshotId: requestTask ? requestTask.snapshotId : null,
          options: requestPlan ? clone(requestPlan.view.options) : {},
          acceptedAt: NOW,
        })
      }
      case 'plan_action':
        return handlePlanAction(input)
      case 'start_action':
        return handleStartAction(input)
      case 'resume_task':
        return handleResumeTask(input)
      case 'cancel_task':
        return handleCancelTask(input)
      case 'list_snapshots': {
        var snapshotOwner = findGame(input.gameId)
        if (!snapshotOwner) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        var snapshotList = (state.snapshots[snapshotOwner.gameId] || []).slice().sort(function (left, right) {
          return new Date(right.createdAt).getTime() - new Date(left.createdAt).getTime()
        })
        return ok({ snapshots: clone(snapshotList) })
      }
      case 'list_recovery_items': {
        var recoveryOwner = findGame(input.gameId)
        if (!recoveryOwner) return apiError('GAME_NOT_FOUND', '这款游戏已不在本机登记中', 'REFRESH_LIBRARY')
        var recoveryList = (state.recovery[recoveryOwner.gameId] || []).filter(function (item) {
          return input.includeUndone || item.status === 'AVAILABLE'
        })
        return ok({ items: clone(recoveryList) })
      }
      default:
        return null
    }
  }

  async function invoke(command, args) {
    // @tauri-apps/api/event 的 listen() 走 plugin:event|listen；它不是业务命令，
    // 不入 state.calls（业务命令仍严格断言只有一个 { input } 入参）。
    if (command === 'plugin:event|listen') {
      state.eventListeners.push({ event: args.event, handler: args.handler })
      return args.handler
    }
    if (command === 'plugin:event|unlisten') {
      state.eventListeners = state.eventListeners.filter(function (listener) {
        return !(listener.event === args.event && listener.handler === args.eventId)
      })
      return null
    }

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

  function registerCallback(callback, once) {
    state.callbackSeq += 1
    var id = 3000 + state.callbackSeq
    state.callbacks[id] = function (data) {
      if (once) delete state.callbacks[id]
      if (typeof callback === 'function') return callback(data)
    }
    return id
  }

  window.__TAURI_INTERNALS__ = {
    invoke: invoke,
    transformCallback: registerCallback,
    unregisterCallback: function (id) {
      delete state.callbacks[id]
    },
    callbacks: state.callbacks,
    metadata: { currentWebview: { label: 'main', windowLabel: 'main' } },
  }
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: function (event, id) {
      delete state.callbacks[id]
      state.eventListeners = state.eventListeners.filter(function (listener) {
        return !(listener.event === event && listener.handler === id)
      })
    },
  }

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
        snapshots: state.snapshots,
        recoveryItems: state.recovery,
        eventListeners: state.eventListeners.length,
        planCount: Object.keys(state.plans).length,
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
    /** Persistent outcome override, e.g. setActionOutcome('RESTORE_AND_LAUNCH', 'LAUNCH_FAILED'). */
    setActionOutcome: function (action, outcome) {
      if (outcome === undefined || outcome === null) delete state.actionOutcomes[action]
      else state.actionOutcomes[action] = outcome
    },
    /** One-shot task failure for the next task with this action. */
    failTask: function (action, error) {
      state.taskFailures[action] = clone(error) || {}
    },
    setTaskStepMs: function (ms) {
      state.taskStepMs = ms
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
