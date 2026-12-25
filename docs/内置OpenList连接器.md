# GameHub 0.2.0 内置 OpenList 连接器

## 用户流程（不再需要手动安装/填 WebDAV）

1. 打开 GameHub 顶栏“从网盘找回”（或网盘状态）。
2. 点 **“一键启动内置 OpenList 并打开授权页”**。
3. GameHub 在后台启动安装包自带的 OpenList（仅 `127.0.0.1` 随机回环端口），自动完成首次管理员初始化，并立即用默认浏览器打开 OpenList 自己的页面。GameHub 会显示本次生成的本机 OpenList 管理员账号/密码，供在该页面登录。
4. 用户在 OpenList 页面按它自己的流程登录/扫码完成**本人**的夸克授权，添加并启用一个正常存储。GameHub 不阅读用户的浏览器 Cookie、夸克令牌、OpenList 数据目录或授权令牌。
5. 回到 GameHub 点 **“我已完成，自动连接”**。GameHub 自动：
   - 通过 OpenList 本机管理 API 找到正常工作的存储（多个时优先 Quark 驱动）；
   - 将该存储的目录缓存设为 0、WebDAV 策略设为 `native_proxy`；
   - 在该存储下创建 `GameHub/runs`；
   - 创建随机的专用 WebDAV 用户（`base_path=<挂载路径>/GameHub`，最小所需权限），随机密码不显示；
   - 调现有已验证 `cloud::connect_storage` 走真实回环 PROPFIND，并将密码用 Windows DPAPI 保存为 GameHub 绑定；
   - 关闭此向导后即可按原流程上传并释放/云端恢复。不需要填地址、前缀、用户名或密码。
6. 关闭 GameHub 时会结束自己启动的 OpenList 子进程。临时崩溃残留只监听回环；下次点一键启动会复用同一随机端口/数据目录。

已有自带 OpenList 的用户仍可在“高级手动连接”里填原有 WebDAV（默认折叠）。

## 实现细节

