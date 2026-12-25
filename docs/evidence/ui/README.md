# 第一份界面验收证据（无头 Edge + IPC 替身）

由 `pnpm test:ui` 生成：**Microsoft Edge 159.0.4402.78 无头实例 + 自管 Vite dev server（127.0.0.1:1420）+ 仅测试可见的 `window.__TAURI_INTERNALS__.invoke` 替身**。
真实 Vue 组件与 `src/ipc/client.ts` 全部照常运行；数据来自浏览器内存 mock，**没有**连接真实后端或网盘、没有调用真实程序/文件对话框、没有读写真实游戏目录。

- 最终结果：**222 项断言通过 / 6 个场景 / 22 张 PNG**
- 机器可读报告：[run-report.json](./run-report.json)（含每个场景断言数、每张截图实际像素与字节数）
- 复现与替身说明：[tests/ui/README.md](../../tests/ui/README.md)

| 场景 | 断言数 | 结果 |
|---|---:|---|
| 回退详情：海报/图标回退、长路径、右键菜单 | 28 | PASS |
| 主流程：空库→添加→取消不改旧图→编辑保存→网盘说明→更多→移出→空库 | 115 | PASS |
| 最小窗口 900×600：详情 / 更多菜单 / 编辑器 / 空库 | 33 | PASS |
| 业务错误留在编辑器：`PROGRAM_ALREADY_REGISTERED` / `ROOT_MIXED_DIRECTORY` | 23 | PASS |
| 启动：`launch_game` → 运行中（无编辑按钮 / 无空更多菜单） | 13 | PASS |
| 读取失败：`get_bootstrap` 失败页 → 重试恢复 | 10 | PASS |
| **合计** | **222** | **全部通过** |

## 截图索引

除标注 900×600 的最小窗口对照外，其余均为 **1120×720**；脚本从 PNG IHDR 读取实际宽高并逐张断言。

| 文件 | 视口 | 内容 |
|---|---|---|
| [01-detail-fallback-1120x720.png](./01-detail-fallback-1120x720.png) | 1120×720 | 无海报/无图标：hero 首字回退、左栏字形、仅启动状态、长程序路径折叠截断、顶栏网盘未连接 |
| [02-list-context-menu-1120x720.png](./02-list-context-menu-1120x720.png) | 1120×720 | 列表项右键菜单：更换图标 / 编辑游戏（完整位于视口内） |
| [03-empty-library-1120x720.png](./03-empty-library-1120x720.png) | 1120×720 | 空库：主区域只有“添加游戏”；顶栏可见 添加游戏 / 从网盘找回 / 网盘：未连接 |
| [04-editor-add-filled-1120x720.png](./04-editor-add-filled-1120x720.png) | 1120×720 | 添加弹窗：程序已选、名称 4/80、存档位置区、固定底栏 |
| [05-editor-artwork-preview-1120x720.png](./05-editor-artwork-preview-1120x720.png) | 1120×720 | 添加弹窗：海报 + 透明图标预览（data URL）、两个“待保存新图”徽标、存档目录草稿 |
| [06-detail-saved-toast-1120x720.png](./06-detail-saved-toast-1120x720.png) | 1120×720 | 首存成功详情（toast 可见）：海报与图标生效，toast 不遮挡底部 更换海报 / 编辑游戏 / 更多 按钮 |
| [07-detail-with-artwork-1120x720.png](./07-detail-with-artwork-1120x720.png) | 1120×720 | 首存后稳定详情（关闭 toast） |
| [08-editor-edit-draft-1120x720.png](./08-editor-edit-draft-1120x720.png) | 1120×720 | 编辑草稿：改名、新增存档文件、替换海报/图标，显示“待保存新图”，底部“保存修改”可见 |
| [09-detail-edited-1120x720.png](./09-detail-edited-1120x720.png) | 1120×720 | 保存编辑后详情：新标题 / 新海报 / 新图标 / 目录 + 文件 2 个存档根 |
| [10-storage-disconnected-1120x720.png](./10-storage-disconnected-1120x720.png) | 1120×720 | 网盘说明弹窗：“网盘尚未连接”、未连接状态；无已连接状态、假上传入口或假快照 |
| [11-more-menu-1120x720.png](./11-more-menu-1120x720.png) | 1120×720 | “更多”菜单：fixed 定位、夹在视口内（修复被滚动容器裁切后） |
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

### 关键截图

空库（只显示添加入口，顶栏可见 添加 / 找回 / 网盘未连接）：

![空库 1120×720](./03-empty-library-1120x720.png)

编辑弹窗里的海报 / 图标预览（各自独立的“待保存新图”）：

![编辑预览 1120×720](./05-editor-artwork-preview-1120x720.png)

