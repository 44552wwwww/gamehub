#requires -Version 7.0
# GameHub T01 common helpers (PowerShell 7, no external modules).
# This file performs no network I/O. It only validates inputs, hashes/generates
# local test data, and serializes sanitized evidence/state.
Set-StrictMode -Version 2.0

$script:T01Version = '1.0.0'
$script:T01FullSizeBytes = [long]2147483648
$script:T01ToolRoot = [System.IO.Path]::GetFullPath($PSScriptRoot)
# Local artifacts (state/evidence/work/benchmarks) live in this dedicated,
# gitignored directory by default. Invoke-GameHubT01.ps1 -DataRoot can point
# at another dedicated directory; Resolve-T01ContainedPath always confines
# every artifact path beneath the selected root.
$script:T01DataRoot = [System.IO.Path]::GetFullPath((Join-Path $script:T01ToolRoot '.t01'))
$script:T01Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$script:T01SensitiveKeyPattern = '^(authorization|proxy-authorization|set-cookie|cookie|password|passwd|pwd|secret|token|access_token|refresh_token|credential|credentials|api_key|api-key)$'

function Get-T01UtcNow {
    return [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [Globalization.CultureInfo]::InvariantCulture)
}

function Get-T01HexSha256Text {
    param([Parameter(Mandatory)][AllowEmptyString()][string]$Text)
    $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
    $hash = [Security.Cryptography.SHA256]::HashData($bytes)
    return [Convert]::ToHexString($hash).ToLowerInvariant()
}

