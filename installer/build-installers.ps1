[CmdletBinding()]
param(
    [string]$IsccPath = "",

    [ValidateSet("all", "universal", "x64", "arm64")]
    [string]$Target = "all"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$scriptDir = $PSScriptRoot
$repoRoot = Split-Path -Parent $scriptDir
$issPath = Join-Path $scriptDir "quick-zh-en.iss"
$releaseDir = Join-Path $repoRoot "release"

function Resolve-IsccExecutable {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified ISCC.exe was not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe",
        "${env:LOCALAPPDATA}\Programs\Inno Setup 6\ISCC.exe"
    )

    foreach ($candidate in $candidates) {
        if (-not [string]::IsNullOrWhiteSpace($candidate) -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }

    $cmd = Get-Command -Name "ISCC.exe" -ErrorAction SilentlyContinue
    if ($null -ne $cmd -and -not [string]::IsNullOrWhiteSpace($cmd.Source)) {
        return $cmd.Source
    }

    throw "Could not locate Inno Setup 6 ISCC.exe. Pass -IsccPath <path-to-ISCC.exe>."
}

$targetsToBuild = if ($Target -eq "all") {
    @("universal", "x64", "arm64")
} else {
    @($Target)
}

$outputFilenames = @{
    "universal" = "QuickZhEn-Setup-0.1.0-Universal.exe"
    "x64"       = "QuickZhEn-Setup-0.1.0-x64.exe"
    "arm64"     = "QuickZhEn-Setup-0.1.0-arm64.exe"
}

$requiredInputs = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
[void]$requiredInputs.Add($issPath)
[void]$requiredInputs.Add((Join-Path $scriptDir "ChineseTraditional.isl"))
[void]$requiredInputs.Add((Join-Path $scriptDir "README.txt"))
[void]$requiredInputs.Add((Join-Path $repoRoot "assets\app.ico"))

foreach ($arch in $targetsToBuild) {
    if ($arch -eq "universal" -or $arch -eq "x64") {
        [void]$requiredInputs.Add((Join-Path $repoRoot "dist\quick-zh-en.exe"))
        [void]$requiredInputs.Add((Join-Path $repoRoot "dist\WebView2Loader.dll"))
    }
    if ($arch -eq "universal" -or $arch -eq "arm64") {
        [void]$requiredInputs.Add((Join-Path $repoRoot "dist-arm64\quick-zh-en.exe"))
        [void]$requiredInputs.Add((Join-Path $repoRoot "dist-arm64\WebView2Loader.dll"))
    }
}

$missingFiles = @($requiredInputs | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) } | Sort-Object)
if ($missingFiles.Count -gt 0) {
    $formatted = ($missingFiles | ForEach-Object { "  - $_" }) -join [Environment]::NewLine
    throw "Missing required input file(s) for target '$Target':$([Environment]::NewLine)$formatted"
}

$resolvedIscc = Resolve-IsccExecutable -ExplicitPath $IsccPath
Write-Host "Using ISCC: $resolvedIscc"

if (-not (Test-Path -LiteralPath $releaseDir -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $releaseDir | Out-Null
}

$builtOutputs = @()
foreach ($arch in $targetsToBuild) {
    Write-Host "=== Building installer ($arch) ==="
    & $resolvedIscc "/DTargetArch=$arch" $issPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed for TargetArch=$arch with exit code $LASTEXITCODE"
    }

    $outFile = Join-Path $releaseDir $outputFilenames[$arch]
    if (-not (Test-Path -LiteralPath $outFile -PathType Leaf)) {
        throw "Expected installer output was not created: $outFile"
    }
    $builtOutputs += Get-Item -LiteralPath $outFile
}

Write-Host ""
Write-Host "=== Built Installers ==="
foreach ($item in $builtOutputs) {
    $mb = [Math]::Round($item.Length / 1MB, 2)
    Write-Host ("{0} : {1:N0} bytes ({2} MB)" -f $item.FullName, $item.Length, $mb)
}
