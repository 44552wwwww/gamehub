# GameHub

Windows 本地游戏库与存档管理桌面端。技术栈为 Tauri 2 + Vue 3 + TypeScript + Rust，业务逻辑只在本机运行，不提供 HTTP 业务服务，不使用数据库。

## 双模式操作

- 在桌面登记游戏、编辑路径和连接网盘。大屏用 LB／RB 或 L1／R1（键盘 Q／E）切换游戏、游戏记录、存档管理；☰ 或 Options（键盘 T）打开后台任务，B 或 ○（键盘 Esc）逐层返回。退出大屏时桌面跟随所选游戏。
- 主页左右选游戏，A 启动或执行提示操作，X 打开存档，Y 设置当前游戏。存档页左右切换本地／云端，上下选版本，A 预览恢复，X 预览恢复并启动，Y 打开更多操作。删除云端版本需要单独确认。
- 同一款游戏提交结果不明时，在任务中核对原请求。恢复已完成而启动失败时只重试启动。网盘限流期间可查看缓存和管理未被任务占用的本地存档。

## Windows 构建与验证

在安装了 WebView2、Visual Studio C++ 构建工具、Rust stable MSVC、Node.js 20 和 pnpm 的 Windows x64 环境中，依次执行 `pnpm install --frozen-lockfile`、`pnpm openlist:prepare` 和 `pnpm tauri build --bundles nsis`。安装包输出到 `src-tauri/target/release/bundle/nsis/`。

`.github/workflows/windows.yml` 仅手动触发，先运行前端单测与 Rust 库测试，再打包并上传 Actions 构建产物，不创建 Release。`node tests/ui/big-picture.mjs` 使用 Windows Edge 或 macOS Chrome 和模拟 IPC，验证两种模式间的操作，不连接实际网盘。

## 当前实施拆分

详细范围、验收与明确不做项见 [docs/工作拆分.md](docs/工作拆分.md)。

1. **本地游戏库与桌面壳**：工程、IPC 契约、登记/编辑/解除登记、路径边界、配图、独立启动与单窗口界面。
2. **存档安全核心**：存档扫描/打包/校验/解包、任务持久化与幂等、恢复回滚、清空/撤销/释放、卸载清理。
3. **网盘与发布**：统一存储适配、夸克本机连接器验证、找回闭环、安装包与全量验收。

当前状态（2026-12-25）：

