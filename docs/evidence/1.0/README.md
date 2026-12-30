> 2026-12-30：已拉取远端最新 master `bab10d3` 并重新构建。远端将 Tauri bundle 目标设为 `nsis`，本次只产出 NSIS + exe；旧 MSI 已从候选目录和 GitHub Release 移除。

# GameHub 1.0.0 验收记录（2026-12-29，复查修复后最终候选）

## 复查后修复的实际问题

- 纸面（paper）主题的大屏顶栏、导航、首页快捷按钮 hover 变成白字，图标在浅色背景上“消失”。根因是 paper 把 `--mint` 设为 white，而通用 hover 用了 `color: var(--mint)`；已在 `bigPictureAppearance.css` 加 paper 专用 hover/focus 覆盖，选中导航仍白字深底。
- 大屏音效设置入口原来只在桌面左上角齿轮里，不易找。现在从大屏「大屏外观 / 画板」面板里即可进入「界面音效设置」，仍保留桌面设置入口；关闭设置回到同一大屏会话，并立即重载所选音效。
- 绑定过账号但断网退出时，原 `require_operational_binding` 会要求最近检查成功，导致拿不到绑定 id、不会生成待传队列。现在 `create_exit_auto_snapshot` 和 `list_auto_backup_queue` 使用已保存的 `active_binding_id` 记录待传；真正上传仍须通过可操作绑定检查。
- 修正 `has_cloud_backup` 及删除确认项/警告在源码中固定为 false/始终要求无云确认的问题（由 Rust 全库测试发现）。

- 真实 Tauri CSP 拦截了音效 WAV 的 fetch：`connect-src` 只有 `ipc: http://ipc.localhost`，没有 `'self'`。设置试听用 `<audio>` 不受 connect-src 限制所以能响，大屏 `fetch+decode` 则被拦并静默回退合成音。已在 `tauri.conf.json` 的 connect-src 加入 `'self'`；并在真实 Tauri WebView 重载后复验抓到 4 个 WAV 请求且 decode 全部成功。此前浏览器验收用 Vite preview 没有 Tauri CSP 响应头，也未断言 fetch/decode 与实际播放 buffer，这是漏检原因。现在 verify 脚本会读取真实 `tauri.conf.json` CSP 作为响应头，并注入 AudioContext 探针断言实际播放的 buffer 时长。

- 结束游戏按用户要求复用原主按钮：桌面在 RUNNING 时「开始游戏」变为可点击「结束游戏」，停止后恢复「开始游戏」；大屏主按钮同样切换，不再添加额外按钮。后端 `terminate_game` 仅在 pid+创建时间匹配 GameHub 跟踪的进程时终止并等待 STOPPED，随后触发退出自动备份。

## 已执行的自动验证

- `pnpm typecheck`：通过
- `pnpm test:unit`：20 个测试文件 / **167 项通过**
- `cargo test --manifest-path src-tauri\Cargo.toml --lib --locked`：**267 项通过 / 0 失败**
- `pnpm build`（1.0.0）：通过，产出 `dist/`
- 浏览器构建产物验收：`node tests/ui/verify-1.0-built.mjs`，Vite preview + Edge headless 加载 `dist`，使用测试专用 Tauri IPC mock；**48 项通过**
  - 设置显示 v1.0.0，桌面设置存在「大屏 UI 音效」
  - 4 个动作行，30 个 Nintendo 音效 WAV 可选，默认 move=tick，切换后 localStorage 按动作持久化，恢复默认有效
  - 云连接首次使用显示「连接夸克」「暂时跳过」「高级设置（端口 / WebDAV）」
  - 本地快照可填写备注「最终 Boss 前」并保存，永久保留开关可勾选
  - 大屏以 paper 皮肤打开，顶栏、非当前导航、快捷按钮 hover 前后计算颜色一致且不是白色（不消失）
  - 大屏「大屏外观」面板包含「界面音效设置」入口，可打开四动作弹窗，关闭后回到同一大屏
- 在真实 Tauri CSP 响应头下，默认 4 个 WAV 全部 decode 成功；从画板把 move 改成 home 后重新 decode 成功；按方向键实际播放的 buffer 是 1.070s 的 home，不是旧 tick/合成音
- 桌面运行中主按钮显示可点击「结束游戏」，点击后 mock 状态变 STOPPED、按钮恢复「开始游戏」；大屏 paper+cards 主按钮显示「结束游戏」，点击后恢复「开始游戏」
  - mock 无未知 IPC 错误、页面无异常
- 截图（已逐张查看）：

| 文件 | 内容 |
|---|---|
| [01-ui-sound-settings.png](./01-ui-sound-settings.png) | UI 音效设置弹窗，四个动作与 30 个 Nintendo 库选项 |
| [02-quark-connect-first-use.png](./02-quark-connect-first-use.png) | 夸克首次连接：连接夸克 / 暂时跳过 / 高级设置 |
| [03-local-snapshot-note-keep.png](./03-local-snapshot-note-keep.png) | 本地快照备注「最终 Boss 前」+ 永久保留已勾选 |
| [04-big-picture-appearance.png](./04-big-picture-appearance.png) | 大屏外观 / 画板面板，界面音效设置入口 |
| [05-big-picture-sound-settings.png](./05-big-picture-sound-settings.png) | 从大屏外观打开的四动作音效设置弹窗 |
| [06-desktop-end-game.png](./06-desktop-end-game.png) | 桌面运行中：原「开始游戏」主按钮变成「结束游戏」 |
| [07-big-picture-end-game.png](./07-big-picture-end-game.png) | 大屏运行中：原主操作变成「结束游戏」（paper+cards） |

完整机器可读断言见 [run-report.json](./run-report.json)。

## 构建产物（本地候选，未发布）

来源构建：`pnpm tauri build`（手动触发）→ 成功；`beforeBuildCommand` 重新运行了 `pnpm build`。
候选目录：`D:\GameHub-env\release\candidate-1.0.0\`（**没有覆盖 `release\final`，没有上传 GitHub Release，没有推送**）

| 文件 | 字节 | SHA256 |
|---|---:|---|
| `GameHub_1.0.0_x64-setup.exe` | 51,681,114 | `3aea7ff665aa1ba67c14d3db7c4aa1bc489a32e3736d0394cf10cdc54c0e1d9d` |
| `gamehub.exe` | 29,800,448 | `ff6a3466b1451d52bc323a627d056d641fa141e9aec8c80b96ebabccdd32d166` |

`gamehub.exe` FileVersion=1.0.0，ProductVersion=1.0.0，ProductName=GameHub。
两个安装包当前 Authenticode 状态为 **NotSigned**（本项目构建未配置签名证书）。
构建日志：`D:\GameHub-env\logs\build-1.0.0-20261230-r6.log`（也在候选目录副本）。

## 仍需人工真机验收（自动测试不能替代）

以下外部/硬件验收本轮没有真实执行，发布前必须人工确认：

- 真实夸克账号扫码/授权（含自动取得授权结果与返回后检测连接）
- Windows 10/11 真机独立存档、真实手柄导航/焦点恢复
- 真实断网退出 → 重启补传 → 原快照保持一致；真实上传结果未知的原请求核对
- 从 0.7.6 实际安装升级到 1.0.0 后游戏/时长/偏好保留

浏览器验收使用 mock IPC，不证明真实 Rust 文件系统、WebDAV、进程启动或 WebView2 渲染。
没有自动发布，需人工确认后再发布。
