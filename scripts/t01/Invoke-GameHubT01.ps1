<#
.SYNOPSIS
  GameHub T01 单网盘可行性验证：针对本机回环 OpenList/WebDAV 端点的最小、可审计读写工具。

.DESCRIPTION
  只允许 localhost、127.0.0.0/8、::1 的 http/https 端点；拒绝 userinfo、查询串、片段、
  BaseUrl 路径中的点段，并拒绝任何不在 -DataRoot 指定数据根之下的产物路径。
  所有远程写入（MKCOL、PUT）都必须显式传入 -AllowWrite；且只写入
  <BaseUrl>/<TestPrefix>/<本次新建 runId>/ 目录。不删除任何远端或本地测试对象。

  模式：
    Probe        只读：OPTIONS + PROPFIND Depth:0；不写入、不生成运行目录。
    Small        先只读检查前缀，再 MKCOL 新建 runId 目录，生成确定性的 1 MiB
                 非稀疏本地基准文件，流式 PUT，随后用全新 HttpClient、禁缓存、
                 带 cache-bust 参数重新 PROPFIND 并完整 GET 校验长度与 SHA-256；
                 最后做保守的 Range 下载续传探测。需要 -AllowWrite。
    Full         与 Small 相同，但对象长度严格为 2147483648 字节（非稀疏，流式
                 生成与上传，不整文件入内存）。本地基准副本留在 BenchmarkDir，
                 不自动删除；基准目录所在磁盘需至少约 2.5 GiB 可用空间。需要 -AllowWrite。
    Recheck      只读：在新进程中从 -StateFile 读取 runId/对象键/长度/摘要，重新
                 PROPFIND + 完整 GET 校验，评估“重启重连”。
    SmallResume  只读：对状态中一个已上传对象做 Range 下载续传探测。必须同时核对
                 强 ETag/版本、HTTP 206、Content-Range 与后缀 SHA-256 才判定支持。
    Help         显示本帮助。

  认证：默认 -PasswordSource Prompt 用 Read-Host -AsSecureString 读取密码；也可使用
  -PasswordSource Env（明文进程环境变量）或 ProtectedEnv（ConvertFrom-SecureString
  产生的当前用户 DPAPI 密文）。密码不会写入参数日志、状态或证据；不输出
  Authorization/Cookie，不跟随重定向，不使用系统代理。网络超时：建连 10 秒；连续
  60 秒无进展才判定停滞；HttpClient.Timeout 为 Infinite；大文件不按总时长截断。
  只读请求最多自动重试 2 次（退避 1s、3s，遵守 Retry-After）；写请求不自动重试。
  上传续传始终报告为“未知”（未实测，不假设支持）。

  每次调用都会在 -EvidenceDir 生成 JSON 与 Markdown 证据（失败也落证）。全部本地产物
  只放在 -DataRoot 指定的数据根之下（默认 <脚本目录>\.t01，已 gitignore）。真实网盘
  仍需要用户提供回环端点、专用测试前缀和
  本人凭据；未经授权不要运行 Small/Full。

.PARAMETER BaseUrl
  仅本机回环的 WebDAV 基础地址，例如 http://127.0.0.1:5244/dav 。不能带 userinfo、
  ?query、#fragment 或 . / .. 路径段。Recheck/SmallResume 可省略（从状态读取）。

.PARAMETER TestPrefix
  用户指定的专用测试前缀，必须已在 OpenList 中人工存在（本工具不会创建前缀/祖先）。
  只允许相对安全段：字母/数字/点/下划线/连字符，不能以点开头，最多 8 段。

.PARAMETER Mode
  Probe | Small | Full | Recheck | SmallResume | Help（默认 Probe）。

.PARAMETER DataRoot
  本地产物（证据、状态、Small/Full 基准）的根目录。默认 <脚本目录>\.t01，即仓库内
  scripts\t01\.t01（已 gitignore）；也可显式指定其它专用目录。下列相对产物路径均
  相对于 -DataRoot（不是当前工作目录）；任何产物路径经 GetFullPath 规范化后都必须
  位于此数据根之下，否则以退出码 2 拒绝。

.PARAMETER StateFile
  单次验证的状态文件（JSON，无凭据）。默认相对于 -DataRoot 的 state\t01-state.json。
  Small/Full 若复用已有状态文件，会沿用其中 runId，但拒绝覆盖已记录的同名对象；
  要从空白开始请给新的 -StateFile 路径。Recheck/SmallResume 必须能读取状态文件。

.PARAMETER EvidenceDir
  JSON/Markdown 证据目录，默认相对于 -DataRoot 的 evidence 。

.PARAMETER BenchmarkDir
  Full 的 2 GiB 本地基准副本目录，默认相对于 -DataRoot 的 benchmarks ；副本不自动清理。

.PARAMETER WorkDir
  Small 的 1 MiB 本地基准副本目录，默认相对于 -DataRoot 的 work 。

.PARAMETER Username
  WebDAV 用户名。省略时在 Prompt 模式交互询问；Env/ProtectedEnv 模式会回退读进程环境变量
  GAMEHUB_T01_USERNAME。证据只记录用户名的 SHA-256 前 16 位指纹，不记录原文。

.PARAMETER PasswordSource
  Prompt（默认）| Env | ProtectedEnv | Anonymous。

.PARAMETER PasswordEnvVar
  明文密码进程环境变量名，默认 GAMEHUB_T01_PASSWORD（仅 PasswordSource Env）。

.PARAMETER ProtectedPasswordEnvVar
  受 DPAPI 保护密码的进程环境变量名，默认 GAMEHUB_T01_PASSWORD_PROTECTED（仅 ProtectedEnv）。

.PARAMETER AllowWrite
  明确授权本次调用执行 MKCOL/PUT。Small/Full 必须带；Probe/Recheck/SmallResume 永远只读。

.PARAMETER AllowUntrustedLoopbackCertificate
  仅在 BaseUrl 已通过回环校验后，允许 https 回环自签证书（关闭证书校验）。默认严格校验。

.PARAMETER SmallSizeBytes
  Small 模式对象长度，默认 1048576（1 MiB），必须是 16 的倍数，范围 4096..67108864。

.PARAMETER RangeProbeLengthBytes
  SmallResume/写后自动探测的后缀长度。0=自动：小对象取一半，大于 2 MiB 的对象取末尾 1 MiB。

.PARAMETER Seed
  确定性测试数据的种子，默认 gamehub-t01-v1。数据不是机密，只是可复现合成字节。

.PARAMETER ConnectTimeoutSeconds
  TCP/TLS 建连超时，默认 10 秒。

.PARAMETER IdleTimeoutSeconds
  连续无数据/无上传进展的停滞阈值，默认 60 秒；不是总时长上限。

.PARAMETER NoRetry
  关闭只读请求的自动重试（默认最多 3 次尝试 = 首次 + 2 次重试；写操作从不重试）。

.PARAMETER SkipResumeProbe
  Small/Full 写入并回读通过后，跳过自动 Range 下载续传探测。

.PARAMETER ObjectName
  Recheck/SmallResume 可指定单个对象名；Recheck 默认复核全部对象。

.PARAMETER Label
  只用于证据的标签（例如 offline-selftest）。自测证据会明确标注“离线自测”，不是真实网盘验收。

.PARAMETER Help
  显示帮助并退出（也可用 pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -?）。

.EXAMPLE
  pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -Mode Probe -BaseUrl http://127.0.0.1:5244/dav -TestPrefix GameHub/t01

.EXAMPLE
  pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -Mode Small -BaseUrl http://127.0.0.1:5244/dav -TestPrefix GameHub/t01 -AllowWrite -Label real-openlist-run1

.EXAMPLE
  pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -Mode Full -BaseUrl http://127.0.0.1:5244/dav -TestPrefix GameHub/t01 -AllowWrite

.EXAMPLE
  pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -Mode Recheck -StateFile state\t01-state.json

.EXAMPLE
  pwsh -NoProfile -File .\Invoke-GameHubT01.ps1 -Mode SmallResume -StateFile state\t01-state.json
#>
#requires -Version 7.0
[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$BaseUrl = '',
    [string]$TestPrefix = '',
    [ValidateSet('Probe', 'Small', 'Full', 'Recheck', 'SmallResume', 'Help')]
    [string]$Mode = 'Probe',
    [string]$DataRoot = '',
    [string]$StateFile = '',
    [string]$EvidenceDir = '',
    [string]$BenchmarkDir = '',
    [string]$WorkDir = '',
    [string]$Username = '',
    [ValidateSet('Prompt', 'Env', 'ProtectedEnv', 'Anonymous')]
    [string]$PasswordSource = 'Prompt',
    [string]$PasswordEnvVar = 'GAMEHUB_T01_PASSWORD',
    [string]$ProtectedPasswordEnvVar = 'GAMEHUB_T01_PASSWORD_PROTECTED',
    [switch]$AllowWrite,
    [switch]$AllowUntrustedLoopbackCertificate,
    [ValidateRange(4096, 67108864)]
    [int]$SmallSizeBytes = 1048576,
    [long]$RangeProbeLengthBytes = 0,
    [string]$Seed = 'gamehub-t01-v1',
    [ValidateRange(1, 120)]
    [int]$ConnectTimeoutSeconds = 10,
    [ValidateRange(1, 3600)]
    [int]$IdleTimeoutSeconds = 60,
    [switch]$NoRetry,
    [switch]$SkipResumeProbe,
    [string]$ObjectName = '',
    [string]$Label = '',
    [switch]$Help
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'T01.Common.ps1')

if ($Help -or $Mode -eq 'Help') {
    $helpText = Get-Help -Name $PSCommandPath -Full | Out-String -Width 160
    Write-Host $helpText
    return
}

# ---------------------------------------------------------------------------
# HTTP plumbing
# ---------------------------------------------------------------------------

function New-T01Step {
    param(
        [Parameter(Mandatory)][hashtable]$Ctx,
        [Parameter(Mandatory)][string]$Phase,
        [Parameter(Mandatory)][string]$Operation,
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Target,
        [Parameter(Mandatory)][string]$Method
    )
    return [ordered]@{
        seq = 0; phase = $Phase; operation = $Operation; name = $Name; method = $Method; target = $Target
        outcome = 'unknown'; httpStatus = $null; startedAtUtc = (Get-T01UtcNow); finishedAtUtc = $null; durationMs = $null
        expectedBytes = $null; bytesActual = $null; expectedSha256 = $null; actualSha256 = $null; shaMatch = $null
        etag = $null; contentRange = $null; freshSession = $null; noCache = $null; cacheBustNonce = $null
        retryCount = 0; attempts = @(); errorType = $null; errorMessage = $null; details = @{}
    }
}

function Add-T01Step {
    param([Parameter(Mandatory)][hashtable]$Ctx, [Parameter(Mandatory)]$Step)
    $Step['seq'] = [int]$Ctx.Evidence['steps'].Count + 1
    $Step['finishedAtUtc'] = Get-T01UtcNow
    $Ctx.Evidence['steps'].Add($Step)
    return $Step
}

function Update-T01ObservedFlags {
    param([Parameter(Mandatory)][hashtable]$Ctx, [Parameter(Mandatory)]$Response)
    $vals = $null
    if ($Response.Headers.TryGetValues('X-GameHub-T01-Mock', [ref]$vals)) {
        $Ctx.Evidence['mockServerDetected'] = $true
    }
}

function Get-T01SafeResponseHeaders {
    param([Parameter(Mandatory)]$Response)
    $out = @{}
    foreach ($hname in @('DAV', 'Allow', 'Accept-Ranges', 'ETag', 'Last-Modified', 'Content-Length', 'Content-Range', 'Content-Type', 'Retry-After', 'Server')) {
        $vals = $null
        $found = $Response.Headers.TryGetValues($hname, [ref]$vals)
        if (-not $found -and $null -ne $Response.Content) {
            $found = $Response.Content.Headers.TryGetValues($hname, [ref]$vals)
        }
        if ($found) { $out[$hname] = ($vals -join ', ') }
    }
    $vals = $null
    if ($Response.Headers.TryGetValues('WWW-Authenticate', [ref]$vals)) {
        $joined = $vals -join ' '
        $schemes = [System.Collections.Generic.List[string]]::new()
        foreach ($m in [regex]::Matches($joined, '(?i)\b(Basic|Digest|Negotiate|NTLM|Bearer)\b')) {
            if (-not $schemes.Contains($m.Value)) { $schemes.Add($m.Value) }
        }
        $realm = $null
        $rm = [regex]::Match($joined, '(?i)realm="([^"]*)"')
        if ($rm.Success) { $realm = $rm.Groups[1].Value }
        $out['WWW-Authenticate'] = [ordered]@{ schemes = $schemes.ToArray(); realm = $realm }
    }
    return $out
}

function New-T01HttpSession {
    param([Parameter(Mandatory)][hashtable]$Ctx)
    $handler = $null
    try {
        $handler = [System.Net.Http.SocketsHttpHandler]::new()
        $handler.UseProxy = $false
        $handler.AllowAutoRedirect = $false
        $handler.UseCookies = $false
        $handler.AutomaticDecompression = [System.Net.DecompressionMethods]::None
        $handler.ConnectTimeout = [TimeSpan]::FromSeconds([double]$Ctx['ConnectTimeoutSeconds'])
        $handler.MaxConnectionsPerServer = 1
        if ($null -ne $Ctx['NetCredential']) {
            $handler.Credentials = $Ctx['NetCredential']
            $handler.PreAuthenticate = $true
        }
        if ($Ctx['AllowUntrusted']) {
            Initialize-T01Native
            $handler.SslOptions.RemoteCertificateValidationCallback = [System.Net.Security.RemoteCertificateValidationCallback][GameHub.T01.Native]::AlwaysTrustCertificate
        }
        $client = [System.Net.Http.HttpClient]::new($handler, $true)
        $client.Timeout = [System.Threading.Timeout]::InfiniteTimeSpan
        return @{ Client = $client; Handler = $handler }
    }
    catch {
        if ($null -ne $handler) { try { $handler.Dispose() } catch { } }
        throw
    }
}

