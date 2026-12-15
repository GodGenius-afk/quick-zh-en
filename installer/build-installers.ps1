[CmdletBinding()]
param(
    [string]$Version = "26_1215_4",

    [ValidateSet("all", "universal", "x64", "arm64")]
    [string]$Target = "all",

    [string]$IsccPath = "",

    [switch]$SkipBuild,
    [switch]$SkipTests,
    [switch]$SkipPortable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($Version)) {
    throw "Version cannot be empty."
}
if ($Version -match '[\\/:*?"<>|]') {
    throw "Version contains invalid filename characters: $Version"
}

$scriptDir = $PSScriptRoot
$repoRoot = Split-Path -Parent $scriptDir
$issPath = Join-Path $scriptDir "quick-zh-en.iss"
$readmePath = Join-Path $scriptDir "README.txt"
$releaseOutDir = Join-Path $repoRoot ("release\" + $Version)

function Resolve-IsccExecutable {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        if (-not (Test-Path -LiteralPath $ExplicitPath -PathType Leaf)) {
            throw "Specified ISCC.exe was not found: $ExplicitPath"
        }
        return (Resolve-Path -LiteralPath $ExplicitPath).Path
    }

    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 7\ISCC.exe",
        "${env:LOCALAPPDATA}\Programs\Inno Setup 7\ISCC.exe",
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

    throw "Could not locate Inno Setup 7/6 ISCC.exe. Pass -IsccPath <path-to-ISCC.exe>."
}

function Resolve-CargoExecutable {
    $cmd = Get-Command -Name "cargo.exe" -ErrorAction SilentlyContinue
    if ($null -ne $cmd -and -not [string]::IsNullOrWhiteSpace($cmd.Source)) {
        return $cmd.Source
    }

    $fallback = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
    if (Test-Path -LiteralPath $fallback -PathType Leaf) {
        return $fallback
    }

    throw "Could not locate cargo.exe in PATH or $fallback."
}

function Resolve-VcvarsAll {
    $directCandidates = @(
        "${env:ProgramFiles(x86)}\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvarsall.bat",
        "${env:ProgramFiles(x86)}\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat",
        "${env:ProgramFiles}\Microsoft Visual Studio\18\BuildTools\VC\Auxiliary\Build\vcvarsall.bat",
        "${env:ProgramFiles}\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat"
    )

    foreach ($p in $directCandidates) {
        if (-not [string]::IsNullOrWhiteSpace($p) -and (Test-Path -LiteralPath $p -PathType Leaf)) {
            return $p
        }
    }

    foreach ($root in @("${env:ProgramFiles(x86)}\Microsoft Visual Studio", "${env:ProgramFiles}\Microsoft Visual Studio")) {
        if (Test-Path -LiteralPath $root -PathType Container) {
            $found = Get-ChildItem -Path $root -Filter "vcvarsall.bat" -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($null -ne $found) {
                return $found.FullName
            }
        }
    }

    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $installPath = & $vswhere -all -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1
        if (-not [string]::IsNullOrWhiteSpace($installPath)) {
            $candidate = Join-Path $installPath "VC\Auxiliary\Build\vcvarsall.bat"
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                return $candidate
            }
        }
    }

    throw "Could not locate Visual Studio vcvarsall.bat."
}

function Invoke-WithVcvars {
    param(
        [string]$VcvarsPath,
        [string]$ArchArg,
        [string]$Command
    )

    $cmdLine = "`"$VcvarsPath`" $ArchArg >nul && $Command"
    Push-Location -LiteralPath $repoRoot
    try {
        & cmd.exe /c $cmdLine
        if ($LASTEXITCODE -ne 0) {
            throw "Command failed (exit $LASTEXITCODE): $Command"
        }
    } finally {
        Pop-Location
    }
}

function Test-ExeNeedsWebView2Dll {
    param(
        [string]$VcvarsPath,
        [string]$ExePath
    )

    $resolvedExe = (Resolve-Path -LiteralPath $ExePath).Path
    $cmdLine = "`"$VcvarsPath`" x64 >nul && dumpbin /dependents `"$resolvedExe`""
    $output = & cmd.exe /c $cmdLine 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "dumpbin /dependents failed for $resolvedExe (exit $LASTEXITCODE)"
    }
    $text = ($output | Out-String)
    return ($text -match '(?i)WebView2Loader\.dll')
}

