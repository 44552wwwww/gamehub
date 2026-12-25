# 界面验收证据（无头 Edge + IPC 替身）

由 `pnpm test:ui` 生成：**Microsoft Edge 无头实例 + 自管 Vite dev server（127.0.0.1:1420，被占用时自动换空闲端口）+ 仅测试可见的 `window.__TAURI_INTERNALS__.invoke` 替身**。
真实 Vue 组件、`src/ipc/client.ts` 与 `src/ipc/events.ts` 全部照常运行；数据来自浏览器内存 mock，**没有**连接真实后端或网盘、没有调用真实程序 / 文件对话框、没有读写真实游戏目录。

- 最终结果：**376 项断言通过 / 10 个场景 / 35 张 PNG**
- 机器可读报告：[run-report.json](./run-report.json)（含每个场景断言数、每张截图实际像素与字节数）
- 复现与替身说明：[tests/ui/README.md](../../../tests/ui/README.md)
- 以上是 `feat/actions-ui` rebase 到 master `b18f7e3` 后重新运行 `pnpm test:ui` 的结果（保留 master 的 QA-06 详情缓存与 UNKNOWN 运行状态展示）。
- 本版新增覆盖：本地快照 / 可撤销恢复项、`planAction → 确认 → startAction`、`taskChanged` 任务条、重启后的保守任务 `resumeTask` / `cancelTask`、“仅重试启动”不重放恢复。

| 场景 | 断言数 | 结果 |
|---|---:|---|
| 1 回退详情：海报 / 图标回退、长路径、右键菜单 | 28 | PASS |
| 2 主流程：空库→添加→取消不改旧图→编辑保存→网盘说明→更多→移出→空库 | 115 | PASS |
| 3 最小窗口 900×600：详情 / 更多菜单 / 编辑器 / 空库 | 33 | PASS |
| 4 业务错误留在编辑器：`PROGRAM_ALREADY_REGISTERED` / `ROOT_MIXED_DIRECTORY` | 23 | PASS |
| 5 启动：`launch_game` → 运行中（无编辑按钮 / 无空更多菜单） | 13 | PASS |
| 6 读取失败：`get_bootstrap` 失败页 → 重试恢复 | 10 | PASS |
| 7 本地存档：备份快照 → 恢复差异确认 → 清空取消 / 确认 → 撤销清空 → 错误 / 失败展示 | 90 | PASS |
| 8 恢复并启动失败：显示“存档已恢复、游戏未启动”，仅重试启动且不重放恢复 | 19 | PASS |
| 9 重启后的保守任务：继续核对 / 取消（若允许），`TASK_CANNOT_CANCEL` 不谎报取消 | 26 | PASS |
| 10 最小窗口 900×600：本地存档弹窗 / 确认弹窗不溢出，Escape 分层关闭，加载失败可重试 | 19 | PASS |
| **合计** | **376** | **全部通过** |

## 截图索引

除标注 900×600 的最小窗口对照外，其余均为 **1120×720**；脚本从 PNG IHDR 读取实际宽高并逐张断言。

