# GameHub 界面验收：无头 Edge + Vite + Tauri IPC 浏览器替身

这套脚本只存在于测试。它不会打包进 `dist/` 或 Tauri bundle，也不会被 `src/` 下的任何生产代码引用。

```powershell
pnpm test:ui
```

脚本在一次运行里完成：

1. **启动自己的 Vite dev server**：默认 `http://127.0.0.1:1420/`。如果 1420 已被占用，脚本不杀任何进程，而是向系统申请一个空闲端口并打印实际地址，再用 Playwright 导航确认页面可用。
   也可以显式复用已经在跑的 GameHub dev server（脚本会先确认页面 `<title>` 是 `GameHub`，此时不启动、不关闭服务器）：

   ```powershell
   $env:GAMEHUB_UI_BASE_URL = 'http://127.0.0.1:1420/'
   pnpm test:ui
   ```

2. **启动本机 Edge 的无头实例**：使用 `playwright-core` 的 `chromium.launch({ executablePath, headless: true })`，不下载浏览器。脚本依次检查：

   - `GAMEHUB_EDGE_PATH`（可选覆盖）
   - `%PROGRAMFILES(X86)%\Microsoft\Edge\Application\msedge.exe`
   - `C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe`
   - `%PROGRAMFILES%\Microsoft\Edge\Application\msedge.exe`
   - `%LOCALAPPDATA%\Microsoft\Edge\Application\msedge.exe`

3. **在页面脚本运行前注入 IPC 替身**（`page.addInitScript(createMockBackend, …)`）：

   - `window.__TAURI_INTERNALS__.invoke`。`@tauri-apps/api` v2 的 `invoke(cmd, args)` 实现就是
     `return window.__TAURI_INTERNALS__.invoke(cmd, args, options)`（见 `node_modules/@tauri-apps/api/core.js`），
     所以生产代码里的 `src/ipc/client.ts` 走的仍是真实的解包/`input` 包装代码，只是最终落到替身。
   - `window.__GAMEHUB_MOCK__`：只给测试断言用的只读快照和故障注入接口。生产代码不引用它。
   - 替身状态只存在该页面的 JS 内存里；每个场景开新的浏览器 context，所以场景之间天然隔离，不会读写真实 `%LOCALAPPDATA%\GameHub`。

4. **跑 6 个场景、断言 mock 契约、截图**，然后无论通过与否都在 `finally` 里关闭浏览器和自己启动的 Vite，不遗留后台进程。

5. 写出 `docs/evidence/ui/*.png` 与 `docs/evidence/ui/run-report.json`（断言数、场景结果、每张截图的宽高和字节数）。

> `pnpm test:ui` 会用 `tests/ui/fixtures/*.png` 作为“选图预览”的 data URL 夹具，所以不依赖网速或任何个人文件。
> 配图夹具可用 `python tests/ui/fixtures/generate_fixtures.py`（Pillow + numpy）重新生成；平时不需要重新生成。

## 替身覆盖的真实命令

`src/ipc/contracts.ts` 的 `COMMAND_NAMES` 中每一条都有处理分支：

| 命令 | 替身行为 |
|---|---|
| `get_bootstrap` | 返回 `{schemaVersion:'1.0', games:[summary], storage, tasks:[]}`，`storage` 永远是 `DISCONNECTED` |
| `list_games` | 返回摘要列表（当前 UI 不调用） |
| `get_game` | 按 `gameId` 返回详情，找不到返回 `GAME_NOT_FOUND` |
| `begin_edit` / `cancel_edit` | 在页面内存维护 `editId` 草稿、选择凭据和预览；失效草稿返回 `DRAFT_EXPIRED` |
| `pick_local` | 按 `purpose` 返回固定夹具路径，不打开真实文件对话框；`selection` 为 `null` 表示用户取消 |
| `preview_artwork` | 校验草稿/选择凭据后用 PNG 夹具的 data URL 返回预览，不引用原选图路径 |
| `save_game` | 按契约校验名称、修订号、程序重复、存档根用途/混合目录/重叠和外观 choice；成功后更新内存库 |
| `unlink_game` | 只从内存库移除登记；不删除任何“文件” |
| `launch_game` | 只把内存里 `processState` 改为 `RUNNING`，返回假 pid；不启动任何进程 |
| `open_location` | 只记录调用；不打开资源管理器 |

所有响应严格保持 `{ok:true,data}` / `{ok:false,error:{code,message,next,taskId:null}}` 与 camelCase 字段；每次 invoke 都记录 `argKeys`，测试断言它恰好是 `['input']`（除 `input` 外没有第二个参数）。

替身自身也会产生贴近后端文案的业务失败，供错误路径点测：

- `PROGRAM_ALREADY_REGISTERED`：新程序路径已被另一款游戏登记（文案带已有游戏名）
- `ROOT_MIXED_DIRECTORY`：把包含程序的目录或它的上级目录选作存档目录
- 以及 `INVALID_NAME`、`REVISION_CONFLICT`、`GAME_RUNNING`、`ROOT_OVERLAP`、`ROOT_INVALID`、`ROOT_SELECTION_INVALID`、`SELECTION_INVALID`、`ARTWORK_PREVIEW_REQUIRED` / `ARTWORK_PREVIEW_INVALID` / `ARTWORK_SLOT_MISMATCH`、`GAME_NOT_FOUND`、`DRAFT_EXPIRED` 等边界校验