function Assert-Arm64LinkerAvailable {
    param([string]$VcvarsPath)

    $vcToolsBase = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $VcvarsPath))
    $msvcRoot = Join-Path $vcToolsBase "Tools\MSVC"
    if (Test-Path -LiteralPath $msvcRoot -PathType Container) {
        $arm64Link = Get-ChildItem -Path $msvcRoot -Filter "link.exe" -Recurse -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\Hostx64\\arm64\\link\.exe$' } |
            Select-Object -First 1
        if ($null -ne $arm64Link) {
            return
        }
    }

    throw "ARM64 MSVC linker (Hostx64\arm64\link.exe) is missing. Install VS Build Tools component 'Microsoft.VisualStudio.Component.VC.Tools.ARM64' in an elevated shell, then re-run."
}

$targetsToBuild = if ($Target -eq "all") {
    @("universal", "x64", "arm64")
} else {
    @($Target)
}

$needsX64 = ($targetsToBuild -contains "universal") -or ($targetsToBuild -contains "x64")
$needsArm64 = ($targetsToBuild -contains "universal") -or ($targetsToBuild -contains "arm64")

$resolvedIscc = Resolve-IsccExecutable -ExplicitPath $IsccPath
Write-Host "Using ISCC: $resolvedIscc"
$vcvarsPath = Resolve-VcvarsAll
Write-Host "Using vcvarsall: $vcvarsPath"

$cargoTargetDir = [Environment]::GetEnvironmentVariable("CARGO_TARGET_DIR")
if ([string]::IsNullOrWhiteSpace($cargoTargetDir)) {
    $cargoTargetDir = Join-Path $repoRoot "target"
}
$x64DistDir = Join-Path $repoRoot "dist"
$arm64DistDir = Join-Path $repoRoot "dist-arm64"
$x64DistExe = Join-Path $x64DistDir "quick-zh-en.exe"
$x64DistDll = Join-Path $x64DistDir "WebView2Loader.dll"
$arm64DistExe = Join-Path $arm64DistDir "quick-zh-en.exe"
$arm64DistDll = Join-Path $arm64DistDir "WebView2Loader.dll"

