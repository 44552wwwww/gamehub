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
- **应用内云端闭环已接通（2026-12-25 最终）**：`planAction` / `startAction` / `resumeTask` / `cancelTask` / `listSnapshots` / `listRecoveryItems` / `connectStorage` / `checkStorage` / `disconnectStorage` / `listCloudSnapshots` / `listCloudGames` / `adoptCloudGame` 已注册并与 `jobs`、`saves`、`service` 打通。`OFFLOAD` 执行冻结打包 → 流式上传 → 新连接完整回读/逐文件解包校验 → 仅在证据匹配后删除本地登记文件；`RESTORE` / `RESTORE_AND_LAUNCH` 可指定云端 `bindingId + snapshotId`；没有登记的新设备可扫描云端游戏、逐个映射 `rootId` 到本机程序/存档目录后恢复。`UNINSTALL` 仍未实现真实卸载，保持拒绝且零副作用。
- 界面已接入真实网盘连接表单、重新检查、断开绑定、云端游戏扫描与本机路径映射、按游戏的本地/云端快照分区、上传并释放、从云端恢复/恢复并启动。云列表只在 `CONNECTED` 时读取；读取失败显示错误和重试，不伪造快照。已有 OpenList 的高级手动连接表单默认折叠；不读取浏览器凭证、不显示密码。
- **0.2.0 内置 OpenList 一键连接器**：安装包自带未修改的 OpenList v4.2.10（AGPL-3.0，许可/对应源码说明随包）。用户点“一键启动内置 OpenList 并打开授权页”→ 在 OpenList 自己的页面登录并用本人账号完成夸克授权/添加一个正常存储 → 回 GameHub 点“我已完成，自动连接”。GameHub 自动启动隔离的本机 OpenList、初始化随机管理员（DPAPI 保存）、建 `GameHub/runs` 与专用最小权限 WebDAV 用户、设置目录缓存 0/本地代理 WebDAV、调现成真实连接验证并保存绑定；不再手填地址/前缀/用户名/密码。实现/许可/验证边界见 [内置 OpenList 连接器](docs/内置OpenList连接器.md)。
- **0.2.0 界面更新**：主窗口无边框自绘顶栏（去掉系统黑色标题栏，含最小化/最大化/关闭与可拖拽区域）；游戏列表图标按透明内容边界自动放大铺满格子；新增白色主题与顶栏自由切换（偏好写入本机 localStorage，重启保留）。说明见 [界面更新](docs/界面更新-无边框与双主题.md)，浅色截图 `docs/evidence/ui/10a-light-theme-1120x720.png`。
- **应用自身的真实后端端到端已通过**（不是独立 T01 工具）：使用本机 OpenList/WebDAV 与专用合成存档夹具，应用后端真实完成了 OFFLOAD 四步（移除本地 2 文件 9,266 字节）、云端列表可见、云端 RESTORE（恢复 2 文件逐字节一致）、模拟新设备的云端发现与映射 RESTORE。见 [云端闭环验收报告](docs/云端闭环验收报告.md) 与 `docs/evidence/in-app-cloud-e2e/`。
- 边界：真实验收只操作 `D:\GameHub-TestData\cloud-e2e` 合成夹具，未对用户的真实两款游戏执行 OFFLOAD/删除；2 GiB Full 长测经用户明确决定不执行，因此不写成 2 GiB 通过；OpenList 身份仍未知、上传续传仍未知；真实 UNINSTALL 未实现。OpenList 的 `/quark-open` 目录缓存必须调低/关闭才能即时看到新目录，本机已设为 `cache_expiration=0`；夸克短时间密集请求会限流，应用已放慢重试且绝不重发结果未知的 PUT。
- T01 回环 WebDAV 验证工具、使用边界与离线自测见 [scripts/t01/README.md](scripts/t01/README.md) 和 [scripts/t01/SELFTEST-REPORT.md](scripts/t01/SELFTEST-REPORT.md)；真实脱敏证据见 [docs/evidence/t01-real-openlist/README.md](docs/evidence/t01-real-openlist/README.md) 与 [docs/evidence/totk-real-save-upload/README.md](docs/evidence/totk-real-save-upload/README.md)。离线 mock 自测不是真实网盘验收。