编辑保存后的详情（标题、海报、图标、2 个存档根均更新）：

![编辑后详情 1120×720](./09-detail-edited-1120x720.png)

移出确认弹窗：

![移出确认 1120×720](./12-unlink-confirm-1120x720.png)

最小窗口 900×600 对照：

![900×600 详情](./14-detail-900x600.png)

业务错误显示在编辑器内、不关闭：

![PROGRAM_ALREADY_REGISTERED](./19-editor-error-duplicate-program-1120x720.png)

## 点测通过的主要流程

- **空库** → 顶栏“添加游戏”/空库主按钮均能打开添加编辑器；主区域只有 1 个“添加游戏”按钮，不渲染列表/详情。
- **添加** → 选择程序后名称自动预填 `FogValley` → 改名为“雾谷纪行”；添加存档目录；分别选择海报、图标得到 data URL 预览与“待保存新图” → 保存 → 左栏列表与右侧详情出现；海报/图标与预览一致且图片真实解码（1280×720 / 256×256）；`save_game` 入参断言为 camelCase，程序 `selectionId`、新根 `rootId:null + selectionId`、外观 `REPLACE + previewId`，每次 invoke 只有 `{input}`。
- **取消不改旧图** → 编辑中改名并更换海报预览 → 取消 → 详情名称、海报、列表名称全部保持旧值；`save_game` 没有再调用；`cancel_edit` 清理了草稿；再次打开编辑弹窗恢复为已保存值。
- **编辑保存** → 改名“雾谷纪行：重制版”、添加存档文件、分别更换海报与图标、拖动海报预览调整可见区域并居中重置 → 保存修改 → 列表与详情的新标题/新图标/新海报、2 个存档根、`revision=2`、`rulesVersion=2` 全部生效；旧存档根以 `rootId` 保留，新根以 `selectionId` 提交。
- **网盘入口** → 顶栏“从网盘找回”和网盘状态 chip 都只打开“网盘尚未连接”说明；状态卡“未连接”；没有 `.is-connected`、假上传按钮或假快照；“知道了”与 Escape 可关闭。
- **更多菜单** → 完整位于视口内；Escape、点击外部均可关闭；“打开程序位置”调用 `open_location({gameId})`；菜单项顺序：编辑游戏与外观 / 打开程序位置 / 移出列表。
- **移出** → 更多 → 移出列表 → 确认弹窗写明游戏名与不删除范围；取消后游戏仍在；再次确认后回到空库；`unlink_game({gameId, requestId})` 被调用；内存库为空且无残留草稿。
- **业务失败** → `PROGRAM_ALREADY_REGISTERED` 与 `ROOT_MIXED_DIRECTORY` 都在编辑器内显示为纯文本错误，编辑器不关闭、用户输入与草稿保留；移除混合目录草稿、改选专用子目录后可以成功保存。
- **启动** → 点击“开始游戏”调用 `launch_game({gameId, requestId})`，进入运行中；主按钮禁用并显示“运行中”，hero 标签与左栏项显示运行中；不提供编辑/更换海报按钮，也不渲染空的“更多”菜单。
- **读取失败** → `get_bootstrap` 业务失败显示错误页与后端消息，并明确“没有创建空库”；点击“重试读取”再次调用并进入空库。
- **900×600 最小窗口** → 详情、更多菜单、编辑弹窗、外观区、空库均无页面级溢出；顶栏 4 项不重叠；更多菜单不被滚动容器裁切；编辑弹窗底部保存按钮始终可见（内容区内部滚动）。

## 本轮发现并修复的缺陷

以下都是真实页面渲染/点击暴露的问题，修复只改本分支前端（未改 `src/state/*`、`src/ipc/contracts.ts`、`src/ipc/client.ts`、`TaskStrip.vue`）。