function Close-T01HttpSession {
    param([AllowNull()]$Session)
    if ($null -ne $Session) { try { $Session['Client'].Dispose() } catch { } }
}

function Test-T01RetryableStatus {
    param([int]$StatusCode)
    return ($StatusCode -eq 408 -or $StatusCode -eq 429 -or $StatusCode -eq 500 -or $StatusCode -eq 502 -or $StatusCode -eq 503 -or $StatusCode -eq 504)
}

function Get-T01RetryDelaySeconds {
    param([hashtable]$Ctx, [int]$CompletedAttempt, [AllowNull()]$Headers)
    $delay = if ($CompletedAttempt -eq 1) { 1 } else { 3 }
    if ($null -ne $Headers -and $Headers.ContainsKey('Retry-After')) {
        $raw = [string]$Headers['Retry-After']
        $secs = 0
        if ([int]::TryParse($raw, [ref]$secs)) {
            if ($secs -gt 120) { return -1 }
            if ($secs -gt $delay) { $delay = $secs }
        }
        else {
            $dt = [DateTimeOffset]::MinValue
            if ([DateTimeOffset]::TryParse($raw, [ref]$dt)) {
                $delta = [int][Math]::Ceiling(($dt - [DateTimeOffset]::UtcNow).TotalSeconds)
                if ($delta -gt 120) { return -1 }
                if ($delta -gt $delay) { $delay = $delta }
            }
        }
    }
    return $delay
}

function Read-T01ResponseBytes {
    param([Parameter(Mandatory)][hashtable]$Ctx, [Parameter(Mandatory)][System.IO.Stream]$Stream, [int]$MaxBytes = 4194304)
    $ms = [IO.MemoryStream]::new()
    try {
        $buffer = [byte[]]::new(65536)
        while ($true) {
            $readCts = [Threading.CancellationTokenSource]::new()
            $readCts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['IdleTimeoutSeconds']))
            try { $n = $Stream.ReadAsync($buffer, 0, $buffer.Length, $readCts.Token).GetAwaiter().GetResult() }
            finally { $readCts.Dispose() }
            if ($n -le 0) { break }
            $ms.Write($buffer, 0, $n)
            if ($ms.Length -gt $MaxBytes) { throw [IO.InvalidDataException]::new("响应体超过 $MaxBytes 字节上限。") }
        }
        $bytes = $ms.ToArray()
        return [ordered]@{ bytes = $bytes; length = $bytes.Length }
    }
    finally { $ms.Dispose() }
}

function ConvertFrom-T01PropfindXml {
    param([Parameter(Mandatory)][byte[]]$Bytes)
    $result = [ordered]@{ ok = $false; responses = @(); first = $null; error = $null }
    $ms = $null; $reader = $null
    try {
        $settings = [System.Xml.XmlReaderSettings]::new()
        $settings.DtdProcessing = [System.Xml.DtdProcessing]::Prohibit
        $settings.XmlResolver = $null
        $settings.MaxCharactersInDocument = 8388608
        $ms = [IO.MemoryStream]::new($Bytes, $false)
        $reader = [System.Xml.XmlReader]::Create($ms, $settings)
        $doc = [System.Xml.XmlDocument]::new()
        $doc.XmlResolver = $null
        $doc.Load($reader)
        if ($null -eq $doc.DocumentElement -or $doc.DocumentElement.LocalName -ne 'multistatus') {
            $result['error'] = '根元素不是 DAV multistatus'
            return $result
        }
        $list = [System.Collections.Generic.List[object]]::new()
        foreach ($node in $doc.DocumentElement.ChildNodes) {
            if ($node.NodeType -ne [System.Xml.XmlNodeType]::Element -or $node.LocalName -ne 'response') { continue }
            $r = [ordered]@{ href = $null; displayName = $null; isCollection = $false; length = $null; etag = $null; lastModified = $null; principalHref = $null; propStatus = @() }
            foreach ($c in $node.ChildNodes) {
                if ($c.NodeType -eq [System.Xml.XmlNodeType]::Element -and $c.LocalName -eq 'href') { $r['href'] = $c.InnerText.Trim() }
            }
            $statusList = [System.Collections.Generic.List[string]]::new()
            foreach ($ps in $node.ChildNodes) {
                if ($ps.NodeType -ne [System.Xml.XmlNodeType]::Element -or $ps.LocalName -ne 'propstat') { continue }
                $statusText = ''
                $propNode = $null
                foreach ($c in $ps.ChildNodes) {
                    if ($c.LocalName -eq 'status') { $statusText = $c.InnerText.Trim() }
                    if ($c.LocalName -eq 'prop') { $propNode = $c }
                }
                if ($statusText) { $statusList.Add($statusText) }
                if ($statusText -match '\s200(\s|$)' -and $null -ne $propNode) {
                    foreach ($p in $propNode.ChildNodes) {
                        if ($p.NodeType -ne [System.Xml.XmlNodeType]::Element) { continue }
                        switch ($p.LocalName) {
                            'displayname' { $r['displayName'] = $p.InnerText }
                            'getcontentlength' {
                                $tmp = [long]0
                                if ([long]::TryParse($p.InnerText.Trim(), [ref]$tmp)) { $r['length'] = $tmp }
                            }
                            'getetag' { $r['etag'] = $p.InnerText.Trim() }
                            'getlastmodified' { $r['lastModified'] = $p.InnerText.Trim() }
                            'resourcetype' {
                                foreach ($rt in $p.ChildNodes) { if ($rt.LocalName -eq 'collection') { $r['isCollection'] = $true } }
                            }
                            'current-user-principal' {
                                foreach ($pc in $p.ChildNodes) { if ($pc.LocalName -eq 'href') { $r['principalHref'] = $pc.InnerText.Trim() } }
                            }
                        }
                    }
                }
            }
            $r['propStatus'] = $statusList.ToArray()
            $list.Add($r)
        }
        $result['responses'] = $list.ToArray()
        if ($list.Count -gt 0) {
            $result['first'] = $list[0]
            $result['ok'] = $true
        }
        return $result
    }
    catch {
        $result['error'] = $_.Exception.Message
        return $result
    }
    finally {
        if ($reader) { $reader.Dispose() }
        if ($ms) { $ms.Dispose() }
    }
}

function Invoke-T01AuthWarmup {
    param([Parameter(Mandatory)][hashtable]$Ctx, [Parameter(Mandatory)]$Session, [Parameter(Mandatory)][string]$Url)
    $out = [ordered]@{ status = $null; ok = $false; authFailed = $false; errorType = $null; errorMessage = $null }
    if ($null -eq $Ctx['NetCredential']) { $out['ok'] = $true; return $out }
    $cts = $null; $req = $null; $resp = $null
    try {
        $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new('PROPFIND'), $Url)
        $req.Version = [Version]'1.1'
        $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
        [void]$req.Headers.TryAddWithoutValidation('Depth', '0')
        [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-store')
        $body = '<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/></d:prop></d:propfind>'
        $req.Content = [System.Net.Http.StringContent]::new($body, [Text.Encoding]::UTF8, 'application/xml')
        $cts = [Threading.CancellationTokenSource]::new()
        $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
        $resp = $Session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
        Update-T01ObservedFlags -Ctx $Ctx -Response $resp
        $out['status'] = [int]$resp.StatusCode
        $out['ok'] = ($out['status'] -lt 400)
        $out['authFailed'] = ($out['status'] -eq 401 -or $out['status'] -eq 403)
    }
    catch {
        $ei = Get-T01ErrorRecord $_
        $out['errorType'] = $ei['errorType']; $out['errorMessage'] = $ei['errorMessage']
    }
    finally {
        if ($resp) { $resp.Dispose() }
        if ($req) { $req.Dispose() }
        if ($cts) { $cts.Dispose() }
    }
    return $out
}

function Invoke-T01Options {
    param([hashtable]$Ctx, [string]$Url, [string]$Target, [string]$Name, [string]$Phase = 'probe')
    $step = New-T01Step -Ctx $Ctx -Phase $Phase -Operation 'OPTIONS' -Name $Name -Target $Target -Method 'OPTIONS'
    $totalSw = [Diagnostics.Stopwatch]::StartNew()
    $attempts = [System.Collections.Generic.List[object]]::new()
    $final = [ordered]@{ ok = $false; status = $null; headers = $null; errorType = $null; errorMessage = $null }
    $maxAttempts = [int]$Ctx['MaxReadAttempts']
    for ($i = 1; $i -le $maxAttempts; $i++) {
        $attempt = [ordered]@{ attempt = $i; startedAtUtc = (Get-T01UtcNow); durationMs = $null; httpStatus = $null; headers = $null; errorType = $null; errorMessage = $null; retryable = $false }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $session = $null; $req = $null; $resp = $null; $cts = $null
        $retryable = $false
        $final['ok'] = $false; $final['errorType'] = $null; $final['errorMessage'] = $null
        try {
            $session = New-T01HttpSession -Ctx $Ctx
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::Options, $Url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-store')
            $cts = [Threading.CancellationTokenSource]::new()
            $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
            $resp = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
            Update-T01ObservedFlags -Ctx $Ctx -Response $resp
            $status = [int]$resp.StatusCode
            $headers = Get-T01SafeResponseHeaders -Response $resp
            $attempt['httpStatus'] = $status; $attempt['headers'] = $headers
            $final['status'] = $status; $final['headers'] = $headers
            if ($status -ge 200 -and $status -lt 300) { $final['ok'] = $true }
            else {
                $final['errorType'] = 'HttpStatus'
                $final['errorMessage'] = "OPTIONS returned HTTP $status"
                if (Test-T01RetryableStatus -StatusCode $status) { $retryable = $true }
            }
        }
        catch {
            $ei = Get-T01ErrorRecord $_
            $attempt['errorType'] = $ei['errorType']; $attempt['errorMessage'] = $ei['errorMessage']
            $final['errorType'] = $ei['errorType']; $final['errorMessage'] = $ei['errorMessage']
            $retryable = $true
        }
        finally {
            if ($resp) { $resp.Dispose() }
            if ($req) { $req.Dispose() }
            if ($cts) { $cts.Dispose() }
            Close-T01HttpSession -Session $session
            $sw.Stop()
            $attempt['durationMs'] = $sw.ElapsedMilliseconds
            $attempt['retryable'] = $retryable
            $attempts.Add($attempt)
        }
        if ($final['ok']) { break }
        if ($i -lt $maxAttempts -and $retryable) {
            $delay = Get-T01RetryDelaySeconds -Ctx $Ctx -CompletedAttempt $i -Headers $final['headers']
            if ($delay -ge 0) { Start-Sleep -Seconds $delay; continue }
        }
        break
    }
    $totalSw.Stop()
    $last = $attempts[$attempts.Count - 1]
    $step['startedAtUtc'] = $attempts[0]['startedAtUtc']
    $step['durationMs'] = $totalSw.ElapsedMilliseconds
    $step['retryCount'] = $attempts.Count - 1
    $step['attempts'] = $attempts.ToArray()
    $step['httpStatus'] = $final['status']
    $step['freshSession'] = $true
    $step['noCache'] = $true
    $step['outcome'] = if ($final['ok']) { 'ok' } else { 'failed' }
    $step['errorType'] = $final['errorType']; $step['errorMessage'] = $final['errorMessage']
    $step['details'] = @{ headers = $final['headers']; url = (Protect-T01Url -Url $Url) }
    [void](Add-T01Step -Ctx $Ctx -Step $step)
    return $final
}