- 第一份已完成：可运行的 Tauri 单窗口、本地登记/编辑/解除登记、配图、启动与策略。
- 第二份的核心模块已实现并通过临时夹具测试：存档快照与安全解包、恢复回滚、清空/撤销/受控释放、幂等任务日志、卸载只读计划与模拟驱动。
- **应用内云端闭环已接通**：`planAction` / `startAction` / `resumeTask` / `cancelTask` / `listSnapshots` / `listRecoveryItems` / `connectStorage` / `checkStorage` / `disconnectStorage` / `listCloudSnapshots` / `listCloudGames` / `adoptCloudGame` 已注册并与 `jobs`、`saves`、`service` 打通。`RESTORE` / `RESTORE_AND_LAUNCH` 可指定云端 `bindingId + snapshotId`；没有登记的新设备可扫描云端游戏、逐个映射 `rootId` 到本机程序/存档目录后恢复。
- **0.3.0 云备份/删除游戏（用户新需求）**：`CLOUD_BACKUP`“上传云备份（保留本地）”：冻结打包→上传→新连接完整回读/逐文件解包校验，成功后本地存档不删除、saveState 仍 LOCAL、云端新增快照；**`OFFLOAD` 已彻底下线**：新计划/受理/旧任务恢复一律 `OFFLOAD_REMOVED` 且不继续删除，旧 OFFLOADED 记录与旧云快照仍可显示/恢复。新增危险动作 `DELETE_GAME`：官方卸载器模式（不隐藏窗口、结果未知不重试）或绿色版专属安装目录模式（先只读候选清单，执行前复核，不跟随链接、不删共享上级/其他游戏/备份/云端）；失败保留卡片，成功后移除游戏本体+登记存档+卡片。云路径改为 `GameHub/v1/games/{净化游戏名}__{gameId}/snapshots/{时间}__{snapshotId}/save.zip+manifest.json`，旧格式仍列出/校验/恢复、不迁移。完整契约与验收见 [云备份与删除游戏 0.3.0](docs/云备份与删除游戏-0.3.0.md)。
- **0.3.2 夸克限流修复**：确认“限流”是夸克 Open API 业务错误（OpenList QuarkOpen 以 500 透传，无 Retry-After）；正常上传路径不新增等待/不限速，`save.zip` 结果未知绝不重发；仅 `manifest.json` 小文件在确认缺失后做 create-only 退避重试，并在重启恢复时先完整核对 archive 后才补缺失 manifest。见 [限流修复 0.3.2](docs/限流修复-0.3.2.md)。500 MB 无实测记录；10 秒内需约 400 Mbps 持续上行且还需完整回读校验，应用无法保证。
- **0.3.3 任务提示可关闭**：已结束（含旧失败）任务条右侧有 ×，点击即隐藏并记住；运行中/等待核对任务不能被关闭；任务记录本身仍保留在 jobs。
- **0.3.4 任务提示按游戏展示 + 上传请求优化**：详情页顶部 TaskStrip 只显示当前选中游戏的任务，切换游戏不会继续挂着上一款游戏的上传成功提示（运行脉冲仍覆盖所有游戏）。上传改为 create-first 目录创建、archive/manifest 不再各自重复探测父目录、校验直接走冻结 manifest 的已知路径（只 GET manifest+archive，不再上传成功后立刻全量列目录），并在校验 500 时自动 2/5/10/20/30 秒退避；实测日志的限流推断与请求数对比见 [上传优化与限流触发分析 0.3.4](docs/上传优化与限流触发分析-0.3.4.md)。
- **0.3.5 上传动态与真实状态**：任务条运行中显示阶段提示与流动的不确定进度条（有真实字节时显示确定进度条、不伪造百分比），后端云备份推送 PACKING/UPLOADING/VERIFYING 阶段；详情“备份时间”不再是硬编码，改读后端云索引最新快照 createdAt；“传输状态”改为跟当前选中游戏的真实活动任务联动。见 [上传进度与备份时间 0.3.5](docs/上传进度与备份时间-0.3.5.md)。
- 界面已接入真实网盘连接表单、重新检查、断开绑定、云端游戏扫描与本机路径映射、按游戏的本地/云端快照分区、“上传云备份（保留本地）”、从云端恢复/恢复并启动、以及独立红色“删除游戏…”危险入口和只读候选/确认弹窗；已移除原“上传并释放空间”入口与文案。云列表只在 `CONNECTED` 时读取；读取失败显示错误和重试，不伪造快照。已有 OpenList 的高级手动连接表单默认折叠；不读取浏览器凭证、不显示密码。
- **0.2.0 内置 OpenList 一键连接器**：安装包自带未修改的 OpenList v4.2.10（AGPL-3.0，许可/对应源码说明随包）。用户点“一键启动内置 OpenList 并打开授权页”→ 在 OpenList 自己的页面登录并用本人账号完成夸克授权/添加一个正常存储 → 回 GameHub 点“我已完成，自动连接”。GameHub 自动启动隔离的本机 OpenList、初始化随机管理员（DPAPI 保存）、建 `GameHub/runs` 与专用最小权限 WebDAV 用户、设置目录缓存 0/本地代理 WebDAV、调现成真实连接验证并保存绑定；不再手填地址/前缀/用户名/密码。实现/许可/验证边界见 [内置 OpenList 连接器](docs/内置OpenList连接器.md)。
- **0.2.0 界面更新**：主窗口无边框自绘顶栏（去掉系统黑色标题栏，含最小化/最大化/关闭与可拖拽区域）；游戏列表图标按透明内容边界自动放大铺满格子；新增白色主题与顶栏自由切换（偏好写入本机 localStorage，重启保留）。说明见 [界面更新](docs/界面更新-无边框与双主题.md)，浅色截图 `docs/evidence/ui/10a-light-theme-1120x720.png`。
- **应用自身的真实后端端到端已通过**（不是独立 T01 工具）：历史 0.1.0 用本机 OpenList/WebDAV 与专用合成夹具真实验证了旧 OFFLOAD 四步、云端 RESTORE 与新设备映射；0.3.0 已用独立合成夹具真实验证 `CLOUD_BACKUP` 成功（云端 1 快照、本地 2 文件字节不变、saveState=LOCAL、cloudState=AVAILABLE、primary=LAUNCH），并确认 OpenList 实际创建中文可读目录 `云备份验收夹具__{gameId}/snapshots/{时间}__{snapshotId}/`；`OFFLOAD` 新计划返回 `OFFLOAD_REMOVED`。见 [云备份与删除游戏 0.3.0](docs/云备份与删除游戏-0.3.0.md) 与 `docs/evidence/in-app-cloud-e2e/05-cloud-backup-readable-real.log`。
- 边界：真实验收只操作 `D:\GameHub-TestData\...` 合成夹具，未对用户的真实两款游戏执行删除/云备份删除等；2 GiB Full 长测经用户明确决定不执行，因此不写成 2 GiB 通过；OpenList 身份仍未知、上传续传仍未知；旧 `UNINSTALL` 占位仍不执行真实卸载，新 `DELETE_GAME` 的官方分支只由 fake runner 自动测试，未启动真实 GUI 卸载器；绿色版部分失败不自动重试/续删。OpenList 的 `/quark-open` 目录缓存必须调低/关闭才能即时看到新目录，本机已设为 `cache_expiration=0`；夸克短时间密集请求会限流，应用已放慢重试且绝不重发结果未知的 PUT。
- T01 回环 WebDAV 验证工具、使用边界与离线自测见 [scripts/t01/README.md](scripts/t01/README.md) 和 [scripts/t01/SELFTEST-REPORT.md](scripts/t01/SELFTEST-REPORT.md)；真实脱敏证据见 [docs/evidence/t01-real-openlist/README.md](docs/evidence/t01-real-openlist/README.md) 与 [docs/evidence/totk-real-save-upload/README.md](docs/evidence/totk-real-save-upload/README.md)。离线 mock 自测不是真实网盘验收。

