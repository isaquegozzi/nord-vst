# Build an actual Windows x64 MSVC NIH-plug bundle and package it for REAPER.
# No NPNO samples are read or included. Linux target/ and its bundles are untouched.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Do not emit AVX/SSE4 instructions when the bundle is meant for a 2009 CPU.
$compilerFlags = "$env:RUSTFLAGS $env:CARGO_ENCODED_RUSTFLAGS"
if (($compilerFlags -match 'target-cpu=' -and $compilerFlags -notmatch 'target-cpu=x86-64') -or
    $compilerFlags -match '\+(avx|sse4|fma|bmi)') {
    throw 'CPU tuning in RUSTFLAGS/CARGO_ENCODED_RUSTFLAGS is not safe for the old Toshiba. Use generic x86-64/SSE2.'
}

function Assert-WindowsX64Pe {
    param([Parameter(Mandatory = $true)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "Missing plugin binary: $Path"
    }

    $stream = [System.IO.File]::OpenRead($Path)
    $reader = [System.IO.BinaryReader]::new($stream)
    try {
        if ($stream.Length -lt 512 -or $reader.ReadUInt16() -ne 0x5A4D) {
            throw "Plugin binary is not a Windows PE file: $Path"
        }
        $stream.Position = 0x3C
        $peOffset = $reader.ReadInt32()
        if ($peOffset -lt 0x40 -or ($peOffset + 6) -gt $stream.Length) {
            throw "Invalid PE header offset: $Path"
        }
        $stream.Position = $peOffset
        if ($reader.ReadUInt32() -ne 0x00004550) {
            throw "Invalid PE signature: $Path"
        }
        if ($reader.ReadUInt16() -ne 0x8664) {
            throw "Plugin binary must target Windows x86_64 (AMD64): $Path"
        }
    }
    finally {
        $reader.Dispose()
    }
}

if ($env:OS -ne 'Windows_NT') {
    throw 'Run this script on 64-bit Windows with the MSVC Rust toolchain (or the GitHub Windows runner).'
}

$rustInfo = & rustc -vV
if ($LASTEXITCODE -ne 0 -or -not ($rustInfo -contains 'host: x86_64-pc-windows-msvc')) {
    throw 'The active Rust host must be x86_64-pc-windows-msvc; install/select the MSVC toolchain.'
}

$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if (-not (Test-Path -LiteralPath (Join-Path $projectRoot 'Cargo.toml') -PathType Leaf)) {
    throw "Could not find the nord-vst3 workspace at $projectRoot"
}

# Separate target directory avoids touching any Linux bundles in target/bundled.
$targetDir = Join-Path $projectRoot 'target/windows-msvc'
$bundleDir = Join-Path $targetDir 'bundled'
$sourceVst = Join-Path $bundleDir 'nord-vst3.vst3'
$sourceBinary = Join-Path $sourceVst 'Contents/x86_64-win/nord-vst3.vst3'
$sourceClap = Join-Path $bundleDir 'nord-vst3.clap'
$packageDir = Join-Path $targetDir 'package'
$stageDir = Join-Path $packageDir '_stage'
$finalVst = Join-Path $stageDir 'Nord.vst3'
$finalBinary = Join-Path $finalVst 'Contents/x86_64-win/Nord.vst3'
$zipPath = Join-Path $packageDir 'Nord-Windows-x64.zip'

$oldTargetDir = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
$env:CARGO_TARGET_DIR = $targetDir
try {
    # Require new bundles from this invocation; never package stale successes.
    if (Test-Path -LiteralPath $sourceVst) {
        Remove-Item -LiteralPath $sourceVst -Recurse -Force
    }
    if (Test-Path -LiteralPath $sourceClap) {
        Remove-Item -LiteralPath $sourceClap -Force
    }

    Push-Location $projectRoot
    try {
        & cargo xtask bundle nord-vst3 --release
        if ($LASTEXITCODE -ne 0) {
            throw "NIH-plug cargo xtask bundle failed (exit $LASTEXITCODE)."
        }
    }
    finally {
        Pop-Location
    }

    Assert-WindowsX64Pe -Path $sourceBinary

    if (Test-Path -LiteralPath $stageDir) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

    # Copy the WHOLE VST3 bundle. Renaming both names keeps the host's expected
    # outer/inner module names aligned; the compiled PE bytes stay unchanged.
    Copy-Item -LiteralPath $sourceVst -Destination $finalVst -Recurse
    $copiedBinary = Join-Path $finalVst 'Contents/x86_64-win/nord-vst3.vst3'
    Move-Item -LiteralPath $copiedBinary -Destination $finalBinary
    Assert-WindowsX64Pe -Path $finalBinary

    $archivePaths = @($finalVst)
    if (Test-Path -LiteralPath $sourceClap -PathType Leaf) {
        Assert-WindowsX64Pe -Path $sourceClap
        $finalClap = Join-Path $stageDir 'Nord.clap'
        Copy-Item -LiteralPath $sourceClap -Destination $finalClap
        $archivePaths += $finalClap
    }
    else {
        Write-Warning 'NIH-plug did not produce a CLAP bundle; packaging VST3 only.'
    }

    $unexpectedSamples = @(Get-ChildItem -LiteralPath $stageDir -Recurse -File -Filter '*.npno')
    if ($unexpectedSamples.Count -gt 0) {
        throw 'Packaging aborted: NPNO samples must never be included in the release.'
    }

    if (Test-Path -LiteralPath $zipPath) {
        Remove-Item -LiteralPath $zipPath -Force
    }
    Compress-Archive -LiteralPath $archivePaths -DestinationPath $zipPath -CompressionLevel Optimal

    # Verify that the archive really contains the unflattened Windows bundle.
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        $names = @($archive.Entries | ForEach-Object { $_.FullName.Replace('\', '/') })
        if ($names -notcontains 'Nord.vst3/Contents/x86_64-win/Nord.vst3') {
            throw 'The ZIP is missing the Windows VST3 module at the expected path.'
        }
        if (Test-Path -LiteralPath $sourceClap -PathType Leaf) {
            if ($names -notcontains 'Nord.clap') {
                throw 'The ZIP is missing the compiled CLAP module.'
            }
        }
        if (@($names | Where-Object { $_ -match '(?i)\.npno$' }).Count -gt 0) {
            throw 'The ZIP unexpectedly contains an NPNO sample.'
        }
    }
    finally {
        $archive.Dispose()
    }

    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash
    Write-Host "Windows x64 VST3 verified: $finalBinary"
    Write-Host "Package: $zipPath"
    Write-Host "SHA256: $hash"
}
finally {
    if ($null -eq $oldTargetDir) {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    }
    else {
        $env:CARGO_TARGET_DIR = $oldTargetDir
    }
}