function Invoke-T01Propfind {
    param([hashtable]$Ctx, [string]$Url, [string]$Target, [string]$Name, [string]$Phase = 'probe')
    $propfindBody = '<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getetag/><d:getlastmodified/><d:displayname/><d:current-user-principal/></d:prop></d:propfind>'
    $step = New-T01Step -Ctx $Ctx -Phase $Phase -Operation 'PROPFIND' -Name $Name -Target $Target -Method 'PROPFIND'
    $totalSw = [Diagnostics.Stopwatch]::StartNew()
    $attempts = [System.Collections.Generic.List[object]]::new()
    $final = [ordered]@{ ok = $false; status = $null; httpStatus = $null; exists = $false; isCollection = $false; length = $null; etag = $null; lastModified = $null; principalHref = $null; displayName = $null; href = $null; headers = $null; errorType = $null; errorMessage = $null; responseBytes = $null }
    $maxAttempts = [int]$Ctx['MaxReadAttempts']
    for ($i = 1; $i -le $maxAttempts; $i++) {
        $attempt = [ordered]@{ attempt = $i; startedAtUtc = (Get-T01UtcNow); durationMs = $null; httpStatus = $null; responseBytes = $null; headers = $null; errorType = $null; errorMessage = $null; retryable = $false }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $session = $null; $req = $null; $resp = $null; $cts = $null; $stream = $null
        $retryable = $false
        $final['ok'] = $false; $final['status'] = $null; $final['httpStatus'] = $null; $final['errorType'] = $null; $final['errorMessage'] = $null
        $final['exists'] = $false; $final['isCollection'] = $false; $final['length'] = $null; $final['etag'] = $null; $final['lastModified'] = $null; $final['principalHref'] = $null; $final['displayName'] = $null; $final['href'] = $null; $final['responseBytes'] = $null
        try {
            $session = New-T01HttpSession -Ctx $Ctx
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new('PROPFIND'), $Url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            [void]$req.Headers.TryAddWithoutValidation('Depth', '0')
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-store')
            $req.Content = [System.Net.Http.StringContent]::new($propfindBody, [Text.Encoding]::UTF8, 'application/xml')
            $cts = [Threading.CancellationTokenSource]::new()
            $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
            $resp = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
            Update-T01ObservedFlags -Ctx $Ctx -Response $resp
            $status = [int]$resp.StatusCode
            $headers = Get-T01SafeResponseHeaders -Response $resp
            $attempt['httpStatus'] = $status; $attempt['headers'] = $headers
            $final['status'] = $status; $final['httpStatus'] = $status; $final['headers'] = $headers
            $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
            $bodyInfo = Read-T01ResponseBytes -Ctx $Ctx -Stream $stream -MaxBytes 4194304
            $attempt['responseBytes'] = $bodyInfo['length']; $final['responseBytes'] = $bodyInfo['length']
            if ($status -eq 207) {
                $parsed = ConvertFrom-T01PropfindXml -Bytes $bodyInfo['bytes']
                if ($parsed['ok']) {
                    $first = $parsed['first']
                    $final['ok'] = $true
                    $final['exists'] = $true
                    $final['href'] = $first['href']; $final['isCollection'] = [bool]$first['isCollection']; $final['length'] = $first['length']
                    $final['etag'] = $first['etag']; $final['lastModified'] = $first['lastModified']; $final['displayName'] = $first['displayName']; $final['principalHref'] = $first['principalHref']
                    foreach ($rr in @($parsed['responses'])) {
                        if ($rr['principalHref']) { $final['principalHref'] = $rr['principalHref'] }
                    }
                }
                else {
                    $final['errorType'] = 'PropfindParse'
                    $final['errorMessage'] = "PROPFIND 207 XML 解析失败：$($parsed['error'])"
                    $retryable = $false
                }
            }
            elseif ($status -eq 404) {
                $final['errorType'] = 'HttpStatus'; $final['errorMessage'] = 'PROPFIND returned HTTP 404'
            }
            else {
                $final['errorType'] = 'HttpStatus'; $final['errorMessage'] = "PROPFIND returned HTTP $status"
                if (Test-T01RetryableStatus -StatusCode $status) { $retryable = $true }
            }
        }
        catch {
            $ei = Get-T01ErrorRecord $_
            $attempt['errorType'] = $ei['errorType']; $attempt['errorMessage'] = $ei['errorMessage']
            $final['errorType'] = $ei['errorType']; $final['errorMessage'] = $ei['errorMessage']
            $retryable = $true
        }
        finally {
            if ($stream) { $stream.Dispose() }
            if ($resp) { $resp.Dispose() }
            if ($req) { $req.Dispose() }
            if ($cts) { $cts.Dispose() }
            Close-T01HttpSession -Session $session
            $sw.Stop()
            $attempt['durationMs'] = $sw.ElapsedMilliseconds
            $attempt['retryable'] = $retryable
            $attempts.Add($attempt)
        }
        if ($final['ok']) { break }
        if ($i -lt $maxAttempts -and $retryable) {
            $delay = Get-T01RetryDelaySeconds -Ctx $Ctx -CompletedAttempt $i -Headers $final['headers']
            if ($delay -ge 0) { Start-Sleep -Seconds $delay; continue }
        }
        break
    }
    $totalSw.Stop()
    $step['startedAtUtc'] = $attempts[0]['startedAtUtc']
    $step['durationMs'] = $totalSw.ElapsedMilliseconds
    $step['retryCount'] = $attempts.Count - 1
    $step['attempts'] = $attempts.ToArray()
    $step['httpStatus'] = $final['status']
    $step['bytesActual'] = $final['responseBytes']
    $step['freshSession'] = $true
    $step['noCache'] = $true
    $step['outcome'] = if ($final['ok']) { 'ok' } else { 'failed' }
    $step['errorType'] = $final['errorType']; $step['errorMessage'] = $final['errorMessage']
    $step['details'] = @{ headers = $final['headers']; exists = $final['exists']; isCollection = $final['isCollection']; href = $final['href']; remoteLength = $final['length']; etag = $final['etag']; lastModified = $final['lastModified']; principalHref = $final['principalHref']; displayName = $final['displayName']; url = (Protect-T01Url -Url $Url) }
    [void](Add-T01Step -Ctx $Ctx -Step $step)
    return $final
}

function Invoke-T01Mkcol {
    param([hashtable]$Ctx, [string]$Url, [string]$WarmUrl, [string]$Target, [string]$Name)
    $step = New-T01Step -Ctx $Ctx -Phase 'write' -Operation 'MKCOL' -Name $Name -Target $Target -Method 'MKCOL'
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $result = [ordered]@{ ok = $false; httpStatus = $null; headers = $null; errorType = $null; errorMessage = $null; durationMs = $null; requestSent = $false; authWarmupStatus = $null; authWarmupErrorType = $null; authWarmupErrorMessage = $null }
    $session = $null; $resp = $null; $req = $null; $cts = $null
    try {
        $session = New-T01HttpSession -Ctx $Ctx
        if ($null -ne $Ctx['NetCredential']) {
            $warm = Invoke-T01AuthWarmup -Ctx $Ctx -Session $session -Url $WarmUrl
            $result['authWarmupStatus'] = $warm['status']
            $result['authWarmupErrorType'] = $warm['errorType']; $result['authWarmupErrorMessage'] = $warm['errorMessage']
            if (-not $warm['ok']) {
                $result['errorType'] = 'AuthWarmupFailed'
                $result['errorMessage'] = "写前认证预热未成功（HTTP $($warm['status'])）：$($warm['errorType']) $($warm['errorMessage'])。未发送 MKCOL。"
            }
        }
        if ($null -eq $result['errorType']) {
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new('MKCOL'), $Url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-store')
            $cts = [Threading.CancellationTokenSource]::new()
            $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
            $result['requestSent'] = $true
            $Ctx.Evidence['invocation']['writePerformed'] = $true
            $resp = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
            Update-T01ObservedFlags -Ctx $Ctx -Response $resp
            $status = [int]$resp.StatusCode
            $result['httpStatus'] = $status
            $result['headers'] = Get-T01SafeResponseHeaders -Response $resp
            if ($status -ge 200 -and $status -lt 300) { $result['ok'] = $true }
            else {
                $result['errorType'] = 'HttpStatus'
                $result['errorMessage'] = "MKCOL returned HTTP $status"
            }
        }
    }
    catch {
        if ($null -eq $result['errorType']) {
            $ei = Get-T01ErrorRecord $_
            $result['errorType'] = $ei['errorType']; $result['errorMessage'] = $ei['errorMessage']
        }
    }
    finally {
        if ($resp) { $resp.Dispose() }
        if ($req) { $req.Dispose() }
        if ($cts) { $cts.Dispose() }
        Close-T01HttpSession -Session $session
        $sw.Stop()
        $result['durationMs'] = $sw.ElapsedMilliseconds
        $step['httpStatus'] = $result['httpStatus']
        $step['durationMs'] = $result['durationMs']
        $step['outcome'] = if ($result['ok']) { 'ok' } else { 'failed' }
        $step['freshSession'] = $true
        $step['noCache'] = $true
        $step['errorType'] = $result['errorType']; $step['errorMessage'] = $result['errorMessage']
        $step['details'] = @{ headers = $result['headers']; requestSent = $result['requestSent']; authWarmupStatus = $result['authWarmupStatus']; authWarmupErrorType = $result['authWarmupErrorType']; authWarmupErrorMessage = $result['authWarmupErrorMessage']; url = (Protect-T01Url -Url $Url) }
        [void](Add-T01Step -Ctx $Ctx -Step $step)
    }
    return $result
}

function Invoke-T01PutFile {
    param(
        [hashtable]$Ctx, [string]$Url, [string]$WarmUrl, [string]$LocalPath,
        [long]$ExpectedBytes, [string]$ExpectedSha256, [string]$Target, [string]$Name
    )
    $step = New-T01Step -Ctx $Ctx -Phase 'write' -Operation 'PUT' -Name $Name -Target $Target -Method 'PUT'
    $step['expectedBytes'] = $ExpectedBytes
    $step['expectedSha256'] = $ExpectedSha256
    $step['freshSession'] = $true
    $step['noCache'] = $true
    $step['startedAtUtc'] = Get-T01UtcNow
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $result = [ordered]@{
        ok = $false; httpStatus = $null; headers = $null; errorType = $null; errorMessage = $null; durationMs = $null
        startedAtUtc = $step['startedAtUtc']; timeToHeadersMs = $null; bytesFromLocal = 0; watchdogTimedOut = $false
        requestSent = $false; etag = $null; authWarmupStatus = $null; authWarmupErrorType = $null; authWarmupErrorMessage = $null
    }
    $session = $null; $fs = $null; $req = $null; $content = $null; $cts = $null; $resp = $null
    $timedOut = $false
    try {
        $session = New-T01HttpSession -Ctx $Ctx
        $blocked = $false
        if ($null -ne $Ctx['NetCredential']) {
            $warm = Invoke-T01AuthWarmup -Ctx $Ctx -Session $session -Url $WarmUrl
            $result['authWarmupStatus'] = $warm['status']
            $result['authWarmupErrorType'] = $warm['errorType']; $result['authWarmupErrorMessage'] = $warm['errorMessage']
            if (-not $warm['ok']) {
                $blocked = $true
                $result['errorType'] = 'AuthWarmupFailed'
                $result['errorMessage'] = "写前认证预热未成功（HTTP $($warm['status'])）：$($warm['errorType']) $($warm['errorMessage'])。未发送 PUT。"
            }
        }
        if (-not $blocked) {
            $fs = [IO.FileStream]::new($LocalPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read, 1048576, [IO.FileOptions]::SequentialScan)
            if ($fs.Length -ne $ExpectedBytes) { throw [IO.InvalidDataException]::new("本地文件长度 $($fs.Length) 与期望 $ExpectedBytes 不符。") }
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::Put, $Url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            $req.Headers.ExpectContinue = $false
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-store')
            $content = [System.Net.Http.StreamContent]::new($fs, 1048576)
            $content.Headers.ContentType = [System.Net.Http.Headers.MediaTypeHeaderValue]::new('application/octet-stream')
            $content.Headers.ContentLength = $ExpectedBytes
            $req.Content = $content
            $cts = [Threading.CancellationTokenSource]::new()
            $result['requestSent'] = $true
            $Ctx.Evidence['invocation']['writePerformed'] = $true
            $task = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token)
            $lastPos = -1L
            $lastChange = $sw.Elapsed
            while (-not $task.IsCompleted) {
                Start-Sleep -Milliseconds 200
                $pos = $fs.Position
                if ($pos -ne $lastPos) { $lastPos = $pos; $lastChange = $sw.Elapsed }
                elseif (($sw.Elapsed - $lastChange).TotalSeconds -ge [double]$Ctx['IdleTimeoutSeconds']) {
                    $timedOut = $true
                    $cts.Cancel()
                    break
                }
            }
            $result['timeToHeadersMs'] = $sw.ElapsedMilliseconds
            try { $resp = $task.GetAwaiter().GetResult() }
            catch {
                $ei = Get-T01ErrorRecord $_
                $result['errorType'] = if ($timedOut) { 'IdleTimeout/' + $ei['errorType'] } else { $ei['errorType'] }
                $result['errorMessage'] = $ei['errorMessage']
            }
            if ($null -ne $resp) {
                Update-T01ObservedFlags -Ctx $Ctx -Response $resp
                $status = [int]$resp.StatusCode
                $result['httpStatus'] = $status
                $result['headers'] = Get-T01SafeResponseHeaders -Response $resp
                if ($result['headers'].ContainsKey('ETag')) { $result['etag'] = [string]$result['headers']['ETag'] }
                if ($status -ge 200 -and $status -lt 300) { $result['ok'] = $true }
                else {
                    $result['errorType'] = 'HttpStatus'
                    $result['errorMessage'] = "PUT returned HTTP $status"
                }
            }
        }
    }
    catch {
        if ($null -eq $result['errorType']) {
            $ei = Get-T01ErrorRecord $_
            $result['errorType'] = $ei['errorType']; $result['errorMessage'] = $ei['errorMessage']
        }
    }
    finally {
        $sw.Stop()
        $result['durationMs'] = $sw.ElapsedMilliseconds
        $result['watchdogTimedOut'] = $timedOut
        if ($null -ne $fs) { try { $result['bytesFromLocal'] = [long]$fs.Position } catch { } }
        if ($resp) { $resp.Dispose() }
        if ($req) { $req.Dispose() }
        if ($content) { $content.Dispose() }
        if ($fs) { try { $fs.Dispose() } catch { } }
        if ($cts) { $cts.Dispose() }
        Close-T01HttpSession -Session $session
        $step['durationMs'] = $result['durationMs']
        $step['httpStatus'] = $result['httpStatus']
        $step['bytesActual'] = $result['bytesFromLocal']
        $step['etag'] = $result['etag']
        $step['outcome'] = if ($result['ok']) { 'ok' } else { 'failed' }
        $step['errorType'] = $result['errorType']; $step['errorMessage'] = $result['errorMessage']
        $step['details'] = @{ headers = $result['headers']; requestSent = $result['requestSent']; authWarmupStatus = $result['authWarmupStatus']; authWarmupErrorType = $result['authWarmupErrorType']; authWarmupErrorMessage = $result['authWarmupErrorMessage']; timeToHeadersMs = $result['timeToHeadersMs']; watchdogTimedOut = $timedOut; bytesConsumedFromLocal = $result['bytesFromLocal']; url = (Protect-T01Url -Url $Url) }
        [void](Add-T01Step -Ctx $Ctx -Step $step)
    }
    return $result
}

