# GameHub T01 离线自测报告

> **仅离线单元测试 + 本地回环 mock。不是真实网盘验收，也没有生成/上传 2 GiB 对象。**

- 执行完成（UTC）：2026-12-25T11:48:07.490Z
- PowerShell：7.7.1 / Core；运行时：.NET 11.0.1
- pwsh 路径：D:\GameHub-env\t01\.tools\pwsh-7.7.1\pwsh.exe
- 结果：**PASS 68 / FAIL 0 / 总计 68**
- 自测产物根：scripts/t01/.selftest/artifacts

## 检查项

| # | 结果 | 检查 | 详情 |
|---:|---|---|---|
| 1 | PASS | 所有工具脚本 PowerShell 7 语法解析通过 |  |
| 2 | PASS | 静态检查：无总时长超时/禁代理/禁重定向/禁缓存/禁用 cookie |  |
| 3 | PASS | Full 常量严格为 2147483648 字节 |  |
| 4 | PASS | BaseUrl 接受 localhost / 127.x / ::1 的 http(s) |  |
| 5 | PASS | BaseUrl 拒绝非回环/userinfo/query/fragment/点段/编码斜杠等 | 误接受= |
| 6 | PASS | BaseUrl 拒绝均以 ArgumentException 抛错 |  |
| 7 | PASS | TestPrefix 接受相对安全段（含中文） |  |
| 8 | PASS | TestPrefix 拒绝绝对/穿越/空段/反斜杠/特殊字符/超长/超段数 | 误接受= |
| 9 | PASS | Join-T01Uri 拼接位于 BaseUrl 路径之下 | http://127.0.0.1:5244/dav/GameHub/t01/t01-20261225-111111-abcdef12/small-1048576.bin |
| 10 | PASS | Join-T01Uri 对 Unicode 段做百分号编码 | http://127.0.0.1:5244/dav/%E6%B5%8B%E8%AF%95/%E4%B8%93%E7%94%A8-01/r1/x.bin |
| 11 | PASS | Join-T01Uri 拒绝越界/分隔符/编码字符段 | 误接受= |
| 12 | PASS | 产物相对路径解析到默认数据目录内 | scripts/t01/.t01/evidence/x.txt |
| 13 | PASS | 默认状态路径在默认数据目录内 | scripts/t01/.t01/state/t01-state.json |
| 14 | PASS | 产物路径拒绝数据目录之外的位置（含工具目录内 tracked 文件） | rejected=3/3 |
| 15 | PASS | 证据脱敏：Authorization/Cookie/Password/Token 值与 URL userinfo 不残留 |  |
| 16 | PASS | 证据脱敏不修改原对象且保留 SHA-256 |  |
| 17 | PASS | Protect-T01Url 去掉 userinfo/query/fragment | http://127.0.0.1:5244/dav |
| 18 | PASS | 1 MiB 确定性文件长度正确 |  |
| 19 | PASS | 1 MiB 确定性文件 SHA-256 等于固定期望值 | 8793903f3b6751b97586290e015f24c8459480ae8dbe34f0a5b6062289645e40 |
| 20 | PASS | 生成时流式 SHA-256 与回读磁盘 SHA-256 一致 |  |
| 21 | PASS | 1 MiB 文件非稀疏（未设置 SparseFile 属性） |  |
| 22 | PASS | 同种子重复生成哈希一致 |  |
| 23 | PASS | 不同种子生成不同内容 |  |
| 24 | PASS | Get-T01DeterministicBytes 1 MiB 摘要与文件一致 | 8793903f3b6751b97586290e015f24c8459480ae8dbe34f0a5b6062289645e40 |
| 25 | PASS | 生成器偏移可寻址（不同偏移字节不同） |  |
| 26 | PASS | 生成器拒绝非 16 对齐的偏移 |  |
| 27 | PASS | 状态 JSON 往返后时间戳仍是字符串（DateKind String） |  |
| 28 | PASS | pwsh -File ... -? 与 -Help 都显示手写帮助且退出 0 |  |
| 29 | PASS | Probe 退出 0 且证据写入并标记 mock |  |
| 30 | PASS | Probe：身份可识别（mock 返回 current-user-principal），其余能力保持未知 |  |
| 31 | PASS | Probe 没有任何写步骤/写标记 |  |
| 32 | PASS | Probe 不创建状态文件 |  |
| 33 | PASS | Small 未带 -AllowWrite 被拒绝（退出 2）且未发写请求 |  |
| 34 | PASS | Small -AllowWrite 退出 0 | exit=0 |
| 35 | PASS | Small 摘要：身份/读写/回读/下载续传=verified，重启/上传续传=unknown |  |
| 36 | PASS | Small 证据：MKCOL 201、PUT 201/204、PROPFIND 207、完整 GET 200 |  |
| 37 | PASS | PUT 实际从本地流读取 1048576 字节且只发一次 |  |
| 38 | PASS | 回读使用全新 HttpClient（freshSession）、禁缓存、cache-bust nonce |  |
| 39 | PASS | 完整 GET 实际字节 1048576、SHA-256 与本地基准一致且无重试 |  |
| 40 | PASS | 本地生成步骤 1 MiB、非稀疏、哈希一致 |  |
| 41 | PASS | 状态：runId 唯一格式与对象键在专用前缀下 |  |
| 42 | PASS | 状态：对象长度 1048576、SHA-256 固定期望、upload=uploaded、readback=verified |  |
| 43 | PASS | 本地 1 MiB 基准副本保留且长度/摘要匹配 |  |
| 44 | PASS | mock 存储确有新 runId 目录下的 1 MiB 对象且摘要一致 |  |
| 45 | PASS | mock 日志：发生一次 MKCOL 与一次 PUT（无重发） |  |
| 46 | PASS | Recheck 只凭状态文件也退出 0 | exit=0 |
| 47 | PASS | Recheck 后重启重连=verified、回读可信=verified、详情为同一启动会话 |  |
| 48 | PASS | Recheck 记录独立新进程、实际完整 GET 读取 1048576 字节且 SHA 一致、bootChanged=false |  |
| 49 | PASS | Recheck 证据：新会话完整 GET 200、SHA 一致、状态文件对象数仍为 1 |  |
| 50 | PASS | SmallResume 退出 0 且下载续传=verified |  |
| 51 | PASS | 下载续传：强 ETag、206、Content-Range、后缀 SHA-256、版本前后一致 |  |
| 52 | PASS | 续传 GET 使用 If-Match、全新会话与禁缓存 |  |
| 53 | PASS | 同一 StateFile 的第二个 Small 对象复用 runId，跳过 MKCOL，不再新建目录 |  |
| 54 | PASS | 第二个 Small 对象：未出现新的 MKCOL，有 8 KiB 对象回读 SHA 一致 |  |
| 55 | PASS | 第二个 Small 证据无新的 write.mkcol 步骤，且有 write.rundir-check 207 |  |
| 56 | PASS | ProtectedEnv（DPAPI）认证成功且 Probe 仍只读 |  |
| 57 | PASS | 错误凭据 Probe 退出 1、身份 failed、鉴权失败不重试 |  |
| 58 | PASS | 同一 StateFile 重复 Small 被拒（防覆盖对象，退出 2，无新写请求） |  |
| 59 | PASS | 远端内容损坏时 Recheck 退出 1，回读可信/重启重连均失败 |  |
| 60 | PASS | 损坏检测：GET 200 但实际 SHA-256 不等于期望、shaMatch=false、状态记录复核失败 |  |
| 61 | PASS | 服务器忽略 Range 返回 200：核心读写/回读通过，但下载续传=unsupported（不声称支持） |  |
| 62 | PASS | 远端无强 ETag：核心读写/回读通过，但下载续传=unknown 且不发送 Range GET |  |
| 63 | PASS | 入口拒绝非回环 BaseUrl：退出 2、无步骤、证据已落盘 |  |
| 64 | PASS | 合成密码 / Basic 令牌 / 用户名 / DPAPI 密文未出现在任何证据、状态、日志、stdout 文本中 | 扫描 75 个文本文件；命中=0  |
| 65 | PASS | 所有证据/状态 JSON 不含敏感字段名（authorization/password/cookie/token 等） | 扫描 17 个 JSON；命中=0  |
| 66 | PASS | mock 日志没有 Authorization 头值或 Cookie |  |
| 67 | PASS | 自测未生成/上传 2 GiB 对象（仅 1 MiB 生成文件） |  |
| 68 | PASS | 最终自测报告/结果文本不含合成凭据 | 仅在写入前检查内存中的报告文本 |

