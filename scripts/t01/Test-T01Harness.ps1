#requires -Version 7.0
<#
.SYNOPSIS
  GameHub T01 离线自测：回环规则、路径拼接、脱敏、确定性生成、哈希、小文件 mock 流程。
.DESCRIPTION
  不访问任何真实网盘或外部网络。只启动绑定 127.0.0.1 的临时 mock 服务器。
  合成密码只在进程内存/子进程环境中使用，不写入任何文件。测试结果与证据位于
  脚本目录的 .selftest\ 下（已被仓库 .gitignore 忽略）。mock 结果只能标为
  “离线自测”，不是真实网盘验收。
  不会生成或上传 2 GiB 对象；只验证常量 2147483648 与 1 MiB 流式生成器。
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$PwshPath = ''
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$root = $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($PwshPath)) {
    $currentPath = [Diagnostics.Process]::GetCurrentProcess().Path
    if ($currentPath -and ([IO.Path]::GetFileName($currentPath) -ieq 'pwsh.exe')) { $PwshPath = $currentPath }
}
if ([string]::IsNullOrWhiteSpace($PwshPath) -or -not (Test-Path -LiteralPath $PwshPath)) {
    throw '找不到 PowerShell 7 (pwsh.exe)。请用 pwsh 7 运行本自测，或传入 -PwshPath。'
}
. (Join-Path $root 'T01.Common.ps1')

$selftestDir = Join-Path $root '.selftest'
$artifactsDir = Join-Path $selftestDir 'artifacts'
$expectedArtifacts = [IO.Path]::GetFullPath((Join-Path $root '.selftest\artifacts'))
if ([IO.Path]::GetFullPath($artifactsDir) -ne $expectedArtifacts) { throw '自测产物目录不符合预期。' }
if (Test-Path -LiteralPath $artifactsDir) { Remove-Item -LiteralPath $artifactsDir -Recurse -Force }
[void][IO.Directory]::CreateDirectory($artifactsDir)
$unitDir = Join-Path $artifactsDir 'unit'
$evidenceDir = Join-Path $artifactsDir 'evidence'
$logsDir = Join-Path $artifactsDir 'logs'
$stateDir = Join-Path $artifactsDir 'state'
$workDir = Join-Path $artifactsDir 'work'
$benchDir = Join-Path $artifactsDir 'benchmarks'
foreach ($d in @($unitDir, $evidenceDir, $logsDir, $stateDir, $workDir, $benchDir)) { [void][IO.Directory]::CreateDirectory($d) }