function Invoke-T01FullGet {
    param(
        [hashtable]$Ctx, [string]$CanonicalUrl, [string]$Target, [string]$Name,
        [long]$ExpectedBytes, [string]$ExpectedSha256, [string]$Phase = 'readback'
    )
    $step = New-T01Step -Ctx $Ctx -Phase $Phase -Operation 'GET' -Name $Name -Target $Target -Method 'GET'
    $step['expectedBytes'] = $ExpectedBytes
    $step['expectedSha256'] = $ExpectedSha256
    $step['freshSession'] = $true
    $step['noCache'] = $true
    $totalSw = [Diagnostics.Stopwatch]::StartNew()
    $attempts = [System.Collections.Generic.List[object]]::new()
    $maxAttempts = [int]$Ctx['MaxReadAttempts']
    $success = $false
    for ($i = 1; $i -le $maxAttempts; $i++) {
        $nonce = Get-T01Nonce
        $url = Get-T01CacheBustedUrl -Url $CanonicalUrl -Nonce $nonce
        $attempt = [ordered]@{ attempt = $i; cacheBustNonce = $nonce; startedAtUtc = (Get-T01UtcNow); durationMs = $null; httpStatus = $null; ttfbMs = $null; bytesRead = 0L; sha256 = $null; shaMatch = $false; contentLengthHeader = $null; headers = $null; etag = $null; errorType = $null; errorMessage = $null; retryable = $false }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $session = $null; $req = $null; $resp = $null; $cts = $null; $stream = $null; $hash = $null
        $retryable = $false
        $count = 0L
        try {
            $session = New-T01HttpSession -Ctx $Ctx
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::Get, $url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-cache, no-store')
            [void]$req.Headers.TryAddWithoutValidation('Pragma', 'no-cache')
            [void]$req.Headers.TryAddWithoutValidation('Accept-Encoding', 'identity')
            $cts = [Threading.CancellationTokenSource]::new()
            $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
            $resp = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
            Update-T01ObservedFlags -Ctx $Ctx -Response $resp
            $status = [int]$resp.StatusCode
            $headers = Get-T01SafeResponseHeaders -Response $resp
            $attempt['httpStatus'] = $status
            $attempt['ttfbMs'] = $sw.ElapsedMilliseconds
            $attempt['headers'] = $headers
            if ($headers.ContainsKey('ETag')) { $attempt['etag'] = [string]$headers['ETag'] }
            if ($status -ne 200) {
                $attempt['errorType'] = 'HttpStatus'
                $attempt['errorMessage'] = "GET returned HTTP $status; body not read."
                if (Test-T01RetryableStatus -StatusCode $status) { $retryable = $true }
            }
            else {
                if ($headers.ContainsKey('Content-Length')) {
                    $hcl = [long]0
                    if ([long]::TryParse([string]$headers['Content-Length'], [ref]$hcl)) { $attempt['contentLengthHeader'] = $hcl }
                }
                $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
                $hash = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
                $buffer = [byte[]]::new(1048576)
                $nextPercent = 20
                while ($true) {
                    $readCts = [Threading.CancellationTokenSource]::new()
                    $readCts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['IdleTimeoutSeconds']))
                    try { $n = $stream.ReadAsync($buffer, 0, $buffer.Length, $readCts.Token).GetAwaiter().GetResult() }
                    finally { $readCts.Dispose() }
                    if ($n -le 0) { break }
                    $hash.AppendData($buffer, 0, $n)
                    $count += $n
                    if ($ExpectedBytes -ge 268435456) {
                        $pct = [int](($count * 100) / $ExpectedBytes)
                        while ($pct -ge $nextPercent) {
                            Write-Host ("回读 {0}: {1:N0} / {2:N0} bytes ({3}%)" -f $Target, $count, $ExpectedBytes, $nextPercent)
                            $nextPercent += 20
                        }
                    }
                }
                $actualSha = [Convert]::ToHexString($hash.GetHashAndReset()).ToLowerInvariant()
                $attempt['bytesRead'] = $count
                $attempt['sha256'] = $actualSha
                $match = ($count -eq $ExpectedBytes -and $actualSha -eq $ExpectedSha256)
                $attempt['shaMatch'] = $match
                if ($match) { $success = $true }
                else {
                    $attempt['errorType'] = 'ReadbackMismatch'
                    $attempt['errorMessage'] = "GET completed with mismatch: bytes=$count expected=$ExpectedBytes shaMatch=$($actualSha -eq $ExpectedSha256)"
                    $retryable = $false
                }
            }
        }
        catch {
            $ei = Get-T01ErrorRecord $_
            $attempt['errorType'] = $ei['errorType']; $attempt['errorMessage'] = $ei['errorMessage']
            if ($null -ne $hash) { $attempt['bytesRead'] = $count }
            $retryable = $true
        }
        finally {
            if ($hash) { $hash.Dispose() }
            if ($stream) { $stream.Dispose() }
            if ($resp) { $resp.Dispose() }
            if ($req) { $req.Dispose() }
            if ($cts) { $cts.Dispose() }
            Close-T01HttpSession -Session $session
            $sw.Stop()
            $attempt['durationMs'] = $sw.ElapsedMilliseconds
            $attempt['retryable'] = $retryable
            $attempts.Add($attempt)
        }
        if ($success) { break }
        if ($i -lt $maxAttempts -and $retryable) {
            $delay = Get-T01RetryDelaySeconds -Ctx $Ctx -CompletedAttempt $i -Headers $attempt['headers']
            if ($delay -ge 0) { Start-Sleep -Seconds $delay; continue }
        }
        break
    }
    $totalSw.Stop()
    $last = $attempts[$attempts.Count - 1]
    $step['startedAtUtc'] = $attempts[0]['startedAtUtc']
    $step['durationMs'] = $totalSw.ElapsedMilliseconds
    $step['httpStatus'] = $last['httpStatus']
    $step['bytesActual'] = $last['bytesRead']
    $step['actualSha256'] = $last['sha256']
    $step['shaMatch'] = [bool]$last['shaMatch']
    $step['etag'] = $last['etag']
    $step['cacheBustNonce'] = $last['cacheBustNonce']
    $step['retryCount'] = $attempts.Count - 1
    $step['attempts'] = $attempts.ToArray()
    $step['outcome'] = if ($success) { 'ok' } else { 'failed' }
    $step['errorType'] = $last['errorType']; $step['errorMessage'] = $last['errorMessage']
    $step['details'] = @{ ttfbMs = $last['ttfbMs']; contentLengthHeader = $last['contentLengthHeader']; headers = $last['headers']; url = (Protect-T01Url -Url $CanonicalUrl); target = $Target }
    [void](Add-T01Step -Ctx $Ctx -Step $step)
    return [ordered]@{ ok = $success; httpStatus = $last['httpStatus']; bytesRead = $last['bytesRead']; sha256 = $last['sha256']; shaMatch = [bool]$last['shaMatch']; durationMs = $totalSw.ElapsedMilliseconds; etag = $last['etag']; cacheBustNonce = $last['cacheBustNonce']; errorType = $last['errorType']; errorMessage = $last['errorMessage'] }
}

