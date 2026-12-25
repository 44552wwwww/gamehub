<#
.SYNOPSIS
  仅用于离线自测的最小回环 WebDAV mock 服务器（TcpListener，非 HttpListener）。
.DESCRIPTION
  只绑定 127.0.0.1，只模拟 OPTIONS / PROPFIND(Depth:0) / MKCOL / PUT / GET / HEAD。
  支持 Basic 认证、ETag、Range 206/Content-Range/If-Match，用于证明工具流程，
  绝不代表真实网盘验收。数据只写入 -StoreDir。不记录 Authorization 头的值。
#>
#requires -Version 7.0
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory)][int]$Port,
    [Parameter(Mandatory)][string]$StoreDir,
    [Parameter(Mandatory)][string]$LogFile,
    [Parameter(Mandatory)][string]$ReadyFile,
    [string]$StopFile = '',
    [string]$BasePath = '/dav',
    [string]$ExistingPrefix = 'GameHub/t01',
    [int]$MaxSeconds = 300,
    [switch]$IgnoreRange,
    [switch]$NoEtag,
    [switch]$NoPrincipal
)
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$user = [Environment]::GetEnvironmentVariable('T01_MOCK_USER', 'Process')
$pass = [Environment]::GetEnvironmentVariable('T01_MOCK_PASSWORD', 'Process')
if ([string]::IsNullOrEmpty($user) -or [string]::IsNullOrEmpty($pass)) { throw 'mock 凭据环境变量缺失。' }
$expectedAuth = 'Basic ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($user + ':' + $pass))

$filesRoot = [IO.Path]::GetFullPath((Join-Path $StoreDir 'files'))
[void][IO.Directory]::CreateDirectory($filesRoot)
[void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($LogFile))
[void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($ReadyFile))
$dirs = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$meta = [System.Collections.Generic.Dictionary[string, object]]::new([StringComparer]::Ordinal)

function Get-StorePath {
    param([string]$UrlPath)
    $rel = $UrlPath.TrimStart('/').Replace('/', [IO.Path]::DirectorySeparatorChar)
    $full = [IO.Path]::GetFullPath((Join-Path $filesRoot $rel))
    $rootWithSep = $filesRoot.TrimEnd([IO.Path]::DirectorySeparatorChar) + [IO.Path]::DirectorySeparatorChar
    if (-not $full.StartsWith($rootWithSep, [StringComparison]::OrdinalIgnoreCase)) { throw '路径越过 mock 存储根。' }
    return $full
}

function Add-MockDir {
    param([string]$UrlPath)
    if ($UrlPath.Length -gt 1) { $UrlPath = $UrlPath.TrimEnd('/') }
    [void]$dirs.Add($UrlPath)
    [void][IO.Directory]::CreateDirectory((Get-StorePath $UrlPath))
}

function Add-MockParentDirs {
    param([string]$UrlPath)
    $parts = $UrlPath.Trim('/').Split('/')
    $cur = ''
    foreach ($p in $parts) {
        $cur = $cur + '/' + $p
        if (-not $dirs.Contains($cur)) { return $false }
    }
    return $true
}

function Write-MockLog {
    param([string]$Line)
    try { [IO.File]::AppendAllText($LogFile, $Line + "`n", [Text.UTF8Encoding]::new($false)) } catch { }
}