function Get-T01SelftestDisplayPath {
    param([AllowNull()][AllowEmptyString()][string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return $Path }
    $fullPath = [IO.Path]::GetFullPath($Path)
    $rootPrefix = $root.TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $fullPath.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) { return $fullPath }
    $repoPrefix = [IO.Path]::GetFileName([IO.Path]::GetDirectoryName($root)) + '/' + [IO.Path]::GetFileName($root) + '/'
    return $repoPrefix + $fullPath.Substring($rootPrefix.Length).Replace('\', '/')
}

$mockUser = 't01user'
$mainPassword = 'T01-Selftest-' + [Guid]::NewGuid().ToString('N') + '-' + [Guid]::NewGuid().ToString('N')
$wrongPassword = 'T01-Wrong-' + [Guid]::NewGuid().ToString('N')
$expected1MiB = '8793903f3b6751b97586290e015f24c8459480ae8dbe34f0a5b6062289645e40'
$oldMockUser = [Environment]::GetEnvironmentVariable('T01_MOCK_USER', 'Process')
$oldMockPassword = [Environment]::GetEnvironmentVariable('T01_MOCK_PASSWORD', 'Process')
[Environment]::SetEnvironmentVariable('T01_MOCK_USER', $mockUser, 'Process')
[Environment]::SetEnvironmentVariable('T01_MOCK_PASSWORD', $mainPassword, 'Process')

$script:Results = [System.Collections.Generic.List[object]]::new()
$script:PassCount = 0
$script:FailCount = 0

function Add-TestResult {
    param([string]$Name, [bool]$Passed, [string]$Detail = '')
    if ($Passed) { $script:PassCount++ } else { $script:FailCount++ }
    $script:Results.Add([ordered]@{ name = $Name; passed = $Passed; detail = $Detail })
    $tag = if ($Passed) { 'PASS' } else { 'FAIL' }
    if ($Detail) { Write-Host "[$tag] $Name — $Detail" } else { Write-Host "[$tag] $Name" }
}

function Assert-True {
    param([string]$Name, [bool]$Condition, [string]$Detail = '')
    Add-TestResult -Name $Name -Passed $Condition -Detail $Detail
}

function Read-T01JsonFile {
    param([string]$Path)
    $text = [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
    return ($text | ConvertFrom-Json -AsHashtable -Depth 60 -DateKind String)
}

function Get-T01MockLogText {
    param($Mock)
    if ($null -eq $Mock -or -not [IO.File]::Exists($Mock.Log)) { return '' }
    $stream = [IO.FileStream]::new($Mock.Log, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::UTF8)
        try { return $reader.ReadToEnd() } finally { $reader.Dispose() }
    }
    finally { $stream.Dispose() }
}

function Get-T01MockWriteCount {
    param($Mock)
    return [regex]::Matches((Get-T01MockLogText $Mock), '(?m)^\S+\s+(MKCOL|PUT)\s').Count
}

function Get-T01FreeLoopbackPort {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = ([Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()
    return $port
}

function Start-T01MockServer {
    param([string]$Name, [switch]$IgnoreRange, [switch]$NoEtag)
    $dir = Join-Path $artifactsDir ('mock-' + $Name)
    [void][IO.Directory]::CreateDirectory($dir)
    $port = Get-T01FreeLoopbackPort
    $readyFile = Join-Path $dir 'ready.txt'
    $stopFile = Join-Path $dir 'stop.txt'
    $logFile = Join-Path $dir 'mock.log'
    $stdoutFile = Join-Path $dir 'mock.stdout.txt'
    $stderrFile = Join-Path $dir 'mock.stderr.txt'
    $mockArgs = @('-NoLogo', '-NoProfile', '-File', (Join-Path $root 'Mock-T01WebDav.ps1'), '-Port', [string]$port, '-StoreDir', (Join-Path $dir 'store'), '-LogFile', $logFile, '-ReadyFile', $readyFile, '-StopFile', $stopFile, '-MaxSeconds', '600')
    if ($IgnoreRange) { $mockArgs += '-IgnoreRange' }
    if ($NoEtag) { $mockArgs += '-NoEtag' }
    $proc = Start-Process -FilePath $PwshPath -ArgumentList $mockArgs -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutFile -RedirectStandardError $stderrFile
    $waited = 0
    while (-not [IO.File]::Exists($readyFile) -and $waited -lt 25000) {
        if ($proc.HasExited) { break }
        Start-Sleep -Milliseconds 100
        $waited += 100
    }
    if (-not [IO.File]::Exists($readyFile)) {
        $err = ''
        if ([IO.File]::Exists($stderrFile)) { $err = [IO.File]::ReadAllText($stderrFile) }
        throw "mock '$Name' 未就绪（等待 $waited ms）。$err"
    }
    return @{ Name = $Name; Process = $proc; Port = $port; BaseUrl = "http://127.0.0.1:$port/dav"; Dir = $dir; Log = $logFile; Stop = $stopFile }
}

function Stop-T01MockServer {
    param($Mock)
    if ($null -eq $Mock) { return }
    try { [IO.File]::WriteAllText($Mock.Stop, 'stop') } catch { }
    try {
        if ($Mock.Process -and -not $Mock.Process.HasExited) {
            [void]$Mock.Process.WaitForExit(8000)
            if (-not $Mock.Process.HasExited) { $Mock.Process.Kill($true) }
        }
    }
    catch { }
}

function Invoke-T01ChildProcess {
    param([string[]]$Arguments, [hashtable]$EnvOverrides = @{}, [int]$TimeoutMs = 180000)
    $psi = [Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $PwshPath
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.WorkingDirectory = $root
    [void]$psi.ArgumentList.Add('-NoLogo')
    [void]$psi.ArgumentList.Add('-NoProfile')
    foreach ($a in $Arguments) { [void]$psi.ArgumentList.Add([string]$a) }
    foreach ($k in $EnvOverrides.Keys) { $psi.Environment[$k] = [string]$EnvOverrides[$k] }
    $p = [Diagnostics.Process]::Start($psi)
    $outTask = $p.StandardOutput.ReadToEndAsync()
    $errTask = $p.StandardError.ReadToEndAsync()
    $exited = $p.WaitForExit($TimeoutMs)
    $timedOut = $false
    if (-not $exited) {
        $timedOut = $true
        try { $p.Kill($true) } catch { }
        try { [void]$p.WaitForExit(5000) } catch { }
    }
    $stdout = $outTask.GetAwaiter().GetResult()
    $stderr = $errTask.GetAwaiter().GetResult()
    if ($exited) { $p.WaitForExit() }
    $code = $null
    try { $code = $p.ExitCode } catch { }
    return @{ ExitCode = $code; StdOut = $stdout; StdErr = $stderr; TimedOut = $timedOut }
}

function Invoke-T01Entry {
    param([string]$LogName, [string[]]$Arguments, [hashtable]$EnvOverrides = @{}, [int]$TimeoutMs = 180000)
    $all = @('-File', (Join-Path $root 'Invoke-GameHubT01.ps1'), '-DataRoot', $artifactsDir) + $Arguments
    $res = Invoke-T01ChildProcess -Arguments $all -EnvOverrides $EnvOverrides -TimeoutMs $TimeoutMs
    Write-T01Utf8File -Path (Join-Path $logsDir ($LogName + '.stdout.txt')) -Text $res.StdOut
    Write-T01Utf8File -Path (Join-Path $logsDir ($LogName + '.stderr.txt')) -Text $res.StdErr
    return $res
}

function Get-EvidenceJsonPathFromStdout {
    param([string]$StdOut)
    $m = [regex]::Match($StdOut, '(?m)evidence JSON:\s*(\S.*\.json)\s*$')
    if ($m.Success) { return $m.Groups[1].Value.Trim() }
    return $null
}

function Get-EvidenceFromStdout {
    param([string]$StdOut)
    $p = Get-EvidenceJsonPathFromStdout -StdOut $StdOut
    if (-not $p -or -not [IO.File]::Exists($p)) { return $null }
    return Read-T01JsonFile -Path $p
}

function Get-CapStatus {
    param($Evidence, [string]$Capability)
    try { return [string]$Evidence['summary'][$Capability]['status'] } catch { return '' }
}

function Get-EvidenceStep {
    param($Evidence, [string]$Name)
    $matched = @($Evidence['steps'] | Where-Object { $_['name'] -eq $Name })
    if ($matched.Count -eq 0) { return $null }
    return $matched[-1]
}

function Get-T01CommonArgs {
    param([string]$BaseUrlValue, [switch]$NoAuth)
    $a = @('-BaseUrl', $BaseUrlValue, '-TestPrefix', 'GameHub/t01', '-Username', $mockUser, '-EvidenceDir', $evidenceDir, '-WorkDir', $workDir, '-BenchmarkDir', $benchDir, '-Label', 'offline-selftest-mock')
    if (-not $NoAuth) { $a += @('-PasswordSource', 'Env', '-PasswordEnvVar', 'T01_MOCK_PASSWORD') }
    return $a
}

function Get-SensitiveKeysRecursive {
    param([AllowNull()]$Value, [string]$Path = '$')
    $found = [System.Collections.Generic.List[string]]::new()
    if ($null -eq $Value) { return ,$found.ToArray() }
    if ($Value -is [System.Collections.IDictionary]) {
        foreach ($k in @($Value.Keys)) {
            $key = [string]$k
            $p = "$Path.$key"
            if ($key -match $script:T01SensitiveKeyPattern) { $found.Add($p) }
            $sub = Get-SensitiveKeysRecursive -Value $Value[$k] -Path $p
            foreach ($s in $sub) { $found.Add($s) }
        }
        return ,$found.ToArray()
    }
    if ($Value -is [System.Collections.IEnumerable] -and $Value -isnot [string]) {
        $idx = 0
        foreach ($item in $Value) {
            $sub = Get-SensitiveKeysRecursive -Value $item -Path "$Path[$idx]"
            foreach ($s in $sub) { $found.Add($s) }
            $idx++
        }
        return ,$found.ToArray()
    }
    return ,$found.ToArray()
}

$mainMock = $null
$noRangeMock = $null
$noEtagMock = $null
$fatal = $null
$finishedAtUtc = $null
$mainBasic = ''
$protectedBlob = ''

try {
    # ------------------------------------------------------------------
    # 1. Syntax / static checks
    # ------------------------------------------------------------------
    $parseErrors = [System.Collections.Generic.List[string]]::new()
    foreach ($f in @(Get-ChildItem -LiteralPath $root -Filter '*.ps1' -File)) {
        $tokens = $null; $errors = $null
        [void][System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$tokens, [ref]$errors)
        foreach ($e in @($errors)) { $parseErrors.Add("$($f.Name):$($e.Extent.StartLineNumber): $($e.Message)") }
    }
    Assert-True '所有工具脚本 PowerShell 7 语法解析通过' ($parseErrors.Count -eq 0) (($parseErrors -join '; ') -replace '\s+', ' ')

    $invokeText = [IO.File]::ReadAllText((Join-Path $root 'Invoke-GameHubT01.ps1'), [Text.Encoding]::UTF8)
    $staticOk = $invokeText.Contains('Timeout = [System.Threading.Timeout]::InfiniteTimeSpan') -and
        $invokeText.Contains('ConnectTimeout = [TimeSpan]::FromSeconds') -and
        $invokeText.Contains('UseProxy = $false') -and
        $invokeText.Contains('AllowAutoRedirect = $false') -and
        $invokeText.Contains('AutomaticDecompression = [System.Net.DecompressionMethods]::None') -and
        $invokeText.Contains('UseCookies = $false') -and
        $invokeText.Contains("TryAddWithoutValidation('Cache-Control', 'no-cache, no-store')") -and
        $invokeText.Contains("Get-T01CacheBustedUrl")
    Assert-True '静态检查：无总时长超时/禁代理/禁重定向/禁缓存/禁用 cookie' $staticOk
    Assert-True 'Full 常量严格为 2147483648 字节' ([long]$script:T01FullSizeBytes -eq 2147483648L)

    # ------------------------------------------------------------------
    # 2. Unit tests: URL / prefix / join / contained path
    # ------------------------------------------------------------------
    $validBases = @('http://127.0.0.1:5244/dav', 'https://localhost:8443/base', 'http://[::1]:5244', 'http://127.8.9.10:1234/dav')
    $badAccepts = [System.Collections.Generic.List[string]]::new()
    foreach ($u in $validBases) { try { [void](Resolve-T01BaseUrl -BaseUrl $u) } catch { $badAccepts.Add("$u => $($_.Exception.Message)") } }
    Assert-True 'BaseUrl 接受 localhost / 127.x / ::1 的 http(s)' ($badAccepts.Count -eq 0) ($badAccepts -join '; ')

    $invalidBases = @(
        'http://example.com/dav', 'https://10.0.0.1/dav', 'http://192.168.1.5/dav', 'http://0.0.0.0:5244/dav',
        'http://127.0.0.1.evil.com/dav', 'http://localhost.evil.com/dav', 'http://127.0.0.1@evil.com/dav',
        'http://user:pass@127.0.0.1:5244/dav', 'http://127.0.0.1:5244/dav?x=1', 'http://127.0.0.1:5244/dav#frag',
        'http://127.0.0.1:5244/dav?', 'http://127.0.0.1:5244/dav#', 'ftp://127.0.0.1/dav', 'file:///C:/x',
        'http://127.0.0.1:5244/dav/../secret', 'http://127.0.0.1:5244/dav/%2e%2e/secret', 'http://127.0.0.1:5244/dav/%2E%2E/secret',
        'http://127.0.0.1:5244/dav/./x', 'http://127.0.0.1:5244/dav//x', 'http://127.0.0.1:5244/dav/%2fsecret',
        'http://127.0.0.1:5244/dav\evil', 'http://[::ffff:127.0.0.1]:5244/dav', 'http://[::1%25lo]:5244/dav',
        '', '/dav', '127.0.0.1:5244/dav'
    )
    $wronglyAccepted = [System.Collections.Generic.List[string]]::new()
    $notArgumentException = [System.Collections.Generic.List[string]]::new()
    foreach ($u in $invalidBases) {
        try { $null = Resolve-T01BaseUrl -BaseUrl $u; $wronglyAccepted.Add($u) }
        catch { if ($_.Exception -isnot [System.ArgumentException]) { $notArgumentException.Add("$u :: $($_.Exception.GetType().Name)") } }
    }
    Assert-True 'BaseUrl 拒绝非回环/userinfo/query/fragment/点段/编码斜杠等' ($wronglyAccepted.Count -eq 0) ("误接受=$($wronglyAccepted -join ', ')")
    Assert-True 'BaseUrl 拒绝均以 ArgumentException 抛错' ($notArgumentException.Count -eq 0) (($notArgumentException -join '; ') -replace '\s+', ' ')

    $validPrefixes = @('GameHub/t01', 'gamehub-t01/test_1', '测试/专用-01', 'a')
    $badPrefixAccepts = [System.Collections.Generic.List[string]]::new()
    foreach ($p in $validPrefixes) { try { [void](Split-T01TestPrefix -TestPrefix $p) } catch { $badPrefixAccepts.Add("$p => $($_.Exception.Message)") } }
    Assert-True 'TestPrefix 接受相对安全段（含中文）' ($badPrefixAccepts.Count -eq 0) ($badPrefixAccepts -join '; ')

    $invalidPrefixes = @('', '/abs', 'a/', 'a//b', '../x', 'a/../b', 'a/./b', 'a\b', 'a b', 'a?b', 'a#b', 'a%2fb', '.hidden', 'a/.hidden', 'a:b', 'a*.b', ('a' * 65), 'a/b/c/d/e/f/g/h/i')
    $wrongPrefix = [System.Collections.Generic.List[string]]::new()
    foreach ($p in $invalidPrefixes) { try { $null = Split-T01TestPrefix -TestPrefix $p; $wrongPrefix.Add($p) } catch { } }
    Assert-True 'TestPrefix 拒绝绝对/穿越/空段/反斜杠/特殊字符/超长/超段数' ($wrongPrefix.Count -eq 0) ("误接受=$($wrongPrefix -join ', ')")

    $segs = Split-T01TestPrefix -TestPrefix 'GameHub/t01'
    $allSegs = [string[]]($segs + @('t01-20261225-111111-abcdef12') + @('small-1048576.bin'))
    $joined = Join-T01Uri -NormalizedBaseUrl 'http://127.0.0.1:5244/dav' -Segments $allSegs
    Assert-True 'Join-T01Uri 拼接位于 BaseUrl 路径之下' ($joined -eq 'http://127.0.0.1:5244/dav/GameHub/t01/t01-20261225-111111-abcdef12/small-1048576.bin') $joined
    $cSegs = Split-T01TestPrefix -TestPrefix '测试/专用-01'
    $cJoined = Join-T01Uri -NormalizedBaseUrl 'http://127.0.0.1:5244/dav' -Segments ([string[]]($cSegs + @('r1') + @('x.bin')))
    Assert-True 'Join-T01Uri 对 Unicode 段做百分号编码' ($cJoined -eq 'http://127.0.0.1:5244/dav/%E6%B5%8B%E8%AF%95/%E4%B8%93%E7%94%A8-01/r1/x.bin') $cJoined
    $badJoin = [System.Collections.Generic.List[string]]::new()
    foreach ($seg in @('..', '.', 'a/b', 'a\b', 'a?b', 'a#b', '%2e%2e', 'a b', '')) {
        try { $null = Join-T01Uri -NormalizedBaseUrl 'http://127.0.0.1:5244/dav' -Segments ([string[]](@('GameHub') + @($seg))); $badJoin.Add($seg) } catch { }
    }
    Assert-True 'Join-T01Uri 拒绝越界/分隔符/编码字符段' ($badJoin.Count -eq 0) ("误接受=$($badJoin -join ', ')")

    $contained = Resolve-T01ContainedPath -Path 'evidence\x.txt' -DefaultRelative 'state\t01-state.json'
    Assert-True '产物相对路径解析到默认数据目录内' ($contained -eq [IO.Path]::GetFullPath((Join-Path $script:T01DataRoot 'evidence\x.txt'))) (Get-T01SelftestDisplayPath $contained)
    $defaultStatePath = Resolve-T01ContainedPath -Path '' -DefaultRelative 'state\t01-state.json'
    Assert-True '默认状态路径在默认数据目录内' ($defaultStatePath -eq [IO.Path]::GetFullPath((Join-Path $script:T01DataRoot 'state\t01-state.json'))) (Get-T01SelftestDisplayPath $defaultStatePath)
    $outsideRejected = 0
    foreach ($p in @('C:\Temp\x', '..\..\evil', (Join-Path $root 'README.md'))) {
        try { $null = Resolve-T01ContainedPath -Path $p -DefaultRelative 'x' } catch { if ($_.Exception -is [System.ArgumentException]) { $outsideRejected++ } }
    }
    Assert-True '产物路径拒绝数据目录之外的位置（含工具目录内 tracked 文件）' ($outsideRejected -eq 3) "rejected=$outsideRejected/3"

    # ------------------------------------------------------------------
    # 3. Evidence sanitizer
    # ------------------------------------------------------------------
    $fakeSecret = 'SENTINEL-' + [Guid]::NewGuid().ToString('N')
    $fakeBasic = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('u:' + $fakeSecret))
    $rawEvidence = [ordered]@{
        authorization = 'Basic ' + $fakeBasic
        nested = [ordered]@{ cookie = $fakeSecret; password = $fakeSecret; 'set-cookie' = $fakeSecret; safe = 'keep-me' }
        message = "Authorization: Bearer $fakeSecret and Cookie: $fakeSecret"
        url = "http://u:$fakeSecret@127.0.0.1:5244/dav?token=$fakeSecret#frag"
        'proxy-authorization' = $fakeSecret
        sha256 = $expected1MiB
    }
    $safeEvidence = Protect-T01Evidence -Value $rawEvidence
    $safeJson = $safeEvidence | ConvertTo-Json -Depth 20 -Compress
    Assert-True '证据脱敏：Authorization/Cookie/Password/Token 值与 URL userinfo 不残留' ((-not $safeJson.Contains($fakeSecret)) -and (-not $safeJson.Contains($fakeBasic)) -and $safeJson.Contains('keep-me'))
    Assert-True '证据脱敏不修改原对象且保留 SHA-256' (($rawEvidence['authorization'] -eq ('Basic ' + $fakeBasic)) -and ($safeEvidence['sha256'] -eq $expected1MiB))
    $safeUrl = Protect-T01Url -Url $rawEvidence['url']
    Assert-True 'Protect-T01Url 去掉 userinfo/query/fragment' ((-not $safeUrl.Contains($fakeSecret)) -and (-not $safeUrl.Contains('token=')) -and (-not $safeUrl.Contains('#frag')) -and $safeUrl.StartsWith('http://127.0.0.1:5244/dav')) $safeUrl

    # ------------------------------------------------------------------
    # 4. Generator + streaming SHA-256
    # ------------------------------------------------------------------
    $genPath = Join-Path $unitDir 'gen-1MiB.bin'
    $gen = New-T01DeterministicFile -Path $genPath -SizeBytes 1048576 -Seed 'gamehub-t01-v1'
    Assert-True '1 MiB 确定性文件长度正确' (([IO.FileInfo]$genPath).Length -eq 1048576 -and $gen['diskLength'] -eq 1048576)
    Assert-True '1 MiB 确定性文件 SHA-256 等于固定期望值' ($gen['sha256'] -eq $expected1MiB) $gen['sha256']
    Assert-True '生成时流式 SHA-256 与回读磁盘 SHA-256 一致' ($gen['sha256DuringWrite'] -eq $gen['sha256FromDisk'] -and $gen['hashMatch'] -eq $true)
    Assert-True '1 MiB 文件非稀疏（未设置 SparseFile 属性）' ($gen['sparseFileAttribute'] -eq $false -and $gen['nonSparse'] -eq $true)
    $genPathAgain = Join-Path $unitDir 'gen-1MiB-again.bin'
    $genAgain = New-T01DeterministicFile -Path $genPathAgain -SizeBytes 1048576 -Seed 'gamehub-t01-v1'
    Assert-True '同种子重复生成哈希一致' ($genAgain['sha256'] -eq $gen['sha256'])
    $genOther = New-T01DeterministicFile -Path (Join-Path $unitDir 'gen-1MiB-other.bin') -SizeBytes 1048576 -Seed 'gamehub-t01-v2'
    Assert-True '不同种子生成不同内容' ($genOther['sha256'] -ne $gen['sha256'])
    $bytes1MiB = Get-T01DeterministicBytes -Seed 'gamehub-t01-v1' -Offset 0 -Length 1048576
    $hashBytes = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes1MiB)).ToLowerInvariant()
    Assert-True 'Get-T01DeterministicBytes 1 MiB 摘要与文件一致' ($hashBytes -eq $expected1MiB) $hashBytes
    $tail = Get-T01DeterministicBytes -Seed 'gamehub-t01-v1' -Offset 1048576 -Length 4096
    $head = [byte[]]::new(4096)
    [Array]::Copy($bytes1MiB, 0, $head, 0, 4096)
    Assert-True '生成器偏移可寻址（不同偏移字节不同）' (-not [System.Linq.Enumerable]::SequenceEqual($head, $tail))
    $badOffsetRejected = $false
    try { $null = Get-T01DeterministicBytes -Seed 'x' -Offset 1 -Length 16 } catch { $badOffsetRejected = $true }
    Assert-True '生成器拒绝非 16 对齐的偏移' $badOffsetRejected

    $roundtripState = [ordered]@{ schemaVersion = 't01.state/1'; toolVersion = 'test'; runId = 't01-20260101-000000-abcdef12'; createdAtUtc = '2026-01-01T00:00:00.000Z'; baseUrl = 'http://127.0.0.1:1/dav'; testPrefix = 'GameHub/t01'; objects = @(); identityProbe = $null; downloadResumeProbe = $null; capabilities = [ordered]@{}; lastUpdatedAtUtc = $null }
    $roundtripPath = Join-Path $unitDir 'state-roundtrip.json'
    Write-T01StateFile -State $roundtripState -Path $roundtripPath
    $roundtripLoaded = Read-T01StateFile -Path $roundtripPath
    Assert-True '状态 JSON 往返后时间戳仍是字符串（DateKind String）' (($roundtripLoaded['createdAtUtc'] -is [string]) -and ($roundtripLoaded['createdAtUtc'] -eq '2026-01-01T00:00:00.000Z'))

    # ------------------------------------------------------------------
    # 5. Help
    # ------------------------------------------------------------------
    $helpQ = Invoke-T01Entry -LogName 'help-dash-question' -Arguments @('-?')
    $helpSwitch = Invoke-T01Entry -LogName 'help-switch' -Arguments @('-Help')
    $helpOk = ($helpQ.ExitCode -eq 0) -and ($helpSwitch.ExitCode -eq 0) -and $helpQ.StdOut.Contains('SYNOPSIS') -and $helpQ.StdOut.Contains('AllowWrite') -and $helpQ.StdOut.Contains('DESCRIPTION') -and $helpSwitch.StdOut.Contains('DESCRIPTION') -and $helpSwitch.StdOut.Contains('离线自测') -and $helpSwitch.StdOut.Contains('AllowWrite')
    Assert-True 'pwsh -File ... -? 与 -Help 都显示手写帮助且退出 0' $helpOk

    # ------------------------------------------------------------------
    # 6. Mock main server: Probe / write refusal / Small / Recheck / SmallResume
    # ------------------------------------------------------------------
    $mainMock = Start-T01MockServer -Name 'main'
    $smallState = Join-Path $stateDir 'small.json'

    $r01 = Invoke-T01Entry -LogName '01-probe' -Arguments (@('-Mode', 'Probe') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl))
    $ev01 = Get-EvidenceFromStdout -StdOut $r01.StdOut
    Assert-True 'Probe 退出 0 且证据写入并标记 mock' (($r01.ExitCode -eq 0) -and ($null -ne $ev01) -and ($ev01['mockServerDetected'] -eq $true) -and $r01.StdOut.Contains('离线自测'))
    Assert-True 'Probe：身份可识别（mock 返回 current-user-principal），其余能力保持未知' ((Get-CapStatus $ev01 'identity') -eq 'verified' -and (Get-CapStatus $ev01 'readWrite') -eq 'unknown' -and (Get-CapStatus $ev01 'downloadResume') -eq 'unknown')
    Assert-True 'Probe 没有任何写步骤/写标记' (($ev01['invocation']['writePerformed'] -eq $false) -and (@($ev01['steps'] | Where-Object { $_['operation'] -in @('MKCOL', 'PUT') }).Count -eq 0) -and (Get-T01MockWriteCount $mainMock) -eq 0)
    Assert-True 'Probe 不创建状态文件' (-not [IO.File]::Exists($smallState))

    $r02 = Invoke-T01Entry -LogName '02-small-without-allowwrite' -Arguments (@('-Mode', 'Small', '-StateFile', $smallState) + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl))
    $ev02 = Get-EvidenceFromStdout -StdOut $r02.StdOut
    Assert-True 'Small 未带 -AllowWrite 被拒绝（退出 2）且未发写请求' (($r02.ExitCode -eq 2) -and ($null -ne $ev02) -and ($ev02['errors'].Count -ge 1) -and ($ev02['errors'][0]['errorType'] -like '*ArgumentException') -and ($ev02['invocation']['writePerformed'] -eq $false) -and (@($ev02['steps']).Count -eq 0) -and ((Get-T01MockWriteCount $mainMock) -eq 0) -and (-not [IO.File]::Exists($smallState)))

    $r03 = Invoke-T01Entry -LogName '03-small-write' -Arguments (@('-Mode', 'Small', '-StateFile', $smallState, '-AllowWrite') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl))
    $ev03 = Get-EvidenceFromStdout -StdOut $r03.StdOut
    Assert-True 'Small -AllowWrite 退出 0' ($r03.ExitCode -eq 0) ("exit=$($r03.ExitCode)")
    Assert-True 'Small 摘要：身份/读写/回读/下载续传=verified，重启/上传续传=unknown' (((Get-CapStatus $ev03 'identity') -eq 'verified') -and ((Get-CapStatus $ev03 'readWrite') -eq 'verified') -and ((Get-CapStatus $ev03 'readbackTrusted') -eq 'verified') -and ((Get-CapStatus $ev03 'restartReconnect') -eq 'unknown') -and ((Get-CapStatus $ev03 'uploadResume') -eq 'unknown') -and ((Get-CapStatus $ev03 'downloadResume') -eq 'verified'))
    $mk = Get-EvidenceStep -Evidence $ev03 -Name 'write.mkcol'
    $put = Get-EvidenceStep -Evidence $ev03 -Name 'write.put'
    $vp = Get-EvidenceStep -Evidence $ev03 -Name 'verify.propfind'
    $get = Get-EvidenceStep -Evidence $ev03 -Name 'verify.get'
    $genStep = Get-EvidenceStep -Evidence $ev03 -Name 'local.generate'
    Assert-True 'Small 证据：MKCOL 201、PUT 201/204、PROPFIND 207、完整 GET 200' (($mk['httpStatus'] -eq 201) -and ($mk['outcome'] -eq 'ok') -and (@($put['httpStatus']) -contains 201 -or @($put['httpStatus']) -contains 204) -and ($vp['httpStatus'] -eq 207) -and ($get['httpStatus'] -eq 200))
    Assert-True 'PUT 实际从本地流读取 1048576 字节且只发一次' (($put['bytesActual'] -eq 1048576) -and ($put['expectedBytes'] -eq 1048576) -and (@($ev03['steps'] | Where-Object { $_['name'] -eq 'write.put' }).Count -eq 1) -and ($put['retryCount'] -eq 0))
    Assert-True '回读使用全新 HttpClient（freshSession）、禁缓存、cache-bust nonce' (($get['freshSession'] -eq $true) -and ($get['noCache'] -eq $true) -and ([string]$get['cacheBustNonce'] -match '^[0-9a-f]{16}$') -and ($vp['freshSession'] -eq $true) -and ($vp['noCache'] -eq $true))
    Assert-True '完整 GET 实际字节 1048576、SHA-256 与本地基准一致且无重试' (($get['bytesActual'] -eq 1048576) -and ($get['expectedBytes'] -eq 1048576) -and ($get['shaMatch'] -eq $true) -and ($get['actualSha256'] -eq $expected1MiB) -and ($get['expectedSha256'] -eq $expected1MiB) -and ($get['retryCount'] -eq 0) -and ($get['attempts'].Count -eq 1) -and ($get['attempts'][0]['bytesRead'] -eq 1048576))
    Assert-True '本地生成步骤 1 MiB、非稀疏、哈希一致' (($genStep['bytesActual'] -eq 1048576) -and ($genStep['shaMatch'] -eq $true) -and ($genStep['details']['sparseFileAttribute'] -eq $false) -and ($genStep['details']['nonSparse'] -eq $true))

    $state03 = Read-T01JsonFile -Path $smallState
    $obj03 = @($state03['objects'])[0]
    $runId03 = [string]$state03['runId']
    $keyOk = ($runId03 -match '^t01-[0-9]{8}-[0-9]{6}-[0-9a-f]{8}$') -and ($obj03['objectKey'] -eq "GameHub/t01/$runId03/small-1048576.bin")
    Assert-True '状态：runId 唯一格式与对象键在专用前缀下' ($keyOk -and $obj03['name'] -eq 'small-1048576.bin')
    Assert-True '状态：对象长度 1048576、SHA-256 固定期望、upload=uploaded、readback=verified' (($obj03['sizeBytes'] -eq 1048576) -and ($obj03['sha256'] -eq $expected1MiB) -and ($obj03['upload']['status'] -eq 'uploaded') -and ($obj03['readback']['status'] -eq 'verified') -and ($obj03['readback']['sha256'] -eq $expected1MiB) -and ($obj03['readback']['bytesRead'] -eq 1048576))
    $localBaseline = [string]$obj03['localBaselinePath']
    Assert-True '本地 1 MiB 基准副本保留且长度/摘要匹配' (([IO.File]::Exists($localBaseline)) -and (([IO.FileInfo]$localBaseline).Length -eq 1048576) -and ((Get-T01FileSha256 -Path $localBaseline) -eq $expected1MiB))
    $mockStored = Join-Path $mainMock.Dir ('store\files\dav\' + ([string]$obj03['objectKey']).Replace('/', '\'))
    Assert-True 'mock 存储确有新 runId 目录下的 1 MiB 对象且摘要一致' (([IO.File]::Exists($mockStored)) -and (([IO.FileInfo]$mockStored).Length -eq 1048576) -and ((Get-T01FileSha256 -Path $mockStored) -eq $expected1MiB) -and ([IO.Directory]::Exists((Split-Path -Parent $mockStored))))
    $log03 = Get-T01MockLogText $mainMock
    Assert-True 'mock 日志：发生一次 MKCOL 与一次 PUT（无重发）' ((Get-T01MockWriteCount $mainMock) -eq 2 -and $log03.Contains("MKCOL /dav/GameHub/t01/$runId03 status=201") -and $log03.Contains("PUT /dav/GameHub/t01/$runId03/small-1048576.bin status=201") -and $log03.Contains("GET /dav/GameHub/t01/$runId03/small-1048576.bin status=200 bytes=1048576"))

    $r04 = Invoke-T01Entry -LogName '04-recheck' -Arguments @('-Mode', 'Recheck', '-StateFile', $smallState, '-Username', $mockUser, '-PasswordSource', 'Env', '-PasswordEnvVar', 'T01_MOCK_PASSWORD', '-EvidenceDir', $evidenceDir, '-Label', 'offline-selftest-mock')
    $ev04 = Get-EvidenceFromStdout -StdOut $r04.StdOut
    $state04 = Read-T01JsonFile -Path $smallState
    $obj04 = @($state04['objects'])[0]
    $rc04 = @($obj04['rechecks'])[-1]
    Assert-True 'Recheck 只凭状态文件也退出 0' ($r04.ExitCode -eq 0) ("exit=$($r04.ExitCode)")
    Assert-True 'Recheck 后重启重连=verified、回读可信=verified、详情为同一启动会话' (((Get-CapStatus $ev04 'restartReconnect') -eq 'verified') -and ((Get-CapStatus $ev04 'readbackTrusted') -eq 'verified') -and ([string]$ev04['summary']['restartReconnect']['detail']).Contains('同一启动会话内'))
    Assert-True 'Recheck 记录独立新进程、实际完整 GET 读取 1048576 字节且 SHA 一致、bootChanged=false' (($rc04['ok'] -eq $true) -and ($rc04['newProcess'] -eq $true) -and ($rc04['bootChanged'] -eq $false) -and ($rc04['sameBoot'] -eq $true) -and ($rc04['bytesRead'] -eq 1048576) -and ($rc04['sha256'] -eq $expected1MiB) -and ($rc04['shaMatch'] -eq $true))
    $rg04 = Get-EvidenceStep -Evidence $ev04 -Name 'recheck.get'
    Assert-True 'Recheck 证据：新会话完整 GET 200、SHA 一致、状态文件对象数仍为 1' (($rg04['httpStatus'] -eq 200) -and ($rg04['freshSession'] -eq $true) -and ($rg04['shaMatch'] -eq $true) -and ($rg04['bytesActual'] -eq 1048576) -and (@($state04['objects']).Count -eq 1) -and ([string]$ev04['parameters']['baseUrl'] -eq $mainMock.BaseUrl))

    $r05 = Invoke-T01Entry -LogName '05-smallresume' -Arguments @('-Mode', 'SmallResume', '-StateFile', $smallState, '-Username', $mockUser, '-PasswordSource', 'Env', '-PasswordEnvVar', 'T01_MOCK_PASSWORD', '-EvidenceDir', $evidenceDir, '-Label', 'offline-selftest-mock')
    $ev05 = Get-EvidenceFromStdout -StdOut $r05.StdOut
    $state05 = Read-T01JsonFile -Path $smallState
    $dr05 = $state05['downloadResumeProbe']
    $range05 = Get-EvidenceStep -Evidence $ev05 -Name 'resume.range-get'
    $before05 = Get-EvidenceStep -Evidence $ev05 -Name 'resume.propfind.before'
    $after05 = Get-EvidenceStep -Evidence $ev05 -Name 'resume.propfind.after'
    Assert-True 'SmallResume 退出 0 且下载续传=verified' (($r05.ExitCode -eq 0) -and ((Get-CapStatus $ev05 'downloadResume') -eq 'verified') -and ($dr05['status'] -eq 'verified'))
    Assert-True '下载续传：强 ETag、206、Content-Range、后缀 SHA-256、版本前后一致' (($before05['httpStatus'] -eq 207) -and ($after05['httpStatus'] -eq 207) -and ($range05['httpStatus'] -eq 206) -and ($range05['outcome'] -eq 'ok') -and ($range05['contentRange'] -eq 'bytes 524288-1048575/1048576') -and ($range05['bytesActual'] -eq 524288) -and ($range05['shaMatch'] -eq $true) -and ($dr05['versionSame'] -eq $true) -and ($dr05['expectedSuffixSha256'] -eq $dr05['actualSuffixSha256']) -and ([string]$dr05['etag']).StartsWith('"'))
    Assert-True '续传 GET 使用 If-Match、全新会话与禁缓存' (($range05['freshSession'] -eq $true) -and ($range05['noCache'] -eq $true) -and ($range05['details']['ifMatch'] -eq $dr05['etag']) -and ($range05['details']['range'] -eq 'bytes=524288-'))

    # Same StateFile may add another object (e.g. Small then Full) under the same
    # runId. It must verify the existing runId collection and must not MKCOL again.
    $r05b = Invoke-T01Entry -LogName '05b-small-second-object' -Arguments (@('-Mode', 'Small', '-StateFile', $smallState, '-AllowWrite', '-SmallSizeBytes', '8192') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl))
    $ev05b = Get-EvidenceFromStdout -StdOut $r05b.StdOut
    $state05b = Read-T01JsonFile -Path $smallState
    $log05b = Get-T01MockLogText $mainMock
    $second = @($state05b['objects'] | Where-Object { $_['name'] -eq 'small-8192.bin' })
    Assert-True '同一 StateFile 的第二个 Small 对象复用 runId，跳过 MKCOL，不再新建目录' (($r05b.ExitCode -eq 0) -and (@($state05b['objects']).Count -eq 2) -and ($state05b['runId'] -eq $runId03) -and ($second.Count -eq 1) -and ($second[0]['sizeBytes'] -eq 8192) -and ($state05b['runDirCreated'] -eq $true))
    Assert-True '第二个 Small 对象：未出现新的 MKCOL，有 8 KiB 对象回读 SHA 一致' (([regex]::Matches($log05b, '(?m)^\S+\s+MKCOL\s')).Count -eq 1 -and $log05b.Contains("PUT /dav/GameHub/t01/$runId03/small-8192.bin status=201") -and ($second[0]['readback']['status'] -eq 'verified') -and ($second[0]['readback']['bytesRead'] -eq 8192) -and ((Get-T01FileRangeSha256 -Path ([string]$second[0]['localBaselinePath']) -Offset 0 -Length 8192) -eq [string]$second[0]['sha256']))
    Assert-True '第二个 Small 证据无新的 write.mkcol 步骤，且有 write.rundir-check 207' (($null -eq (Get-EvidenceStep -Evidence $ev05b -Name 'write.mkcol')) -and ((Get-EvidenceStep -Evidence $ev05b -Name 'write.rundir-check')['httpStatus'] -eq 207) -and ((Get-CapStatus $ev05b 'readWrite') -eq 'verified') -and ((Get-CapStatus $ev05b 'readbackTrusted') -eq 'verified'))

    # ------------------------------------------------------------------
    # 7. ProtectedEnv credentials / wrong password / state overwrite guard
    # ------------------------------------------------------------------
    $sec = ConvertTo-SecureString -String $mainPassword -AsPlainText -Force
    $protectedBlob = ConvertFrom-SecureString -SecureString $sec
    $r06 = Invoke-T01Entry -LogName '06-protected-env-probe' -Arguments (@('-Mode', 'Probe') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl -NoAuth) + @('-PasswordSource', 'ProtectedEnv', '-ProtectedPasswordEnvVar', 'GAMEHUB_T01_PASSWORD_PROTECTED')) -EnvOverrides @{ GAMEHUB_T01_PASSWORD_PROTECTED = $protectedBlob }
    $ev06 = Get-EvidenceFromStdout -StdOut $r06.StdOut
    Assert-True 'ProtectedEnv（DPAPI）认证成功且 Probe 仍只读' (($r06.ExitCode -eq 0) -and ((Get-CapStatus $ev06 'identity') -eq 'verified') -and ($ev06['auth']['source'] -eq 'ProtectedEnv') -and ($ev06['auth']['anonymous'] -eq $false) -and ($ev06['invocation']['writePerformed'] -eq $false))

    $r07 = Invoke-T01Entry -LogName '07-wrong-password-probe' -Arguments (@('-Mode', 'Probe') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl)) -EnvOverrides @{ T01_MOCK_PASSWORD = $wrongPassword }
    $ev07 = Get-EvidenceFromStdout -StdOut $r07.StdOut
    $wopt = Get-EvidenceStep -Evidence $ev07 -Name 'probe.options'
    $wpf = Get-EvidenceStep -Evidence $ev07 -Name 'probe.propfind'
    Assert-True '错误凭据 Probe 退出 1、身份 failed、鉴权失败不重试' (($r07.ExitCode -eq 1) -and ((Get-CapStatus $ev07 'identity') -eq 'failed') -and ($wopt['httpStatus'] -eq 401) -and ($wpf['httpStatus'] -eq 401) -and ($wopt['retryCount'] -eq 0) -and ($wpf['retryCount'] -eq 0) -and ($ev07['errors'].Count -ge 1))

    $writeCountBefore08 = Get-T01MockWriteCount $mainMock
    $r08 = Invoke-T01Entry -LogName '08-small-state-conflict' -Arguments (@('-Mode', 'Small', '-StateFile', $smallState, '-AllowWrite') + (Get-T01CommonArgs -BaseUrlValue $mainMock.BaseUrl))
    $ev08 = Get-EvidenceFromStdout -StdOut $r08.StdOut
    Assert-True '同一 StateFile 重复 Small 被拒（防覆盖对象，退出 2，无新写请求）' (($r08.ExitCode -eq 2) -and ($null -ne $ev08) -and ($ev08['errors'][0]['errorMessage'] -match '已记录对象') -and (@($ev08['steps']).Count -eq 0) -and ((Get-T01MockWriteCount $mainMock) -eq $writeCountBefore08))

    # ------------------------------------------------------------------
    # 8. Corrupt remote object -> Recheck must detect and fail
    # ------------------------------------------------------------------
    $corruptBytes = [IO.File]::ReadAllBytes($mockStored)
    $corruptBytes[4096] = $corruptBytes[4096] -bxor 0xFF
    [IO.File]::WriteAllBytes($mockStored, $corruptBytes)
    $r09 = Invoke-T01Entry -LogName '09-recheck-corrupt' -Arguments @('-Mode', 'Recheck', '-StateFile', $smallState, '-Username', $mockUser, '-PasswordSource', 'Env', '-PasswordEnvVar', 'T01_MOCK_PASSWORD', '-EvidenceDir', $evidenceDir, '-Label', 'offline-selftest-mock')
    $ev09 = Get-EvidenceFromStdout -StdOut $r09.StdOut
    $badGet = @($ev09['steps'] | Where-Object { $_['name'] -eq 'recheck.get' -and $_['target'] -eq $obj03['objectKey'] })[-1]
    $state09 = Read-T01JsonFile -Path $smallState
    $rc09 = @(@($state09['objects'])[0]['rechecks'])[-1]
    Assert-True '远端内容损坏时 Recheck 退出 1，回读可信/重启重连均失败' (($r09.ExitCode -eq 1) -and ((Get-CapStatus $ev09 'readbackTrusted') -eq 'failed') -and ((Get-CapStatus $ev09 'restartReconnect') -eq 'failed') -and ($ev09['errors'].Count -ge 1))
    Assert-True '损坏检测：GET 200 但实际 SHA-256 不等于期望、shaMatch=false、状态记录复核失败' (($badGet['httpStatus'] -eq 200) -and ($badGet['shaMatch'] -eq $false) -and ($badGet['actualSha256'] -ne $expected1MiB) -and ($badGet['bytesActual'] -eq 1048576) -and ($rc09['ok'] -eq $false) -and ($rc09['shaMatch'] -eq $false))

    # ------------------------------------------------------------------
    # 9. Range ignored and missing ETag must NOT be reported as supported
    # ------------------------------------------------------------------
    $noRangeMock = Start-T01MockServer -Name 'norange' -IgnoreRange
    $noRangeState = Join-Path $stateDir 'norange.json'
    $r10 = Invoke-T01Entry -LogName '10-norange-small' -Arguments (@('-Mode', 'Small', '-StateFile', $noRangeState, '-AllowWrite') + (Get-T01CommonArgs -BaseUrlValue $noRangeMock.BaseUrl))
    $ev10 = Get-EvidenceFromStdout -StdOut $r10.StdOut
    $state10 = Read-T01JsonFile -Path $noRangeState
    $range10 = Get-EvidenceStep -Evidence $ev10 -Name 'resume.range-get'
    Assert-True '服务器忽略 Range 返回 200：核心读写/回读通过，但下载续传=unsupported（不声称支持）' (($r10.ExitCode -eq 0) -and ((Get-CapStatus $ev10 'readWrite') -eq 'verified') -and ((Get-CapStatus $ev10 'readbackTrusted') -eq 'verified') -and ((Get-CapStatus $ev10 'downloadResume') -eq 'unsupported') -and ($state10['downloadResumeProbe']['status'] -eq 'unsupported') -and ($range10['httpStatus'] -eq 200) -and ($range10['outcome'] -eq 'unsupported'))

    $noEtagMock = Start-T01MockServer -Name 'noetag' -NoEtag
    $noEtagState = Join-Path $stateDir 'noetag.json'
    $r11 = Invoke-T01Entry -LogName '11-noetag-small' -Arguments (@('-Mode', 'Small', '-StateFile', $noEtagState, '-AllowWrite') + (Get-T01CommonArgs -BaseUrlValue $noEtagMock.BaseUrl))
    $ev11 = Get-EvidenceFromStdout -StdOut $r11.StdOut
    $state11 = Read-T01JsonFile -Path $noEtagState
    $noRangeStep11 = Get-EvidenceStep -Evidence $ev11 -Name 'resume.range-get'
    Assert-True '远端无强 ETag：核心读写/回读通过，但下载续传=unknown 且不发送 Range GET' (($r11.ExitCode -eq 0) -and ((Get-CapStatus $ev11 'readWrite') -eq 'verified') -and ((Get-CapStatus $ev11 'readbackTrusted') -eq 'verified') -and ((Get-CapStatus $ev11 'downloadResume') -eq 'unknown') -and ($state11['downloadResumeProbe']['status'] -eq 'unknown') -and ($null -eq $noRangeStep11))

    # ------------------------------------------------------------------
    # 10. Entry-level loopback rejection (no steps, no network)
    # ------------------------------------------------------------------
    $invalidEvidenceDir = Join-Path $artifactsDir 'evidence-invalid'
    $r12 = Invoke-T01Entry -LogName '12-invalid-baseurl' -Arguments @('-Mode', 'Probe', '-BaseUrl', 'http://example.com/dav', '-TestPrefix', 'GameHub/t01', '-PasswordSource', 'Anonymous', '-EvidenceDir', $invalidEvidenceDir, '-Label', 'offline-selftest-mock')
    $ev12 = Get-EvidenceFromStdout -StdOut $r12.StdOut
    Assert-True '入口拒绝非回环 BaseUrl：退出 2、无步骤、证据已落盘' (($r12.ExitCode -eq 2) -and ($null -ne $ev12) -and ($ev12['errors'].Count -ge 1) -and ($ev12['errors'][0]['errorType'] -like '*ArgumentException') -and (@($ev12['steps']).Count -eq 0) -and ($ev12['invocation']['writePerformed'] -eq $false))

    # ------------------------------------------------------------------
    # 11. Secret leak scan over artifacts (text files + JSON keys)
    # ------------------------------------------------------------------
    # Stop mock processes first so their redirected stderr/stdout files are closed.
    Stop-T01MockServer -Mock $mainMock
    Stop-T01MockServer -Mock $noRangeMock
    Stop-T01MockServer -Mock $noEtagMock
    $mainBasic = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($mockUser + ':' + $mainPassword))
    $secretsToFind = @($mainPassword, $wrongPassword, $mainBasic, $protectedBlob, $mockUser)
    $textExtensions = @('.json', '.md', '.txt', '.log', '.xml', '.out', '.err')
    $artifactFiles = @(Get-ChildItem -LiteralPath $artifactsDir -Recurse -File)
    $leaks = [System.Collections.Generic.List[string]]::new()
    $textFileCount = 0
    foreach ($f in $artifactFiles) {
        if ($textExtensions -notcontains $f.Extension.ToLowerInvariant()) { continue }
        $textFileCount++
        $txt = [IO.File]::ReadAllText($f.FullName, [Text.Encoding]::UTF8)
        foreach ($s in $secretsToFind) {
            if ($txt.Contains($s)) { $leaks.Add($f.FullName.Substring($artifactsDir.Length).TrimStart('\')) }
        }
    }
    $artifactNorm = $artifactsDir.TrimEnd('\') + '\'
    $leaks = [System.Collections.Generic.List[string]]::new([string[]]@($leaks | Select-Object -Unique))
    Assert-True '合成密码 / Basic 令牌 / 用户名 / DPAPI 密文未出现在任何证据、状态、日志、stdout 文本中' ($leaks.Count -eq 0) ("扫描 $textFileCount 个文本文件；命中=$($leaks.Count) $($leaks -join ', ')")

    $jsonFiles = @($artifactFiles | Where-Object { $_.Extension -ieq '.json' })
    $badJsonKeys = [System.Collections.Generic.List[string]]::new()
    foreach ($jf in $jsonFiles) {
        $jo = Read-T01JsonFile -Path $jf.FullName
        $keys = Get-SensitiveKeysRecursive -Value $jo
        foreach ($k in $keys) { $badJsonKeys.Add($jf.Name + ':' + $k) }
    }
    Assert-True '所有证据/状态 JSON 不含敏感字段名（authorization/password/cookie/token 等）' ($badJsonKeys.Count -eq 0) ("扫描 $($jsonFiles.Count) 个 JSON；命中=$($badJsonKeys.Count) $($badJsonKeys -join ', ')")

    $mockLogAll = (Get-T01MockLogText $mainMock) + (Get-T01MockLogText $noRangeMock) + (Get-T01MockLogText $noEtagMock)
    Assert-True 'mock 日志没有 Authorization 头值或 Cookie' ((-not $mockLogAll.Contains($mainBasic)) -and ($mockLogAll -notmatch '(?im)^\s*(authorization|cookie|set-cookie)\s*:'))

    $expectedHashOk = ([Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes('gamehub-t01-v1')))).ToLowerInvariant()
    Assert-True '自测未生成/上传 2 GiB 对象（仅 1 MiB 生成文件）' (-not [IO.File]::Exists((Join-Path $benchDir 'full-2147483648.bin')))
}
catch {
    $fatal = $_
    Add-TestResult -Name '自测脚本无未预期异常地完成' -Passed $false -Detail (($_.Exception.GetType().FullName) + ': ' + $_.Exception.Message)
}
finally {
    Stop-T01MockServer -Mock $mainMock
    Stop-T01MockServer -Mock $noRangeMock
    Stop-T01MockServer -Mock $noEtagMock
    if ($null -eq $oldMockUser) { [Environment]::SetEnvironmentVariable('T01_MOCK_USER', $null, 'Process') } else { [Environment]::SetEnvironmentVariable('T01_MOCK_USER', $oldMockUser, 'Process') }
    if ($null -eq $oldMockPassword) { [Environment]::SetEnvironmentVariable('T01_MOCK_PASSWORD', $null, 'Process') } else { [Environment]::SetEnvironmentVariable('T01_MOCK_PASSWORD', $oldMockPassword, 'Process') }
}

# ---------------------------------------------------------------------------
# Final report (never includes synthetic secrets)
# ---------------------------------------------------------------------------
$finishedAtUtc = Get-T01UtcNow
$totalTests = $script:PassCount + $script:FailCount
$reportPath = Join-Path $selftestDir 'SELFTEST-REPORT.md'
$resultsPath = Join-Path $selftestDir 'selftest-results.json'

function New-T01SelftestReportText {
    $lines = [System.Collections.Generic.List[string]]::new()
    $lines.Add('# GameHub T01 离线自测报告')
    $lines.Add('')
    $lines.Add('> **仅离线单元测试 + 本地回环 mock。不是真实网盘验收，也没有生成/上传 2 GiB 对象。**')
    $lines.Add('')
    $lines.Add("- 执行完成（UTC）：$finishedAtUtc")
    $lines.Add("- PowerShell：$( $PSVersionTable.PSVersion ) / $($PSVersionTable.PSEdition)；运行时：$([Runtime.InteropServices.RuntimeInformation]::FrameworkDescription)")
    $lines.Add("- pwsh 路径：$PwshPath")
    $lines.Add("- 结果：**PASS $script:PassCount / FAIL $script:FailCount / 总计 $($script:PassCount + $script:FailCount)**")
    $lines.Add("- 自测产物根：$(Get-T01SelftestDisplayPath $artifactsDir)")
    $lines.Add('')
    $lines.Add('## 检查项')
    $lines.Add('')
    $lines.Add('| # | 结果 | 检查 | 详情 |')
    $lines.Add('|---:|---|---|---|')
    $i = 0
    foreach ($t in $script:Results) {
        $i++
        $tag = if ($t['passed']) { 'PASS' } else { 'FAIL' }
        $detail = [string]$t['detail']
        $detail = $detail.Replace('|', '\|').Replace("`r`n", '<br>').Replace("`n", '<br>')
        $lines.Add("| $i | $tag | $($t['name'].Replace('|', '\|')) | $detail |")
    }
    $lines.Add('')
    $lines.Add('## 产物')
    $lines.Add('')
    $lines.Add('- 证据 JSON / Markdown：`.selftest\artifacts\evidence\`（Small、Probe、Recheck、SmallResume 以及 NoRange/NoETag 场景）。')
    $lines.Add('- 状态文件：`.selftest\artifacts\state\`；本地 1 MiB 基准副本：`.selftest\artifacts\work\<runId>\`。')
    $lines.Add('- mock 服务器存储与日志（仅 127.0.0.1）：`.selftest\artifacts\mock-main|mock-norange|mock-noetag\`。')
    $lines.Add('- 子进程 stdout/stderr：`.selftest\artifacts\logs\`。')
    $lines.Add('- 机器可读结果：`.selftest\selftest-results.json`。')
    $lines.Add('')
    $lines.Add('## 未执行 / 不得混淆')
    $lines.Add('')
    $lines.Add('- **真实网盘（夸克经 OpenList / WebDAV）尚未验证**：没有用户提供的回环端点、已存在专用测试前缀和本人凭据。')
    $lines.Add('- **2 GiB 对象未实际生成、上传或回读**：只验证常量 `2147483648` 与 1 MiB 流式生成器；Full 的真实流程待授权后运行。')
    $lines.Add('- **操作系统重启未测试**：Recheck 只验证了独立新进程；同一启动会话内 `bootChanged=false`。')
    $lines.Add('- **上传续传未知**：本工具从不自动重发被中断的 PUT，也没有声明支持可续传上传。')
    $lines.Add('- mock 的 `downloadResume=verified` 只针对 mock 的 206/Content-Range/ETag 行为，不代表真实网盘。NoRange=unsupported、NoETag=unknown 分支也已验证。')
    $lines.Add('')
    $lines.Add('## 凭据检查')
    $lines.Add('')
    $lines.Add('- 合成密码在自测运行时随机生成，只存在内存和子进程环境变量；没有写入脚本、参数日志、证据、状态或报告。')
    $lines.Add('- 已扫描自测产物中的所有文本文件及 JSON 字段名；未发现密码、Basic 令牌、用户名、DPAPI 密文字符串。')
    $lines.Add('')
    return ($lines -join "`n")
}

$environmentInfo = [ordered]@{ powershellVersion = $PSVersionTable.PSVersion.ToString(); edition = [string]$PSVersionTable.PSEdition; dotnet = [Runtime.InteropServices.RuntimeInformation]::FrameworkDescription; os = [Environment]::OSVersion.VersionString; pwshPath = $PwshPath; hostProcessId = $PID; realNetworkExecuted = $false; full2GiBExecuted = $false }
$testResultArray = $script:Results.ToArray()
function New-T01SelftestResultsJson {
    $obj = [ordered]@{ schemaVersion = 't01.selftest-results/1'; executedAtUtc = $finishedAtUtc; environment = $environmentInfo; pass = $script:PassCount; fail = $script:FailCount; total = ($script:PassCount + $script:FailCount); tests = $script:Results.ToArray(); artifacts = [ordered]@{ root = (Get-T01SelftestDisplayPath $artifactsDir); evidenceDir = (Get-T01SelftestDisplayPath $evidenceDir); logsDir = (Get-T01SelftestDisplayPath $logsDir) } }
    return ($obj | ConvertTo-Json -Depth 30)
}

# Pre-write check: the report/results text itself must not contain the synthetic secrets.
$reportCandidate = New-T01SelftestReportText
$resultsCandidate = New-T01SelftestResultsJson
$reportSecrets = @($mainPassword, $wrongPassword, $protectedBlob, $mockUser)
$reportLeak = $false
foreach ($s in $reportSecrets) { if ($reportCandidate.Contains($s) -or $resultsCandidate.Contains($s)) { $reportLeak = $true } }
Add-TestResult -Name '最终自测报告/结果文本不含合成凭据' -Passed (-not $reportLeak) -Detail '仅在写入前检查内存中的报告文本'
$finalReport = New-T01SelftestReportText
$finalResults = New-T01SelftestResultsJson
Write-T01Utf8File -Path $reportPath -Text $finalReport
Write-T01Utf8File -Path $resultsPath -Text $finalResults

# Re-scan the two final files plus artifacts text after writing.
$finalLeakFiles = [System.Collections.Generic.List[string]]::new()
foreach ($p in @($reportPath, $resultsPath)) {
    $txt = [IO.File]::ReadAllText($p, [Text.Encoding]::UTF8)
    foreach ($s in @($mainPassword, $wrongPassword, $mainBasic, $protectedBlob, $mockUser)) { if ($txt.Contains($s)) { $finalLeakFiles.Add([IO.Path]::GetFileName($p)) } }
}
if ($finalLeakFiles.Count -gt 0) {
    Write-Host '[FAIL] 最终报告文件重扫发现合成凭据，正在移除并标记失败。'
    $script:FailCount++; $script:PassCount--
    # Replace the last check outcome with a failure and rewrite (still without any secret detail).
    $script:Results[$script:Results.Count - 1]['passed'] = $false
    $script:Results[$script:Results.Count - 1]['detail'] = '最终报告文件重扫命中；凭据值未写入报告。'
    Write-T01Utf8File -Path $reportPath -Text (New-T01SelftestReportText)
    Write-T01Utf8File -Path $resultsPath -Text (New-T01SelftestResultsJson)
}

$finalTotal = $script:PassCount + $script:FailCount
Write-Host ''
Write-Host ("SELF-TEST SUMMARY: PASS {0} / FAIL {1} / TOTAL {2}" -f $script:PassCount, $script:FailCount, $finalTotal)
Write-Host ("REPORT: {0}" -f $reportPath)
Write-Host ("RESULTS: {0}" -f $resultsPath)
if ($script:FailCount -gt 0) { exit 1 } else { exit 0 }