function Invoke-T01RangeGet {
    param(
        [hashtable]$Ctx, [string]$CanonicalUrl, [string]$Target, [string]$Name,
        [long]$ExpectedSize, [long]$Offset, [long]$ExpectedSuffixLength, [string]$ExpectedSuffixSha256, [string]$PreEtag
    )
    $step = New-T01Step -Ctx $Ctx -Phase 'resume' -Operation 'RANGE-GET' -Name $Name -Target $Target -Method 'GET'
    $step['expectedBytes'] = $ExpectedSuffixLength
    $step['expectedSha256'] = $ExpectedSuffixSha256
    $step['freshSession'] = $true
    $step['noCache'] = $true
    $totalSw = [Diagnostics.Stopwatch]::StartNew()
    $attempts = [System.Collections.Generic.List[object]]::new()
    $maxAttempts = [int]$Ctx['MaxReadAttempts']
    $final = [ordered]@{ ok = $false; httpStatus = $null; rangeIgnored = $false; rangeUnsupported = $false; preconditionFailed = $false; rangeValid = $false; contentRange = $null; etagResponse = $null; bytesRead = 0L; sha256 = $null; shaMatch = $false; durationMs = $null; cacheBustNonce = $null; errorType = $null; errorMessage = $null }
    for ($i = 1; $i -le $maxAttempts; $i++) {
        $nonce = Get-T01Nonce
        $url = Get-T01CacheBustedUrl -Url $CanonicalUrl -Nonce $nonce
        $attempt = [ordered]@{ attempt = $i; cacheBustNonce = $nonce; startedAtUtc = (Get-T01UtcNow); durationMs = $null; httpStatus = $null; ttfbMs = $null; bytesRead = 0L; sha256 = $null; shaMatch = $false; contentRange = $null; etag = $null; headers = $null; errorType = $null; errorMessage = $null; retryable = $false }
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $session = $null; $req = $null; $resp = $null; $cts = $null; $stream = $null; $hash = $null
        $retryable = $false
        $count = 0L
        $attemptOutcome = 'failed'
        $final['ok'] = $false; $final['rangeIgnored'] = $false; $final['rangeUnsupported'] = $false; $final['preconditionFailed'] = $false; $final['rangeValid'] = $false; $final['contentRange'] = $null; $final['etagResponse'] = $null; $final['bytesRead'] = 0L; $final['sha256'] = $null; $final['shaMatch'] = $false; $final['errorType'] = $null; $final['errorMessage'] = $null
        try {
            $session = New-T01HttpSession -Ctx $Ctx
            $req = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::Get, $url)
            $req.Version = [Version]'1.1'
            $req.VersionPolicy = [System.Net.Http.HttpVersionPolicy]::RequestVersionOrLower
            [void]$req.Headers.TryAddWithoutValidation('Cache-Control', 'no-cache, no-store')
            [void]$req.Headers.TryAddWithoutValidation('Pragma', 'no-cache')
            [void]$req.Headers.TryAddWithoutValidation('Accept-Encoding', 'identity')
            [void]$req.Headers.TryAddWithoutValidation('Range', "bytes=$Offset-")
            [void]$req.Headers.TryAddWithoutValidation('If-Match', $PreEtag)
            $cts = [Threading.CancellationTokenSource]::new()
            $cts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['HeaderWaitTimeoutSeconds']))
            $resp = $session['Client'].SendAsync($req, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cts.Token).GetAwaiter().GetResult()
            Update-T01ObservedFlags -Ctx $Ctx -Response $resp
            $status = [int]$resp.StatusCode
            $headers = Get-T01SafeResponseHeaders -Response $resp
            $attempt['httpStatus'] = $status; $final['httpStatus'] = $status; $attempt['ttfbMs'] = $sw.ElapsedMilliseconds; $attempt['headers'] = $headers
            if ($headers.ContainsKey('ETag')) { $attempt['etag'] = [string]$headers['ETag']; $final['etagResponse'] = [string]$headers['ETag'] }
            if ($status -eq 200) {
                $final['rangeIgnored'] = $true; $attemptOutcome = 'unsupported'
                $attempt['errorType'] = 'RangeIgnored'; $attempt['errorMessage'] = 'Server ignored Range and returned HTTP 200; body not read.'
                $final['errorType'] = 'RangeIgnored'; $final['errorMessage'] = $attempt['errorMessage']
            }
            elseif ($status -eq 412) {
                $final['preconditionFailed'] = $true; $attemptOutcome = 'unknown'
                $attempt['errorType'] = 'PreconditionFailed'; $attempt['errorMessage'] = 'HTTP 412: If-Match precondition failed.'
                $final['errorType'] = 'PreconditionFailed'; $final['errorMessage'] = $attempt['errorMessage']
            }
            elseif ($status -eq 416 -or $status -eq 405 -or $status -eq 501) {
                $final['rangeUnsupported'] = $true; $attemptOutcome = 'unsupported'
                $attempt['errorType'] = 'RangeUnsupported'; $attempt['errorMessage'] = "Range request returned HTTP $status."
                $final['errorType'] = 'RangeUnsupported'; $final['errorMessage'] = $attempt['errorMessage']
            }
            elseif ($status -eq 206) {
                $cr = ''
                if ($headers.ContainsKey('Content-Range')) { $cr = [string]$headers['Content-Range'] }
                $attempt['contentRange'] = $cr; $final['contentRange'] = $cr
                $m = [regex]::Match($cr, '^bytes (\d+)-(\d+)/(\d+)$')
                $headersOk = $false
                if ($m.Success) {
                    $s = [long]$m.Groups[1].Value; $e = [long]$m.Groups[2].Value; $t = [long]$m.Groups[3].Value
                    if ($s -eq $Offset -and $e -eq ($ExpectedSize - 1) -and $t -eq $ExpectedSize -and ($e - $s + 1) -eq $ExpectedSuffixLength) { $headersOk = $true }
                }
                if ($headersOk -and $headers.ContainsKey('Content-Length')) {
                    $cl = [long]0
                    if ([long]::TryParse([string]$headers['Content-Length'], [ref]$cl)) { if ($cl -ne $ExpectedSuffixLength) { $headersOk = $false } }
                }
                if ($headersOk -and $headers.ContainsKey('ETag') -and ([string]$headers['ETag'] -cne $PreEtag)) {
                    $headersOk = $false
                    $attempt['errorType'] = 'ETagChanged'
                    $attempt['errorMessage'] = "206 response ETag $($headers['ETag']) != pre-probe ETag $PreEtag"
                }
                if (-not $headersOk) {
                    $final['rangeValid'] = $false
                    if ($null -eq $attempt['errorType']) {
                        $attempt['errorType'] = 'InvalidContentRange'
                        $attempt['errorMessage'] = "206 header mismatch: Content-Range='$cr' expected bytes $Offset-$($ExpectedSize-1)/$ExpectedSize"
                    }
                    $final['errorType'] = $attempt['errorType']; $final['errorMessage'] = $attempt['errorMessage']
                }
                else {
                    $final['rangeValid'] = $true
                    $stream = $resp.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
                    $hash = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
                    $buffer = [byte[]]::new(1048576)
                    while ($true) {
                        $readCts = [Threading.CancellationTokenSource]::new()
                        $readCts.CancelAfter([TimeSpan]::FromSeconds([double]$Ctx['IdleTimeoutSeconds']))
                        try { $n = $stream.ReadAsync($buffer, 0, $buffer.Length, $readCts.Token).GetAwaiter().GetResult() }
                        finally { $readCts.Dispose() }
                        if ($n -le 0) { break }
                        $hash.AppendData($buffer, 0, $n)
                        $count += $n
                    }
                    $actualSha = [Convert]::ToHexString($hash.GetHashAndReset()).ToLowerInvariant()
                    $attempt['bytesRead'] = $count; $attempt['sha256'] = $actualSha
                    $final['bytesRead'] = $count; $final['sha256'] = $actualSha
                    $match = ($count -eq $ExpectedSuffixLength -and $actualSha -eq $ExpectedSuffixSha256)
                    $attempt['shaMatch'] = $match; $final['shaMatch'] = $match
                    if ($match) { $final['ok'] = $true; $attemptOutcome = 'ok' }
                    else {
                        $attempt['errorType'] = 'ReadbackMismatch'
                        $attempt['errorMessage'] = "Range 206 suffix mismatch: bytes=$count expected=$ExpectedSuffixLength shaMatch=$($actualSha -eq $ExpectedSuffixSha256)"
                        $final['errorType'] = $attempt['errorType']; $final['errorMessage'] = $attempt['errorMessage']
                        $retryable = $false
                    }
                }
            }
            else {
                $attempt['errorType'] = 'HttpStatus'; $attempt['errorMessage'] = "Range GET returned HTTP $status; body not read."
                $final['errorType'] = $attempt['errorType']; $final['errorMessage'] = $attempt['errorMessage']
                if (Test-T01RetryableStatus -StatusCode $status) { $retryable = $true }
            }
        }
        catch {
            $ei = Get-T01ErrorRecord $_
            $attempt['errorType'] = $ei['errorType']; $attempt['errorMessage'] = $ei['errorMessage']
            $final['errorType'] = $ei['errorType']; $final['errorMessage'] = $ei['errorMessage']
            if ($null -ne $hash) { $attempt['bytesRead'] = $count; $final['bytesRead'] = $count }
            $retryable = $true
        }
        finally {
            if ($hash) { $hash.Dispose() }
            if ($stream) { $stream.Dispose() }
            if ($resp) { $resp.Dispose() }
            if ($req) { $req.Dispose() }
            if ($cts) { $cts.Dispose() }
            Close-T01HttpSession -Session $session
            $sw.Stop()
            $attempt['durationMs'] = $sw.ElapsedMilliseconds
            $attempt['retryable'] = $retryable
            $attempt['attemptOutcome'] = $attemptOutcome
            $attempts.Add($attempt)
        }
        $final['cacheBustNonce'] = $nonce
        if ($final['ok']) { break }
        if ($i -lt $maxAttempts -and $retryable) {
            $delay = Get-T01RetryDelaySeconds -Ctx $Ctx -CompletedAttempt $i -Headers $attempt['headers']
            if ($delay -ge 0) { Start-Sleep -Seconds $delay; continue }
        }
        break
    }
    $totalSw.Stop()
    $last = $attempts[$attempts.Count - 1]
    $lastOutcome = $last['attemptOutcome']
    $step['startedAtUtc'] = $attempts[0]['startedAtUtc']
    $step['durationMs'] = $totalSw.ElapsedMilliseconds
    $step['httpStatus'] = $final['httpStatus']
    $step['bytesActual'] = $final['bytesRead']
    $step['actualSha256'] = $final['sha256']
    $step['shaMatch'] = [bool]$final['shaMatch']
    $step['etag'] = $final['etagResponse']
    $step['contentRange'] = $final['contentRange']
    $step['cacheBustNonce'] = $final['cacheBustNonce']
    $step['retryCount'] = $attempts.Count - 1
    $step['attempts'] = $attempts.ToArray()
    $step['outcome'] = if ($final['ok']) { 'ok' } elseif ($lastOutcome -eq 'unsupported') { 'unsupported' } elseif ($lastOutcome -eq 'unknown') { 'unknown' } else { 'failed' }
    $step['errorType'] = $final['errorType']; $step['errorMessage'] = $final['errorMessage']
    $step['details'] = @{ headers = $last['headers']; range = "bytes=$Offset-"; ifMatch = $PreEtag; url = (Protect-T01Url -Url $CanonicalUrl); target = $Target }
    [void](Add-T01Step -Ctx $Ctx -Step $step)
    $final['durationMs'] = $totalSw.ElapsedMilliseconds
    return $final
}

# ---------------------------------------------------------------------------
# Higher-level operations
# ---------------------------------------------------------------------------

function Get-T01ObjectUri {
    param([hashtable]$Ctx, [string]$RunId, [string]$Name)
    $segments = [string[]]($Ctx['PrefixSegments'] + @($RunId) + @($Name))
    return Join-T01Uri -NormalizedBaseUrl $Ctx['BaseUrl'] -Segments $segments
}

function Get-T01RunUri {
    param([hashtable]$Ctx, [string]$RunId)
    $segments = [string[]]($Ctx['PrefixSegments'] + @($RunId))
    return Join-T01Uri -NormalizedBaseUrl $Ctx['BaseUrl'] -Segments $segments
}

function Save-T01State {
    param([hashtable]$Ctx)
    if ($Ctx['StateFile']) {
        if ($null -eq $Ctx['State']) { throw '内部错误：缺少 state 对象。' }
        Write-T01StateFile -State $Ctx['State'] -Path $Ctx['StateFile']
    }
}

function Sync-T01EvidenceWithState {
    param([hashtable]$Ctx)
    $state = $Ctx['State']
    $state['capabilities'] = Update-T01StateCapabilities -State $state
    $Ctx['Evidence']['summary'] = $state['capabilities']
    $objs = [System.Collections.Generic.List[object]]::new()
    foreach ($o in @($state['objects'])) {
        $objs.Add([ordered]@{ name = $o['name']; objectKey = $o['objectKey']; sizeBytes = [long]$o['sizeBytes']; sha256 = $o['sha256']; localBaselinePath = $o['localBaselinePath']; sparseFileAttribute = $o['sparseFileAttribute']; localBaselineKept = $true })
    }
    $Ctx['Evidence']['objects'] = $objs.ToArray()
    $Ctx['Evidence']['run'] = [ordered]@{ runId = $state['runId']; stateFile = $Ctx['StateFile']; testPrefix = $state['testPrefix']; objectCount = @($state['objects']).Count }
}

function Invoke-T01IdentityProbe {
    param([hashtable]$Ctx, [string]$BaseUrl)
    $opt = Invoke-T01Options -Ctx $Ctx -Url $BaseUrl -Target 'base' -Name 'probe.options' -Phase 'probe'
    $pf = Invoke-T01Propfind -Ctx $Ctx -Url $BaseUrl -Target 'base' -Name 'probe.propfind' -Phase 'probe'
    $realm = $null
    if ($null -ne $opt['headers'] -and $opt['headers'].ContainsKey('WWW-Authenticate')) { $realm = $opt['headers']['WWW-Authenticate']['realm'] }
    $status = 'unknown'
    $detail = ''
    if ($pf['ok'] -and $pf['exists'] -and -not [string]::IsNullOrWhiteSpace([string]$pf['principalHref'])) {
        $status = 'verified'
        $detail = "PROPFIND Depth:0 返回 HTTP 207 且提供 current-user-principal：$($pf['principalHref'])"
    }
    elseif ($pf['httpStatus'] -eq 401 -or $pf['httpStatus'] -eq 403) {
        $status = 'failed'
        $detail = "PROPFIND 返回 HTTP $($pf['httpStatus'])：认证失败或无权限；没有可用的身份证据。"
    }
    elseif ($pf['ok'] -and $pf['exists']) {
        $status = 'unknown'
        $detail = 'PROPFIND 返回 HTTP 207，但未提供 current-user-principal；HTTP 认证通过不等于服务器账号身份可识别。'
    }
    else {
        $status = 'unknown'
        $detail = "身份探测未完成：OPTIONS HTTP $($opt['status'])，PROPFIND HTTP $($pf['httpStatus']) $($pf['errorMessage'])"
    }
    return [ordered]@{ status = $status; detail = $detail; checkedAtUtc = (Get-T01UtcNow); principalHref = $pf['principalHref']; realm = $realm; optionsHttpStatus = $opt['status']; propfindHttpStatus = $pf['httpStatus'] }
}

function Invoke-T01RangeResumeProbe {
    param([hashtable]$Ctx, $State, $Obj, [long]$ProbeLengthBytes = 0)
    $res = [ordered]@{
        status = 'unknown'; detail = ''; checkedAtUtc = (Get-T01UtcNow); objectName = [string]$Obj['name']; offsetBytes = $null; bytes = $null
        expectedSuffixSha256 = $null; actualSuffixSha256 = $null; etag = $null; contentRange = $null; httpStatus = $null; versionSame = $null
    }
    $size = [long]$Obj['sizeBytes']
    $name = [string]$Obj['name']
    $localPath = [string]$Obj['localBaselinePath']
    if ([string]::IsNullOrWhiteSpace($localPath) -or -not [IO.File]::Exists($localPath)) {
        $res['detail'] = '本地基准副本缺失，无法计算后缀期望摘要；未验证下载续传。'
        return $res
    }
    if (([IO.FileInfo]$localPath).Length -ne $size) {
        $res['detail'] = '本地基准副本长度与状态不符，拒绝做续传判定。'
        return $res
    }
    $probeLen = $ProbeLengthBytes
    if ($probeLen -le 0) {
        if ($size -le 2097152) { $probeLen = [long][Math]::Floor($size / 2) } else { $probeLen = [long]1048576 }
    }
    if ($probeLen -lt 1 -or $probeLen -ge $size) {
        $res['detail'] = "Range 探测长度 $probeLen 对 $size 字节对象无效；未验证下载续传。"
        return $res
    }
    $offset = $size - $probeLen
    try { $expectedSuffix = Get-T01FileRangeSha256 -Path $localPath -Offset $offset -Length $probeLen }
    catch {
        $res['detail'] = '本地基准后缀摘要计算失败：' + $_.Exception.Message
        return $res
    }
    $res['offsetBytes'] = $offset; $res['bytes'] = $probeLen; $res['expectedSuffixSha256'] = $expectedSuffix
    $runId = [string]$State['runId']
    $url = Get-T01ObjectUri -Ctx $Ctx -RunId $runId -Name $name
    $target = [string]$Obj['objectKey']
    $pre = Invoke-T01Propfind -Ctx $Ctx -Url (Get-T01CacheBustedUrl -Url $url -Nonce (Get-T01Nonce)) -Target $target -Name 'resume.propfind.before' -Phase 'resume'
    if (-not ($pre['ok'] -and $pre['exists'] -and $pre['length'] -eq $size)) {
        $res['status'] = 'failed'; $res['httpStatus'] = $pre['httpStatus']
        $res['detail'] = "Range 探测前的 PROPFIND 失败或远端长度不一致（HTTP $($pre['httpStatus'])，length=$($pre['length'])）。"
        return $res
    }
    $preEtag = [string]$pre['etag']
    $res['etag'] = $preEtag
    if ([string]::IsNullOrWhiteSpace($preEtag) -or $preEtag -match '^[Ww]/') {
        $res['status'] = 'unknown'; $res['httpStatus'] = $pre['httpStatus']
        $res['detail'] = '远端没有强 ETag（缺失或为弱 ETag），按规范不声称支持下载续传。'
        return $res
    }
    $get = Invoke-T01RangeGet -Ctx $Ctx -CanonicalUrl $url -Target $target -Name 'resume.range-get' -ExpectedSize $size -Offset $offset -ExpectedSuffixLength $probeLen -ExpectedSuffixSha256 $expectedSuffix -PreEtag $preEtag
    $res['httpStatus'] = $get['httpStatus']
    if ($get['ok']) {
        $res['actualSuffixSha256'] = $get['sha256']; $res['contentRange'] = $get['contentRange']
        $post = Invoke-T01Propfind -Ctx $Ctx -Url (Get-T01CacheBustedUrl -Url $url -Nonce (Get-T01Nonce)) -Target $target -Name 'resume.propfind.after' -Phase 'resume'
        if (-not ($post['ok'] -and $post['exists'] -and $post['length'] -eq $size)) {
            $res['status'] = 'unknown'
            $res['detail'] = '206 后缀摘要正确，但探测后的版本核对 PROPFIND 失败，不能确认版本未变。'
            return $res
        }
        $postEtag = [string]$post['etag']
        $same = ($postEtag -ceq $preEtag)
        $res['versionSame'] = $same
        if ($same -and -not ($postEtag -match '^[Ww]/')) {
            $res['status'] = 'verified'
            $res['detail'] = "下载续传实测：强 ETag=$preEtag 前后一致；Range 返回 206，Content-Range=$($get['contentRange'])，末尾 $probeLen 字节 SHA-256 与本地基准一致。"
        }
        else {
            $res['status'] = 'unknown'
            $res['detail'] = '206 后缀摘要正确，但探测前后 ETag 不一致或变弱，不能确认版本未变。'
        }
    }
    elseif ($get['rangeIgnored']) {
        $res['status'] = 'unsupported'
        $res['detail'] = '服务器忽略 Range 并返回 200（未读取完整响应体），不判定支持下载续传。'
    }
    elseif ($get['rangeUnsupported']) {
        $res['status'] = 'unsupported'
        $res['detail'] = "服务器对 Range 返回 HTTP $($get['httpStatus'])（不支持/无法满足），不声称支持下载续传。"
    }
    elseif ($get['preconditionFailed']) {
        $res['status'] = 'unknown'
        $res['detail'] = 'Range GET 返回 412 If-Match 前置条件失败，远端版本在探测中变化。'
    }
    else {
        $res['status'] = 'failed'
        $res['detail'] = "Range 续传探测失败：$($get['errorType']) $($get['errorMessage'])"
    }
    return $res
}

