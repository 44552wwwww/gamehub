# GameHub T01 单网盘可行性验证工具（OpenList / WebDAV 回环）

> **2026-12-25 真实运行更新（优先于下方初始交付状态）**  
> 已在 OpenList 4.2.10 + “夸克网盘 Open” + 专用回环 WebDAV 上完成真实 **1 MiB Small / Recheck / SmallResume**。首次 PUT 返回 HTTP 500 后没有重发；独立新进程 Recheck 确认对象完整且 SHA-256 匹配。摘要：`identity=unknown`、`readWrite=verified`、`readbackTrusted=verified`、`restartReconnect=verified`（独立新进程、同 Windows 启动会话）、`uploadResume=unknown`、`downloadResume=verified`。脱敏证据在 `docs/evidence/t01-real-openlist/`。**2 GiB Full 尚未执行，仍需单独确认。**

## 当前状态（先看这里）

- **工具与离线自测已完成；没有对任何真实网盘执行验证。**
- 没有连接真实 OpenList/夸克，没有查找或读取浏览器/配置文件里的凭据，没有安装常驻服务，没有上传真实数据；本次入库没有修改应用源码（`src/`、`src-tauri/`）。
- **需要 PowerShell 7+**（`pwsh`，无外部模块）。本机 PATH 默认没有 `pwsh` 时，可使用未入库的便携版 `D:\GameHub-env\t01\.tools\pwsh-7.7.1\pwsh.exe`；该约 150 MB 运行时不在仓库中。工具本身不使用外部 PowerShell 模块；确定性数据生成使用 `Add-Type` 内联 C#（AES 计数器密钥流，只生成测试数据，不是加密用途）。
- 最近一次离线自测：**PASS 68 / FAIL 0 / 总计 68**，详见 [`SELFTEST-REPORT.md`](SELFTEST-REPORT.md) 与 [`selftest-results.json`](selftest-results.json)。这些结果全部来自离线单元测试和 `127.0.0.1` 上的 mock，**不是真实网盘验收**。
- **真实网盘验证仍然阻塞**，还缺用户本人提供的：① 本机回环 OpenList/WebDAV 端点（`scheme://host:端口/路径`，host 只能是 `localhost`、`127.x.x.x` 或 `[::1]`）；② 已在 OpenList 中人工创建并授权给本次测试的专用 `TestPrefix`；③ 本人输入的 WebDAV 用户名和密码；④ 执行 `Small`（以及之后的 `Full`）时明确给出的 `-AllowWrite` 授权。`Full` 还需要数据根所在磁盘至少约 2.5 GiB 可用空间，以及用户允许上传/回读 2 GiB 的流量与时间。
- `uploadResume` 在任何真实运行中都会保持 **未知**：本工具不假设、也不声称支持可续传上传；不会自动重发被中断的 `PUT`。

配套规格：`GameHub-Windows-v1.md` 的 05、08、13、16 节，以及任务卡 T01、T07。T01 通过真实运行给出证据前，不能启用真实释放，也不能宣布首版可用；本工具本身不实现 T07 适配器。

## 文件

