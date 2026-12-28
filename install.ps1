# wyj-code 一键安装引导脚本（Windows）—— irm <url>/install.ps1 | iex
#
# 与仓库根目录的 install.bat 不是同一个文件：那个脚本随 release 压缩包分发，假定
# wyj-code.exe 已经和它解压在同一目录，只负责"装到 %USERPROFILE%\.wyj-code\bin +
# 配置用户级 PATH"。这个脚本运行在用户还什么都没有的机器上，只做前置工作——从
# GitHub Releases 重定向解析最新版本、下载对应压缩包、校验 sha256、解压——解压完成后
# 直接调用包内那个 install.bat，把安装这一步完全交给它，不重复实现一遍。
#
# 注意：本文件必须以 **UTF-8 with BOM** 保存。GitHub Pages 以
# application/octet-stream（没有 charset）返回 .ps1，Windows PowerShell 5.1 的
# Invoke-RestMethod 在缺 charset 时按 ISO-8859-1 解码；带 BOM 时 StreamReader
# 才会识别为 UTF-8，否则中文提示会全部变成乱码。

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

# Windows PowerShell 5.1 / 旧 .NET Framework 默认可能不启用 TLS 1.2，而 GitHub 已
# 停止支持 TLS 1.0/1.1，不显式打开会直接报连接失败。
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # PowerShell 7 / 已不支持显式设置协议的运行时：忽略，使用系统默认
}

$RepoOwner = "wangyooujin"
$RepoName = "wyj-code"
$Binary = "wyj-code"
# self_update.rs::target_for 里 Windows 只映射了这一个 target。
# ARM64 Windows 通过系统 x64 模拟运行同一构建产物。
$Target = "x86_64-pc-windows-msvc"
$MaxAttempts = 3
$ProxyUrl = $env:WYJ_CODE_PROXY

# 支持标准代理环境变量：.NET Framework 的 Invoke-WebRequest 只读系统/IE 代理，
# 不会读取 HTTPS_PROXY，需要显式传给 -Proxy。
if (-not $ProxyUrl) {
    foreach ($name in @("HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy")) {
        $value = [Environment]::GetEnvironmentVariable($name)
        if ($value) {
            $ProxyUrl = $value
            break
        }
    }
}

# 可选的 GitHub 镜像前缀：GitHub 直连不可达（常见于公司网络/代理环境）时，
# 例如 $env:WYJ_CODE_MIRROR = "https://ghfast.top/"；也支持含 {url} 占位的模板。
$Mirror = $env:WYJ_CODE_MIRROR
if ($Mirror) {
    $Mirror = $Mirror.Trim()
}

function Get-NetworkHint {
    $lines = @(
        "如果无法直连 GitHub，可以在当前 PowerShell 里设置后重试：",
        "  代理： `$env:HTTPS_PROXY = 'http://127.0.0.1:7890'",
        "  镜像： `$env:WYJ_CODE_MIRROR = 'https://ghfast.top/'",
        "  指定版本： `$env:WYJ_CODE_VERSION = '0.3.46'"
    )
    return ($lines -join "`n")
}

function Fail($msg) {
    Write-Host "错误：$msg" -ForegroundColor Red
    Write-Host (Get-NetworkHint)
    Write-Host "也可以到 https://github.com/$RepoOwner/$RepoName/releases 手动下载压缩包并运行其中的 install.bat。"
    # 不要用 exit：这个脚本由 `irm | iex` 在当前 PowerShell 会话里执行，
    # exit 会直接把用户的终端窗口关掉。throw 只中止本次安装并保留窗口。
    throw "wyj-code 安装失败：$msg"
}

function Resolve-GitHubUrl([string]$Path) {
    $url = "https://github.com/$Path"
    if (-not $Mirror) {
        return $url
    }
    if ($Mirror.Contains("{url}")) {
        return $Mirror.Replace("{url}", $url)
    }
    return ($Mirror.TrimEnd("/") + "/" + $url)
}

function Resolve-GitHubApiUrl([string]$Path) {
    $url = "https://api.github.com/$Path"
    if (-not $Mirror) {
        return $url
    }
    if ($Mirror.Contains("{url}")) {
        return $Mirror.Replace("{url}", $url)
    }
    return ($Mirror.TrimEnd("/") + "/" + $url)
}

function New-WebRequestParams([string]$Uri) {
    $params = @{
        Uri = $Uri
        TimeoutSec = 30
        MaximumRedirection = 10
        UserAgent = "wyj-code-installer"
    }
    # Windows PowerShell 5.1 默认依赖 IE 引擎解析响应；干净系统上未初始化 IE 时
    # 会直接报错，-UseBasicParsing 规避。PowerShell 6+ 没有这个参数也不需要它。
    if ($PSVersionTable.PSVersion.Major -lt 6) {
        $params["UseBasicParsing"] = $true
    }
    if ($ProxyUrl) {
        $params["Proxy"] = $ProxyUrl
    }
    return $params
}