function Invoke-T01WriteMode {
    param([hashtable]$Ctx, $State, [string]$ObjectName, [long]$SizeBytes, [bool]$IsFull, [bool]$SkipResumeProbeLocal)
    $runId = [string]$State['runId']
    $prefixUrl = Join-T01Uri -NormalizedBaseUrl $Ctx['BaseUrl'] -Segments $Ctx['PrefixSegments']
    $pf = Invoke-T01Propfind -Ctx $Ctx -Url $prefixUrl -Target ('prefix:' + $Ctx['Prefix']) -Name 'prefix.propfind' -Phase 'probe'
    if (-not ($pf['ok'] -and $pf['exists'])) {
        throw [IO.IOException]::new("测试前缀无法以 Depth:0 PROPFIND 读取（HTTP $($pf['httpStatus'])）。请先在 OpenList 中人工创建该专用前缀；本工具不会创建前缀或祖先目录，也未执行写入。")
    }
    if (-not $pf['isCollection']) {
        throw [IO.IOException]::new('测试前缀不是 WebDAV 集合（resourcetype 不含 collection）；未执行写入。')
    }
    $identity = Invoke-T01IdentityProbe -Ctx $Ctx -BaseUrl $Ctx['BaseUrl']
    $State['identityProbe'] = $identity
    Sync-T01EvidenceWithState -Ctx $Ctx
    Save-T01State -Ctx $Ctx

    $runUrl = Get-T01RunUri -Ctx $Ctx -RunId $runId
    $runDirReady = ($State['runDirCreated'] -eq $true)
    if ($runDirReady) {
        # Same StateFile, same runId: a previous Small/Full already created the
        # dedicated run directory. Verify it is still there and never delete or
        # rename it; just add the new object inside it.
        $rp = Invoke-T01Propfind -Ctx $Ctx -Url $runUrl -Target ('run:' + $runId) -Name 'write.rundir-check' -Phase 'probe'
        if (-not ($rp['ok'] -and $rp['exists'] -and $rp['isCollection'])) {
            throw [IO.IOException]::new("State 标记 runId 目录已创建，但重新 PROPFIND 未确认它是集合（HTTP $($rp['httpStatus'])）。未写入；不会删除或改名已有远端路径。")
        }
        $Ctx['Evidence']['notes'].Add('runId 目录已由同一 StateFile 先前创建；本次跳过 MKCOL，仅在其中新增对象。')
    }
    else {
        $mk = Invoke-T01Mkcol -Ctx $Ctx -Url $runUrl -WarmUrl $prefixUrl -Target ('run:' + $runId) -Name 'write.mkcol'
        if (-not $mk['ok']) {
            # The server may have created the directory even though the response
            # was lost or timed out. Resolve with a read-only query, never re-send MKCOL.
            $rq = Invoke-T01Propfind -Ctx $Ctx -Url $runUrl -Target ('run:' + $runId) -Name 'write.mkcol-recheck' -Phase 'write'
            if ($rq['ok'] -and $rq['exists'] -and $rq['isCollection']) {
                $Ctx['Evidence']['notes'].Add("MKCOL 返回 $($mk['httpStatus']) 但只读查询确认 runId 集合已存在；按已创建继续，未重发 MKCOL。")
            }
            else {
                Sync-T01EvidenceWithState -Ctx $Ctx
                Save-T01State -Ctx $Ctx
                throw [IO.IOException]::new("MKCOL 未成功（HTTP $($mk['httpStatus']): $($mk['errorType']) $($mk['errorMessage'])），只读查询也未确认 runId 集合。未上传对象；写操作不自动重试。")
            }
        }
        $State['runDirCreated'] = $true
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
    }

    $baseDir = if ($IsFull) { $Ctx['BenchmarkDir'] } else { $Ctx['WorkDir'] }
    $localDir = Join-Path $baseDir $runId
    [void][IO.Directory]::CreateDirectory($localDir)
    $localPath = Join-Path $localDir $ObjectName
    if ([IO.File]::Exists($localPath)) {
        $stem = [IO.Path]::GetFileNameWithoutExtension($ObjectName)
        $ext = [IO.Path]::GetExtension($ObjectName)
        $localPath = Join-Path $localDir ($stem + '-' + (Get-T01Nonce) + $ext)
    }
    $genStep = New-T01Step -Ctx $Ctx -Phase 'local' -Operation 'GENERATE' -Name 'local.generate' -Target $localPath -Method 'LOCAL'
    $genStep['expectedBytes'] = $SizeBytes
    $genSw = [Diagnostics.Stopwatch]::StartNew()
    try {
        $gen = New-T01DeterministicFile -Path $localPath -SizeBytes $SizeBytes -Seed $Ctx['Seed'] -ChunkBytes 1048576 -ProgressLabel ('生成 ' + $ObjectName)
        $genSw.Stop()
        $genStep['bytesActual'] = [long]$gen['diskLength']
        $genStep['expectedSha256'] = [string]$gen['sha256']; $genStep['actualSha256'] = [string]$gen['sha256']; $genStep['shaMatch'] = $true
        $genStep['outcome'] = 'ok'; $genStep['durationMs'] = $genSw.ElapsedMilliseconds
        $genStep['details'] = @{ sparseFileAttribute = $gen['sparseFileAttribute']; nonSparse = $gen['nonSparse']; chunkBytes = $gen['chunkBytes']; seed = $gen['seed']; writeDurationMs = $gen['writeDurationMs']; hashDurationMs = $gen['hashDurationMs']; sha256DuringWrite = $gen['sha256DuringWrite']; sha256FromDisk = $gen['sha256FromDisk']; localBaselineKept = $true }
        [void](Add-T01Step -Ctx $Ctx -Step $genStep)
    }
    catch {
        $genSw.Stop()
        $ei = Get-T01ErrorRecord $_
        $genStep['outcome'] = 'failed'; $genStep['durationMs'] = $genSw.ElapsedMilliseconds
        $genStep['errorType'] = $ei['errorType']; $genStep['errorMessage'] = $ei['errorMessage']
        [void](Add-T01Step -Ctx $Ctx -Step $genStep)
        throw
    }

    $obj = [ordered]@{
        name = $ObjectName; objectKey = ([string]$State['testPrefix'] + '/' + $runId + '/' + $ObjectName)
        sizeBytes = [long]$SizeBytes; sha256 = [string]$gen['sha256']; seed = [string]$Ctx['Seed']
        localBaselinePath = $localPath; localBaselineKept = $true
        sparseFileAttribute = [bool]$gen['sparseFileAttribute']; nonSparse = [bool]$gen['nonSparse']
        generatedAtUtc = [string]$gen['generatedAtUtc']; createdAtUtc = (Get-T01UtcNow)
        upload = [ordered]@{
            status = 'pending'; httpStatus = $null; startedAtUtc = (Get-T01UtcNow); finishedAtUtc = $null; durationMs = $null
            bytesFromLocal = 0; watchdogTimedOut = $false; errorType = $null; errorMessage = $null
            processId = $PID; processStartedAtUtc = (Get-T01ProcessStartTimeUtc); bootTimeApproxUtc = (Get-T01BootTimeApproxUtc)
            etag = $null; postFailureQuery = $null; authWarmupStatus = $null; confirmedByReadbackAfterPutError = $false
        }
        readback = [ordered]@{ status = 'not-run'; checkedAtUtc = $null; httpStatus = $null; bytesRead = $null; sha256 = $null; shaMatch = $false; etag = $null; durationMs = $null; freshSession = $true; noCache = $true; cacheBustNonce = $null }
        rechecks = @()
    }
    $objList = [System.Collections.Generic.List[object]]::new()
    foreach ($o in @($State['objects'])) { $objList.Add($o) }
    $objList.Add($obj)
    $State['objects'] = $objList.ToArray()
    Sync-T01EvidenceWithState -Ctx $Ctx
    Save-T01State -Ctx $Ctx

    $objUrl = Get-T01ObjectUri -Ctx $Ctx -RunId $runId -Name $ObjectName
    $put = Invoke-T01PutFile -Ctx $Ctx -Url $objUrl -WarmUrl $runUrl -LocalPath $localPath -ExpectedBytes $SizeBytes -ExpectedSha256 ([string]$gen['sha256']) -Target ([string]$obj['objectKey']) -Name 'write.put'
    $upload = $obj['upload']
    $upload['httpStatus'] = $put['httpStatus']; $upload['status'] = if ($put['ok']) { 'uploaded' } else { 'failed' }
    $upload['finishedAtUtc'] = Get-T01UtcNow; $upload['durationMs'] = $put['durationMs']; $upload['bytesFromLocal'] = $put['bytesFromLocal']
    $upload['watchdogTimedOut'] = $put['watchdogTimedOut']; $upload['errorType'] = $put['errorType']; $upload['errorMessage'] = $put['errorMessage']
    $upload['authWarmupStatus'] = $put['authWarmupStatus']; $upload['etag'] = $put['etag']; $upload['startedAtUtc'] = $put['startedAtUtc']
    Sync-T01EvidenceWithState -Ctx $Ctx
    Save-T01State -Ctx $Ctx
    $putOk = [bool]$put['ok']
    if (-not $putOk) {
        $qNonce = Get-T01Nonce
        $q = Invoke-T01Propfind -Ctx $Ctx -Url (Get-T01CacheBustedUrl -Url $objUrl -Nonce $qNonce) -Target ([string]$obj['objectKey']) -Name 'write.put-recheck' -Phase 'write'
        $upload['postFailureQuery'] = [ordered]@{ checkedAtUtc = (Get-T01UtcNow); httpStatus = $q['httpStatus']; exists = $q['exists']; length = $q['length']; etag = $q['etag']; isCollection = $q['isCollection'] }
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
        if (-not ($q['ok'] -and $q['exists'] -and $q['length'] -eq $SizeBytes -and $put['requestSent'])) {
            throw [IO.IOException]::new("PUT 失败且只读查询未能确认远端对象完整（PUT HTTP $($put['httpStatus']); query HTTP $($q['httpStatus']) exists=$($q['exists']) length=$($q['length'])）。未重发 PUT；可在新进程执行 -Mode Recheck。")
        }
    }

    $vNonce = Get-T01Nonce
    $vp = Invoke-T01Propfind -Ctx $Ctx -Url (Get-T01CacheBustedUrl -Url $objUrl -Nonce $vNonce) -Target ([string]$obj['objectKey']) -Name 'verify.propfind' -Phase 'readback'
    if (-not ($vp['ok'] -and $vp['exists'] -and $vp['length'] -eq $SizeBytes)) {
        $obj['readback']['status'] = 'failed'; $obj['readback']['checkedAtUtc'] = Get-T01UtcNow; $obj['readback']['httpStatus'] = $vp['httpStatus']
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
        throw [IO.IOException]::new("回读 PROPFIND 未确认对象存在且长度一致（HTTP $($vp['httpStatus']), length=$($vp['length']), expected=$SizeBytes）。")
    }
    $obj['readback']['etag'] = $vp['etag']
    $get = Invoke-T01FullGet -Ctx $Ctx -CanonicalUrl $objUrl -Target ([string]$obj['objectKey']) -Name 'verify.get' -ExpectedBytes $SizeBytes -ExpectedSha256 ([string]$gen['sha256']) -Phase 'readback'
    $rb = $obj['readback']
    $rb['checkedAtUtc'] = Get-T01UtcNow; $rb['httpStatus'] = $get['httpStatus']; $rb['bytesRead'] = $get['bytesRead']; $rb['sha256'] = $get['sha256']; $rb['shaMatch'] = [bool]$get['shaMatch']; $rb['durationMs'] = $get['durationMs']; $rb['cacheBustNonce'] = $get['cacheBustNonce']
    if ($get['ok']) {
        $rb['status'] = 'verified'; $rb['etag'] = $vp['etag']
        if ($putOk) { $upload['status'] = 'uploaded' }
        else { $upload['status'] = 'confirmed-after-query'; $upload['confirmedByReadbackAfterPutError'] = $true }
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
    }
    else {
        $rb['status'] = 'failed'
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
        throw [IO.IOException]::new("回读失败：完整 GET 长度/SHA-256 与本地基准不一致或未完成（HTTP $($get['httpStatus']), bytes=$($get['bytesRead']), err=$($get['errorType']))。未标记为可释放。")
    }
    if (-not $SkipResumeProbeLocal) {
        try {
            $dr = Invoke-T01RangeResumeProbe -Ctx $Ctx -State $State -Obj $obj -ProbeLengthBytes ([long]$Ctx['RangeProbeLengthBytes'])
            $State['downloadResumeProbe'] = $dr
        }
        catch {
            $ei = Get-T01ErrorRecord $_
            $State['downloadResumeProbe'] = [ordered]@{ status = 'unknown'; detail = ('Range 续传探测异常（不影响此前读写结论）：' + $ei['errorType'] + ' ' + $ei['errorMessage']); checkedAtUtc = (Get-T01UtcNow); objectName = $ObjectName }
            $Ctx['Evidence']['notes'].Add(('Range 续传探测异常（未默认支持）：' + $ei['errorMessage']))
        }
        Sync-T01EvidenceWithState -Ctx $Ctx
        Save-T01State -Ctx $Ctx
    }
}

