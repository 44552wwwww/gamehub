# GameHub 1.0.0 验收记录（2026-12-29）

## 已执行的自动验证

- `pnpm typecheck`：通过
- `pnpm test:unit`：20 个测试文件 / **157 项通过**
- `cargo test --manifest-path src-tauri\Cargo.toml --lib --locked`：**264 项通过 / 0 失败**（246.79s）
- `pnpm build`（1.0.0）：通过，产出 `dist/`
- 浏览器构建产物验收：`node tests/ui/verify-1.0-built.mjs`，Vite preview + Edge headless 加载 `dist`，使用测试专用 Tauri IPC mock；**19 项通过**
  - 设置显示 v1.0.0
  - 设置存在「大屏 UI 音效」，4 个动作行
  - 30 个 Nintendo 音效 WAV 可选，默认 move=tick，切换后 localStorage 按动作持久化，恢复默认有效
  - 云连接首次使用显示「连接夸克」「暂时跳过」「高级设置（端口 / WebDAV）」
  - 本地快照可填写备注「最终 Boss 前」并保存，永久保留开关可勾选
  - mock 无未知 IPC 错误、页面无异常
- 截图（已逐张用图片查看器检查）：

| 文件 | 内容 |
|---|---|
| [01-ui-sound-settings.png](./01-ui-sound-settings.png) | UI 音效设置弹窗，四个动作与 30 个 Nintendo 库选项 |
| [02-quark-connect-first-use.png](./02-quark-connect-first-use.png) | 夸克首次连接：连接夸克 / 暂时跳过 / 高级设置 |
| [03-local-snapshot-note-keep.png](./03-local-snapshot-note-keep.png) | 本地快照备注「最终 Boss 前」+ 永久保留已勾选 |

完整机器可读断言见 [run-report.json](./run-report.json)。

## 构建产物（本地候选，未发布）

来源构建：`pnpm tauri build`（手动触发）→ 成功；`beforeBuildCommand` 重新运行了 `pnpm build`。
候选目录：`D:\GameHub-env\release\candidate-1.0.0\`（**没有覆盖 `release\final`，没有上传 GitHub Release，没有推送**）

| 文件 | 字节 | SHA256 |
|---|---:|---|
| `GameHub_1.0.0_x64_en-US.msi` | 72,220,672 | `e6cbc697c311935f9a3e04105320974d43dcbd58eedc611b58d7ba22f831e07f` |
| `GameHub_1.0.0_x64-setup.exe` | 51,671,166 | `46c88c863d6b16e07bb60344941fd8006a2031fdcde52e09a6e84eade7cda556` |
| `gamehub.exe` | 29,800,448 | `7683ed315ff89c16dec5c705cb2bb6f1ef443cc9adc29bdc3fd5cc86674fd411` |

`gamehub.exe` FileVersion=1.0.0，ProductVersion=1.0.0，ProductName=GameHub。
两个安装包当前 Authenticode 状态为 **NotSigned**（本项目构建未配置签名证书）。
构建日志：`D:\GameHub-env\logs\build-1.0.0-20261229.log`（也在候选目录副本）。

## 仍需人工真机验收（自动测试不能替代）

以下外部/硬件验收本轮没有真实执行，发布前必须人工确认：

- 真实夸克账号扫码/授权（含自动取得授权结果与返回后检测连接）
- Windows 10/11 真机独立存档、真实手柄导航/焦点恢复
- 真实断网退出 → 重启补传 → 原快照保持一致；真实上传结果未知的原请求核对
- 从 0.7.6 实际安装升级到 1.0.0 后游戏/时长/偏好保留

浏览器验收使用 mock IPC，不证明真实 Rust 文件系统、WebDAV、进程启动或 WebView2 渲染。
没有自动发布，需人工确认后再发布。