function Write-HttpResponse {
    param(
        [Net.Sockets.NetworkStream]$Stream, [int]$Status, [string]$Reason,
        [System.Collections.IDictionary]$Headers, [AllowNull()][byte[]]$Body,
        [string]$FilePath = '', [long]$FileOffset = 0, [long]$FileCount = 0
    )
    $sb = [Text.StringBuilder]::new()
    [void]$sb.Append("HTTP/1.1 $Status $Reason`r`n")
    if ($null -eq $Headers) { $Headers = @{} }
    foreach ($k in $Headers.Keys) { [void]$sb.Append("${k}: $($Headers[$k])`r`n") }
    [void]$sb.Append("Server: T01-Mock`r`n")
    [void]$sb.Append("X-GameHub-T01-Mock: 1`r`n")
    [void]$sb.Append("Connection: close`r`n")
    if ($FilePath -ne '') {
        [void]$sb.Append("Content-Length: $FileCount`r`n`r`n")
        $head = [Text.Encoding]::ASCII.GetBytes($sb.ToString())
        $Stream.Write($head, 0, $head.Length)
        $fs = [IO.File]::Open($FilePath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        try {
            if ($FileOffset -gt 0) { [void]$fs.Seek($FileOffset, [IO.SeekOrigin]::Begin) }
            $buf = [byte[]]::new(65536)
            $left = $FileCount
            while ($left -gt 0) {
                $want = [int][Math]::Min([long]$buf.Length, $left)
                $n = $fs.Read($buf, 0, $want)
                if ($n -le 0) { break }
                $Stream.Write($buf, 0, $n)
                $left -= $n
            }
        }
        finally { $fs.Dispose() }
    }
    else {
        if ($null -eq $Body) { $Body = [byte[]]::new(0) }
        [void]$sb.Append("Content-Length: $($Body.Length)`r`n`r`n")
        $head = [Text.Encoding]::ASCII.GetBytes($sb.ToString())
        $Stream.Write($head, 0, $head.Length)
        if ($Body.Length -gt 0) { $Stream.Write($Body, 0, $Body.Length) }
    }
    $Stream.Flush()
}

function Read-RequestHead {
    param([Net.Sockets.NetworkStream]$Stream)
    $bytes = [System.Collections.Generic.List[byte]]::new()
    while ($true) {
        $b = $Stream.ReadByte()
        if ($b -lt 0) { return $null }
        $bytes.Add([byte]$b)
        $n = $bytes.Count
        if ($n -ge 4 -and $bytes[$n - 4] -eq 13 -and $bytes[$n - 3] -eq 10 -and $bytes[$n - 2] -eq 13 -and $bytes[$n - 1] -eq 10) { break }
        if ($n -gt 65536) { throw '请求头过大。' }
    }
    $text = [Text.Encoding]::ASCII.GetString($bytes.ToArray())
    $lines = $text.Split("`r`n")
    $parts = $lines[0].Split(' ')
    if ($parts.Length -lt 3) { return $null }
    $headers = @{}
    for ($i = 1; $i -lt $lines.Length; $i++) {
        $line = $lines[$i]
        if ($line.Length -eq 0) { continue }
        $idx = $line.IndexOf(':')
        if ($idx -le 0) { continue }
        $name = $line.Substring(0, $idx).Trim().ToLowerInvariant()
        $value = $line.Substring($idx + 1).Trim()
        if ($headers.ContainsKey($name)) { $headers[$name] = $headers[$name] + ',' + $value } else { $headers[$name] = $value }
    }
    return @{ Method = $parts[0].ToUpperInvariant(); Target = $parts[1]; Version = $parts[2]; Headers = $headers; Stream = $Stream }
}

function Read-RequestBodyBytes {
    param([Net.Sockets.NetworkStream]$Stream, [hashtable]$Headers)
    $len = 0
    if ($Headers.ContainsKey('content-length')) {
        if (-not [int]::TryParse($Headers['content-length'], [ref]$len) -or $len -lt 0) { throw 'Content-Length 无效。' }
    }
    $body = [byte[]]::new($len)
    $got = 0
    while ($got -lt $len) {
        $n = $Stream.Read($body, $got, $len - $got)
        if ($n -le 0) { throw '请求体提前结束。' }
        $got += $n
    }
    return ,$body
}

function Escape-Xml {
    param([AllowNull()][string]$Text)
    if ($null -eq $Text) { return '' }
    return [Security.SecurityElement]::Escape($Text)
}

function Write-PropfindResponse {
    param([Net.Sockets.NetworkStream]$Stream, [string]$UrlPath)
    $href = '/' + ([Uri]::EscapeDataString($UrlPath.TrimStart('/')).Replace('%2F', '/'))
    # EscapeDataString escapes '/', so rebuild href from escaped segments instead.
    $escaped = ($UrlPath.Trim('/').Split('/') | ForEach-Object { [Uri]::EscapeDataString($_) }) -join '/'
    $href = '/' + $escaped
    if ($dirs.Contains($UrlPath)) {
        $props = "<D:resourcetype><D:collection/></D:resourcetype><D:getcontentlength>0</D:getcontentlength>"
        if (-not $NoPrincipal) { $props += "<D:current-user-principal><D:href>/principals/t01-selftest/</D:href></D:current-user-principal>" }
    }
    elseif ($meta.ContainsKey($UrlPath)) {
        $m = $meta[$UrlPath]
        $etagXml = ''
        if (-not $NoEtag) { $etagXml = "<D:getetag>$(Escape-Xml $m['etag'])</D:getetag>" }
        $props = "<D:resourcetype/><D:getcontentlength>$($m['length'])</D:getcontentlength>$etagXml<D:getlastmodified>$($m['lastModified'])</D:getlastmodified>"
    }
    else {
        Write-HttpResponse -Stream $Stream -Status 404 -Reason 'Not Found' -Headers @{} -Body ([Text.Encoding]::UTF8.GetBytes('not found'))
        return 404
    }
    $display = Split-Path -Leaf $UrlPath
    $xml = "<?xml version=`"1.0`" encoding=`"utf-8`"?><D:multistatus xmlns:D=`"DAV:`"><D:response><D:href>$(Escape-Xml $href)</D:href><D:propstat><D:prop><D:displayname>$(Escape-Xml $display)</D:displayname>$props</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    Write-HttpResponse -Stream $Stream -Status 207 -Reason 'Multi-Status' -Headers @{ 'Content-Type' = 'application/xml; charset=utf-8'; 'DAV' = '1,2' } -Body ([Text.Encoding]::UTF8.GetBytes($xml))
    return 207
}

function Get-EtagForFile {
    param([string]$FilePath)
    $sha = [Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($FilePath))
    return '"' + [Convert]::ToHexString($sha).ToLowerInvariant().Substring(0, 32) + '"'
}

# Fixture: the dedicated test prefix already exists; the runId directory does not.
$baseSegs = @($BasePath.Trim('/').Split('/') | Where-Object { $_ -ne '' })
$cur = ''
foreach ($s in $baseSegs) { $cur += '/' + $s; Add-MockDir $cur }
foreach ($s in @($ExistingPrefix.Split('/') | Where-Object { $_ -ne '' })) { $cur += '/' + $s; Add-MockDir $cur }

$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
$listener.Start()
[IO.File]::WriteAllText($ReadyFile, "ready $Port", [Text.UTF8Encoding]::new($false))
Write-MockLog ("START 127.0.0.1:$Port base=$BasePath prefix=$ExistingPrefix ignoreRange=$([bool]$IgnoreRange) noEtag=$([bool]$NoEtag)")
$deadline = [DateTime]::UtcNow.AddSeconds($MaxSeconds)

try {
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($StopFile -ne '' -and [IO.File]::Exists($StopFile)) { break }
        if (-not $listener.Pending()) { Start-Sleep -Milliseconds 15; continue }
        $client = $listener.AcceptTcpClient()
        $stream = $null
        try {
            $stream = $client.GetStream()
            $stream.ReadTimeout = 45000
            $stream.WriteTimeout = 45000
            $req = Read-RequestHead -Stream $stream
            if ($null -eq $req) { continue }
            $method = $req.Method
            $target = $req.Target
            if ($target.StartsWith('http://', [StringComparison]::OrdinalIgnoreCase) -or $target.StartsWith('https://', [StringComparison]::OrdinalIgnoreCase)) {
                $target = ([Uri]$target).AbsolutePath
            }
            $qi = $target.IndexOf('?')
            if ($qi -ge 0) { $target = $target.Substring(0, $qi) }
            $urlPath = [Uri]::UnescapeDataString($target)
            if ($urlPath.Length -gt 1) { $urlPath = $urlPath.TrimEnd('/') }
            $headers = $req.Headers
            $status = 0
            $bytesOut = 0

            $auth = ''
            if ($headers.ContainsKey('authorization')) { $auth = [string]$headers['authorization'] }
            if ($auth -ne $expectedAuth) {
                Write-HttpResponse -Stream $stream -Status 401 -Reason 'Unauthorized' -Headers @{ 'WWW-Authenticate' = 'Basic realm="T01Mock"' } -Body ([byte[]]::new(0))
                $status = 401
            }
            else {
                switch ($method) {
                    'OPTIONS' {
                        $ar = if ($IgnoreRange) { 'none' } else { 'bytes' }
                        Write-HttpResponse -Stream $stream -Status 200 -Reason 'OK' -Headers @{ 'DAV' = '1,2'; 'Allow' = 'OPTIONS, PROPFIND, MKCOL, PUT, GET, HEAD'; 'Accept-Ranges' = $ar } -Body ([byte[]]::new(0))
                        $status = 200
                    }
                    'PROPFIND' {
                        [void](Read-RequestBodyBytes -Stream $stream -Headers $headers)
                        $status = Write-PropfindResponse -Stream $stream -UrlPath $urlPath
                    }
                    'MKCOL' {
                        [void](Read-RequestBodyBytes -Stream $stream -Headers $headers)
                        $parent = [IO.Path]::GetDirectoryName($urlPath).Replace('\', '/')
                        if ($parent -eq '') { $parent = '/' }
                        if ($dirs.Contains($urlPath) -or $meta.ContainsKey($urlPath)) { $status = 405; Write-HttpResponse -Stream $stream -Status 405 -Reason 'Method Not Allowed' -Headers @{} -Body ([byte[]]::new(0)) }
                        elseif (-not $dirs.Contains($parent)) { $status = 409; Write-HttpResponse -Stream $stream -Status 409 -Reason 'Conflict' -Headers @{} -Body ([byte[]]::new(0)) }
                        else {
                            Add-MockDir $urlPath
                            $status = 201
                            Write-HttpResponse -Stream $stream -Status 201 -Reason 'Created' -Headers @{} -Body ([byte[]]::new(0))
                        }
                    }
                    'PUT' {
                        $parent = [IO.Path]::GetDirectoryName($urlPath).Replace('\', '/')
                        if ($parent -eq '') { $parent = '/' }
                        if (-not $dirs.Contains($parent)) { $status = 409; Write-HttpResponse -Stream $stream -Status 409 -Reason 'Conflict' -Headers @{} -Body ([byte[]]::new(0)) }
                        else {
                            $len = 0L
                            if (-not $headers.ContainsKey('content-length') -or -not [long]::TryParse($headers['content-length'], [ref]$len) -or $len -lt 0) {
                                $status = 411; Write-HttpResponse -Stream $stream -Status 411 -Reason 'Length Required' -Headers @{} -Body ([byte[]]::new(0))
                            }
                            else {
                                $filePath = Get-StorePath $urlPath
                                [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($filePath))
                                $existBefore = [IO.File]::Exists($filePath)
                                $fs = [IO.File]::Open($filePath, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
                                $got = 0L
                                try {
                                    $buf = [byte[]]::new(262144)
                                    while ($got -lt $len) {
                                        $want = [int][Math]::Min([long]$buf.Length, $len - $got)
                                        $n = $stream.Read($buf, 0, $want)
                                        if ($n -le 0) { throw [IO.EndOfStreamException]::new('PUT body ended early') }
                                        $fs.Write($buf, 0, $n)
                                        $got += $n
                                    }
                                    $fs.Flush($true)
                                }
                                finally { $fs.Dispose() }
                                if ($got -ne $len) { throw 'PUT incomplete' }
                                $etag = Get-EtagForFile -FilePath $filePath
                                $meta[$urlPath] = @{ length = $len; etag = $etag; lastModified = ([DateTime]::UtcNow.ToString('R', [Globalization.CultureInfo]::InvariantCulture)) }
                                $status = if ($existBefore) { 204 } else { 201 }
                                $reason = if ($existBefore) { 'No Content' } else { 'Created' }
                                Write-HttpResponse -Stream $stream -Status $status -Reason $reason -Headers @{} -Body ([byte[]]::new(0))
                            }
                        }
                    }
                    { $_ -eq 'GET' -or $_ -eq 'HEAD' } {
                        $m = $null
                        if ($meta.ContainsKey($urlPath)) { $m = $meta[$urlPath] }
                        else {
                            $candidate = Get-StorePath $urlPath
                            if ([IO.File]::Exists($candidate)) {
                                $m = @{ length = [long]([IO.FileInfo]::new($candidate)).Length; etag = (Get-EtagForFile -FilePath $candidate); lastModified = ([IO.File]::GetLastWriteTimeUtc($candidate).ToString('R', [Globalization.CultureInfo]::InvariantCulture)) }
                                $meta[$urlPath] = $m
                            }
                        }
                        if ($null -eq $m) { $status = 404; Write-HttpResponse -Stream $stream -Status 404 -Reason 'Not Found' -Headers @{} -Body ([byte[]]::new(0)) }
                        else {
                            $filePath = Get-StorePath $urlPath
                            $total = [long]$m['length']
                            $etag = [string]$m['etag']
                            if ($method -eq 'GET' -and $headers.ContainsKey('range') -and -not $IgnoreRange) {
                                $rm = [regex]::Match([string]$headers['range'], '^bytes=(\d+)-(\d*)$')
                                if (-not $rm.Success) { $status = 416; Write-HttpResponse -Stream $stream -Status 416 -Reason 'Range Not Satisfiable' -Headers @{ 'Content-Range' = "bytes */$total" } -Body ([byte[]]::new(0)) }
                                else {
                                    $start = [long]$rm.Groups[1].Value
                                    $end = if ($rm.Groups[2].Value -ne '') { [long]$rm.Groups[2].Value } else { $total - 1 }
                                    if ($end -ge $total) { $end = $total - 1 }
                                    if ($start -gt $end -or $start -ge $total) { $status = 416; Write-HttpResponse -Stream $stream -Status 416 -Reason 'Range Not Satisfiable' -Headers @{ 'Content-Range' = "bytes */$total" } -Body ([byte[]]::new(0)) }
                                    elseif ($headers.ContainsKey('if-match') -and -not $NoEtag -and ([string]$headers['if-match']).Trim() -ne $etag) {
                                        $status = 412; Write-HttpResponse -Stream $stream -Status 412 -Reason 'Precondition Failed' -Headers @{} -Body ([byte[]]::new(0))
                                    }
                                    else {
                                        $rh = @{ 'Content-Type' = 'application/octet-stream'; 'Accept-Ranges' = 'bytes'; 'Content-Range' = "bytes $start-$end/$total" }
                                        if (-not $NoEtag) { $rh['ETag'] = $etag }
                                        $status = 206
                                        Write-HttpResponse -Stream $stream -Status 206 -Reason 'Partial Content' -Headers $rh -Body $null -FilePath $filePath -FileOffset $start -FileCount ($end - $start + 1)
                                        $bytesOut = $end - $start + 1
                                    }
                                }
                            }
                            else {
                                $rh = @{ 'Content-Type' = 'application/octet-stream'; 'Accept-Ranges' = $(if ($IgnoreRange) { 'none' } else { 'bytes' }) }
                                if (-not $NoEtag) { $rh['ETag'] = $etag }
                                $status = 200
                                if ($method -eq 'HEAD') { Write-HttpResponse -Stream $stream -Status 200 -Reason 'OK' -Headers $rh -Body ([byte[]]::new(0)) }
                                else { Write-HttpResponse -Stream $stream -Status 200 -Reason 'OK' -Headers $rh -Body $null -FilePath $filePath -FileOffset 0 -FileCount $total; $bytesOut = $total }
                            }
                        }
                    }
                    default {
                        $status = 405
                        Write-HttpResponse -Stream $stream -Status 405 -Reason 'Method Not Allowed' -Headers @{ 'Allow' = 'OPTIONS, PROPFIND, MKCOL, PUT, GET, HEAD' } -Body ([byte[]]::new(0))
                    }
                }
            }
            Write-MockLog ("{0} {1} {2} status={3} bytes={4}" -f (Get-Date -Format 'HH:mm:ss.fff'), $method, $urlPath, $status, $bytesOut)
        }
        catch {
            try { Write-MockLog ("{0} ERROR {1}" -f (Get-Date -Format 'HH:mm:ss.fff'), $_.Exception.GetType().Name) } catch { }
        }
        finally {
            try { if ($stream) { $stream.Dispose() } } catch { }
            try { $client.Close() } catch { }
        }
    }
}
finally {
    try { $listener.Stop() } catch { }
    Write-MockLog 'STOP'
}