function Invoke-T01Recheck {
    param([hashtable]$Ctx, $State, [string]$ObjectName)
    $all = @($State['objects'])
    $targets = @($all)
    if (-not [string]::IsNullOrWhiteSpace($ObjectName)) {
        $targets = @($all | Where-Object { $_['name'] -eq $ObjectName })
        if ($targets.Count -eq 0) { throw [ArgumentException]::new("State 中没有名为 $ObjectName 的对象。") }
    }
    if ($targets.Count -eq 0) { throw [ArgumentException]::new('State 中没有可复核的对象。') }
    $procStart = Get-T01ProcessStartTimeUtc
    $bootNow = Get-T01BootTimeApproxUtc
    $allOk = $true
    $runId = [string]$State['runId']
    foreach ($obj in $targets) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $name = [string]$obj['name']; $key = [string]$obj['objectKey']; $size = [long]$obj['sizeBytes']; $expSha = [string]$obj['sha256']
        $url = Get-T01ObjectUri -Ctx $Ctx -RunId $runId -Name $name
        $meta = Invoke-T01Propfind -Ctx $Ctx -Url (Get-T01CacheBustedUrl -Url $url -Nonce (Get-T01Nonce)) -Target $key -Name 'recheck.propfind' -Phase 'recheck'
        $metaOk = [bool]($meta['ok'] -and $meta['exists'] -and $meta['length'] -eq $size)
        $get = $null
        if ($metaOk) {
            $get = Invoke-T01FullGet -Ctx $Ctx -CanonicalUrl $url -Target $key -Name 'recheck.get' -ExpectedBytes $size -ExpectedSha256 $expSha -Phase 'recheck'
        }
        $ok = [bool]($metaOk -and $null -ne $get -and $get['ok'])
        $sw.Stop()
        $upload = $obj['upload']
        $newProcess = ([int]$upload['processId'] -ne $PID) -or ([string]$upload['processStartedAtUtc'] -ne [string]$procStart)
        $bootChanged = Test-T01BootTimeChanged -Old ([string]$upload['bootTimeApproxUtc']) -New ([string]$bootNow)
        $getBytes = $null; $getSha = $null; $getMatch = $null; $getStatus = $null; $getErr = $null; $getErrMsg = $null
        if ($null -ne $get) {
            $getBytes = $get['bytesRead']; $getSha = $get['sha256']; $getMatch = [bool]$get['shaMatch']; $getStatus = $get['httpStatus']; $getErr = $get['errorType']; $getErrMsg = $get['errorMessage']
        }
        $errType = $null; $errMsg = $null
        if (-not $metaOk) { $errType = 'MetadataMismatch'; $errMsg = "PROPFIND failed/mismatch: HTTP $($meta['httpStatus']), exists=$($meta['exists']), length=$($meta['length']), expected=$size" }
        elseif ($null -ne $get -and -not $get['ok']) { $errType = $getErr; $errMsg = $getErrMsg }
        $rec = [ordered]@{
            checkedAtUtc = Get-T01UtcNow; ok = $ok; newProcess = $newProcess; sameBoot = (-not $bootChanged); bootChanged = $bootChanged
            metaOk = $metaOk; metaHttpStatus = $meta['httpStatus']; remoteLength = $meta['length']; expectedBytes = $size
            etagBefore = $meta['etag']; bytesRead = $getBytes; sha256 = $getSha; shaMatch = $getMatch; getHttpStatus = $getStatus; getErrorType = $getErr; getErrorMessage = $getErrMsg
            durationMs = $sw.ElapsedMilliseconds; processId = $PID; processStartedAtUtc = $procStart; bootTimeApproxUtc = $bootNow
            errorType = $errType; errorMessage = $errMsg
        }
        $rlist = [System.Collections.Generic.List[object]]::new()
        foreach ($r in @($obj['rechecks'])) { $rlist.Add($r) }
        $rlist.Add($rec)
        $obj['rechecks'] = $rlist.ToArray()
        if (-not $ok) { $allOk = $false }
    }
    Sync-T01EvidenceWithState -Ctx $Ctx
    Save-T01State -Ctx $Ctx
    return $allOk
}

# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------

$totalSw = [Diagnostics.Stopwatch]::StartNew()
$exitCode = 0
$evidenceDirResolved = $null
$evidenceFiles = $null
$state = $null
$ctx = $null
$utcStarted = Get-T01UtcNow
$evidence = [ordered]@{
    schemaVersion = 't01.evidence/1'
    toolVersion = $script:T01Version
    label = [string]$Label
    mockServerDetected = $false
    invocation = [ordered]@{
        mode = $Mode; label = [string]$Label; startedAtUtc = $utcStarted; finishedAtUtc = $null; durationMs = $null
        processId = $PID; processStartedAtUtc = (Get-T01ProcessStartTimeUtc); bootTimeApproxUtc = (Get-T01BootTimeApproxUtc)
        powershellVersion = $PSVersionTable.PSVersion.ToString(); os = [Environment]::OSVersion.VersionString
        allowWrite = [bool]$AllowWrite; writeRequested = (($Mode -eq 'Small' -or $Mode -eq 'Full') -and [bool]$AllowWrite)
        writePerformed = $false; retriesEnabled = (-not [bool]$NoRetry)
        connectTimeoutSeconds = $ConnectTimeoutSeconds; idleTimeoutSeconds = $IdleTimeoutSeconds
    }
    parameters = [ordered]@{ mode = $Mode; allowWrite = [bool]$AllowWrite; fullSizeBytes = $script:T01FullSizeBytes; smallSizeBytes = $SmallSizeBytes; rangeProbeLengthBytes = $RangeProbeLengthBytes; seed = [string]$Seed; connectTimeoutSeconds = $ConnectTimeoutSeconds; idleTimeoutSeconds = $IdleTimeoutSeconds; retriesEnabled = (-not [bool]$NoRetry); passwordSource = $PasswordSource }
    auth = [ordered]@{ anonymous = $null; source = $PasswordSource; usernameFingerprint = $null; usernameRecorded = $false; passwordRecorded = $false }
    run = [ordered]@{}
    summary = [ordered]@{}
    steps = [System.Collections.Generic.List[object]]::new()
    objects = @()
    errors = [System.Collections.Generic.List[object]]::new()
    notes = [System.Collections.Generic.List[string]]::new()
    artifacts = [ordered]@{}
}