| 文件 | 作用 |
|---|---|
| `Invoke-GameHubT01.ps1` | 唯一入口：`Probe / Small / Full / Recheck / SmallResume`；支持 `-?`、`-Help`。 |
| `T01.Common.ps1` | 不联网的公共函数：URL/前缀校验、路径拼接、脱敏、生成器、哈希、状态与证据读写。 |
| `Mock-T01WebDav.ps1` | 仅供自测的最小回环 WebDAV mock（`TcpListener`，只绑 `127.0.0.1`）。不是真实网盘。 |
| `Test-T01Harness.ps1` | 无 Pester 的离线自测；会重建 `.selftest\artifacts\` 并生成报告。 |
| `README.md` | 本文件。 |
| `SELFTEST-REPORT.md` / `selftest-results.json` | 最近一次已入库的离线自测报告与机器可读结果。 |
| `.t01\`（运行时生成，已 gitignore） | 默认数据根：`state\`、`evidence\`、`work\`、`benchmarks\`；保存运行的状态、证据、Small 1 MiB 基准和 Full 2 GiB 基准；不自动清理。 |
| `.selftest\`（自测时生成，已 gitignore） | 每次运行自测的证据、日志、mock 存储、1 MiB 自测基准、报告和结果 JSON。**全部是 mock/自测。** |

## 精确运行命令

需要 PowerShell 7+（下文写作 `pwsh`）。若本机 PATH 没有 `pwsh`，用未入库的便携版完整路径
`D:\GameHub-env\t01\.tools\pwsh-7.7.1\pwsh.exe` 替换即可。以下示例在仓库根目录执行：

```powershell
$pwsh   = 'pwsh'   # 或本机未入库便携版的完整路径
$script = 'scripts/t01/Invoke-GameHubT01.ps1'
```

### 1. 离线自测（不访问真实网盘）

```powershell
& $pwsh -NoProfile -File 'scripts/t01/Test-T01Harness.ps1'
```

自测只启动 `127.0.0.1` 的临时 mock，不访问外部网络，不生成或上传 2 GiB。退出码 0 表示自测通过。本次运行的报告、结果 JSON 和 artifacts 写入已忽略的 `.selftest\`；仓库内 `SELFTEST-REPORT.md` 与 `selftest-results.json` 是最近一次入库摘要。

### 2. 查看帮助

```powershell
& $pwsh -NoProfile -File $script -?
& $pwsh -NoProfile -File $script -Help
```

### 3. 用户给出回环端点、前缀并本人输入凭据后的最短下一步

**只读 Probe（先运行这个；它不会 MKCOL/PUT）**。省略 `-Username` 时会提示用户名，密码用 `Read-Host -AsSecureString` 不回显读取：

```powershell
& $pwsh -NoProfile -File $script -Mode Probe `
  -BaseUrl 'http://127.0.0.1:<端口>/dav' `
  -TestPrefix '<已存在且专用的测试前缀>'
```

`TestPrefix` 必须已由用户本人在 OpenList 中创建；本工具**不会**创建前缀或其祖先目录。Probe 会输出证据 JSON/Markdown 的路径和六项能力摘要。只有 Probe 成功、摘要确实反映预期端点后，再考虑小文件写入。

### 4. 小文件（明确 `-AllowWrite` 才写入）

```powershell
& $pwsh -NoProfile -File $script -Mode Small `
  -BaseUrl 'http://127.0.0.1:<端口>/dav' `
  -TestPrefix '<专用测试前缀>' `
  -AllowWrite `
  -StateFile 'state\run1.json' `
  -Label 'real-openlist-run1'
```

它会在 `<TestPrefix>` 下新建唯一 `t01-<UTC时间>-<随机8位>` 的 `runId` 目录（`MKCOL`），生成并保留 1 MiB 确定性非稀疏文件，流式 `PUT`，再用全新 HttpClient、禁缓存、带唯一 `t01cb` 参数的 `PROPFIND Depth:0` + 完整 `GET` 核对长度与 SHA-256；最后做保守的 Range 下载续传探测。默认 `-SmallSizeBytes 1048576`。

### 5. 重连复核与续传探测（只读）

```powershell
# 新进程只凭状态文件重新 PROPFIND + 完整 GET；可省略 BaseUrl/TestPrefix（从状态读取）
& $pwsh -NoProfile -File $script -Mode Recheck `
  -StateFile 'state\run1.json'

# 只读 Range 探测；默认对状态中的小对象（没有小对象时取最后一个对象）
& $pwsh -NoProfile -File $script -Mode SmallResume `
  -StateFile 'state\run1.json'
```

两命令仍会用 `-PasswordSource Prompt` 询问凭据（不写入状态/证据）。`Recheck` 是新的操作系统进程；`SmallResume` 也可以指定 `-ObjectName full-2147483648.bin` 来探测 Full 对象。

### 6. 2 GiB Full（会真实写盘和上传；需单独确认）

```powershell
& $pwsh -NoProfile -File $script -Mode Full `
  -BaseUrl 'http://127.0.0.1:<端口>/dav' `
  -TestPrefix '<专用测试前缀>' `
  -AllowWrite `
  -StateFile 'state\run1.json' `
  -Label 'real-openlist-run1'