if (-not $SkipBuild) {
    $cargoExe = Resolve-CargoExecutable
    Write-Host "Using Cargo: $cargoExe"

    if (-not $SkipTests) {
        Write-Host "=== Running cargo test --offline ==="
        Invoke-WithVcvars -VcvarsPath $vcvarsPath -ArchArg "x64" -Command "`"$cargoExe`" test --offline"
    }

    if ($needsX64) {
        Write-Host "=== Building x64 release ==="
        Invoke-WithVcvars -VcvarsPath $vcvarsPath -ArchArg "x64" -Command "`"$cargoExe`" build --release --offline"

        if (-not (Test-Path -LiteralPath $x64DistDir -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $x64DistDir | Out-Null
        }
        $x64BuiltExe = Join-Path $cargoTargetDir "release\quick-zh-en.exe"
        Copy-Item -LiteralPath $x64BuiltExe -Destination $x64DistExe -Force

        $x64NeedsDll = Test-ExeNeedsWebView2Dll -VcvarsPath $vcvarsPath -ExePath $x64DistExe
        if ($x64NeedsDll) {
            $x64BuiltDll = Join-Path $cargoTargetDir "release\WebView2Loader.dll"
            if (-not (Test-Path -LiteralPath $x64BuiltDll -PathType Leaf)) {
                throw "x64 executable requires WebView2Loader.dll, but $x64BuiltDll was not found."
            }
            Copy-Item -LiteralPath $x64BuiltDll -Destination $x64DistDll -Force
            Write-Host "x64 staged with WebView2Loader.dll"
        } else {
            if (Test-Path -LiteralPath $x64DistDll -PathType Leaf) {
                Remove-Item -LiteralPath $x64DistDll -Force
            }
            Write-Host "x64 staged as static single-EXE (no WebView2Loader.dll required)"
        }
    }

    if ($needsArm64) {
        Assert-Arm64LinkerAvailable -VcvarsPath $vcvarsPath
        Write-Host "=== Building ARM64 release ==="
        Invoke-WithVcvars -VcvarsPath $vcvarsPath -ArchArg "amd64_arm64" -Command "`"$cargoExe`" build --release --offline --target aarch64-pc-windows-msvc"

        if (-not (Test-Path -LiteralPath $arm64DistDir -PathType Container)) {
            New-Item -ItemType Directory -Force -Path $arm64DistDir | Out-Null
        }
        $arm64BuiltExe = Join-Path $cargoTargetDir "aarch64-pc-windows-msvc\release\quick-zh-en.exe"
        Copy-Item -LiteralPath $arm64BuiltExe -Destination $arm64DistExe -Force

        $arm64NeedsDll = Test-ExeNeedsWebView2Dll -VcvarsPath $vcvarsPath -ExePath $arm64DistExe
        if ($arm64NeedsDll) {
            $arm64BuiltDll = Join-Path $cargoTargetDir "aarch64-pc-windows-msvc\release\WebView2Loader.dll"
            if (-not (Test-Path -LiteralPath $arm64BuiltDll -PathType Leaf)) {
                throw "ARM64 executable requires WebView2Loader.dll, but $arm64BuiltDll was not found."
            }
            Copy-Item -LiteralPath $arm64BuiltDll -Destination $arm64DistDll -Force
            Write-Host "ARM64 staged with WebView2Loader.dll"
        } else {
            if (Test-Path -LiteralPath $arm64DistDll -PathType Leaf) {
                Remove-Item -LiteralPath $arm64DistDll -Force
            }
            Write-Host "ARM64 staged as static single-EXE (no WebView2Loader.dll required)"
        }
    }
}

$x64HasDll = $false
if ($needsX64) {
    if (-not (Test-Path -LiteralPath $x64DistExe -PathType Leaf)) {
        throw "Missing staged x64 executable: $x64DistExe"
    }
    $x64HasDll = Test-ExeNeedsWebView2Dll -VcvarsPath $vcvarsPath -ExePath $x64DistExe
    if ($x64HasDll -and -not (Test-Path -LiteralPath $x64DistDll -PathType Leaf)) {
        throw "x64 executable requires WebView2Loader.dll, missing: $x64DistDll"
    }
}

$arm64HasDll = $false
if ($needsArm64) {
    if (-not (Test-Path -LiteralPath $arm64DistExe -PathType Leaf)) {
        throw "Missing staged ARM64 executable: $arm64DistExe"
    }
    $arm64HasDll = Test-ExeNeedsWebView2Dll -VcvarsPath $vcvarsPath -ExePath $arm64DistExe
    if ($arm64HasDll -and -not (Test-Path -LiteralPath $arm64DistDll -PathType Leaf)) {
        throw "ARM64 executable requires WebView2Loader.dll, missing: $arm64DistDll"
    }
}

$includeDllFlag = if ($x64HasDll -or $arm64HasDll) { "1" } else { "0" }

$requiredInputs = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
[void]$requiredInputs.Add($issPath)
[void]$requiredInputs.Add((Join-Path $scriptDir "ChineseTraditional.isl"))
[void]$requiredInputs.Add($readmePath)
[void]$requiredInputs.Add((Join-Path $repoRoot "assets\app.ico"))

$missingFiles = @($requiredInputs | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) } | Sort-Object)
if ($missingFiles.Count -gt 0) {
    $formatted = ($missingFiles | ForEach-Object { "  - $_" }) -join [Environment]::NewLine
    throw "Missing required input file(s):$([Environment]::NewLine)$formatted"
}

if (-not (Test-Path -LiteralPath $releaseOutDir -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $releaseOutDir | Out-Null
}

$outputFilenames = @{
    "universal" = ("QuickZhEn-Setup-{0}-Universal.exe" -f $Version)
    "x64"       = ("QuickZhEn-Setup-{0}-x64.exe" -f $Version)
    "arm64"     = ("QuickZhEn-Setup-{0}-arm64.exe" -f $Version)
}

$builtOutputs = @()
foreach ($arch in $targetsToBuild) {
    Write-Host "=== Building installer ($arch) ==="
    & $resolvedIscc "/DTargetArch=$arch" "/DAppVersion=$Version" "/DOutputDir=$releaseOutDir" "/DIncludeWebView2Dll=$includeDllFlag" $issPath
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed for TargetArch=$arch with exit code $LASTEXITCODE"
    }

    $outFile = Join-Path $releaseOutDir $outputFilenames[$arch]
    if (-not (Test-Path -LiteralPath $outFile -PathType Leaf)) {
        throw "Expected installer output was not created: $outFile"
    }
    $builtOutputs += Get-Item -LiteralPath $outFile
}

function New-PortableZip {
    param(
        [string]$ArchLabel,
        [string]$ExePath,
        [string]$DllPath,
        [bool]$NeedsDll
    )

    $zipName = "QuickZhEn-Portable-{0}-win64-{1}.zip" -f $Version, $ArchLabel
    $zipPath = Join-Path $releaseOutDir $zipName
    $stageDir = Join-Path $env:TEMP ("quick-zh-en-stage-" + $ArchLabel + "-" + [Guid]::NewGuid().ToString("N"))

    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
    try {
        Copy-Item -LiteralPath $ExePath -Destination (Join-Path $stageDir "quick-zh-en.exe") -Force
        Copy-Item -LiteralPath $readmePath -Destination (Join-Path $stageDir "README.txt") -Force
        if ($NeedsDll -and (Test-Path -LiteralPath $DllPath -PathType Leaf)) {
            Copy-Item -LiteralPath $DllPath -Destination (Join-Path $stageDir "WebView2Loader.dll") -Force
        }
        if (Test-Path -LiteralPath $zipPath -PathType Leaf) {
            Remove-Item -LiteralPath $zipPath -Force
        }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [System.IO.Compression.ZipFile]::CreateFromDirectory(
            $stageDir,
            $zipPath,
            [System.IO.Compression.CompressionLevel]::Optimal,
            $false
        )
    } finally {
        if (Test-Path -LiteralPath $stageDir) {
            Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    return (Get-Item -LiteralPath $zipPath)
}

if (-not $SkipPortable) {
    if ($needsX64) {
        Write-Host "=== Creating Portable ZIP (x64) ==="
        $builtOutputs += New-PortableZip -ArchLabel "x64" -ExePath $x64DistExe -DllPath $x64DistDll -NeedsDll $x64HasDll
    }
    if ($needsArm64) {
        Write-Host "=== Creating Portable ZIP (arm64) ==="
        $builtOutputs += New-PortableZip -ArchLabel "arm64" -ExePath $arm64DistExe -DllPath $arm64DistDll -NeedsDll $arm64HasDll
    }
}

Write-Host ""
Write-Host "=== Release $Version Summary ($releaseOutDir) ==="
foreach ($item in $builtOutputs) {
    $mb = [Math]::Round($item.Length / 1MB, 2)
    $sha = (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash
    Write-Host ("{0} | {1:N0} bytes ({2} MB) | SHA256: {3}" -f $item.Name, $item.Length, $mb, $sha)
}