try {
    $dataRootResolved = if ([string]::IsNullOrWhiteSpace($DataRoot)) { $script:T01DataRoot } else { [IO.Path]::GetFullPath($DataRoot) }
    $evidenceDirResolved = Resolve-T01ContainedPath -Path $EvidenceDir -DefaultRelative 'evidence' -Root $dataRootResolved
    $workDirResolved = Resolve-T01ContainedPath -Path $WorkDir -DefaultRelative 'work' -Root $dataRootResolved
    $benchmarkDirResolved = Resolve-T01ContainedPath -Path $BenchmarkDir -DefaultRelative 'benchmarks' -Root $dataRootResolved
    $statePathResolved = Resolve-T01ContainedPath -Path $StateFile -DefaultRelative 'state\t01-state.json' -Root $dataRootResolved

    if (($Mode -eq 'Small' -or $Mode -eq 'Full') -and -not [bool]$AllowWrite) {
        throw [System.ArgumentException]::new("Mode '$Mode' 会创建远端 runId 目录并上传数据；必须显式传入 -AllowWrite。本次未发出任何网络请求。")
    }
    if ($SmallSizeBytes % 16 -ne 0) { throw [System.ArgumentException]::new('SmallSizeBytes 必须是 16 的倍数。') }
    if ($RangeProbeLengthBytes -lt 0) { throw [System.ArgumentException]::new('RangeProbeLengthBytes 不能为负。') }

    $normalizedBase = $null; $prefix = $null; $prefixSegments = $null
    $plannedName = ''; $plannedSize = [long]0
    $stateful = ($Mode -eq 'Recheck' -or $Mode -eq 'SmallResume')
    if ($stateful) {
        if (-not [IO.File]::Exists($statePathResolved)) { throw [IO.FileNotFoundException]::new("缺少状态文件：$statePathResolved") }
        $state = Read-T01StateFile -Path $statePathResolved
        $normalizedBase = [string]$state['baseUrl']; $prefix = [string]$state['testPrefix']; $prefixSegments = Split-T01TestPrefix -TestPrefix $prefix
        if (-not [string]::IsNullOrWhiteSpace($BaseUrl)) {
            $givenBase = Resolve-T01BaseUrl -BaseUrl $BaseUrl
            if ($givenBase -ne $normalizedBase) { throw [System.ArgumentException]::new("StateFile 属于另一个 BaseUrl（$normalizedBase）；请使用匹配的 -StateFile 或换新的状态文件。") }
        }
        if (-not [string]::IsNullOrWhiteSpace($TestPrefix)) {
            [void](Split-T01TestPrefix -TestPrefix $TestPrefix)
            if ($TestPrefix -cne $prefix) { throw [System.ArgumentException]::new("StateFile 属于另一个 TestPrefix（$prefix）；请使用匹配的 -StateFile。") }
        }
    }
    else {
        $normalizedBase = Resolve-T01BaseUrl -BaseUrl $BaseUrl
        if ($Mode -eq 'Probe') {
            if (-not [string]::IsNullOrWhiteSpace($TestPrefix)) {
                $prefixSegments = Split-T01TestPrefix -TestPrefix $TestPrefix
                $prefix = Join-T01TestPrefix -Segments $prefixSegments
            }
        }
        else {
            $prefixSegments = Split-T01TestPrefix -TestPrefix $TestPrefix
            $prefix = Join-T01TestPrefix -Segments $prefixSegments
            if ([IO.File]::Exists($statePathResolved)) {
                $state = Read-T01StateFile -Path $statePathResolved
                if ([string]$state['baseUrl'] -ne $normalizedBase) { throw [System.ArgumentException]::new("StateFile 属于另一个 BaseUrl（$($state['baseUrl'])）；请使用新的 -StateFile 路径重新开始。") }
                if ([string]$state['testPrefix'] -cne $prefix) { throw [System.ArgumentException]::new("StateFile 属于另一个 TestPrefix（$($state['testPrefix'])）；请使用新的 -StateFile 路径重新开始。") }
            }
            else {
                $state = [ordered]@{
                    schemaVersion = 't01.state/1'; toolVersion = $script:T01Version; runId = (Get-T01RunId); createdAtUtc = (Get-T01UtcNow)
                    baseUrl = $normalizedBase; testPrefix = $prefix; label = [string]$Label; objects = @(); runDirCreated = $false
                    identityProbe = $null; downloadResumeProbe = $null; capabilities = [ordered]@{}; lastUpdatedAtUtc = $null
                }
            }
            if ($Mode -eq 'Small') { $plannedName = "small-$SmallSizeBytes.bin"; $plannedSize = [long]$SmallSizeBytes }
            else { $plannedName = "full-$($script:T01FullSizeBytes).bin"; $plannedSize = [long]$script:T01FullSizeBytes }
            if (@($state['objects'] | Where-Object { $_['name'] -eq $plannedName }).Count -gt 0) {
                throw [System.ArgumentException]::new("该 StateFile 已记录对象 '$plannedName'。为防止覆盖已有远端对象，本次未写入；若要重新验证请使用新的 -StateFile 路径。")
            }
        }
    }

    if ($Mode -eq 'Full') {
        $free = Get-T01FreeBytes -Path $benchmarkDirResolved
        $minimum = [long]($script:T01FullSizeBytes + 536870912)
        if ($free -lt $minimum) {
            throw [IO.IOException]::new("数据根所在磁盘可用空间不足：Full 需要生成并保留 2147483648 字节本地基准副本，另需 512 MiB 余量；当前可用 $free 字节。未发生网络写入。")
        }
        $evidence['notes'].Add("Full 将实际生成精确 2147483648 字节非稀疏本地基准副本到 $benchmarkDirResolved\$($state['runId'])；上传后完整回读；副本不自动删除。可用空间 $free 字节。")
    }

    $evidence['parameters'] = [ordered]@{
        mode = $Mode; baseUrl = $normalizedBase; testPrefix = $prefix
        dataRoot = $dataRootResolved
        stateFile = if ($Mode -eq 'Probe') { $null } else { $statePathResolved }
        evidenceDir = $evidenceDirResolved; workDir = $workDirResolved; benchmarkDir = $benchmarkDirResolved
        allowWrite = [bool]$AllowWrite; smallSizeBytes = $SmallSizeBytes; fullSizeBytes = $script:T01FullSizeBytes
        rangeProbeLengthBytes = $RangeProbeLengthBytes; seed = [string]$Seed
        connectTimeoutSeconds = $ConnectTimeoutSeconds; idleTimeoutSeconds = $IdleTimeoutSeconds; retriesEnabled = (-not [bool]$NoRetry)
        passwordSource = $PasswordSource; objectName = $(if ([string]::IsNullOrWhiteSpace($ObjectName)) { $null } else { $ObjectName })
    }

    $netCred = $null; $anonymous = $false; $usernameFingerprint = $null
    if ($PasswordSource -eq 'Anonymous') {
        $anonymous = $true
        if (-not [string]::IsNullOrWhiteSpace($Username)) { throw [System.ArgumentException]::new('使用 -PasswordSource Anonymous 时不要同时提供 -Username。') }
    }
    else {
        if ([string]::IsNullOrWhiteSpace($Username)) {
            if ($PasswordSource -eq 'Env' -or $PasswordSource -eq 'ProtectedEnv') {
                $Username = [Environment]::GetEnvironmentVariable('GAMEHUB_T01_USERNAME', 'Process')
            }
            if ([string]::IsNullOrWhiteSpace($Username)) { $Username = Read-Host -Prompt 'WebDAV 用户名' }
        }
        if ([string]::IsNullOrWhiteSpace($Username)) { throw [System.ArgumentException]::new('WebDAV 用户名为空。') }
        $secure = $null
        if ($PasswordSource -eq 'Prompt') {
            $secure = Read-Host -AsSecureString -Prompt 'WebDAV 密码（不回显，仅用于本次内存认证）'
        }
        elseif ($PasswordSource -eq 'Env') {
            $plain = [Environment]::GetEnvironmentVariable($PasswordEnvVar, 'Process')
            if ([string]::IsNullOrEmpty($plain)) { throw [System.ArgumentException]::new("进程环境变量 $PasswordEnvVar 为空或不存在。") }
            $secure = ConvertTo-SecureString -String $plain -AsPlainText -Force
            $plain = $null
        }
        elseif ($PasswordSource -eq 'ProtectedEnv') {
            $blob = [Environment]::GetEnvironmentVariable($ProtectedPasswordEnvVar, 'Process')
            if ([string]::IsNullOrEmpty($blob)) { throw [System.ArgumentException]::new("进程环境变量 $ProtectedPasswordEnvVar 为空或不存在。") }
            try { $secure = ConvertTo-SecureString -String $blob }
            catch { throw [System.ArgumentException]::new('受保护密码环境变量无法用当前 Windows 用户解密。') }
        }
        $netCred = [System.Net.NetworkCredential]::new($Username, $secure)
        $usernameFingerprint = (Get-T01HexSha256Text -Text ('GameHub-T01-username|' + $Username)).Substring(0, 16)
        $Username = $null
    }
    $evidence['auth'] = [ordered]@{ anonymous = $anonymous; source = $PasswordSource; usernameFingerprint = $usernameFingerprint; usernameRecorded = $false; passwordRecorded = $false }

    $ctx = @{
        Evidence = $evidence; State = $state; StateFile = $(if ($Mode -eq 'Probe') { $null } else { $statePathResolved })
        NetCredential = $netCred; BaseUrl = $normalizedBase; Prefix = $prefix; PrefixSegments = $prefixSegments
        WorkDir = $workDirResolved; BenchmarkDir = $benchmarkDirResolved; RangeProbeLengthBytes = [long]$RangeProbeLengthBytes
        Seed = [string]$Seed; AllowUntrusted = [bool]$AllowUntrustedLoopbackCertificate
        ConnectTimeoutSeconds = [int]$ConnectTimeoutSeconds; IdleTimeoutSeconds = [int]$IdleTimeoutSeconds
        HeaderWaitTimeoutSeconds = [double]($ConnectTimeoutSeconds + $IdleTimeoutSeconds)
        MaxReadAttempts = $(if ($NoRetry) { 1 } else { 3 })
    }

    switch ($Mode) {
        'Probe' {
            $identity = Invoke-T01IdentityProbe -Ctx $ctx -BaseUrl $normalizedBase
            $summary = [ordered]@{
                identity = [ordered]@{ status = $identity['status']; detail = $identity['detail'] }
                readWrite = [ordered]@{ status = 'unknown'; detail = 'Probe 为只读模式，未执行 MKCOL/PUT，不测量读写。' }
                readbackTrusted = [ordered]@{ status = 'unknown'; detail = 'Probe 未执行完整回读，不测量回读可信。' }
                restartReconnect = [ordered]@{ status = 'unknown'; detail = 'Probe 不使用状态文件，不测量重启重连。' }
                uploadResume = [ordered]@{ status = 'unknown'; detail = '未执行可续传上传实测。' }
                downloadResume = [ordered]@{ status = 'unknown'; detail = 'Probe 未执行 Range 续传实测。' }
            }
            $probeFailure = $null
            if ($identity['status'] -eq 'failed') {
                $probeFailure = "身份探测失败：PROPFIND 返回 HTTP $($identity['propfindHttpStatus'])（认证失败或无权限）。"
            }
            elseif ($null -eq $identity['propfindHttpStatus'] -or [int]$identity['propfindHttpStatus'] -lt 200 -or [int]$identity['propfindHttpStatus'] -ge 300) {
                $probeFailure = "Probe 未取得可用的 PROPFIND 响应（HTTP $($identity['propfindHttpStatus'])）。"
            }
            if ($null -ne $prefixSegments) {
                $prefixUrl = Join-T01Uri -NormalizedBaseUrl $normalizedBase -Segments $prefixSegments
                $pfx = Invoke-T01Propfind -Ctx $ctx -Url $prefixUrl -Target ('prefix:' + $prefix) -Name 'probe.prefix' -Phase 'probe'
                $summary['readWrite']['detail'] = "Probe 为只读模式，未执行 MKCOL/PUT；前缀读取结果：HTTP $($pfx['httpStatus'])，存在=$($pfx['exists'])，集合=$($pfx['isCollection'])。"
                $evidence['notes'].Add("Probe 前缀探测：exists=$($pfx['exists']) collection=$($pfx['isCollection']) http=$($pfx['httpStatus'])")
                if (-not ($pfx['ok'] -and $pfx['exists'])) {
                    if (-not $probeFailure) { $probeFailure = "Probe 无法以 Depth:0 PROPFIND 读取测试前缀（HTTP $($pfx['httpStatus'])）。请先在 OpenList 中人工创建该专用前缀；本工具不会创建前缀。"; }
                }
                elseif (-not $pfx['isCollection']) {
                    if (-not $probeFailure) { $probeFailure = 'Probe 发现测试前缀不是 WebDAV 集合（resourcetype 不含 collection）。'; }
                }
            }
            $evidence['summary'] = $summary
            if ($probeFailure) { throw [IO.IOException]::new($probeFailure) }
        }
        'Small' {
            Invoke-T01WriteMode -Ctx $ctx -State $state -ObjectName $plannedName -SizeBytes ([long]$SmallSizeBytes) -IsFull $false -SkipResumeProbeLocal ([bool]$SkipResumeProbe)
        }
        'Full' {
            Invoke-T01WriteMode -Ctx $ctx -State $state -ObjectName $plannedName -SizeBytes ([long]$script:T01FullSizeBytes) -IsFull $true -SkipResumeProbeLocal ([bool]$SkipResumeProbe)
        }
        'Recheck' {
            $ok = Invoke-T01Recheck -Ctx $ctx -State $state -ObjectName $ObjectName
            if (-not $ok) { throw [IO.IOException]::new('Recheck 未通过：至少一个对象的元数据或完整 SHA-256 复核不一致，详见证据。') }
        }
        'SmallResume' {
            $all = @($state['objects'])
            $obj = $null
            if (-not [string]::IsNullOrWhiteSpace($ObjectName)) {
                $matched = @($all | Where-Object { $_['name'] -eq $ObjectName })
                if ($matched.Count -eq 0) { throw [System.ArgumentException]::new("State 中没有名为 $ObjectName 的对象。") }
                $obj = $matched[0]
            }
            else {
                $small = @($all | Where-Object { $_['name'] -like 'small-*' })
                if ($small.Count -gt 0) { $obj = $small[-1] }
                elseif ($all.Count -gt 0) { $obj = $all[-1] }
                else { throw [System.ArgumentException]::new('State 中没有可探测的对象。') }
            }
            $dr = Invoke-T01RangeResumeProbe -Ctx $ctx -State $state -Obj $obj -ProbeLengthBytes ([long]$RangeProbeLengthBytes)
            $state['downloadResumeProbe'] = $dr
            Sync-T01EvidenceWithState -Ctx $ctx
            Save-T01State -Ctx $ctx
            if ($dr['status'] -eq 'failed') { throw [IO.IOException]::new("Range 续传探测失败：$($dr['detail'])") }
        }
    }
}
catch {
    $rec = Get-T01ErrorRecord $_
    $evidence['errors'].Add([ordered]@{ atUtc = (Get-T01UtcNow); errorType = $rec['errorType']; errorMessage = $rec['errorMessage'] })
    if ($exitCode -eq 0) {
        $ex = $_.Exception
        if ($ex -is [System.ArgumentException] -or $ex -is [System.IO.InvalidDataException] -or $ex -is [System.IO.FileNotFoundException]) { $exitCode = 2 }
        else { $exitCode = 1 }
    }
}
finally {
    try {
        $totalSw.Stop()
        $evidence['invocation']['finishedAtUtc'] = Get-T01UtcNow
        $evidence['invocation']['durationMs'] = $totalSw.ElapsedMilliseconds
        $evidence['notes'].Add('所有远端写入仅发生在 -TestPrefix 下本次新建的 runId 目录；工具不删除任何远端或本地测试对象。')
        if ($null -ne $state -and $Mode -ne 'Probe') {
            try {
                $state['capabilities'] = Update-T01StateCapabilities -State $state
                $evidence['summary'] = $state['capabilities']
            }
            catch { }
        }
        $capKeys = @('identity', 'readWrite', 'readbackTrusted', 'restartReconnect', 'uploadResume', 'downloadResume')
        foreach ($k in $capKeys) {
            if (-not $evidence['summary'].Contains($k) -or $null -eq $evidence['summary'][$k]) {
                $evidence['summary'][$k] = [ordered]@{ status = 'unknown'; detail = '本次调用未完成该能力测量。' }
            }
        }
        if ($evidenceDirResolved) {
            $stamp = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfffZ', [Globalization.CultureInfo]::InvariantCulture)
            $rid = if ($null -ne $state) { [string]$state['runId'] } else { 'norun' }
            $baseName = "$stamp-$($Mode.ToLowerInvariant())-$rid"
            try {
                $evidenceFiles = Write-T01EvidenceFiles -Evidence $evidence -EvidenceDir $evidenceDirResolved -BaseName $baseName
            }
            catch {
                $ei = Get-T01ErrorRecord $_
                Write-Host ('证据写入失败：' + $ei['errorMessage'])
                if ($exitCode -eq 0) { $exitCode = 1 }
            }
        }
    }
    catch {
        Write-Host ('最终化异常：' + $_.Exception.Message)
        if ($exitCode -eq 0) { $exitCode = 1 }
    }
    $labels = [ordered]@{ identity = '身份可识别'; readWrite = '读写'; readbackTrusted = '回读可信'; restartReconnect = '重启重连'; uploadResume = '上传续传'; downloadResume = '下载续传' }
    $statusText = @{ verified = '已实测通过'; unknown = '未知'; unsupported = '不支持/未证实'; failed = '失败' }
    Write-Host ''
    Write-Host ("GameHub T01 [{0}] label={1}" -f $Mode, $Label)
    foreach ($k in $labels.Keys) {
        $item = $evidence['summary'][$k]
        $st = [string]$item['status']
        if ($statusText.ContainsKey($st)) { $st = $statusText[$st] }
        Write-Host ("  {0}：{1} — {2}" -f $labels[$k], $st, $item['detail'])
    }
    if ($evidence['mockServerDetected'] -eq $true) { Write-Host '  [离线自测] mock 服务器响应头已检测到；本记录不是真实网盘验收。' }
    if ($evidenceFiles) {
        Write-Host ("  evidence JSON: " + $evidenceFiles['Json'])
        Write-Host ("  evidence MD  : " + $evidenceFiles['Markdown'])
    }
    if ($evidence['errors'].Count -gt 0) {
        Write-Host ("  错误：" + $evidence['errors'][0]['errorType'] + ' — ' + $evidence['errors'][0]['errorMessage'])
    }
    Write-Host ("  exit=" + $exitCode)
}
exit $exitCode