function Invoke-WebText([string]$Uri, [string]$What) {
    $lastError = $null
    for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
        try {
            $params = New-WebRequestParams -Uri $Uri
            return Invoke-WebRequest @params
        } catch {
            $lastError = $_
            if ($attempt -lt $MaxAttempts) {
                Write-Host "==> $What 失败（第 $attempt/$MaxAttempts 次）：$($_.Exception.Message)，重试中..." -ForegroundColor Yellow
                Start-Sleep -Seconds 2
            }
        }
    }
    throw $lastError
}

function Invoke-WebDownload([string]$Uri, [string]$OutFile, [string]$What) {
    $lastError = $null
    for ($attempt = 1; $attempt -le $MaxAttempts; $attempt++) {
        try {
            if (Test-Path $OutFile) {
                Remove-Item -Path $OutFile -Force -ErrorAction SilentlyContinue
            }
            $params = New-WebRequestParams -Uri $Uri
            $params["OutFile"] = $OutFile
            $params["TimeoutSec"] = 120
            Invoke-WebRequest @params
            return
        } catch {
            $lastError = $_
            if (Test-Path $OutFile) {
                Remove-Item -Path $OutFile -Force -ErrorAction SilentlyContinue
            }
            if ($attempt -lt $MaxAttempts) {
                Write-Host "==> $What 失败（第 $attempt/$MaxAttempts 次）：$($_.Exception.Message)，重试中..." -ForegroundColor Yellow
                Start-Sleep -Seconds 2
            }
        }
    }
    throw $lastError
}

function Get-FinalUri($Response) {
    # PowerShell 7：顶层 RequestMessage.RequestUri
    try {
        if ($Response.RequestMessage -and $Response.RequestMessage.RequestUri) {
            return $Response.RequestMessage.RequestUri.AbsoluteUri
        }
    } catch {}
    # PowerShell 6+：BaseResponse 是 HttpResponseMessage
    try {
        if ($Response.BaseResponse -and $Response.BaseResponse.RequestMessage -and $Response.BaseResponse.RequestMessage.RequestUri) {
            return $Response.BaseResponse.RequestMessage.RequestUri.AbsoluteUri
        }
    } catch {}
    # Windows PowerShell 5.1：BaseResponse 是 HttpWebResponse
    try {
        if ($Response.BaseResponse -and $Response.BaseResponse.ResponseUri) {
            return $Response.BaseResponse.ResponseUri.AbsoluteUri
        }
    } catch {}
    return $null
}

# 0. 架构检查。32 位 PowerShell 运行在 64 位 Windows 上时，PROCESSOR_ARCHITECTURE
#    是 x86，真实架构在 PROCESSOR_ARCHITEW6432；按真实架构判断才能装对包。
$Arch = $env:PROCESSOR_ARCHITEW6432
if (-not $Arch) {
    $Arch = $env:PROCESSOR_ARCHITECTURE
}
if ($Arch -eq "ARM64") {
    Write-Host "==> 检测到 Windows ARM64，将安装可通过 x64 模拟运行的版本"
} elseif ($Arch -ne "AMD64") {
    Fail "不支持的 Windows 架构：$Arch（仅提供 x64 构建）"
}

# 1. 版本：默认查最新 release，可用 WYJ_CODE_VERSION 环境变量指定具体版本回滚/固定
if ($env:WYJ_CODE_VERSION) {
    $Version = $env:WYJ_CODE_VERSION.Trim()
    if ($Version.StartsWith("v")) {
        $Version = $Version.Substring(1)
    }
    if ($Version -notmatch '^[0-9]') {
        Fail "无效的 WYJ_CODE_VERSION：$($env:WYJ_CODE_VERSION)"
    }
    $Tag = "v$Version"
    Write-Host "==> 使用指定版本：$Version（来自 WYJ_CODE_VERSION）"
} else {
    Write-Host "==> 查询最新版本..."
    $latestUrl = Resolve-GitHubUrl "$RepoOwner/$RepoName/releases/latest"
    $latestLocation = $null
    try {
        $latestResponse = Invoke-WebText -Uri $latestUrl -What "查询最新 release"
        $latestLocation = Get-FinalUri $latestResponse
    } catch {
        Fail "查询最新 release 失败：$latestUrl（$($_.Exception.Message)）"
    }
    $Tag = $null
    if ($latestLocation) {
        $tagMatch = [regex]::Match($latestLocation, '/releases/tag/([^/?#]+)')
        if ($tagMatch.Success) {
            $Tag = $tagMatch.Groups[1].Value
        }
    }
    if (-not $Tag) {
        # 镜像不跟随重定向或返回整页 HTML 时，再试一次 GitHub API。
        $apiUrl = Resolve-GitHubApiUrl "repos/$RepoOwner/$RepoName/releases/latest"
        try {
            $apiResponse = Invoke-WebText -Uri $apiUrl -What "查询 GitHub API"
            $apiJson = $apiResponse.Content | ConvertFrom-Json
            if ($apiJson -and $apiJson.tag_name) {
                $Tag = [string]$apiJson.tag_name
            }
        } catch {
            # 下面统一给出可操作的失败信息
        }
    }
    if (-not $Tag) {
        Fail "无法从 GitHub Releases 解析最新版本（可能被网络/镜像重定向拦截），可先设置 `$env:WYJ_CODE_VERSION 指定版本后重试。返回地址：$latestLocation"
    }
    if ($Tag -notmatch '^v[0-9]') {
        Fail "GitHub Releases 返回了无效版本 tag：$Tag"
    }
    $Version = $Tag -replace '^v', ''
    Write-Host "==> 最新版本：$Version"
}

