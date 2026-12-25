# T01 真实夸克小文件验证（2026-12-25）

本目录是 **真实 OpenList/夸克链路** 的脱敏证据，不是 mock 自测。

- 端点：`http://127.0.0.1:5244/dav`（本机回环）
- OpenList 4.2.10 驱动：`夸克网盘 Open`，挂载 `/quark-open`
- 专用 WebDAV 用户基本路径限制：`/quark-open/GameHub-T01-Test`
- 专用 TestPrefix：`runs`
- runId：`t01-20261225-121100-4047e1d9`
- 对象：`runs/t01-20261225-121100-4047e1d9/small-1048576.bin`
- 真实长度：`1048576` 字节
- SHA-256：`8793903f3b6751b97586290e015f24c8459480ae8dbe34f0a5b6062289645e40`

## 结果

| 能力 | 状态 | 依据 |
|---|---|---|
| 身份可识别 | unknown | 认证与 PROPFIND 成功，但 OpenList 未返回 `current-user-principal` |
| 读写 | verified | 首次 Small 的 PUT 得到 HTTP 500；未重发 PUT。独立新进程 Recheck 确认对象实际存在且内容完整 |
| 回读可信 | verified | 新 HttpClient、禁缓存完整 GET，1,048,576 字节与 SHA-256 一致 |
| 重启重连 | verified | 独立新进程 Recheck 成功；同一 Windows 启动会话（不是整机重启） |
| 上传续传 | unknown | 未进行可续传上传实测 |
| 下载续传 | verified | 强 ETag 前后一致，Range 返回 206，后缀 524,288 字节摘要一致 |

## 文件

- `*probe*`：只读 OPTIONS/PROPFIND。
- `*small*`：第一次 Small 写入的失败证据（OpenList 上传成功后立即内部 `fs.Get` 未取到对象）。
- `*recheck*`：独立新进程的完整回读复核，确认真实写入与回读可信。
- `*smallresume*`：Range 下载续传探测。
- `state-real-openlist-quark-open.json`：脱敏状态（无用户名、密码、Authorization、Cookie、令牌）。

## 尚未执行

`Full` 的精确 2,147,483,648 字节文件上传/回读尚未执行，需要用户另行确认流量、时间和网盘空间。测试对象保留在专用目录，不自动清理。真实存档释放/卸载未启用。