| 文件 | 视口 | 内容 |
|---|---|---|
| [01-detail-fallback-1120x720.png](./01-detail-fallback-1120x720.png) | 1120×720 | 无海报 / 无图标：hero 首字回退、左栏字形、仅启动状态、长程序路径折叠截断、顶栏网盘未连接 |
| [02-list-context-menu-1120x720.png](./02-list-context-menu-1120x720.png) | 1120×720 | 列表项右键菜单：更换图标 / 编辑游戏（完整位于视口内） |
| [03-empty-library-1120x720.png](./03-empty-library-1120x720.png) | 1120×720 | 空库：主区域只有“添加游戏”；顶栏可见 添加游戏 / 从网盘找回 / 网盘：未连接 |
| [04-editor-add-filled-1120x720.png](./04-editor-add-filled-1120x720.png) | 1120×720 | 添加弹窗：程序已选、名称 4/80、存档位置区、固定底栏 |
| [05-editor-artwork-preview-1120x720.png](./05-editor-artwork-preview-1120x720.png) | 1120×720 | 添加弹窗：海报 + 透明图标预览（data URL）、两个“待保存新图”徽标、存档目录草稿 |
| [06-detail-saved-toast-1120x720.png](./06-detail-saved-toast-1120x720.png) | 1120×720 | 首存成功详情（toast 可见）：海报与图标生效，toast 不遮挡底部 更换海报 / 编辑游戏 / 更多 按钮 |
| [07-detail-with-artwork-1120x720.png](./07-detail-with-artwork-1120x720.png) | 1120×720 | 首存后稳定详情（关闭 toast） |
| [08-editor-edit-draft-1120x720.png](./08-editor-edit-draft-1120x720.png) | 1120×720 | 编辑草稿：改名、新增存档文件、替换海报 / 图标，显示“待保存新图”，底部“保存修改”可见 |
| [09-detail-edited-1120x720.png](./09-detail-edited-1120x720.png) | 1120×720 | 保存编辑后详情：新标题 / 新海报 / 新图标 / 目录 + 文件 2 个存档根 |
| [10-storage-disconnected-1120x720.png](./10-storage-disconnected-1120x720.png) | 1120×720 | 网盘说明弹窗：“网盘尚未连接”、未连接状态；无已连接状态、假上传入口或假快照 |
| [11-more-menu-1120x720.png](./11-more-menu-1120x720.png) | 1120×720 | “更多”菜单：fixed 定位、夹在视口内 |
| [12-unlink-confirm-1120x720.png](./12-unlink-confirm-1120x720.png) | 1120×720 | 移出确认弹窗：写明游戏名与“不删除游戏程序、存档、配图”，危险按钮 |
| [13-empty-after-unlink-1120x720.png](./13-empty-after-unlink-1120x720.png) | 1120×720 | 确认移出后回到空库，并提示“游戏文件和存档没有被删除” |
| [14-detail-900x600.png](./14-detail-900x600.png) | 900×600 | 最小窗口详情：顶栏不溢出、状态卡 2 列、左栏约 212px |
| [15-more-menu-900x600.png](./15-more-menu-900x600.png) | 900×600 | 最小窗口滚到底部后的“更多”菜单：完整在视口内、未被详情滚动容器裁切 |
| [16-editor-900x600.png](./16-editor-900x600.png) | 900×600 | 最小窗口编辑弹窗（顶部）：弹窗完整在视口内、底栏保存可见 |
| [17-editor-artwork-900x600.png](./17-editor-artwork-900x600.png) | 900×600 | 最小窗口编辑弹窗滚到外观区：单列布局、无横向溢出、底部“保存修改”仍可见 |
| [18-empty-library-900x600.png](./18-empty-library-900x600.png) | 900×600 | 最小窗口空库：卡片完整可见、只有一个添加入口 |
| [19-editor-error-duplicate-program-1120x720.png](./19-editor-error-duplicate-program-1120x720.png) | 1120×720 | `PROGRAM_ALREADY_REGISTERED`：错误在编辑器内显示、编辑器未关闭、输入保留 |
| [20-editor-error-mixed-directory-1120x720.png](./20-editor-error-mixed-directory-1120x720.png) | 1120×720 | `ROOT_MIXED_DIRECTORY`：错误在编辑器内显示、编辑器未关闭、草稿保留 |
| [21-running-game-1120x720.png](./21-running-game-1120x720.png) | 1120×720 | 启动后运行中：主按钮禁用“运行中”、状态标签与左栏标识、无编辑按钮、无空“更多”菜单 |
| [22-bootstrap-error-1120x720.png](./22-bootstrap-error-1120x720.png) | 1120×720 | `get_bootstrap` 失败错误页：说明“没有创建空库”，点“重试读取”后可恢复空库 |
| [23-local-backup-confirm-1120x720.png](./23-local-backup-confirm-1120x720.png) | 1120×720 | 备份计划确认：动作名 + 游戏名、后端计划说明（本机受管快照、不上传云端）、无强制确认项即可确认 |
| [24-local-snapshots-1120x720.png](./24-local-snapshots-1120x720.png) | 1120×720 | 本地存档弹窗：1 个本地快照（仅本机、创建时间、4.00 KiB、2 个文件）、恢复 / 恢复并启动、恢复项空态、未启用说明 |
| [25-restore-preview-confirm-1120x720.png](./25-restore-preview-confirm-1120x720.png) | 1120×720 | 恢复差异确认：新建 1 / 替换 1 / 仅删除 1 / 相同 2、写入 3.00 KiB / 删除 512 B、合并策略、3 个差异文件、`REPLACE_LOCAL` 已勾选 |
| [26-clear-local-confirm-1120x720.png](./26-clear-local-confirm-1120x720.png) | 1120×720 | 清空强确认：会清空本地存档 + 清空前生成恢复副本；已勾选 `CLEAR_LOCAL`；危险按钮 |
| [27-recovery-available-1120x720.png](./27-recovery-available-1120x720.png) | 1120×720 | 清空后出现 1 个 AVAILABLE 恢复项（可撤销、4.00 KiB、2 个文件、“撤销清空”可用），本地快照仍在 |
| [28-local-action-error-1120x720.png](./28-local-action-error-1120x720.png) | 1120×720 | `plan_action` 业务错误以纯文本显示（消息里的 `<b>` 不被解析），不弹确认框，快照列表仍可用 |
| [29-task-failure-1120x720.png](./29-task-failure-1120x720.png) | 1120×720 | BACKUP 任务失败：TaskStrip 显示“失败”与后端错误消息，未新增假快照 |
| [30-launch-failed-retry-1120x720.png](./30-launch-failed-retry-1120x720.png) | 1120×720 | `RESTORE_AND_LAUNCH` 部分完成：存档已恢复、游戏未启动；提供“仅重试启动” |
| [31-launch-retry-done-1120x720.png](./31-launch-retry-done-1120x720.png) | 1120×720 | 仅重试启动后：游戏 RUNNING、提示“已仅重试启动”、按钮消失；没有新增 `start_action` / `plan_action` / 恢复 |
| [32-recovered-task-cannot-cancel-1120x720.png](./32-recovered-task-cannot-cancel-1120x720.png) | 1120×720 | 2 个重启后的保守任务：继续核对 / 取消（若允许）；`WAITING_USER` 取消被拒显示 `TASK_CANNOT_CANCEL`，任务状态保持 |
| [33-local-saves-900x600.png](./33-local-saves-900x600.png) | 900×600 | 最小窗口本地存档弹窗完整在视口内、没有横向溢出 |
| [34-local-backup-confirm-900x600.png](./34-local-backup-confirm-900x600.png) | 900×600 | 最小窗口备份确认弹窗完整在视口内、没有横向溢出 |
| [35-local-saves-load-error-900x600.png](./35-local-saves-load-error-900x600.png) | 900×600 | `list_snapshots` 失败：显示错误文本与“重试”按钮；重试成功后显示真实快照 |