最终状态、A01–E04 追踪、最终构建与哈希：

- [独立验收与最终状态](docs/独立验收与最终状态.md) — 已完成功能、三层证据、真实限制与需要用户决策的剩余项
- [验收追踪矩阵](docs/验收追踪矩阵.md) — A01–E04 逐号推断口径、测试证据与未执行项
- [云端闭环验收报告](docs/云端闭环验收报告.md) — 应用内真实闭环证据、界面接入、测试与剩余边界
- [内置 OpenList 连接器](docs/内置OpenList连接器.md) — 0.2.0 一键启动/授权跳转/自动绑定、AGPL 合规与验证边界
- [最终构建报告](docs/最终构建报告.md) 与 [SHA256SUMS](docs/release/SHA256SUMS.txt) — 当前构建产物与哈希（NotSigned）
- [交付与验收报告](docs/交付与验收报告.md) — 各阶段实现与测试的追加式记录

## 开发命令

```powershell
pnpm install
pnpm typecheck
pnpm test:unit
pnpm test:coverage
pnpm test:ui
pnpm build
pnpm tauri dev
pnpm tauri build
cargo test --manifest-path src-tauri\Cargo.toml --lib --locked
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

`snapshots/` 下只是应用数据目录里的**本地受管快照**，`listSnapshots` 返回的 `source` 固定为 `LOCAL`。云端绑定与 DPAPI 密文位于 `storage/bindings.json`、`storage/credentials/`；云端快照列表来自 `listCloudSnapshots`，下载校验后的缓存位于 `storage/cache/<bindingId>/<gameId>/<snapshotId>/`，不与本地快照混淆。`OFFLOAD` 只有已验证绑定、且上传后完整回读与冻结包全量比对通过才会删除本地登记文件。

解除登记不会删除游戏目录、存档或配图。清空或释放存档也不会删除配图。

### 本地动作调用流程（后端契约）

1. `planAction({ gameId, action, snapshotId?, options? })` → 返回不可变 `planId`、`requiredConfirmations`、`expiresAt`，RESTORE 还带 `restorePreview`（差异预览），UNDO_CLEAR 带 `recovery`。
2. 用户确认后 `startAction({ requestId, planId, confirmations })`。`requestId` 由前端每次提交生成；`confirmations` 必须与 `requiredConfirmations` 集合完全一致。返回 `{ task, requestId, originalRequestId, created }`。
3. 任务先持久化再在后台线程执行；进度/终态通过 `taskChanged` 事件或 `getTask` 查询。`requestId` 重放返回原任务；同键改参得到 `REQUEST_CONFLICT`；不同键复用同一计划得到原任务（`created: false`）。
4. `resumeTask({ taskId })` 只用于重启后的 `CHECKING` / `WAITING_USER` 任务：核对在途步骤、完成尚未写回的状态或重试仅“启动”这类安全剩余步骤，绝不重放清空/恢复/上传；`cancelTask({ taskId })` 只对没有在途意图的保守任务返回 `TASK_CANCELLED`，否则返回 `TASK_CANNOT_CANCEL`。
5. `RESTORE_AND_LAUNCH` 中恢复成功但启动失败时，任务以 `FINISHED` + `error.code = "LAUNCH_FAILED"`、`error.next = "RETRY_LAUNCH_ONLY"`、`result.launchState = "NOT_LAUNCHED"` 结束；存档已恢复且 `saveState = LOCAL`，仅可调用 `launchGame` 重试启动（不会再次恢复）。
6. `OFFLOAD` 需要已连接网盘并在确认框中勾选 `REMOVE_LOCAL_AFTER_VERIFY`；上传结果未知时只读复查原路径、不重发 PUT；校验失败/源变化保留本地。没有连接或绑定无效时安全拒绝。`UNINSTALL` → `UNINSTALL_NOT_AUTHORIZED`（`next: OPEN_UNINSTALLER`），不创建计划/任务、不删除文件、不调用卸载器。

`pnpm test:ui` 使用本机 Edge 无头实例和仅存在于测试脚本的 IPC 替身，不会显示成真实网盘。