1. **编辑已有游戏保存后，详情区仍显示旧标题 / 旧海报 / 旧存档根（列表已更新）**
   - 现象：第二次编辑保存后，左栏出现新名称/新图标，但右侧 hero 仍是旧名称与旧海报；等多久都不变。
   - 原因：`App.onSaved` 只 `store.load()` + `store.selectGame(gameId)`；`load()` 保留仍存在游戏的 `detailsById` 缓存，`loadDetail()` 因缓存命中直接返回，不会重新 `get_game`。
   - 修复：[`src/App.vue:65`](../../../src/App.vue#L65) 在保存后 `await store.refreshGame(gameId)` 强制取新详情，再选择该游戏。
   - 验证：主流程保存编辑后详情标题/海报/图标/存档根全部更新；[`src/__tests__/App.test.ts`](../../../src/__tests__/App.test.ts) 的回归用例断言保存后 `getGame` 被再次调用且 `.game-detail h1` 为新名称。

2. **海报“拖动调整可见区域”时预览不动（保存后才生效）**
   - 现象：在编辑器的海报预览上按住拖动，`posterFocus` 数值变了（居中按钮变为可用），但预览的可见区域始终在中间。
   - 原因：模板只给 `.poster-drop` 绑定了 `backgroundImage`，`background-position` 由样式表固定在 `center`，没有反映 `posterFocus`。
   - 修复：[`src/components/GameEditor.vue:86`](../../../src/components/GameEditor.vue#L86) 新增 `posterPreviewStyle`，把 `backgroundPosition` 绑定为 `posterFocus` 的百分比，并在模板使用。
   - 验证：主流程拖动后计算样式 `background-position` 由 `50% 50%` 变为 `72% 66%`；点击“居中可见区域”回到 `50% 50%`；保存后 `posterFocus` 为 0.5/0.5。

3. **“更多”菜单被详情滚动容器裁切；点击外部 / Escape 不关闭**
   - 现象：1120×720 和 900×600 下点“更多”，菜单向下伸出视口并被 `.detail-pane` 裁掉（按钮不可见）；点页面空白或按 Escape 菜单仍开着。
   - 修复：[`src/components/GameDetail.vue:136`](../../../src/components/GameDetail.vue#L136) 起：菜单 `Teleport to="body"` 成 fixed 浮层并按按钮位置夹在视口内（下方不够则向上开）；监听 window click / keydown Escape / resize / scroll 关闭菜单，Escape 后把焦点还给“更多”按钮；样式见 [`src/styles.css:1020`](../../../src/styles.css#L1020)。
   - 验证：1120×720 与 900×600 的菜单 boundingBox 均完整在视口内且不被详情容器裁切；Escape、点击外部均关闭；“打开程序位置”仍正常调用。

4. **运行中（allowedActions 仅 `RUNNING`）仍显示“更多”按钮，点开是空菜单**
   - 修复：[`src/components/GameDetail.vue:136`](../../../src/components/GameDetail.vue#L136) 增加 `hasMoreActions`（EDIT / OPEN_LOCATION / UNLINK 任意可用才显示），没有更多动作时连同按钮和菜单都不渲染；动作集合变化时关闭已打开的菜单。
   - 验证：启动场景进入运行中后编辑/更换海报按钮为 0 个，“更多”按钮也不存在。

5. **保存成功 toast 固定在右下角，会持续盖住详情底部的“更多”按钮**
   - 现象：1120×720 首次保存后，toast 与详情底部的“更多”按钮重叠（截图 06 修复前可见），且 toast 不会自动消失，用户必须先手动关闭才能点到被盖住的按钮。
   - 修复：[`src/styles.css:1817`](../../../src/styles.css#L1817) 把 toast 的 `bottom` 从 22px 提到 100px，浮在底部操作区上方（遮挡的是信息面板的空白右缘，不再挡按钮）。
   - 验证：首次保存 toast 出现时断言它与 `.detail-footer button` 的矩形不相交；截图 06 为修复后效果。

## 仍未修 / 已知限制

- **弹窗焦点管理（可访问性，未修）**：`GameEditor`、`ActionDialog`、`StorageDialog` 没有在打开时把焦点移入弹窗、没有焦点陷阱、没有给背景 `#app` 设 `inert`；打开编辑器后 `document.activeElement` 仍是背景的“添加游戏”按钮，Shift+Tab 会回到背景控件。`role="dialog"`/`aria-modal`/labelledby 已存在，Escape 与点击遮罩也可用。该问题不影响本次鼠标点测；修复需要统一处理三个弹窗的焦点归还/循环，未在本轮展开。
- **右栏列表的右键菜单仅鼠标入口**：规格明确是右键列表项；`contextmenu` 事件可由键盘 Menu 键触发，但坐标与焦点没有专门验证。
- **没有真实验证 Tauri/Rust 后端**：本证据是浏览器注入替身验收，不证明 Rust 命令的真实路径规范化、真实文件选择器、真实图片解码、真实程序启动或 WebView2 渲染；这些需用 Tauri 构建与 Rust 测试/手工验收。
- 无头 Edge 会额外请求 `/favicon.ico` 并打印一条 404 `console.error`（Tauri 窗口没有浏览器标签页）；脚本只忽略这一条（按 console location 的 `/favicon.ico` 与 404 文案精确匹配），其它任何 console error、页面异常、失败请求、4xx/5xx 都会让场景失败。
- 替身为了速度只模拟了必要的行为：`preview_artwork` 返回夹具 PNG 的 data URL（海报按 1280×720、图标按 256×256），不解析真实图片格式/EXIF/ICO；`launch_game` 只改内存中的 `processState`，不启动进程；`open_location` 只记录调用。
