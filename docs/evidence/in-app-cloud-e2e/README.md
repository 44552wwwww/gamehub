# 应用内云端闭环真实日志（脱敏节选）

这些日志来自 `cargo test --test live_cloud_e2e -- --ignored --nocapture` 的终端输出，测试代码是临时验收文件，已从仓库移除（它引用本机专用路径与 DPAPI 文件，不应当作为产品测试/安装包内容）。测试只作用于 `D:\GameHub-TestData\cloud-e2e` 合成夹具，调用的是 GameHub 自己的后端公开 API，不是 T01 独立脚本。

| 文件 | 对应运行 | 说明 |
|---|---|---|
| `01-offload-and-restore.log` | 2026-12-25 21:24 +08:00 | **OFFLOAD 四步全部成功**，`removedBytes=9266`，云端列表 1 个快照，随后 **云端 RESTORE** 成功，`restoredFiles=2`。该次运行最后模拟新设备发现时遇到夸克 500 限流，测试因此在“新设备发现”处停止；不影响前面已断言成功的 OFFLOAD/RESTORE。之后冷却，未重做上传/释放。 |
| `02-newdevice-discovery.log` | 21:35 +08:00 单次重试 | 冷却后 `listCloudGames` 成功，`rootPresent=true games=1 warnings=3`，找到目标游戏与一个完整快照。之后计划调用因测试漏传 `bindingId` 而错误地按本地恢复去查找（`SNAPSHOT_NOT_FOUND`），属测试参数问题，不是云端/限流问题。 |
| `03-newdevice-mapped-restore.log` | 21:36 +08:00 | 修正参数后，使用新设备自己的 `bindingId` 计划 `source=CLOUD create=2`，任务 FINISHED，`restoredFiles=2`，`NEW_DEVICE_RESTORE_OK files=2 bytesA=4800 bytesB=4466`。没有再次上传或释放。 |
| `04-embedded-openlist-autoprovision.log` | 22:03 +08:00（0.2.0） | 内置 OpenList 隔离真实实例：自动启动/初始化，测试添加一个 Local 挂载代替用户完成的夸克授权，随后 `finish_embedded` 自动设策略/建目录/建专用 WebDAV 用户/真实 PROPFIND 并返回 `CONNECTED binding-...`；`connector.json` 不含明文管理员密码。详见 [内置 OpenList 连接器](../../内置OpenList连接器.md)。 |
| `05-cloud-backup-readable-real.log` | 22:29 +08:00（0.3.0） | 真实 OpenList/WebDAV 上 `CLOUD_BACKUP` 成功：三个步骤 FINISHED、error=null、`removedBytes=0`；本地 2 文件字节不变；`saveState=LOCAL`、`cloudState=AVAILABLE`、`primary=LAUNCH`；云端列出 1 个完整快照；旧 `OFFLOAD` 计划返回 `OFFLOAD_REMOVED/REPLAN`。OpenList 日志确认实际可读目录 `云备份验收夹具__game-cloud-backup-live-1798208976/snapshots/2026-12-25_22-29-36__snap-...`（夹具，不是用户真实游戏）。 |

`warnings=3` 是早期调试失败/限流留在云端的目录被严格校验跳过（没有完整 manifest+大小匹配 archive），不是成功快照；发现结果只列出一个完整游戏和一个完整快照。真实用户的游戏目录、存档与绑定未被这些测试修改。完整背景与边界见 [云端闭环验收报告](../../云端闭环验收报告.md)。
