#Requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $InstallRoot,
    [Parameter(Mandatory = $true)]
    [string] $WorkerExe
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# The supplied install and worker are read-only inputs. Nothing here runs the worker.
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
$WorkerExe = [IO.Path]::GetFullPath($WorkerExe)
$stageWorker = Join-Path $PSScriptRoot 'stage-worker.ps1'
$stageRuntime = Join-Path $PSScriptRoot 'stage-test-runtime.ps1'
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("asciiwall-native-staging-" + [guid]::NewGuid().ToString('N'))
# Without -Force, an existing directory is an error and is never cleaned up by this test.
New-Item -ItemType Directory -Path $scratch -ErrorAction Stop | Out-Null
try {
    $install = Join-Path $scratch 'install'
    $bin = Join-Path $install 'bin'
    New-Item -ItemType Directory -Path $bin | Out-Null
    $inputDlls = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'bin') -Filter '*.dll' -File | Sort-Object Name)
    if ($inputDlls.Count -ne 3) { throw 'The supplied FFmpeg install must contain exactly three DLLs.' }
    foreach ($dll in $inputDlls) { Copy-Item -LiteralPath $dll.FullName -Destination $bin }
    foreach ($name in @('ffmpeg-provenance.json', 'COPYING.LGPLv2.1')) {
        Copy-Item -LiteralPath (Join-Path $InstallRoot $name) -Destination $install
    }
    $provenancePath = Join-Path $install 'ffmpeg-provenance.json'
    $originalProvenance = [IO.File]::ReadAllText($provenancePath)

    function Assert-SameFile([string] $Expected, [string] $Actual) {
        if (-not (Test-Path -LiteralPath $Actual -PathType Leaf) -or
            (Get-FileHash -LiteralPath $Expected -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $Actual -Algorithm SHA256).Hash) {
            throw "Staged file is missing or differs from input: $Actual"
        }
    }

    function Assert-Rejected([string] $Name, [string] $ExpectedMessage) {
        $package = Join-Path $scratch "package-$Name"
        $runtime = Join-Path $scratch "runtime-$Name"
        New-Item -ItemType Directory -Path $runtime | Out-Null
        foreach ($kind in @('worker', 'runtime')) {
            $caught = $null
            try {
                if ($kind -eq 'worker') {
                    & $stageWorker -WorkerExe $WorkerExe -InstallRoot $install -OutputDirectory $package | Out-Null
                } else {
                    & $stageRuntime -WorkerExe $WorkerExe -InstallRoot $install -RuntimeDirectories @($runtime) | Out-Null
                }
            } catch { $caught = $_ }
            if ($null -eq $caught) { throw "$kind staging unexpectedly accepted $Name" }
            if ($caught.Exception.Message -notlike "*$ExpectedMessage*") {
                throw "$kind staging rejected ${Name} for an unexpected reason: $($caught.Exception.Message)"
            }
        }
        if (Test-Path -LiteralPath (Join-Path $package 'worker-package-provenance.json')) {
            throw "Rejected case $Name produced a successful package manifest."
        }
    }

    $package = Join-Path $scratch 'package-good'
    & $stageWorker -WorkerExe $WorkerExe -InstallRoot $install -OutputDirectory $package | Out-Null
    $workerName = [IO.Path]::GetFileName($WorkerExe)
    Assert-SameFile $WorkerExe (Join-Path $package $workerName)
    foreach ($dll in $inputDlls) { Assert-SameFile $dll.FullName (Join-Path $package $dll.Name) }
    foreach ($name in @('ffmpeg-provenance.json', 'COPYING.LGPLv2.1')) {
        Assert-SameFile (Join-Path $InstallRoot $name) (Join-Path $package $name)
    }
    $manifestPath = Join-Path $package 'worker-package-provenance.json'
    $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -AsHashtable
    $expectedNames = @($workerName, 'ffmpeg-provenance.json', 'COPYING.LGPLv2.1') + @($inputDlls | ForEach-Object Name)
    $packageNames = @(Get-ChildItem -LiteralPath $package -File | ForEach-Object Name)
    if ((Compare-Object ($expectedNames + 'worker-package-provenance.json' | Sort-Object) ($packageNames | Sort-Object)) -or
        (Compare-Object ($expectedNames | Sort-Object) (@($manifest.files | ForEach-Object { $_.path }) | Sort-Object)) -or
        $manifest.worker -ne $workerName -or
        (Compare-Object (@($inputDlls | ForEach-Object Name) | Sort-Object) (@($manifest.nativeLibraries) | Sort-Object))) {
        throw 'Worker package contents or manifest entries do not match the expected files.'
    }
    foreach ($entry in $manifest.files) {
        $file = Get-Item -LiteralPath (Join-Path $package $entry.path)
        if ($entry.bytes -ne $file.Length -or $entry.sha256 -cne (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()) {
            throw "Worker package manifest does not match $($entry.path)."
        }
    }

    $runtime = Join-Path $scratch 'runtime-good'
    New-Item -ItemType Directory -Path $runtime | Out-Null
    # Repeat to exercise the existing-identical-file path without touching any external directory.
    for ($i = 0; $i -lt 2; $i++) {
        & $stageRuntime -WorkerExe $WorkerExe -InstallRoot $install -RuntimeDirectories @($runtime) | Out-Null
    }
    Assert-SameFile $WorkerExe (Join-Path $runtime $workerName)
    foreach ($dll in $inputDlls) { Assert-SameFile $dll.FullName (Join-Path $runtime $dll.Name) }
    $runtimeNames = @(Get-ChildItem -LiteralPath $runtime -File | ForEach-Object Name)
    if (Compare-Object (@($workerName) + @($inputDlls | ForEach-Object Name) | Sort-Object) ($runtimeNames | Sort-Object)) {
        throw 'Runtime directory contains an unexpected file set.'
    }
    $conflict = Join-Path $scratch 'runtime-conflict'
    New-Item -ItemType Directory -Path $conflict | Out-Null
    $conflictFile = Join-Path $conflict $workerName
    [IO.File]::WriteAllText($conflictFile, 'test-owned conflicting file')
    $caught = $null
    try { & $stageRuntime -WorkerExe $WorkerExe -InstallRoot $install -RuntimeDirectories @($conflict) | Out-Null }
    catch { $caught = $_ }
    if ($null -eq $caught -or $caught.Exception.Message -notlike '*Refusing to overwrite a different file*' -or
        [IO.File]::ReadAllText($conflictFile) -cne 'test-owned conflicting file') {
        throw 'Runtime staging did not preserve a conflicting file and reject it.'
    }

    Remove-Item -LiteralPath $provenancePath
    Assert-Rejected 'missing-provenance' 'provenance is missing'
    $cases = @(
        @{ name = 'git-only'; field = ''; value = ''; message = 'pinned version' },
        @{ name = 'archive-sha'; field = 'archiveSha256'; value = ('0' * 64); message = 'pinned archiveSha256' },
        @{ name = 'fingerprint'; field = 'archiveSignerFingerprint'; value = ('0' * 40); message = 'pinned archiveSignerFingerprint' },
        @{ name = 'archive-url'; field = 'archiveUrl'; value = 'https://example.invalid/ffmpeg.tar.xz'; message = 'pinned archiveUrl' },
        @{ name = 'signature-url'; field = 'archiveSignatureUrl'; value = 'https://example.invalid/ffmpeg.tar.xz.asc'; message = 'pinned archiveSignatureUrl' },
        @{ name = 'key-url'; field = 'archiveSignerKeyUrl'; value = 'https://example.invalid/key.asc'; message = 'pinned archiveSignerKeyUrl' }
    )
    foreach ($case in $cases) {
        $provenance = ConvertFrom-Json -InputObject $originalProvenance -AsHashtable
        if ($case.name -eq 'git-only') {
            # Previous production manifests recorded the Git tag alongside archive metadata,
            # but did not attest to a release-archive signature.
            $provenance.source = @{
                tag = 'n9.1'
                commit = '74e4393595cf2b5857f0da925c4e0dd74ea306e5'
                tagSignerFingerprint = 'DD1EC9E8DE085C629B3E1846B18E8928B3948D64'
                tagSignerKeyUrl = 'https://ffmpeg.org/git-tag-key.asc'
                archiveUrl = $provenance.source.archiveUrl
                archiveSha256 = $provenance.source.archiveSha256
                archiveBytes = $provenance.source.archiveBytes
            }
        } else {
            $provenance.source[$case.field] = $case.value
        }
        $provenance | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $provenancePath -Encoding utf8
        Assert-Rejected $case.name $case.message
    }
    [IO.File]::WriteAllText($provenancePath, $originalProvenance)
    $tamperedDll = Join-Path $bin $inputDlls[0].Name
    $stream = [IO.File]::Open($tamperedDll, [IO.FileMode]::Append, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.WriteByte(0) } finally { $stream.Dispose() }
    Assert-Rejected 'modified-dll' 'does not match'
    Write-Output 'Native FFmpeg worker and test-runtime staging checks passed.'
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