### 关键截图

本地存档弹窗（仅本机快照、空态 / 恢复项、未启用说明）：

![本地存档弹窗 1120×720](./24-local-snapshots-1120x720.png)

恢复差异与强制确认（数据全部来自后端 `restorePreview` 字段）：

![恢复差异确认 1120×720](./25-restore-preview-confirm-1120x720.png)

清空恢复项与“撤销清空”：

![可撤销恢复项 1120×720](./27-recovery-available-1120x720.png)

`RESTORE_AND_LAUNCH` 启动失败后的“仅重试启动”：

![恢复并启动失败 1120×720](./30-launch-failed-retry-1120x720.png)

重启后的保守任务与 `TASK_CANNOT_CANCEL`：

![保守任务与取消被拒 1120×720](./32-recovered-task-cannot-cancel-1120x720.png)

最小窗口下的本地存档弹窗：

![本地存档 900×600](./33-local-saves-900x600.png)

## 点测通过的主要流程

- **空库** → 顶栏“添加游戏”/ 空库主按钮均能打开添加编辑器；主区域只有 1 个“添加游戏”按钮，不渲染列表 / 详情。
- **添加** → 选择程序后名称自动预填 `FogValley` → 改名为“雾谷纪行”；添加存档目录；分别选择海报、图标得到 data URL 预览与“待保存新图” → 保存 → 左栏列表与右侧详情出现；海报 / 图标与预览一致且图片真实解码（1280×720 / 256×256）；`save_game` 入参断言为 camelCase，程序 `selectionId`、新根 `rootId:null + selectionId`、外观 `REPLACE + previewId`，每次 invoke 只有 `{input}`。
- **取消不改旧图** → 编辑中改名并更换海报预览 → 取消 → 详情名称、海报、列表名称全部保持旧值；`save_game` 没有再调用；`cancel_edit` 清理了草稿。
- **编辑保存** → 改名、添加存档文件、分别更换海报与图标、拖动海报预览调整可见区域并居中重置 → 保存修改 → 列表与详情的新标题 / 新图标 / 新海报、2 个存档根、`revision=2`、`rulesVersion=2` 全部生效；旧存档根以 `rootId` 保留，新根以 `selectionId` 提交。
- **网盘入口** → 顶栏“从网盘找回”和网盘状态 chip 都只打开“网盘尚未连接”说明；状态卡“未连接”；没有 `.is-connected`、假上传按钮或假快照；“知道了”与 Escape 可关闭。
- **更多菜单** → 完整位于视口内；Escape、点击外部均可关闭；“打开程序位置”调用 `open_location({gameId})`；菜单项顺序：编辑游戏与外观 / 打开程序位置 / 移出列表。
- **移出** → 更多 → 移出列表 → 确认弹窗写明游戏名与不删除范围；取消后游戏仍在；再次确认后回到空库；`unlink_game({gameId, requestId})` 被调用；内存库为空且无残留草稿。
- **业务失败** → `PROGRAM_ALREADY_REGISTERED` 与 `ROOT_MIXED_DIRECTORY` 都在编辑器内显示为纯文本错误，编辑器不关闭、用户输入与草稿保留；移除混合目录草稿、改选专用子目录后可以成功保存。
- **启动** → 点击“开始游戏”调用 `launch_game({gameId, requestId})`，进入运行中；主按钮禁用并显示“运行中”，hero 标签与左栏项显示运行中；不提供编辑 / 更换海报按钮，也不渲染空的“更多”菜单。
- **读取失败** → `get_bootstrap` 业务失败显示错误页与后端消息，并明确“没有创建空库”；点击“重试读取”再次调用并进入空库。
- **本地快照入口** → 详情底部新增不抢主按钮的“本地存档”区，明确“本地快照（仅本机，不是网盘）”与“上传并释放 / 卸载清理尚未启用 · 需真实网盘 / 单独授权”；选中游戏后按 `gameId` 调用 `list_snapshots` 与 `list_recovery_items`；网盘仍显示未连接。
- **本地存档弹窗** → 快照 / 可撤销恢复项分别有空态；快照展示创建时间、大小、文件数、“仅本机”徽标；`OFFLOAD` / `UNINSTALL` 只有文字说明，没有可点击的启用按钮。
- **备份** → “备份当前进度”调用 `plan_action({gameId, action:'BACKUP'})`；无 `requiredConfirmations` 时可以直接确认；确认后 `start_action` 带新 `requestId`、`planId`、空 `confirmations`；TaskStrip 经真实 `taskChanged` 事件显示 `ACCEPTED → RUNNING → FINISHED` / 成功 / 后端步骤；终态后刷新 `getGame`、快照、恢复项和列表摘要，快照出现。
- **恢复** → 选中快照点“恢复”调用 `plan_action({gameId, action:'RESTORE', snapshotId})`；确认弹窗显示动作名 + 游戏名、后端 `restorePreview` 的 create / replace / delete / unchanged 数量、写入 / 删除字节、目录合并策略与逐项差异；未勾选 `REPLACE_LOCAL` 不能提交；勾选后 `start_action` 的 `confirmations` 完全一致，成功后刷新。
- **清空** → `CLEAR_LOCAL` 强确认写明“会清空本地存档但保留可撤销恢复副本”，`CLEAR_LOCAL` 是明确 checkbox；未勾选不能提交；勾选后点“取消”不会调用 `start_action`、状态不变；确认后走 `start_action`，完成后 `saveState=NEW_GAME` 并出现 AVAILABLE 恢复项。
- **撤销清空** → 对 AVAILABLE 恢复项点“撤销清空”，调用 `plan_action({gameId, action:'UNDO_CLEAR', options:{recoveryId}})`（只有 `recoveryId` 一个选项）；按计划确认后 `start_action`，成功后 `saveState=LOCAL`、恢复项 `UNDONE`、默认恢复列表为空、快照仍在，详情与摘要刷新。
- **错误 / 失败展示** → `plan_action` 失败（消息含 `<b>`）在本地存档弹窗内以纯文本显示，不弹确认框、不调用 `start_action`；任务失败时 TaskStrip 显示“失败”与后端错误消息（纯文本），不新增快照、不冒充成功。
- **恢复并启动失败** → `RESTORE_AND_LAUNCH` 的部分完成结果带 `error.next='RETRY_LAUNCH_ONLY'` 时显示“存档已恢复、游戏未启动”与“仅重试启动”；按钮只调用 `launch_game({gameId, requestId})`，不新增 `plan_action` / `start_action`、`restoreCount` 不变；成功后按钮消失、游戏运行中。
- **重启后的保守任务** → bootstrap 中 `CHECKING` / `WAITING_USER` 任务显示“继续核对 / 取消（若允许）”；`WAITING_USER` 取消得到 `TASK_CANNOT_CANCEL` 时在行内显示原因并保留任务、引导继续核对；点“继续核对”调用 `resume_task({taskId})` 后由事件进入成功；“取消（若允许）”对无在途意图的 `CHECKING` 成功并显示“已取消”。
- **900×600 最小窗口** → 本地存档弹窗与确认弹窗完整在视口内、无横向溢出；Escape 只关闭最上层确认弹窗、第二次关闭本地存档弹窗；取消不调用 `start_action`；`list_snapshots` 失败显示错误与“重试”，重试成功后显示真实快照；页面级无溢出。