`window.__GAMEHUB_MOCK__` 还提供 `failNext(command, error)`（一次性注入任意业务失败）与 `setPick(purpose, path)`（覆盖下一次文件选择返回的路径）供脚本使用。它从不返回 `CONNECTED` 状态，也没有上传/快照列表的假数据。

## 场景（`run-ui-qa.mjs`）

| # | 场景 | 主要断言 |
|---|---|---|
| 1 | 回退详情 + 长路径 + 右键菜单 | 无海报/图标时的首字回退与字形回退；长路径折叠截断 → 点击展开换行 → 收起；右键菜单完整可见并能打开编辑 |
| 2 | 主流程：空库→添加→取消不改旧图→编辑保存→网盘→更多→移出→空库 | 见下 |
| 3 | 最小窗口 900×600 | 页面无溢出；顶栏 4 项不重叠；状态卡 2 列；更多菜单在视口内且不被滚动容器裁切；编辑弹窗/单列外观区/底部保存按钮可见 |
| 4 | 业务错误留在编辑器 | `PROGRAM_ALREADY_REGISTERED`、`ROOT_MIXED_DIRECTORY` 显示在编辑器内且不关闭；草稿/输入保留；修正后可以成功保存 |
| 5 | 启动 → 运行中 | 主按钮调用 `launch_game` 并进入运行中；主按钮禁用、标签/列表“运行中”；运行中不提供编辑按钮，也没有空的“更多”菜单 |
| 6 | `get_bootstrap` 失败 → 重试 | 显示错误页而不是空库；说明“没有创建空库”；点“重试读取”后恢复空库 |

主流程（场景 2）逐步点测：

- 空库：主区域只有 1 个“添加游戏”按钮；顶栏可见“添加游戏 / 从网盘找回 / 网盘：未连接”。
- 添加：`选择程序` → 名称自动预填 `FogValley` → 改名为“雾谷纪行”；添加存档目录；分别选海报、图标得到 data URL 预览与“待保存新图”；保存。
- 保存后：列表 + 详情出现；海报/图标与预览一致且真实解码（1280×720 / 256×256）；`save_game` 请求为 camelCase、`rootId:null + selectionId`、程序 `selectionId`、外观 `REPLACE + previewId`。
- 编辑取消：改名 + 换海报预览 → 取消 → 名称/海报/列表都不变，未调用 `save_game`，调用了 `cancel_edit` 清草稿；再次打开编辑已恢复旧值。
- 编辑保存：改名“雾谷纪行：重制版”、添加存档文件、换海报 + 换图标、拖动海报调整可见区域（预览的 `background-position` 随 `posterFocus` 改变）→ 点“居中可见区域” → 保存 → 列表/详情标题、海报、图标、2 个存档根、`revision=2`、`rulesVersion=2` 全部更新；旧根以 `rootId` 保留，新根以 `selectionId` 提交。
- 网盘：顶栏“从网盘找回”和状态 chip 都只打开“网盘尚未连接”说明；状态是未连接；没有已连接状态元素、假上传入口或假快照；Escape / “知道了”可关。
- 更多菜单：打开后完整位于视口内；Escape、点击外部都关闭；“打开程序位置”调用 `open_location({gameId})`。
- 移出：更多 → 移出列表 → 确认弹窗带游戏名与“不删除游戏程序/存档/配图”说明；先“取消”游戏仍在，再确认 → 回到空库；`unlink_game` 带 `requestId`；mock 库为空、无残留草稿。

## 环境变量

| 变量 | 作用 |
|---|---|
| `GAMEHUB_EDGE_PATH` | 指定 Edge `msedge.exe` 的绝对路径（默认自动探测） |
| `GAMEHUB_UI_BASE_URL` | 复用已在运行的 GameHub dev server；设置后脚本不启动/不关闭 Vite |

## 截图与报告

- 证据目录：[`docs/evidence/ui/`](../../docs/evidence/ui/README.md)
- 机器可读结果：[`docs/evidence/ui/run-report.json`](../../docs/evidence/ui/run-report.json)
- 除明确标注 `900x600` 的最小窗口对照外，所有截图都是 **1120×720**（脚本从 PNG IHDR 读取实际宽高并断言）。

## 已知的测试环境细节与未覆盖范围

- 无头 Edge 在网页上下文之外请求 `/favicon.ico` 并打印一条 404 `console.error`；Tauri 窗口没有浏览器标签页，因此脚本只忽略**位置 URL 正好是 `/favicon.ico` 且文案是 404** 的这一条，其它任何 `console.error`、页面异常、失败请求或 4xx/5xx 都会让场景失败。
- 浏览器 viewport 对应 WebView 内容区（1120×720 / 900×600），包含 Tauri 配置的默认/最小尺寸；没有包含系统标题栏像素。
- 这是**浏览器注入替身**验收：不证明真实 Rust 命令的路径规范化、文件选择器、图片解码、进程启动或 WebView2 渲染。真实后端需要另用 Tauri 构建与 Rust 测试/手工验收。
- 替身不模拟真实磁盘、真实 exe、真实网盘；每次 `pick_local` 返回固定夹具路径；`launch_game` 不会启动程序。
- 未覆盖：键盘焦点陷阱/弹窗 `inert`（见证据目录的“仍未修 / 已知限制”）、真实运行中进程的退出轮询、大于 80 字符名称在 hero 中的极端换行、真实图片格式/大小边界（这些由 Rust 侧测试覆盖）。