- 模块：`src-tauri/src/embedded_openlist.rs`，Tauri 命令：`start_embedded_openlist`、`open_embedded_openlist`、`finish_embedded_openlist`（IPC 逻辑名 `startEmbeddedOpenList` 等）。
- 运行时目录：`%LOCALAPPDATA%\GameHub\embedded-openlist\`（或隔离 `GAMEHUB_DATA_DIR` 下）。包含 OpenList 配置/数据库/日志和 `connector.json`（仅端口、管理员用户名）；管理员密码只存 `admin.password.dpapi`（当前 Windows 用户 DPAPI）。运行数据/令牌不在安装包、不提交 Git。
- 子进程：`openlist.exe --data <GameHub embedded-openlist> server`，`current_dir` 为该目录，`CREATE_NO_WINDOW`，工作目录隔离；端口由系统空闲回环端口分配。应用退出事件调用 `stop_managed()`。
- 管理员初始化：OpenList v4.2.10 首次启动不再自动建管理员；模块用其官方公共接口 `GET /api/public/init_status` + `POST /api/public/init/setup`，用户名 `admin`、每次全新随机密码（DPAPI 保存）。
- 自动配置：管理登录 `POST /api/auth/login`（token 原样放 `Authorization`，不是 Bearer）；`GET /api/admin/storage/list`；`POST /api/admin/storage/update` 设置 `cache_expiration=0`/`webdav_policy=native_proxy`（不记录响应体，因为包含驱动私有 addition）；`POST /api/fs/mkdir`；`POST /api/admin/user/create`（role=0, permission=904, base_path 限定）；最后调 `cloud::connect_storage`。
- 只向回环地址发 HTTP（`reqwest::blocking` + `no_proxy`，服务地址 `127.0.0.1:<port>`）；外部浏览器 URL 仅由端口数字拼成，不接收用户输入 URL。
- 启动错误/超时会给出明确 `EMBEDDED_OPENLIST_*` 业务错误；不会把 OpenList 响应正文或驱动 addition 放入日志/错误/返回值。

## 许可与再分发

- 随安装包分发的是未经修改的 **OpenList v4.2.10** Windows amd64（实测二进制 SHA-256 `23578aabc8e04770fc75b705e7ad50f7391b03f6ec7f68957fa89b7b03b3761d`，163.77 MiB）。上游为 **AGPL-3.0**（[OpenList 仓库](https://github.com/OpenListTeam/OpenList)、[官方条款说明](https://doc.oplist.org/terms)）。
- 安装包资源包含 `openlist/LICENSE`（完整 AGPL-3.0 文本）、`openlist/THIRD_PARTY_NOTICES.md`、`openlist/openlist.exe.sha256`，连接界面也标注版本/许可/源码地址。对应源码获取：https://github.com/OpenListTeam/OpenList/tree/v4.2.10 。GameHub 未修改 OpenList；如后续修改，必须按 AGPL-3.0 标注修改并提供修改后的对应源码。
- 二进制不进 Git（`.gitignore`），正式发布时由 `pnpm openlist:prepare`（`scripts/openlist/fetch-embedded.ps1`）从官方 v4.2.10 release 下载并逐层核对 zip SHA-256 与解包后的 exe SHA-256；亦可 `-LocalExe` 指定本地已核对哈希的官方依赖。然后 `pnpm tauri build` 通过 `bundle.resources` 打入安装包。
- 安装包体积因此明显增大（OpenList exe 163.77 MiB，压缩后安装包约几十~一百多 MiB），这是内置方案预期的代价；哈希/大小以新构建报告为准。

## 已验证（隔离合成挂载，不涉个人账号）

真实运行模块（临时测试代码已移除，脱敏输出见 `docs/evidence/in-app-cloud-e2e/04-embedded-openlist-autoprovision.log`）：

- `start_embedded` 自动启动 OpenList v4.2.10 隔离实例（随机回环端口 16349），生成管理员并用 DPAPI 保存，`START phase=RUNNING`。
- 以管理员在隔离 OpenList 内通过官方 API 新增一个 `Local` 测试存储，模拟“用户在 OpenList 页面添加好一个正常存储”。
- `finish_embedded` 返回 `phase=CONNECTED binding=Some("binding-3ed47a3de113488e8f2b")`；说明自动更新策略/建目录/建专用 WebDAV 用户/DPAPI 绑定/真实回环 PROPFIND 全部成功。
- 通过自动绑定执行真实 `cloud::list_cloud_snapshots` 成功返回空目录语义（directoryPresent=false）；连接已走通。
- `connector.json` 只含端口和管理员用户名，**不含明文管理员密码**；测试结束 `stop_managed` 结束 OpenList 子进程。

**尚未自动化的部分**：真实夸克账号的扫码/令牌授权及 QuarkOpen 驱动添加仍由用户本人在 OpenList 官方页面完成（无法替用户绕过授权/验证码）。上述真实测试用的是 Local 挂载，用来验证自动启动/绑定链；没有把用户的私密夸克令牌复制进嵌入式测试实例，也没有用新的夸克账号重复 T01。界面“启动→打开页面→自动连接”由 Vitest（+1 组件测试）和 Edge headless 基线验证；原 0.1.0 真实云端 OFFLOAD/RESTORE 证据保持有效。

## 没有改变的安全边界

- 不包含、不读取、不展示 Quark Cookie/Token/OpenList addition；不向公网监听；不把任何个人数据打包。
- 自动生成的 OpenList 管理员密码仅在 GameHub 当前对话框内存中展示给用户，供登录本机 OpenList 页面；保存只有 DPAPI 密文。专用 WebDAV 随机密码不显示，只进入 DPAPI 绑定。
- OpenList 是第三方程序；其自身安全、夸克限流、上游更新风险不因内置而消失。默认 Windows SmartScreen 仍可能提示 NotSigned。