# 2. 拼资产名（命名规则与 .github/workflows/release.yml / asset_names() 一致）
$Archive = "$Binary-$Version-$Target.zip"
$ReleaseUrl = Resolve-GitHubUrl "$RepoOwner/$RepoName/releases/download/$Tag"
$ArchiveUrl = "$ReleaseUrl/$Archive"
$Sha256Url = "$ArchiveUrl.sha256"
$SumsUrl = "$ReleaseUrl/SHA256SUMS"

# 3. 下载 + 校验 + 解压
$TmpDir = Join-Path $env:TEMP ("wyj-code-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Archive
    $Sha256Path = "$ArchivePath.sha256"

    Write-Host "==> 下载 $ArchiveUrl"
    try {
        Invoke-WebDownload -Uri $ArchiveUrl -OutFile $ArchivePath -What "下载安装包"
    } catch {
        Fail "下载安装包失败：$($_.Exception.Message)"
    }
    try {
        Invoke-WebDownload -Uri $Sha256Url -OutFile $Sha256Path -What "下载校验和"
    } catch {
        Write-Host "==> 单独校验和不存在，尝试 SHA256SUMS"
        $SumsPath = Join-Path $TmpDir "SHA256SUMS"
        try {
            Invoke-WebDownload -Uri $SumsUrl -OutFile $SumsPath -What "下载 SHA256SUMS"
        } catch {
            Fail "下载校验和文件失败：$($_.Exception.Message)"
        }
        $line = Get-Content $SumsPath | Where-Object {
            $parts = $_.Trim() -split '\s+'
            $parts.Count -ge 2 -and $parts[1].TrimStart([char]'*') -eq $Archive
        } | Select-Object -First 1
        if (-not $line) {
            Fail "SHA256SUMS 中未找到 $Archive"
        }
        Set-Content -Path $Sha256Path -Encoding ascii -Value $line
    }

    Write-Host "==> 校验 sha256"
    $shaText = Get-Content $Sha256Path -Raw
    if ($shaText -notmatch '([0-9a-fA-F]{64})') {
        Fail "校验和文件格式不正确"
    }
    $expected = $Matches[1].ToLower()
    $actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLower()
    if ($expected -ne $actual) {
        Fail "sha256 校验失败：期望 $expected，实际 $actual（安装包可能已损坏或被篡改）"
    }

    Write-Host "==> 解压"
    try {
        Expand-Archive -Path $ArchivePath -DestinationPath $TmpDir -Force
    } catch {
        Fail "解压安装包失败：$($_.Exception.Message)"
    }

    $ExtractedDir = Join-Path $TmpDir "$Binary-$Version-$Target"
    $InstallBat = Join-Path $ExtractedDir "install.bat"
    if (-not (Test-Path $InstallBat)) {
        Fail "压缩包内未找到 install.bat（归档结构异常）"
    }

    # 4. 交给压缩包里自带的 install.bat 完成实际安装（装入用户目录 + 配置 PATH）
    Write-Host "==> 执行安装..."
    Push-Location $ExtractedDir
    try {
        & cmd /c install.bat
        if ($LASTEXITCODE -ne 0) {
            Fail "install.bat 执行失败，退出码 $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }

    # install.bat 只更新注册表里的用户 PATH，当前 PowerShell 进程不会自动重新读取。
    # 这里同步刷新当前进程 PATH，让用户不用重开窗口就能直接运行 wyj-code。
    $BinDir = Join-Path $env:USERPROFILE ".wyj-code\bin"
    $pathParts = @($env:Path -split ';')
    if ($pathParts -notcontains $BinDir) {
        $env:Path = "$BinDir;$env:Path"
    }
    Write-Host "==> 安装完成，当前 PowerShell 窗口可直接运行：wyj-code" -ForegroundColor Green
} finally {
    Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