function Resolve-T01BaseUrl {
    param([AllowNull()][AllowEmptyString()][string]$BaseUrl)
    if ([string]::IsNullOrWhiteSpace($BaseUrl)) {
        throw [System.ArgumentException]::new('BaseUrl 为空：需要本机回环 OpenList/WebDAV 端点（例如 http://127.0.0.1:端口/dav）。')
    }
    $raw = $BaseUrl.Trim()
    if ($raw -match '[\x00-\x20\x7f]') { throw [System.ArgumentException]::new('BaseUrl 含有空白或控制字符。') }
    if ($raw.IndexOf('\') -ge 0) { throw [System.ArgumentException]::new('BaseUrl 不允许反斜杠。') }
    if ($raw.Contains('@')) { throw [System.ArgumentException]::new('BaseUrl 不允许包含 @ / userinfo。') }
    if ($raw.Contains('?') -or $raw.Contains('#')) { throw [System.ArgumentException]::new('BaseUrl 不允许查询串或片段。') }
    $uri = $null
    if (-not [Uri]::TryCreate($raw, [UriKind]::Absolute, [ref]$uri)) { throw [System.ArgumentException]::new('BaseUrl 不是合法的绝对 URI。') }
    if ($uri.Scheme -ne 'http' -and $uri.Scheme -ne 'https') { throw [System.ArgumentException]::new('BaseUrl 只允许 http 或 https。') }
    if ($uri.UserInfo) { throw [System.ArgumentException]::new('BaseUrl 不允许 userinfo。') }
    if ($uri.Query -or $uri.Fragment) { throw [System.ArgumentException]::new('BaseUrl 不允许查询串或片段。') }

    $hostName = $uri.DnsSafeHost
    if ($hostName.Contains('%')) { throw [System.ArgumentException]::new('BaseUrl 不允许 IPv6 区域 ID。') }
    $isLoopback = $false
    if ($hostName -ieq 'localhost') {
        $isLoopback = $true
    }
    else {
        $ip = $null
        if ([Net.IPAddress]::TryParse($hostName, [ref]$ip)) {
            if ($ip.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetwork) {
                $isLoopback = ($ip.GetAddressBytes()[0] -eq 127)
            }
            elseif ($ip.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetworkV6) {
                $isLoopback = $ip.Equals([Net.IPAddress]::IPv6Loopback)
            }
        }
    }
    if (-not $isLoopback) {
        throw [System.ArgumentException]::new('BaseUrl 只允许 localhost、127.0.0.0/8 或 ::1；拒绝其他主机。')
    }

    # Inspect the path as written, before System.Uri removes dot segments. This
    # rejects /../, /%2e%2e/, encoded slashes and empty segments outright.
    $rest = $raw.Substring($raw.IndexOf('://') + 3)
    $slashAt = $rest.IndexOf('/')
    $rawPath = '/'
    if ($slashAt -ge 0) { $rawPath = $rest.Substring($slashAt) }
    if ($rawPath -match '//') { throw [System.ArgumentException]::new('BaseUrl 路径不允许空段或 //。') }
    foreach ($seg in $rawPath.Split('/')) {
        if ($seg.Length -eq 0) { continue }
        $decoded = $null
        try { $decoded = [Uri]::UnescapeDataString($seg) } catch { throw [System.ArgumentException]::new('BaseUrl 路径编码无效。') }
        if ($decoded -eq '.' -or $decoded -eq '..') { throw [System.ArgumentException]::new('BaseUrl 路径不允许 . 或 .. 段。') }
        if ($decoded.Contains('/') -or $decoded.Contains('\')) { throw [System.ArgumentException]::new('BaseUrl 路径段不允许编码的路径分隔符。') }
        if ($decoded -match '[\x00-\x1f\x7f]') { throw [System.ArgumentException]::new('BaseUrl 路径含有控制字符。') }
    }
    $path = $uri.AbsolutePath

    $origin = $uri.GetLeftPart([UriPartial]::Authority)
    $normalized = $origin + $path.TrimEnd('/')
    $check = [Uri]$normalized
    if ($check.Scheme -ne $uri.Scheme -or $check.GetLeftPart([UriPartial]::Authority) -ne $origin) {
        throw [System.ArgumentException]::new('BaseUrl 规范化后不再是同一回环来源。')
    }
    return $normalized
}

function Split-T01TestPrefix {
    param([AllowNull()][AllowEmptyString()][string]$TestPrefix)
    if ([string]::IsNullOrWhiteSpace($TestPrefix)) { throw [System.ArgumentException]::new('TestPrefix 为空：需要用户指定的专用测试前缀。') }
    if ($TestPrefix -ne $TestPrefix.Trim()) { throw [System.ArgumentException]::new('TestPrefix 不能有首尾空白。') }
    if ($TestPrefix.StartsWith('/') -or $TestPrefix.EndsWith('/')) { throw [System.ArgumentException]::new('TestPrefix 必须是相对路径，不能以 / 开始或结束。') }
    if ($TestPrefix.Contains('\') -or $TestPrefix.Contains('//')) { throw [System.ArgumentException]::new('TestPrefix 不允许反斜杠或空段。') }
    if ($TestPrefix.Length -gt 240) { throw [System.ArgumentException]::new('TestPrefix 超过 240 个字符。') }
    $segments = $TestPrefix.Split('/')
    if ($segments.Count -gt 8) { throw [System.ArgumentException]::new('TestPrefix 最多 8 段。') }
    foreach ($seg in $segments) {
        if ($seg -notmatch '^[\p{L}\p{N}_-][\p{L}\p{N}._-]{0,63}$') {
            throw [System.ArgumentException]::new("TestPrefix 段不安全：'$seg'（只允许字母/数字/点/下划线/连字符，不能以点开头，每段 1-64 字符）。")
        }
    }
    return ,$segments
}

function Join-T01TestPrefix {
    param([Parameter(Mandatory)][string[]]$Segments)
    return ($Segments -join '/')
}

function Assert-T01LeafName {
    param([AllowNull()][AllowEmptyString()][string]$Name)
    if ([string]::IsNullOrEmpty($Name) -or $Name -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$') {
        throw [System.ArgumentException]::new("不是安全的单段名称：'$Name'")
    }
    if ($Name -eq '.' -or $Name -eq '..') { throw [System.ArgumentException]::new('名称不能是 . 或 ..') }
}

function Get-T01RunId {
    $stamp = [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss', [Globalization.CultureInfo]::InvariantCulture)
    $suffix = [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(4)).ToLowerInvariant()
    return "t01-$stamp-$suffix"
}

function Join-T01Uri {
    param(
        [Parameter(Mandatory)][string]$NormalizedBaseUrl,
        [Parameter(Mandatory)][string[]]$Segments
    )
    $base = Resolve-T01BaseUrl $NormalizedBaseUrl
    if ($Segments.Count -lt 1) { throw [System.ArgumentException]::new('至少需要一个相对路径段。') }
    $encoded = [System.Collections.Generic.List[string]]::new()
    foreach ($seg in $Segments) {
        if ([string]::IsNullOrEmpty($seg)) { throw [System.ArgumentException]::new('路径段为空。') }
        if ($seg -eq '.' -or $seg -eq '..') { throw [System.ArgumentException]::new('路径段不能是 . 或 ..。') }
        if ($seg -match '[/\\?#%]' -or $seg -match '[\x00-\x1f\x7f]') { throw [System.ArgumentException]::new("路径段含不允许字符：'$seg'") }
        if ($seg -notmatch '^[\p{L}\p{N}_-][\p{L}\p{N}._-]{0,127}$') { throw [System.ArgumentException]::new("路径段不安全：'$seg'") }
        $encoded.Add([Uri]::EscapeDataString($seg))
    }
    $baseUri = [Uri]$base
    $basePath = $baseUri.AbsolutePath
    $prefix = ''
    if ($basePath -ne '/') { $prefix = $basePath.TrimEnd('/') }
    $url = $base + '/' + ($encoded -join '/')
    $result = $null
    if (-not [Uri]::TryCreate($url, [UriKind]::Absolute, [ref]$result)) { throw [System.ArgumentException]::new('拼接后的 URI 无效。') }
    if ($result.Scheme -ne $baseUri.Scheme -or $result.GetLeftPart([UriPartial]::Authority) -ne $baseUri.GetLeftPart([UriPartial]::Authority)) {
        throw [System.ArgumentException]::new('拼接后的 URI 越过了 BaseUrl 来源。')
    }
    if (-not $result.AbsolutePath.StartsWith($prefix + '/', [System.StringComparison]::Ordinal)) {
        throw [System.ArgumentException]::new('拼接后的 URI 越过了 BaseUrl 路径。')
    }
    if ($result.Query -or $result.Fragment) { throw [System.ArgumentException]::new('拼接后的 URI 不允许查询串或片段。') }
    return $result.AbsoluteUri
}

function Get-T01CacheBustedUrl {
    param([Parameter(Mandatory)][string]$Url, [Parameter(Mandatory)][string]$Nonce)
    if ($Nonce -notmatch '^[0-9a-f]{8,32}$') { throw [System.ArgumentException]::new('缓存破坏 nonce 必须是十六进制。') }
    $uri = [Uri]$Url
    if ($uri.Query) { throw [System.ArgumentException]::new('只对无查询串的 URL 追加缓存破坏参数。') }
    return ($Url + '?t01cb=' + $Nonce)
}

function Get-T01Nonce {
    return [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(8)).ToLowerInvariant()
}

function Protect-T01Text {
    param([AllowNull()][AllowEmptyString()][string]$Text)
    if ($null -eq $Text) { return $null }
    $s = $Text
    $s = [regex]::Replace($s, '(?i)\b(Authorization|Proxy-Authorization|Set-Cookie|Cookie|Password|Passwd|Pwd|Secret|Token|Access-Token|Refresh-Token)\b(\s*[:=]\s*)[^\r\n,;]+', '$1$2[REDACTED]')
    $s = [regex]::Replace($s, '(?i)\b(Basic|Bearer)\s+[A-Za-z0-9._~+/=-]{4,}', '$1 [REDACTED]')
    $s = [regex]::Replace($s, '(?i)(\b[a-z][a-z0-9+.-]*://)[^/\s@]+@', '$1[REDACTED]@')
    $s = [regex]::Replace($s, '(?i)([?&](?:access_token|token|key|sig|signature|password|passwd)=)[^&\s]+', '$1[REDACTED]')
    return $s
}

function Protect-T01Url {
    param([AllowNull()][AllowEmptyString()][string]$Url)
    if ([string]::IsNullOrWhiteSpace($Url)) { return $Url }
    try {
        $builder = [UriBuilder]::new([Uri]$Url)
        $builder.UserName = ''
        $builder.Password = ''
        $builder.Query = ''
        $builder.Fragment = ''
        return $builder.Uri.GetComponents([UriComponents]::SchemeAndServer -bor [UriComponents]::Path, [UriFormat]::UriEscaped)
    }
    catch {
        $s = [regex]::Replace($Url, '(?i)(\b[a-z][a-z0-9+.-]*://)[^/\s@]+@', '$1')
        $s = $s.Split('?')[0].Split('#')[0]
        return $s
    }
}

function Protect-T01Evidence {
    param([AllowNull()]$Value)
    if ($null -eq $Value) { return $null }
    if ($Value -is [string]) { return (Protect-T01Text -Text $Value) }
    if ($Value -is [byte[]]) { return '[REDACTED-BYTES]' }
    if ($Value -is [System.Collections.IDictionary]) {
        $out = [ordered]@{}
        foreach ($k in @($Value.Keys)) {
            $key = [string]$k
            if ($key -match $script:T01SensitiveKeyPattern) {
                $out[$key] = '[REDACTED]'
            }
            else {
                $out[$key] = Protect-T01Evidence -Value $Value[$k]
            }
        }
        return $out
    }
    if ($Value -is [System.Collections.IEnumerable]) {
        $list = [System.Collections.Generic.List[object]]::new()
        foreach ($item in $Value) {
            $safeItem = Protect-T01Evidence -Value $item
            $list.Add($safeItem)
        }
        return ,$list.ToArray()
    }
    if ($Value -is [datetime]) { return $Value.ToUniversalTime().ToString('o') }
    if ($Value -is [datetimeoffset]) { return $Value.ToString('o') }
    if ($Value -is [ValueType]) { return $Value }
    $out = [ordered]@{}
    foreach ($p in $Value.PSObject.Properties) {
        if ($p.Name -match $script:T01SensitiveKeyPattern) { $out[$p.Name] = '[REDACTED]' }
        else { $out[$p.Name] = Protect-T01Evidence -Value $p.Value }
    }
    return $out
}

function Resolve-T01ContainedPath {
    param(
        [AllowNull()][AllowEmptyString()][string]$Path,
        [AllowNull()][AllowEmptyString()][string]$DefaultRelative,
        [string]$Root = $script:T01DataRoot
    )
    $rootFull = [IO.Path]::GetFullPath($Root).TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar)
    if ([string]::IsNullOrWhiteSpace($Path)) {
        if ([string]::IsNullOrWhiteSpace($DefaultRelative)) { throw [System.ArgumentException]::new('路径不能为空。') }
        $full = [IO.Path]::GetFullPath([IO.Path]::Combine($rootFull, $DefaultRelative))
    }
    elseif ([IO.Path]::IsPathRooted($Path)) {
        $full = [IO.Path]::GetFullPath($Path)
    }
    else {
        $full = [IO.Path]::GetFullPath([IO.Path]::Combine($rootFull, $Path))
    }
    $prefix = $rootFull.TrimEnd([IO.Path]::DirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $full.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw [System.ArgumentException]::new("产物路径必须位于 $rootFull 之下（拒绝：$full）。")
    }
    return $full
}

function Get-T01FreeBytes {
    param([Parameter(Mandatory)][string]$Path)
    $probe = $Path
    while ($probe -and -not [IO.Directory]::Exists($probe)) {
        $parent = [IO.Path]::GetDirectoryName($probe)
        if ($parent -eq $probe -or [string]::IsNullOrEmpty($parent)) { break }
        $probe = $parent
    }
    if (-not $probe) { throw [IO.IOException]::new('找不到可用于查询磁盘空间的父目录。') }
    $drive = [IO.DriveInfo]::new($probe)
    return [long]$drive.AvailableFreeSpace
}

function Get-T01BootTimeApproxUtc {
    return [DateTime]::UtcNow.AddMilliseconds(-[double][Environment]::TickCount64).ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [Globalization.CultureInfo]::InvariantCulture)
}

function Test-T01BootTimeChanged {
    # Environment.TickCount64 based approximations jitter by milliseconds between
    # processes; a real reboot moves the estimate by minutes or more.
    param([AllowNull()][AllowEmptyString()][string]$Old, [AllowNull()][AllowEmptyString()][string]$New)
    if ([string]::IsNullOrWhiteSpace($Old) -or [string]::IsNullOrWhiteSpace($New)) { return $false }
    try {
        $a = [DateTime]::Parse($Old, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind).ToUniversalTime()
        $b = [DateTime]::Parse($New, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind).ToUniversalTime()
        return ([Math]::Abs(($a - $b).TotalSeconds) -gt 300)
    }
    catch { return $false }
}

function Get-T01ProcessStartTimeUtc {
    try {
        return [Diagnostics.Process]::GetCurrentProcess().StartTime.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [Globalization.CultureInfo]::InvariantCulture)
    }
    catch { return $null }
}

function Get-T01ErrorRecord {
    param([Parameter(Mandatory)]$ErrorObject)
    $ex = $ErrorObject
    if ($ErrorObject -is [Management.Automation.ErrorRecord]) { $ex = $ErrorObject.Exception }
    $typeName = $ex.GetType().FullName
    $message = [string]$ex.Message
    if ($null -ne $ex.InnerException) {
        $typeName = $typeName + ' -> ' + $ex.InnerException.GetType().FullName
        if ($ex.InnerException.Message) { $message = $message + ' | ' + $ex.InnerException.Message }
    }
    return [ordered]@{ errorType = $typeName; errorMessage = $message }
}

function Write-T01Utf8File {
    param([Parameter(Mandatory)][string]$Path, [AllowEmptyString()][string]$Text)
    $dir = [IO.Path]::GetDirectoryName($Path)
    if ($dir) { [void][IO.Directory]::CreateDirectory($dir) }
    [IO.File]::WriteAllText($Path, $Text, $script:T01Utf8NoBom)
}

# ---------------------------------------------------------------------------
# Hashing and deterministic local data
# ---------------------------------------------------------------------------

function Get-T01FileSha256 {
    param([Parameter(Mandatory)][string]$Path)
    $fs = [IO.FileStream]::new($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read, 1048576, [IO.FileOptions]::SequentialScan)
    try {
        $hash = [Security.Cryptography.SHA256]::HashData($fs)
        return [Convert]::ToHexString($hash).ToLowerInvariant()
    }
    finally { $fs.Dispose() }
}

function Get-T01FileRangeSha256 {
    param([Parameter(Mandatory)][string]$Path, [long]$Offset, [long]$Length)
    $fs = [IO.FileStream]::new($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read, 1048576, [IO.FileOptions]::SequentialScan)
    try {
        if ($Offset -lt 0 -or $Length -le 0 -or ($Offset + $Length) -gt $fs.Length) {
            throw [ArgumentOutOfRangeException]::new('Range 超出本地基准文件。')
        }
        [void]$fs.Seek($Offset, [IO.SeekOrigin]::Begin)
        $hash = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
        try {
            $buffer = [byte[]]::new(1048576)
            $remaining = $Length
            while ($remaining -gt 0) {
                $want = [int][Math]::Min([long]$buffer.Length, $remaining)
                $n = $fs.Read($buffer, 0, $want)
                if ($n -le 0) { throw [IO.EndOfStreamException]::new('本地基准文件意外到达 EOF。') }
                $hash.AppendData($buffer, 0, $n)
                $remaining -= $n
            }
            $digest = $hash.GetHashAndReset()
            return [Convert]::ToHexString($digest).ToLowerInvariant()
        }
        finally { $hash.Dispose() }
    }
    finally { $fs.Dispose() }
}

function Initialize-T01Native {
    if ('GameHub.T01.Native' -as [type]) { return }
    $source = @'
using System;
using System.Net.Security;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace GameHub.T01
{
    public static class Native
    {
        // AES-256 in ECB mode over a little-endian 128-bit block counter is used
        // as a deterministic, seekable keystream. Not a secret; test data only.
        public static byte[] DeterministicBytes(byte[] key, long offsetBytes, int length)
        {
            if (key == null || key.Length != 32) throw new ArgumentException("AES-256 key required");
            if (offsetBytes < 0 || (offsetBytes % 16) != 0) throw new ArgumentException("offset must be a non-negative multiple of 16");
            if (length <= 0 || (length % 16) != 0 || length > 16777216) throw new ArgumentException("length must be 16..16777216 and a multiple of 16");
            byte[] counters = new byte[length];
            long start = offsetBytes / 16;
            for (int i = 0; i < length / 16; i++)
            {
                ulong v = (ulong)(start + i);
                int o = i * 16;
                for (int b = 0; b < 8; b++) counters[o + b] = (byte)(v >> (8 * b));
            }
            using (Aes aes = Aes.Create())
            {
                aes.Key = key;
                aes.Mode = CipherMode.ECB;
                aes.Padding = PaddingMode.None;
                using (ICryptoTransform enc = aes.CreateEncryptor())
                {
                    byte[] output = new byte[length];
                    enc.TransformBlock(counters, 0, length, output, 0);
                    return output;
                }
            }
        }

        // Only installed on SocketsHttpHandler after Resolve-T01BaseUrl accepted a
        // loopback endpoint and the caller explicitly passed the opt-in switch.
        public static bool AlwaysTrustCertificate(object sender, X509Certificate certificate, X509Chain chain, SslPolicyErrors errors)
        {
            return true;
        }
    }
}
'@
    Add-Type -TypeDefinition $source -Language CSharp -ErrorAction Stop
}

function Get-T01DeterministicBytes {
    param(
        [Parameter(Mandatory)][string]$Seed,
        [long]$Offset = 0,
        [int]$Length = 1048576
    )
    if ($Offset -lt 0 -or ($Offset % 16) -ne 0) { throw [ArgumentOutOfRangeException]::new('Offset 必须是非负 16 的倍数。') }
    if ($Length -le 0 -or ($Length % 16) -ne 0 -or $Length -gt 16777216) { throw [ArgumentOutOfRangeException]::new('Length 必须是 16 的倍数且不超过 16 MiB。') }
    Initialize-T01Native
    $key = [Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes('GameHub-T01-AES-CTR-v1|' + $Seed))
    $bytes = [GameHub.T01.Native]::DeterministicBytes($key, $Offset, $Length)
    return ,$bytes
}

function New-T01DeterministicFile {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][long]$SizeBytes,
        [Parameter(Mandatory)][string]$Seed,
        [int]$ChunkBytes = 1048576,
        [string]$ProgressLabel = ''
    )
    if ($SizeBytes -le 0 -or ($SizeBytes % 16) -ne 0) { throw [ArgumentOutOfRangeException]::new('SizeBytes 必须是正的 16 的倍数。') }
    if ($ChunkBytes -le 0 -or ($ChunkBytes % 16) -ne 0 -or $ChunkBytes -gt 16777216) { throw [ArgumentOutOfRangeException]::new('ChunkBytes 必须是 16 的倍数且不超过 16 MiB。') }
    $dir = [IO.Path]::GetDirectoryName($Path)
    if ($dir) { [void][IO.Directory]::CreateDirectory($dir) }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $fs = $null
    $hash = $null
    $written = [long]0
    try {
        $fs = [IO.FileStream]::new($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None, 1048576, [IO.FileOptions]::SequentialScan)
        $hash = [Security.Cryptography.IncrementalHash]::CreateHash([Security.Cryptography.HashAlgorithmName]::SHA256)
        $nextPercent = 20
        $showProgress = ($ProgressLabel -ne '') -and ($SizeBytes -ge 67108864)
        $offset = [long]0
        while ($offset -lt $SizeBytes) {
            $remaining = $SizeBytes - $offset
            $want = [int][Math]::Min([long]$ChunkBytes, $remaining)
            $buffer = Get-T01DeterministicBytes -Seed $Seed -Offset $offset -Length $want
            $hash.AppendData($buffer, 0, $want)
            $fs.Write($buffer, 0, $want)
            $written += $want
            $offset += $want
            if ($showProgress) {
                $pct = [int](($written * 100) / $SizeBytes)
                while ($pct -ge $nextPercent) {
                    Write-Host ("{0}: {1:N0} / {2:N0} bytes ({3}%)" -f $ProgressLabel, $written, $SizeBytes, $nextPercent)
                    $nextPercent += 20
                }
            }
        }
        $fs.Flush($true)
        $digestWrite = $hash.GetHashAndReset()
        $shaWrite = [Convert]::ToHexString($digestWrite).ToLowerInvariant()
    }
    finally {
        if ($hash) { $hash.Dispose() }
        if ($fs) { $fs.Dispose() }
    }
    $writeMs = $sw.ElapsedMilliseconds
    $diskLength = ([IO.FileInfo]::new($Path)).Length
    $shaDisk = Get-T01FileSha256 -Path $Path
    $attrs = [IO.File]::GetAttributes($Path)
    $sparse = (($attrs -band [IO.FileAttributes]::SparseFile) -ne 0)
    $sizeMatch = ($diskLength -eq $SizeBytes)
    $hashMatch = ($shaWrite -eq $shaDisk)
    if (-not $sizeMatch -or -not $hashMatch) {
        throw [IO.IOException]::new("本地基准生成校验失败：sizeMatch=$sizeMatch hashMatch=$hashMatch path=$Path")
    }
    $sw.Stop()
    return [ordered]@{
        path = $Path
        expectedSizeBytes = $SizeBytes
        diskLength = $diskLength
        sizeMatch = $sizeMatch
        writtenBytes = $written
        sha256DuringWrite = $shaWrite
        sha256FromDisk = $shaDisk
        sha256 = $shaDisk
        hashMatch = $hashMatch
        sparseFileAttribute = $sparse
        nonSparse = (-not $sparse)
        chunkBytes = $ChunkBytes
        seed = $Seed
        writeDurationMs = $writeMs
        hashDurationMs = ($sw.ElapsedMilliseconds - $writeMs)
        totalDurationMs = $sw.ElapsedMilliseconds
        generatedAtUtc = Get-T01UtcNow
    }
}

# ---------------------------------------------------------------------------
# State and evidence files
# ---------------------------------------------------------------------------

function Write-T01StateFile {
    param([Parameter(Mandatory)]$State, [Parameter(Mandatory)][string]$Path)
    $State['lastUpdatedAtUtc'] = Get-T01UtcNow
    $safe = Protect-T01Evidence -Value $State
    $json = $safe | ConvertTo-Json -Depth 40
    $dir = [IO.Path]::GetDirectoryName($Path)
    if ($dir) { [void][IO.Directory]::CreateDirectory($dir) }
    $tmp = "$Path.tmp-$PID"
    [IO.File]::WriteAllText($tmp, $json, $script:T01Utf8NoBom)
    [IO.File]::Move($tmp, $Path, $true)
}

function Normalize-T01ObjectRecord {
    param([Parameter(Mandatory)]$Object, [Parameter(Mandatory)]$State)
    $obj = $Object
    $name = [string]$obj['name']
    Assert-T01LeafName -Name $name
    $expectedKey = ([string]$State['testPrefix']) + '/' + ([string]$State['runId']) + '/' + $name
    if ([string]$obj['objectKey'] -ne $expectedKey) { throw [IO.InvalidDataException]::new("状态对象键与 runId/name 不一致：$($obj['objectKey'])") }
    $size = [long]$obj['sizeBytes']
    if ($size -le 0) { throw [IO.InvalidDataException]::new('状态对象长度必须为正。') }
    if ([string]$obj['sha256'] -notmatch '^[0-9a-f]{64}$') { throw [IO.InvalidDataException]::new('状态对象 SHA-256 格式无效。') }
    if ($null -eq $obj['rechecks']) { $obj['rechecks'] = @() }
    else { $obj['rechecks'] = @($obj['rechecks']) }
    if ($null -eq $obj['upload']) { $obj['upload'] = [ordered]@{ status = 'pending' } }
    if ($null -eq $obj['readback']) { $obj['readback'] = [ordered]@{ status = 'not-run' } }
    return $obj
}

function Read-T01StateFile {
    param([Parameter(Mandatory)][string]$Path)
    if (-not [IO.File]::Exists($Path)) { throw [IO.FileNotFoundException]::new("状态文件不存在：$Path", $Path) }
    $json = [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
    $state = $json | ConvertFrom-Json -AsHashtable -Depth 50 -DateKind String
    if ($state -isnot [System.Collections.IDictionary]) { throw [IO.InvalidDataException]::new('状态文件不是 JSON 对象。') }
    if ([string]$state['schemaVersion'] -ne 't01.state/1') { throw [IO.InvalidDataException]::new('不支持的状态文件 schemaVersion。') }
    $state['baseUrl'] = Resolve-T01BaseUrl -BaseUrl ([string]$state['baseUrl'])
    [void](Split-T01TestPrefix -TestPrefix ([string]$state['testPrefix']))
    if ([string]$state['runId'] -notmatch '^t01-[0-9]{8}-[0-9]{6}-[0-9a-f]{8}$') { throw [IO.InvalidDataException]::new('状态文件 runId 格式无效。') }
    $objs = @($state['objects'])
    if ($null -eq $state['objects']) { $objs = @() }
    $normalized = [System.Collections.Generic.List[object]]::new()
    foreach ($o in $objs) {
        if ($null -eq $o) { continue }
        $normalized.Add((Normalize-T01ObjectRecord -Object $o -State $state))
    }
    $state['objects'] = $normalized.ToArray()
    return $state
}

function Update-T01StateCapabilities {
    param([Parameter(Mandatory)]$State)
    $objects = @($State['objects'])
    $cap = [ordered]@{}
    $id = $State['identityProbe']
    if ($null -ne $id -and $id['status']) {
        $cap['identity'] = [ordered]@{ status = [string]$id['status']; detail = [string]$id['detail'] }
    }
    else {
        $cap['identity'] = [ordered]@{ status = 'unknown'; detail = '尚未执行只读身份探测。' }
    }

    $n = $objects.Count
    $verifiedObjs = 0
    $anyDefinitiveFailure = $false
    $readbackOkObjs = 0
    $recheckOkAll = ($n -gt 0)
    $recheckAny = $false
    $recheckFailed = $false
    $independentAll = $true
    $bootChangedAny = $false
    $uploadErrors = [System.Collections.Generic.List[string]]::new()
    foreach ($o in $objects) {
        $upload = $o['upload']
        $readback = $o['readback']
        $rechecks = @($o['rechecks'])
        $latest = $null
        if ($rechecks.Count -gt 0) { $latest = $rechecks[-1] }
        $latestFailed = ($null -ne $latest -and -not ($latest['ok'] -eq $true))
        $recheckVerified = ($null -ne $latest -and $latest['ok'] -eq $true)
        $uploadOk = ($upload['status'] -eq 'uploaded' -or $upload['status'] -eq 'confirmed-after-query') -or $recheckVerified
        if ($latestFailed) { $readbackVerified = $false }
        else { $readbackVerified = ($readback['status'] -eq 'verified') -or $recheckVerified }
        if ($uploadOk -and $readbackVerified) { $verifiedObjs++ }
        if ($upload['status'] -eq 'failed' -and -not $recheckVerified) { $anyDefinitiveFailure = $true }
        if ($readback['status'] -eq 'failed' -and -not $recheckVerified) { $anyDefinitiveFailure = $true }
        if ($latestFailed) { $anyDefinitiveFailure = $true }
        if ($readbackVerified) { $readbackOkObjs++ }
        if ($null -ne $latest) {
            $recheckAny = $true
            if (-not $latest['ok']) { $recheckFailed = $true }
            if (-not $latest['ok'] -or -not $latest['newProcess']) { $independentAll = $false }
            if ($latest['bootChanged'] -eq $true) { $bootChangedAny = $true }
        }
        elseif ($recheckFailed -eq $false) { $recheckOkAll = $false }
        if ($latest -and -not $latest['ok']) { $recheckOkAll = $false }
        if ($upload['errorType'] -or $upload['errorMessage']) {
            $uploadErrors.Add(("$($o['name']): $($upload['errorType']) $($upload['errorMessage'])"))
        }
    }

    if ($n -eq 0) {
        $cap['readWrite'] = [ordered]@{ status = 'unknown'; detail = '尚无对象写入记录。' }
        $cap['readbackTrusted'] = [ordered]@{ status = 'unknown'; detail = '尚未执行回读。' }
        $cap['restartReconnect'] = [ordered]@{ status = 'unknown'; detail = '尚无对象可在新进程 Recheck。' }
    }
    else {
        if ($verifiedObjs -eq $n) {
            $cap['readWrite'] = [ordered]@{ status = 'verified'; detail = "$n 个对象均写入成功，并由回读/复核确认。" }
        }
        elseif ($anyDefinitiveFailure) {
            $cap['readWrite'] = [ordered]@{ status = 'failed'; detail = '至少一个对象写入或回读失败；详见证据步骤。' }
        }
        else {
            $cap['readWrite'] = [ordered]@{ status = 'unknown'; detail = '写入或回读尚未全部确认。' }
        }
        if ($readbackOkObjs -eq $n) {
            $cap['readbackTrusted'] = [ordered]@{ status = 'verified'; detail = "全部 $n 个对象均经全新 HttpClient、禁缓存完整 GET，长度与 SHA-256 一致。" }
        }
        elseif ($anyDefinitiveFailure) {
            $cap['readbackTrusted'] = [ordered]@{ status = 'failed'; detail = '至少一次回读/复核失败（长度、状态或 SHA-256 不一致）。' }
        }
        else {
            $cap['readbackTrusted'] = [ordered]@{ status = 'unknown'; detail = '尚未完成全部对象的完整回读校验。' }
        }
        if ($recheckOkAll -and $independentAll -and $recheckAny) {
            $bootText = if ($bootChangedAny) { '检测到开机时间变化（跨重启）' } else { '同一启动会话内' }
            $cap['restartReconnect'] = [ordered]@{ status = 'verified'; detail = "独立新进程 Recheck 全部通过；$bootText。" }
        }
        elseif ($recheckFailed) {
            $cap['restartReconnect'] = [ordered]@{ status = 'failed'; detail = 'Recheck 发现长度或 SHA-256 不一致，详见证据。' }
        }
        else {
            $cap['restartReconnect'] = [ordered]@{ status = 'unknown'; detail = '尚未在独立新进程执行 Recheck。' }
        }
    }
    $cap['uploadResume'] = [ordered]@{ status = 'unknown'; detail = '未执行可续传上传实测；本工具不自动重发被中断的 PUT。' }
    $dr = $State['downloadResumeProbe']
    if ($null -ne $dr -and $dr['status']) {
        $cap['downloadResume'] = [ordered]@{ status = [string]$dr['status']; detail = [string]$dr['detail'] }
    }
    else {
        $cap['downloadResume'] = [ordered]@{ status = 'unknown'; detail = '尚未执行 Range 续传实测。' }
    }
    return $cap
}

function ConvertTo-T01MdCell {
    param([AllowNull()]$Value)
    if ($null -eq $Value) { return '—' }
    if ($Value -is [bool]) { if ($Value) { return '是' } else { return '否' } }
    $s = [string]$Value
    $s = $s.Replace('|', '\|').Replace("`r`n", '<br>').Replace("`n", '<br>').Replace("`r", '<br>')
    return $s
}

function ConvertTo-T01Markdown {
    param([Parameter(Mandatory)]$Evidence)
    $lines = [System.Collections.Generic.List[string]]::new()
    $capLabels = [ordered]@{ identity = '身份可识别'; readWrite = '读写'; readbackTrusted = '回读可信'; restartReconnect = '重启重连'; uploadResume = '上传续传'; downloadResume = '下载续传' }
    $statusLabels = @{ verified = '已实测通过'; unknown = '未知'; unsupported = '不支持 / 未获证实'; failed = '失败' }
    $lines.Add('# GameHub T01 验证记录')
    $lines.Add('')
    if ($Evidence['mockServerDetected'] -eq $true -or ([string]$Evidence['label']) -match '(?i)selftest|mock') {
        $lines.Add('> **离线自测（本地 mock 服务器），不是真实网盘验收。**')
        $lines.Add('')
    }
    $lines.Add('## 结论摘要')
    $lines.Add('')
    $lines.Add('| 能力 | 状态 | 实测依据 |')
    $lines.Add('|---|---|---|')
    $summary = $Evidence['summary']
    foreach ($key in $capLabels.Keys) {
        $item = $null
        if ($null -ne $summary) { $item = $summary[$key] }
        $st = '未知'
        $detail = '本记录未提供该能力结果。'
        if ($null -ne $item) {
            $rawStatus = [string]$item['status']
            if ($statusLabels.ContainsKey($rawStatus)) { $st = $statusLabels[$rawStatus] } else { $st = $rawStatus }
            if ($null -ne $item['detail']) { $detail = [string]$item['detail'] }
        }
        $lines.Add("| $($capLabels[$key]) | $(ConvertTo-T01MdCell $st) | $(ConvertTo-T01MdCell $detail) |")
    }
    $lines.Add('')
    $inv = $Evidence['invocation']
    $lines.Add('## 调用')
    $lines.Add('')
    $lines.Add('| 字段 | 值 |')
    $lines.Add('|---|---|')
    if ($null -ne $inv) {
        foreach ($k in @('mode', 'label', 'startedAtUtc', 'finishedAtUtc', 'durationMs', 'processId', 'powershellVersion', 'allowWrite', 'writePerformed', 'retriesEnabled', 'connectTimeoutSeconds', 'idleTimeoutSeconds', 'os')) {
            if ($inv.Contains($k)) { $lines.Add("| $k | $(ConvertTo-T01MdCell $inv[$k]) |") }
        }
    }
    $params = $Evidence['parameters']
    if ($null -ne $params) {
        $lines.Add('')
        $lines.Add('## 参数（不含凭据）')
        $lines.Add('')
        $lines.Add('| 参数 | 值 |')
        $lines.Add('|---|---|')
        foreach ($k in @($params.Keys)) { $lines.Add("| $k | $(ConvertTo-T01MdCell $params[$k]) |") }
    }
    $objects = @($Evidence['objects'])
    if ($objects.Count -gt 0) {
        $lines.Add('')
        $lines.Add('## 对象与本地摘要')
        $lines.Add('')
        $lines.Add('| 名称 | 对象键 | 长度（字节） | SHA-256 | 本地基准副本 | 稀疏属性 |')
        $lines.Add('|---|---|---:|---|---|---|')
        foreach ($o in $objects) {
            $lines.Add("| $(ConvertTo-T01MdCell $o['name']) | $(ConvertTo-T01MdCell $o['objectKey']) | $($o['sizeBytes']) | $($o['sha256']) | $(ConvertTo-T01MdCell $o['localBaselinePath']) | $(ConvertTo-T01MdCell $o['sparseFileAttribute']) |")
        }
    }
    $steps = @($Evidence['steps'])
    $lines.Add('')
    $lines.Add('## 步骤')
    $lines.Add('')
    if ($steps.Count -eq 0) { $lines.Add('（无步骤记录）') }
    else {
        $lines.Add('| # | phase | 操作 | 目标 | HTTP | 实际字节 | 期望字节 | SHA-256 匹配 | 耗时 ms | 结果 | 错误 |')
        $lines.Add('|---:|---|---|---|---:|---:|---:|---|---:|---|---|')
        foreach ($s in $steps) {
            $err = ''
            if ($s['errorType']) { $err = [string]$s['errorType'] }
            if ($s['errorMessage']) { $err = ($err + ' ' + [string]$s['errorMessage']).Trim() }
            $lines.Add(("| {0} | {1} | {2} | {3} | {4} | {5} | {6} | {7} | {8} | {9} | {10} |" -f `
                $s['seq'], (ConvertTo-T01MdCell $s['phase']), (ConvertTo-T01MdCell $s['operation']), (ConvertTo-T01MdCell $s['target']), `
                (ConvertTo-T01MdCell $s['httpStatus']), (ConvertTo-T01MdCell $s['bytesActual']), (ConvertTo-T01MdCell $s['expectedBytes']), `
                (ConvertTo-T01MdCell $s['shaMatch']), (ConvertTo-T01MdCell $s['durationMs']), (ConvertTo-T01MdCell $s['outcome']), (ConvertTo-T01MdCell $err)))
        }
        $lines.Add('')
        $lines.Add('步骤 JSON 还保存了 attempts、Content-Range、ETag、cache-bust nonce、每次重试的错误类型与耗时。')
    }
    $errors = @($Evidence['errors'])
    $lines.Add('')
    $lines.Add('## 失败 / 异常')
    $lines.Add('')
    if ($errors.Count -eq 0) { $lines.Add('无（本次调用层面）。步骤级失败见上表。') }
    else {
        foreach ($e in $errors) { $lines.Add("- [$($e['atUtc'])] $($e['errorType']): $($e['errorMessage'])") }
    }
    $notes = @($Evidence['notes'])
    if ($notes.Count -gt 0) {
        $lines.Add('')
        $lines.Add('## 说明')
        $lines.Add('')
        foreach ($n in $notes) { $lines.Add("- $n") }
    }
    $lines.Add('')
    $lines.Add('本记录由 JSON 脱敏后生成；不会记录密码明文、Authorization 请求头的值或 Cookie。')
    return ($lines -join "`n")
}

function Write-T01EvidenceFiles {
    param(
        [Parameter(Mandatory)]$Evidence,
        [Parameter(Mandatory)][string]$EvidenceDir,
        [Parameter(Mandatory)][string]$BaseName
    )
    [void][IO.Directory]::CreateDirectory($EvidenceDir)
    $jsonPath = Join-Path $EvidenceDir ($BaseName + '.json')
    $mdPath = Join-Path $EvidenceDir ($BaseName + '.md')
    if ($null -eq $Evidence['artifacts']) { $Evidence['artifacts'] = [ordered]@{} }
    $Evidence['artifacts']['json'] = $jsonPath
    $Evidence['artifacts']['markdown'] = $mdPath
    $safe = Protect-T01Evidence -Value $Evidence
    $json = $safe | ConvertTo-Json -Depth 40
    $md = ConvertTo-T01Markdown -Evidence $safe
    Write-T01Utf8File -Path $jsonPath -Text $json
    Write-T01Utf8File -Path $mdPath -Text $md
    return @{ Json = $jsonPath; Markdown = $mdPath }
}