## 产物

- 证据 JSON / Markdown：`.selftest\artifacts\evidence\`（Small、Probe、Recheck、SmallResume 以及 NoRange/NoETag 场景）。
- 状态文件：`.selftest\artifacts\state\`；本地 1 MiB 基准副本：`.selftest\artifacts\work\<runId>\`。
- mock 服务器存储与日志（仅 127.0.0.1）：`.selftest\artifacts\mock-main|mock-norange|mock-noetag\`。
- 子进程 stdout/stderr：`.selftest\artifacts\logs\`。
- 机器可读结果：`.selftest\selftest-results.json`。

## 未执行 / 不得混淆

- **真实网盘（夸克经 OpenList / WebDAV）尚未验证**：没有用户提供的回环端点、已存在专用测试前缀和本人凭据。
- **2 GiB 对象未实际生成、上传或回读**：只验证常量 `2147483648` 与 1 MiB 流式生成器；Full 的真实流程待授权后运行。
- **操作系统重启未测试**：Recheck 只验证了独立新进程；同一启动会话内 `bootChanged=false`。
- **上传续传未知**：本工具从不自动重发被中断的 PUT，也没有声明支持可续传上传。
- mock 的 `downloadResume=verified` 只针对 mock 的 206/Content-Range/ETag 行为，不代表真实网盘。NoRange=unsupported、NoETag=unknown 分支也已验证。

## 凭据检查

- 合成密码在自测运行时随机生成，只存在内存和子进程环境变量；没有写入脚本、参数日志、证据、状态或报告。
- 已扫描自测产物中的所有文本文件及 JSON 字段名；未发现密码、Basic 令牌、用户名、DPAPI 密文字符串。
