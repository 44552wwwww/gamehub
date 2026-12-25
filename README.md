# GameHub

Windows 本地游戏库与存档管理桌面端。技术栈为 Tauri 2 + Vue 3 + TypeScript + Rust，业务逻辑只在本机运行，不提供 HTTP 业务服务，不使用数据库。

## 当前实施拆分

详细范围、验收与明确不做项见 [docs/工作拆分.md](docs/工作拆分.md)。

1. **本地游戏库与桌面壳**：工程、IPC 契约、登记/编辑/解除登记、路径边界、配图、独立启动与单窗口界面。
2. **存档安全核心**：存档扫描/打包/校验/解包、任务持久化与幂等、恢复回滚、清空/撤销/释放、卸载清理。
3. **网盘与发布**：统一存储适配、夸克本机连接器验证、找回闭环、安装包与全量验收。

当前状态（2026-12-25）：

- 第一份已完成：可运行的 Tauri 单窗口、本地登记/编辑/解除登记、配图、启动与策略。
- 第二份的核心模块已实现并通过临时夹具测试：存档快照与安全解包、恢复回滚、清空/撤销/受控释放、幂等任务日志、卸载只读计划与模拟驱动。
- 动作编排后端已接入 Tauri：`planAction` / `startAction` / `resumeTask` / `cancelTask` / `listSnapshots` / `listRecoveryItems`（蛇形注册）已与 `jobs`、`saves` 和 `service` 的游戏状态打通。**本地安全动作**（`BACKUP`、`RESTORE`、`RESTORE_AND_LAUNCH`、`CLEAR_LOCAL`、`UNDO_CLEAR`）可真实执行；`OFFLOAD` 因未连接真实网盘、`UNINSTALL` 因真实卸载未获授权，均返回明确的业务错误且不产生任何副作用。
- 本地存档界面（`feat/actions-ui`）已接入：详情新增“本地存档”入口与弹窗，展示**本地受管快照（仅本机，不是网盘）**、创建时间 / 大小 / 文件数与可撤销清空恢复项；备份、恢复（含恢复并启动）、清空、撤销清空都走 `planAction → 确认 → startAction`，`taskChanged` 驱动 TaskStrip，终态刷新详情 / 快照 / 恢复项 / 列表摘要；重启后停在 `CHECKING` / `WAITING_USER` 的任务提供“继续核对 / 取消（若允许）”。`RESTORE_AND_LAUNCH` 启动失败只提供“仅重试启动”，不重放恢复。`OFFLOAD` / `UNINSTALL` 仍无可用入口，界面只注明尚未启用。
- 第三份已交付回环 WebDAV 契约、路径/凭据脱敏、先数据包后清单、独立回读校验及 fake transport 测试；**真实夸克 T01/T07 未验证**，界面保持“网盘：未连接”。
- T01 回环 WebDAV 验证工具、使用边界与离线自测见 [scripts/t01/README.md](scripts/t01/README.md) 和 [scripts/t01/SELFTEST-REPORT.md](scripts/t01/SELFTEST-REPORT.md)；离线自测不是真实网盘验收。

详细实测与未执行项见 [docs/交付与验收报告.md](docs/交付与验收报告.md)。

## 开发命令

```powershell
pnpm install
pnpm typecheck
pnpm test:unit
pnpm test:coverage
pnpm test:ui
pnpm build
pnpm tauri dev
```

Rust / MSVC / Windows SDK 由用户另开的窗口安装。本仓库代码不自动安装系统工具链。

## 本地数据

运行数据位于 `%LOCALAPPDATA%\GameHub`（可以用 `GAMEHUB_DATA_DIR` 仅用于隔离测试）：

```text
library.json
library.json.bak
processes.json          # 运行中游戏的 PID 与 Windows 进程创建时间
artwork/{gameId}/...
jobs/...
snapshots/{gameId}/{snapshotId}/save.zip + manifest.json   # 本地受管快照（不是云端备份）
recovery/{gameId}/{ghrec-*}/recovery.json + files/ + action.json  # CLEAR_LOCAL 的可撤销恢复包
staging/{previewId}/...          # RESTORE 预览时安全解包的 staging（任务结束后清理）
actions/previews/{previewId}.json  # 不可变的恢复差异预览（带摘要）
rollback/{taskId}/...            # RESTORE 的 WAL 与旧内容保护副本
```

`snapshots/` 下只是应用数据目录里的**本地受管快照**，`listSnapshots` 返回的 `source` 固定为 `LOCAL`；它们不冒充云端快照，也不与网盘绑定混淆。`OFFLOAD` 在接入真实网盘回读证据前一直拒绝。

解除登记不会删除游戏目录、存档或配图。清空或释放存档也不会删除配图。

### 本地动作调用流程（后端契约）

1. `planAction({ gameId, action, snapshotId?, options? })` → 返回不可变 `planId`、`requiredConfirmations`、`expiresAt`，RESTORE 还带 `restorePreview`（差异预览），UNDO_CLEAR 带 `recovery`。
2. 用户确认后 `startAction({ requestId, planId, confirmations })`。`requestId` 由前端每次提交生成；`confirmations` 必须与 `requiredConfirmations` 集合完全一致。返回 `{ task, requestId, originalRequestId, created }`。
3. 任务先持久化再在后台线程执行；进度/终态通过 `taskChanged` 事件或 `getTask` 查询。`requestId` 重放返回原任务；同键改参得到 `REQUEST_CONFLICT`；不同键复用同一计划得到原任务（`created: false`）。
4. `resumeTask({ taskId })` 只用于重启后的 `CHECKING` / `WAITING_USER` 任务：核对在途步骤、完成尚未写回的状态或重试仅“启动”这类安全剩余步骤，绝不重放清空/恢复/上传；`cancelTask({ taskId })` 只对没有在途意图的保守任务返回 `TASK_CANCELLED`，否则返回 `TASK_CANNOT_CANCEL`。
5. `RESTORE_AND_LAUNCH` 中恢复成功但启动失败时，任务以 `FINISHED` + `error.code = "LAUNCH_FAILED"`、`error.next = "RETRY_LAUNCH_ONLY"`、`result.launchState = "NOT_LAUNCHED"` 结束；存档已恢复且 `saveState = LOCAL`，仅可调用 `launchGame` 重试启动（不会再次恢复）。
6. `OFFLOAD` → `CLOUD_NOT_CONNECTED`（`next: CONNECT_STORAGE`）；`UNINSTALL` → `UNINSTALL_NOT_AUTHORIZED`（`next: OPEN_UNINSTALLER`）。两者都不创建计划/任务、不删除文件、不调用卸载器。

`pnpm test:ui` 使用本机 Edge 无头实例和仅存在于测试脚本的 IPC 替身，不会显示成真实网盘。