```

- 若 `run1.json` 已由 Small 创建，会沿用同一 `runId` 和目录，只新增 `full-2147483648.bin`；若用新的 StateFile，则创建新的 `runId` 目录。同一 StateFile 已记录同名对象时拒绝写入（防止覆盖）。
- 精确长度常量是 **2147483648 字节**（不可通过参数改小）。本地文件流式生成：1 MiB 缓冲，生成时 IncrementalHash，随后重新从磁盘计算 SHA-256；写入顺序遍历全部字节并以 `FileInfo.Length`/SparseFile 属性验证**非稀疏**。不会把 2 GiB 整文件放进内存。
- 本地基准副本在数据根的 `benchmarks\<runId>\full-2147483648.bin`；Small 的 1 MiB 基准在 `work\<runId>\small-1048576.bin`。默认数据根 `scripts\t01\.t01` 时即 `scripts\t01\.t01\benchmarks\...` 与 `scripts\t01\.t01\work\...`。**工具从不删除它们**。Full 前要求数据根所在磁盘可用空间至少 `2147483648 + 536870912 = 2684354560` 字节（约 2.5 GiB；2 GiB 基准 + 512 MiB 余量），不足会在任何网络写入前失败。每次用新 StateFile 再跑 Full 都会再保留一份 2 GiB 基准，请提前留足空间并自行决定是否/何时清理。
- 上传后用全新 HttpClient、禁代理、禁重定向、禁 cookie、禁自动解压、`Cache-Control: no-cache, no-store` 和唯一 nonce 重新 `PROPFIND` 并完整流式 `GET` 重新计算 SHA-256，不额外保存 2 GiB 下载副本。
- **离线自测没有生成/上传 2 GiB**；实际 Full 流程仍待用户授权后运行。Full 的耗时/限速/服务端是否接受单 PUT 大对象，均应以真实证据为准，不能从 mock 推断。

### 7. 凭据来源的其他选项

默认 `-PasswordSource Prompt` 最安全：用户名可作 `-Username '<用户名>'` 参数，密码 `Read-Host -AsSecureString` 读取；未提供用户名时交互询问。

`ProtectedEnv`（Windows DPAPI 当前用户密文；推荐的非交互方式）：

```powershell
# 在当前 PowerShell 7 进程里生成受保护密文；不要把明文写入脚本/历史/文件
$sec = Read-Host -AsSecureString -Prompt 'WebDAV 密码'
$env:GAMEHUB_T01_USERNAME = '<用户名>'
$env:GAMEHUB_T01_PASSWORD_PROTECTED = ConvertFrom-SecureString -SecureString $sec

& $pwsh -NoProfile -File $script -Mode Probe `
  -BaseUrl 'http://127.0.0.1:<端口>/dav' -TestPrefix '<专用前缀>' `
  -PasswordSource ProtectedEnv -ProtectedPasswordEnvVar GAMEHUB_T01_PASSWORD_PROTECTED
```

`Env`（明文进程环境变量，仅在信任当前终端/同用户进程隔离时使用；不写入证据）：

```powershell
$env:GAMEHUB_T01_USERNAME = '<用户名>'
$env:GAMEHUB_T01_PASSWORD = '<明文密码>'
& $pwsh -NoProfile -File $script -Mode Probe -BaseUrl 'http://127.0.0.1:<端口>/dav' -TestPrefix '<专用前缀>' `
  -PasswordSource Env -PasswordEnvVar GAMEHUB_T01_PASSWORD
Remove-Item Env:GAMEHUB_T01_PASSWORD -ErrorAction SilentlyContinue
```

`Anonymous` 仅用于无认证的 mock/测试服务；真实 OpenList 通常需要认证。`-Username` 仅在对应模式下使用；`PasswordSource Anonymous` 不能同时给 `-Username`。

## 参数

