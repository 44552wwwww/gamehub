# GameHub

Windows 本地游戏库与存档管理桌面端。技术栈为 Tauri 2 + Vue 3 + TypeScript + Rust，业务逻辑只在本机运行，不提供 HTTP 业务服务，不使用数据库。

## 当前实施拆分

详细范围、验收与明确不做项见 [docs/工作拆分.md](docs/工作拆分.md)。

1. **本地游戏库与桌面壳**：工程、IPC 契约、登记/编辑/解除登记、路径边界、配图、独立启动与单窗口界面。
2. **存档安全核心**：存档扫描/打包/校验/解包、任务持久化与幂等、恢复回滚、清空/撤销/释放、卸载清理。
3. **网盘与发布**：统一存储适配、夸克本机连接器验证、找回闭环、安装包与全量验收。

当前状态（2026-12-25）：

- 第一份已完成：可运行的 Tauri 单窗口、本地登记/编辑/解除登记、配图、启动与策略。
- 第二份的核心模块已实现并通过临时夹具测试：存档快照与安全解包、恢复回滚、清空/撤销/受控释放、幂等任务日志、卸载只读计划与模拟驱动。它们**尚未接入操作弹窗和执行命令**，因此当前界面不提供存档备份、恢复、清空或卸载按钮。
- 第三份已交付回环 WebDAV 契约、路径/凭据脱敏、先数据包后清单、独立回读校验及 fake transport 测试；**真实夸克 T01/T07 未验证**，界面保持“网盘：未连接”。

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
```

解除登记不会删除游戏目录、存档或配图。清空或释放存档也不会删除配图。

`pnpm test:ui` 使用本机 Edge 无头实例和仅存在于测试脚本的 IPC 替身，不会显示成真实网盘。
