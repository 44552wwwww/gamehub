# GameHub

Windows 本地游戏库与存档管理桌面端。技术栈为 Tauri 2 + Vue 3 + TypeScript + Rust，业务逻辑只在本机运行，不提供 HTTP 业务服务，不使用数据库。

## 当前实施拆分

详细范围、验收与明确不做项见 [docs/工作拆分.md](docs/工作拆分.md)。

1. **本地游戏库与桌面壳**：工程、IPC 契约、登记/编辑/解除登记、路径边界、配图、独立启动与单窗口界面。
2. **存档安全核心**：存档扫描/打包/校验/解包、任务持久化与幂等、恢复回滚、清空/撤销/释放、卸载清理。
3. **网盘与发布**：统一存储适配、夸克本机连接器验证、找回闭环、安装包与全量验收。

第二、三份尚未实现，界面不会将其显示为已可用。

## 开发命令

```powershell
pnpm install
pnpm typecheck
pnpm test:unit
pnpm build
pnpm tauri dev
```

Rust / MSVC / Windows SDK 由用户另开的窗口安装。本仓库代码不自动安装系统工具链。

## 本地数据

运行数据位于 `%LOCALAPPDATA%\GameHub`（可以用 `GAMEHUB_DATA_DIR` 仅用于隔离测试）：

```text
library.json
library.json.bak
artwork/{gameId}/...
```

解除登记不会删除游戏目录、存档或配图。清空或释放存档也不会删除配图。