最终状态、A01–E04 追踪、最终构建与哈希：

- [独立验收与最终状态](docs/独立验收与最终状态.md) — 已完成功能、三层证据、真实限制与需要用户决策的剩余项
- [验收追踪矩阵](docs/验收追踪矩阵.md) — A01–E04 逐号推断口径、测试证据与未执行项
- [云端闭环验收报告](docs/云端闭环验收报告.md) — 应用内真实闭环证据、界面接入、测试与剩余边界
- [云备份与删除游戏 0.3.0](docs/云备份与删除游戏-0.3.0.md) — `CLOUD_BACKUP`、OFFLOAD 移除、`DELETE_GAME` 契约与前端、可读云路径兼容旧格式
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

`snapshots/` 下只是应用数据目录里的**本地受管快照**，`listSnapshots` 返回的 `source` 固定为 `LOCAL`。云端绑定与 DPAPI 密文位于 `storage/bindings.json`、`storage/credentials/`；云端快照列表来自 `listCloudSnapshots`，下载校验后的缓存位于 `storage/cache/<bindingId>/<gameId>/<snapshotId>/`，不与本地快照混淆。`CLOUD_BACKUP` 只有上传后完整回读与冻结包全量比对通过才记录云快照，且**从不删除本地存档**；`OFFLOAD` 已下线。

解除登记不会删除游戏目录、存档或配图。清空存档也不会删除配图。新的“删除游戏”是独立危险操作：会按明确范围/模式删除游戏本体、登记本地存档与卡片，但保留本地快照、恢复包、云端历史，且失败时卡片保留。

### 本地动作调用流程（后端契约）

1. `planAction({ gameId, action, snapshotId?, options? })` → 返回不可变 `planId`、`requiredConfirmations`、`expiresAt`，RESTORE 还带 `restorePreview`（差异预览），UNDO_CLEAR 带 `recovery`，DELETE_GAME 带 `deletePreview`（只读候选/警告/云备份确认），CLOUD_BACKUP 无危险确认。
2. 用户确认后 `startAction({ requestId, planId, confirmations })`。`requestId` 由前端每次提交生成；`confirmations` 必须与 `requiredConfirmations` 集合完全一致。返回 `{ task, requestId, originalRequestId, created }`。
3. 任务先持久化再在后台线程执行；进度/终态通过 `taskChanged` 事件或 `getTask` 查询。`requestId` 重放返回原任务；同键改参得到 `REQUEST_CONFLICT`；不同键复用同一计划得到原任务（`created: false`）。
4. `resumeTask({ taskId })` 只用于重启后的 `CHECKING` / `WAITING_USER` 任务：核对在途步骤、完成尚未写回的状态或重试仅“启动”这类安全剩余步骤，绝不重放清空/恢复/上传；`cancelTask({ taskId })` 只对没有在途意图的保守任务返回 `TASK_CANCELLED`，否则返回 `TASK_CANNOT_CANCEL`。
5. `RESTORE_AND_LAUNCH` 中恢复成功但启动失败时，任务以 `FINISHED` + `error.code = "LAUNCH_FAILED"`、`error.next = "RETRY_LAUNCH_ONLY"`、`result.launchState = "NOT_LAUNCHED"` 结束；存档已恢复且 `saveState = LOCAL`，仅可调用 `launchGame` 重试启动（不会再次恢复）。
6. `CLOUD_BACKUP` 需已连接并本地可打包；三项步骤全部通过后云端新增快照，本地保持原样；上传结果未知只读复查、不重发 PUT。`OFFLOAD` 不再可预检（`OFFLOAD_REMOVED / REPLAN`），旧计划/旧任务也不能继续执行删除。`DELETE_GAME` 需严格按计划的确认项：`DELETE_GAME`＋（无已确认云备份时）`DELETE_WITHOUT_CLOUD_BACKUP`；`mode` 为 `PORTABLE`（installDirectory）或 `OFFICIAL`（uninstallerPath）。旧 `UNINSTALL` 仍是未授权占位。

`pnpm test:ui` 使用本机 Edge 无头实例和仅存在于测试脚本的 IPC 替身，不会显示成真实网盘。