| 参数 | 默认 | 说明 |
|---|---|---|
| `-BaseUrl` | 空 | 仅本机回环 http/https WebDAV 基础地址；拒绝 userinfo、`?query`、`#fragment`、`.`/`..` 段、编码斜杠、反斜杠、空白/控制字符。`Recheck`/`SmallResume` 可省略（从状态读取并重新校验）。 |
| `-TestPrefix` | 空 | 已存在的专用测试前缀；最多 8 段，每段 `[\p{L}\p{N}._-]`，首字符不能是点；不能绝对路径/空段/`..`。`Probe` 可省略（只探端点）；`Recheck`/`SmallResume` 从状态读取。 |
| `-Mode` | `Probe` | `Probe`（只读 OPTIONS+PROPFIND）、`Small`、`Full`、`Recheck`、`SmallResume`、`Help`。 |
| `-DataRoot` | `<脚本目录>\.t01` | 本地产物根目录；仓库内即 `scripts\t01\.t01`（已 gitignore）。可显式指定专用目录；下列相对产物路径都相对于它，不是当前工作目录。 |
| `-StateFile` | `state\t01-state.json` | 一个 StateFile 对应一个 runId；保存 runId、端点、前缀、对象键、长度、SHA-256、本地基准路径、upload/readback/recheck、能力摘要。**不含用户名、密码、Authorization、Cookie。** `Small`/`Full` 会拒绝覆盖已记录的同名对象。 |
| `-EvidenceDir` | `evidence` | 相对于 `-DataRoot` 的 JSON + Markdown 证据目录；失败也写。 |
| `-BenchmarkDir` | `benchmarks` | 相对于 `-DataRoot` 的 Full 本地基准目录；不自动清理。 |
| `-WorkDir` | `work` | 相对于 `-DataRoot` 的 Small 本地基准目录。 |
| `-Username` | 空 | WebDAV 用户名；证据只记录其 SHA-256 前 16 位指纹，不记录原文。 |
| `-PasswordSource` | `Prompt` | `Prompt`（Read-Host -AsSecureString）/`Env`/`ProtectedEnv`/`Anonymous`。 |
| `-PasswordEnvVar` | `GAMEHUB_T01_PASSWORD` | `PasswordSource Env` 时的明文密码进程环境变量名。 |
| `-ProtectedPasswordEnvVar` | `GAMEHUB_T01_PASSWORD_PROTECTED` | `PasswordSource ProtectedEnv` 时的 DPAPI 密文环境变量名。 |
| `-AllowWrite` | 关 | 只有 `Small`/`Full` 需要且必须显式给出；允许 MKCOL/PUT。其它模式永远只读。 |
| `-AllowUntrustedLoopbackCertificate` | 关 | 仅当 BaseUrl 已是回环时，允许 https 回环自签证书（显式关闭校验）；默认严格验证。 |
| `-SmallSizeBytes` | `1048576` | Small 对象长度；4096..67108864 且为 16 的倍数。 |
| `-RangeProbeLengthBytes` | `0` | 0=自动：≤2 MiB 对象取一半，大对象取末尾 1 MiB。指定值必须满足 `1 <= n < size`，否则 capability 为 unknown。 |
| `-Seed` | `gamehub-t01-v1` | 确定性测试数据种子。 |
| `-ConnectTimeoutSeconds` | `10` | TCP/TLS 建连超时。 |
| `-IdleTimeoutSeconds` | `60` | 连续无数据/无进展的停滞阈值，不是总时长上限。 |
| `-NoRetry` | 关 | 关闭只读请求重试（默认最多 3 次尝试=首次+2 次重试：退避 1s、3s；遵守 Retry-After，提示超过 120s 时不再重试）。写操作从不自动重试。 |
| `-SkipResumeProbe` | 关 | Small/Full 写入+回读通过后不自动做 Range 续传探测。 |
| `-ObjectName` | 空 | `Recheck`/`SmallResume` 只处理指定对象。 |
| `-Label` | 空 | 仅写入证据的标签；`offline-selftest` 等 mock 标签会被报告识别，**标签本身不改变真实/自测性质**。 |
| `-Help` | 关 | 显示手写帮助；`-?` 等效。 |