## 本轮发现并修复的问题

- **详情新增本地存档区后，“更多”菜单在点击菜单项时被 scroll 事件关闭**：浏览器把按钮滚入视口或对菜单项做 `scrollIntoViewIfNeeded` 会触发 `scroll`，原逻辑直接关闭菜单，导致点击落到已分离的 DOM。修复：`GameDetail.vue` 在滚动 / 缩放时改为重新锚定浮层（`placeMoreMenu()`），不再关闭菜单；原有 Escape / 点击外部关闭与“完整位于视口内”断言保持通过。
- **本地存档列表与当前选中游戏串台 / 迟到响应覆盖**：`state/library.ts` 按 `gameId` 分别缓存快照、恢复项与加载 / 错误态，并用每游戏读取令牌丢弃较早的迟到响应；`forgetGame` 清理缓存并忽略之后迟到的响应。单测覆盖成功、失败重试、慢响应覆盖与切换游戏。
- **`RESTORE_AND_LAUNCH` 启动失败误导成可重做恢复**：只在 `error.next === 'RETRY_LAUNCH_ONLY'` 时提供“仅重试启动”，只调用 `launchGame`，不重新 `planAction` / `startAction`；事件驱动的任务条显示“部分完成 + 存档已恢复、游戏未启动”。
- **任务取消 / `TASK_CANCELLED` 展示**：`TASK_CANCELLED` 现在显示“已取消”，不冒充失败或成功；`TASK_CANNOT_CANCEL` 显示为“不能安全取消：…”，保留任务与“继续核对”入口。

## 仍未修 / 已知限制

- **弹窗焦点管理（可访问性，未修）**：`GameEditor`、`ActionDialog`、`StorageDialog` 以及本轮新增的 `LocalSaveDialog` / `ActionConfirmDialog` 没有在打开时把焦点移入弹窗、没有焦点陷阱、没有给背景 `#app` 设 `inert`；`role="dialog"` / `aria-modal` / labelledby、Escape 与点击遮罩可用。不影响本轮鼠标点测；需要统一处理弹窗焦点归还 / 循环。
- **右栏列表的右键菜单仅鼠标入口**：规格明确是右键列表项；`contextmenu` 事件可由键盘 Menu 键触发，但坐标与焦点没有专门验证。
- **没有真实验证 Tauri/Rust 后端**：本证据是浏览器注入替身验收，不证明真实 Rust 命令的路径规范化、真实快照压缩 / 解包 / 回滚、真实文件选择器、真实图片解码、真实程序启动或 WebView2 渲染；这些由 Rust 侧测试与真实 Tauri 构建 / 手工验收覆盖。
- **传输失联的 `getRequest` 对账流程未接入 UI**：`startAction` 传输失败时界面只显示 `IpcTransportError` 文本，不会自动用 `getRequest(requestId)` 核对原请求；后端 `getRequest` 与 `getTask` 已可用，后续可补。该场景未被本轮 UI 验收要求覆盖。
- **本地动作没有逐字节进度**：当前 Rust 本地动作的 `progress` 为 `null`（只发阶段 / 状态 / 终态），TaskStrip 对本地动作只显示状态文字、步骤与结果；字节进度展示由已有单测用构造的 `TaskProgress` 覆盖。
- **900×600 下弹窗内容可能需要内部滚动**：本地存档弹窗的说明、列表与底部说明总高度超过视口时由弹窗内部滚动（外层不出溢）；截图显示首屏内容，不证明所有内容一屏可见。
- **替身为了速度只模拟必要行为**：`preview_artwork` 返回夹具 PNG 的 data URL，不解析真实图片格式 / EXIF / ICO；`launch_game` 只改内存 `processState`，不启动进程；`open_location` 只记录调用；`plan_action` 的差异预览与快照 / 恢复项数据是页面内存中的确定性替身，不是真实文件或云端数据；事件由 `plugin:event|listen` 替身与定时器驱动。
- 无头 Edge 会额外请求 `/favicon.ico` 并打印一条 404 `console.error`（Tauri 窗口没有浏览器标签页）；脚本只忽略这一条（按 console location 的 `/favicon.ico` 与 404 文案精确匹配），其它任何 console error、页面异常、失败请求、4xx/5xx 都会让场景失败。