所有产物路径经 `GetFullPath` 规范化后必须位于 `-DataRoot`（默认 `scripts\t01\.t01\`）之下，否则以退出码 2 拒绝，不会写到其它位置。相对产物路径相对于 `-DataRoot`，不是当前工作目录。`-DataRoot` 应指向专用数据目录，不要指向含 tracked 文件的目录；自测使用单独的 `-DataRoot`（`.selftest\artifacts`）。

## 结果怎样解读

每次调用末尾打印六项能力，并写入证据 JSON/Markdown 的 `summary`：

| 能力 | `verified` 的实测含义 | 其它状态 |
|---|---|---|
| 身份可识别 `identity` | `PROPFIND Depth:0` 成功且服务器返回 `current-user-principal`（证据记录 href）。 | 仅 HTTP 认证通过但无 principal → `unknown`；401/403 → `failed`。认证通过不等于账号身份已识别。 |
| 读写 `readWrite` | 至少一个对象的 `MKCOL` + `PUT` 成功，并由回读/Recheck 确认；若 PUT 报错但只读完整 GET 证明对象正确，则标 `confirmed-after-query` 并记录原错误。 | `failed`/`unknown` 见证据步骤。 |
| 回读可信 `readbackTrusted` | 新 HttpClient、禁缓存、禁代理、禁重定向、禁 cookie、禁自动解压、唯一 cache-bust nonce，完整 GET 流式读取的字节数与 SHA-256 都与本地基准一致。 | 任一长度/摘要/状态失败 → `failed`。 |
| 重启重连 `restartReconnect` | 必须在新进程运行 `Recheck`；只凭状态文件重新 PROPFIND + 完整 GET 一致，记录 `newProcess=true`。状态还存近似启动时间，用来提示是否同一启动会话。 | 未跑 Recheck → `unknown`。同一进程/启动会话不会伪称跨重启。**实际操作系统重启**只有在 `bootChanged=true` 时才被近似检测到。 |
| 上传续传 `uploadResume` | 本工具未实现可续传上传实测，真实/自测都保持 **`unknown`**（自测也只验证不自动重发）。 | 不把“PUT 成功”或 Range 下载续传当成上传续传。 |
| 下载续传 `downloadResume` | 先有强 ETag（非弱）；`Range: bytes=<offset>-` + `If-Match: <强ETag>` 返回 **206**，`Content-Range` 精确为 `bytes <offset>-<size-1>/<size>`，后缀 SHA-256 与本地基准一致，且 GET 前后 PROPFIND 的强 ETag 与长度不变 → `verified`。 | Range 被忽略返回 200 → `unsupported`（不读整响应体、不声称支持）；缺少强 ETag → `unknown`；405/416/501 → `unsupported`；412/版本变化 → `unknown`；其它传输失败 → `failed`。 |
| 状态 `downloadResume=unknown/unsupported` | 只代表没有足够的实测证据，不代表网盘一定不支持。 | |

`Probe` 只读模式只测身份；其余能力故意为 `unknown`。只有真实运行得到的 `verified` 才能作为 T01 证据；mock 证据（响应头 `X-GameHub-T01-Mock` 被检测到或标签含 selftest/mock）在证据和 Markdown 中明确标为“离线自测，不是真实网盘验收”。

### 超时、重试和失败行为

- `HttpClient.Timeout = InfiniteTimeSpan`；`SocketsHttpHandler.ConnectTimeout = 10s`（含 TLS 建连）。响应头等待上限为建连+空闲（默认 70s）。下载/回读的每次 `ReadAsync` 单独设置 `CancelAfter(60s)`，成功收到数据就重置；**没有总时长上限**。上传时主线程轮询本地流 `Position`，连续 60s 没有进展才取消，不按总时长截断。可用 `-ConnectTimeoutSeconds`/`-IdleTimeoutSeconds` 调整，默认 10/60。
- 只读请求（OPTIONS/PROPFIND/完整 GET/Range GET）最多首次 +2 次自动重试，退避 1s、3s；遇 408/429/500/502/503/504 或网络异常才考虑重试；鉴权失败、404/412、校验不一致不重试。429/503 的 `Retry-After` 若 ≤120s 会取较大等待；若 >120s 则不重试并在 attempts 记录。`-NoRetry` 可完全关闭。
- 写请求（MKCOL/PUT）**从不重试**。PUT 异常/非 2xx 后只发只读 PROPFIND 查询原对象；若返回长度与期望一致，再做一次完整回读以确认是否其实已成功（不重发 PUT）；确认成功则记录 `confirmed-after-query`，否则退出码 1 并保留状态/证据，之后可用 `-Mode Recheck` 从独立进程核对。`PUT` 前在同一已认证会话上做只读 PROPFIND 预热，避免请求体已上传后才处理 401 的重复发送风险；预热失败则不会发送 MKCOL/PUT 写请求。
- 不跟随 HTTP 3xx（`AllowAutoRedirect=false`）、`UseProxy=false`、`UseCookies=false`、禁用自动解压。不打印/记录 `Authorization` 请求头或 Cookie。

## 安全边界

- 端点只能是 `http`/`https` 的 `localhost`、IPv4 `127.0.0.0/8` 或 IPv6 `::1`；拒绝 `127.0.0.1.evil.com`、`localhost.evil.com`、`127.0.0.1@evil.com`、`user:pass@...`、query、fragment、点段、`%2e%2e`、编码斜杠、反斜杠、IPv4-mapped IPv6、IPv6 zone 等。会拒绝任何代理转发可能：`UseProxy=false`。
- `TestPrefix` 只允许相对安全段；请求 URL 逐段 `EscapeDataString`，拼接后再次校验 scheme/authority/path 仍在 BaseUrl 路径下；状态载入时重新做同样校验并验证对象键与 runId/前缀一致，不能由被改写的状态把请求带出前缀。
- 写入只在 `-AllowWrite` 显式给出且通过只读前缀检查/身份探测后进行；远端只新建 `<TestPrefix>/<runId>/` 并用 PUT 写对象，**没有任何远端或本地删除代码**。清理测试目录/基准副本需另行人工确认；工具不自动清理。
- 凭据只保存在进程内存（`NetworkCredential` 持有 `SecureString`）；不从浏览器读取任何 Cookie/保存的密码/配置文件。普通 `Env` 模式明文环境变量只存在当前进程环境；`ProtectedEnv` 用 Windows 当前用户 DPAPI 密文。参数日志、状态、证据、Markdown 都不含密码、Authorization、Cookie；自测用随机合成密码扫描了所有证据/状态/日志/文本，0 命中，并扫描 JSON 敏感字段名 0 命中。
- 证据/状态中可能包含回环端点实际端口、对象键、本地基准路径、SHA-256、ETag、HTTP 状态、耗时、错误类型/消息、用户名指纹（SHA-256 前 16 位）与服务器 principal href（如返回）。这是验收需要的定位信息；若分享证据请按自身需要评估是否脱敏路径。
- `-AllowUntrustedLoopbackCertificate` 只在显式传入时且 BaseUrl 已通过回环校验后关闭证书校验；不要用于非回环或共享环境。默认使用系统信任链。
- 工具不实现 HEAD 回退：需要 `PROPFIND Depth:0`（OpenList WebDAV 路径）。如果服务器返回 401/403/405/不支持 PROPFIND、或 XML 异常，会记录失败并退出非零，不会盲目写入。

## 证据与状态文件

每次调用（失败也）在 `-EvidenceDir` 写：

```
<UTC yyyyMMddTHHmmssfffZ>-<mode小写>-<runId 或 norun>.json
<UTC yyyyMMddTHHmmssfffZ>-<mode小写>-<runId 或 norun>.md
```

JSON 包含 `invocation`（模式、起止 UTC、耗时、PID、PowerShell、超时、allowWrite/writePerformed、重试开关）、`parameters`（无凭据）、`auth`（来源、匿名标志、用户名指纹、`passwordRecorded=false`）、`run`、`summary`（六项）、`steps`（序号、phase、operation、name、method、target、outcome、httpStatus、started/finished UTC、durationMs、expected/actual bytes、expected/actual SHA-256、shaMatch、ETag、Content-Range、freshSession、noCache、cacheBustNonce、retryCount、attempts、errorType/errorMessage、details）、`objects`（名称/对象键/长度/SHA-256/本地基准/稀疏属性）、`errors`、`notes`、`artifacts`。Markdown 是从脱敏后的同一对象生成的可读表格。步骤 `attempts` 保留每次尝试的错误类型/耗时/状态，便于区分真实失败与重试后成功。

默认状态文件在默认数据根下，即 `scripts\t01\.t01\state\t01-state.json`。它包含 `runId`、`baseUrl`、`testPrefix`、对象记录、`upload`（状态/HTTP/耗时/本地字节/错误）、`readback`（状态/耗时/字节/SHA/ETag/noCache 标记）、`rechecks`（每次新进程复核）、`identityProbe`、`downloadResumeProbe`、`capabilities`；不包含凭据。`Recheck`/`SmallResume` 可只传 `-StateFile`（自动从状态还原端点/前缀/对象；仍重新校验回环规则）。

## 离线自测覆盖（最近一次 68 项全部通过）

- PowerShell 7 语法解析、静态超时/代理/重定向/缓存/cookie 设置、Full 常量 `2147483648`。
- BaseUrl 接受 loopback 形式并拒绝非回环/userinfo/query/fragment/点段/编码斜杠等；`TestPrefix` 正反例；URI 拼接与 Unicode 编码；产物路径限制在默认数据根 `.t01` 内（拒绝数据根之外及工具目录内 tracked 文件等越界路径）。
- 证据脱敏（Authorization/Cookie/Password/Token 值、Basic/Bearer、URL userinfo/query）与不修改原对象。
- 1 MiB 确定性文件：长度、固定 SHA-256、写入时摘要=回读磁盘摘要、非稀疏属性、重复一致、不同种子不同、偏移可寻址；状态时间戳字符串往返。
- 帮助 `-?` / `-Help`。
- `Probe` 只读且不写状态；`Small` 无 `-AllowWrite` 退出 2 且 mock 没有任何 MKCOL/PUT；`Small -AllowWrite` 的 MKCOL 201、PUT 201/204、新会话 PROPFIND 207、完整 GET 200、1 MiB 实际字节、SHA-256 一致与唯一写请求；本地/mock 对象均验证长度+摘要。
- `Recheck` 只凭状态文件、独立新进程、`newProcess=true`、`bootChanged=false`、完整 GET SHA 一致 → `restartReconnect=verified`。
- `SmallResume`：强 ETag 前后一致 + If-Match + 206 + 精确 Content-Range + 后缀摘要一致 → `downloadResume=verified`。
- `ProtectedEnv` DPAPI 认证；错误凭据退出 1/身份 failed/不重试；重复 Small 被拒绝且无新写请求；篡改 mock 对象后 Recheck 退出 1 且 `shaMatch=false`。
- 同一 StateFile 的第二个 Small 对象（8192 字节）复用 runId、跳过第二次 MKCOL、只读确认已有 runId 集合并新增 PUT；8 KiB 回读 SHA-256 一致。这条回归用例保护和 README 中“Small 后同一 StateFile 追加 Full 对象”的路径。
- Range 被忽略返回 200 → `unsupported`；无强 ETag → `unknown` 且不发 Range GET；入口非回环 BaseUrl → 退出 2、0 步骤、证据落盘。
- 合成密码/Basic 令牌/用户名/DPAPI 密文未出现在任何自测文本产物或 JSON 敏感字段名中（扫描 75 个文本文件、17 个 JSON，0 命中）。

**离线自测没有证明**：真实夸克/OpenList 的限速、连续吞吐、单 PUT 2 GiB 是否被接受、真实账号身份、真实 Range 行为、真实重启后的可用性、上传续传。以上必须用真实运行证据判定。

## 最短下一步

1. 用户人工在 OpenList 创建专用测试前缀，并仅提供：回环 WebDAV URL、该前缀、本人用户名；在交互提示中输入密码。
2. 先运行上面第 3 节**只读 Probe**。若摘要显示 `identity` 为 `verified`（或至少 `unknown` 且 HTTP 207 可用）、证据路径已生成，再运行第 4 节 `Small -AllowWrite`。
3. 把 Probe/Small 的 JSON+Markdown 路径和六项摘要回传负责人；不要只报“连接成功”。`Full` 的 2 GiB 验证须在 Small 通过并得到另行明确确认后执行。
