#Requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $WorkerExe,
    [Parameter(Mandatory = $true)]
    [string] $InstallRoot,
    [Parameter(Mandatory = $true)]
    [string] $OutputDirectory
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$WorkerExe = [IO.Path]::GetFullPath($WorkerExe)
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
if (-not (Test-Path -LiteralPath $WorkerExe -PathType Leaf)) { throw "Missing worker executable: $WorkerExe" }
if (-not (Test-Path -LiteralPath $InstallRoot -PathType Container)) { throw "Missing FFmpeg install root: $InstallRoot" }
if (Test-Path -LiteralPath $OutputDirectory) {
    if ((Get-ChildItem -LiteralPath $OutputDirectory -Force | Measure-Object).Count -ne 0) {
        throw "Refusing to overwrite non-empty package directory: $OutputDirectory"
    }
} else {
    New-Item -ItemType Directory -Path $OutputDirectory | Out-Null
}

$provenancePath = Join-Path $InstallRoot 'ffmpeg-provenance.json'
$licensePath = Join-Path $InstallRoot 'COPYING.LGPLv2.1'
if (-not (Test-Path -LiteralPath $provenancePath -PathType Leaf)) { throw 'FFmpeg build provenance is missing.' }
if (-not (Test-Path -LiteralPath $licensePath -PathType Leaf)) { throw 'FFmpeg LGPL notice is missing.' }
$provenance = Get-Content -LiteralPath $provenancePath -Raw | ConvertFrom-Json -AsHashtable
$source = $provenance['source']
$expectedSource = [ordered]@{
    version = '9.1'
    archiveUrl = 'https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz'
    archiveSha256 = '1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433'
    archiveSignatureUrl = 'https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz.asc'
    archiveSignerFingerprint = 'FCF986EA15E6E293A5644F10B4322F04D67658D8'
    archiveSignerKeyUrl = 'https://ffmpeg.org/ffmpeg-devel.asc'
}
if ($source -isnot [System.Collections.IDictionary]) { throw 'FFmpeg release archive provenance is missing.' }
foreach ($field in $expectedSource.Keys) {
    if ($source[$field] -isnot [string] -or
        -not [string]::Equals($source[$field], $expectedSource[$field], [StringComparison]::Ordinal)) {
        throw "FFmpeg release archive provenance does not match the pinned $field."
    }
}

 $protocols = @($provenance.profile.protocols)
 if ($provenance.profile.demuxer -notcontains 'ivf' -or
     $protocols.Count -ne 0 -or
     $provenance.profile.abiVersions.avutil -ne '61.19.100' -or
     $provenance.profile.abiVersions.avcodec -ne '63.24.100' -or
     $provenance.profile.abiVersions.avformat -ne '63.16.100') {
    throw 'FFmpeg provenance does not match the reviewed IVF-only ABI profile.'
}

 $workerName = [IO.Path]::GetFileName($WorkerExe)
 if ($workerName -ne 'ascii-media-video-worker.exe') { throw 'Unexpected video-worker executable name.' }
$runtimeDlls = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'bin') -Filter '*.dll' -File | Sort-Object Name)
if ($runtimeDlls.Count -ne 3) { throw "Expected only the three FFmpeg runtime DLLs; got $($runtimeDlls.Count)." }
foreach ($dll in $runtimeDlls) {
    if ($dll.Name -notmatch '^av(codec|format|util)-\d+\.dll$') { throw "Refusing unexpected runtime DLL: $($dll.Name)" }
     $artifact = @($provenance.artifacts | Where-Object { $_.path -eq "bin/$($dll.Name)" })
     if ($artifact.Count -ne 1 -or $artifact[0].sha256 -ne (Get-FileHash -LiteralPath $dll.FullName -Algorithm SHA256).Hash.ToLowerInvariant()) {
         throw "FFmpeg DLL does not match its build provenance: $($dll.Name)"
     }
}
 Copy-Item -LiteralPath $WorkerExe -Destination (Join-Path $OutputDirectory $workerName)
 foreach ($dll in $runtimeDlls) { Copy-Item -LiteralPath $dll.FullName -Destination (Join-Path $OutputDirectory $dll.Name) }
Copy-Item -LiteralPath $licensePath -Destination (Join-Path $OutputDirectory 'COPYING.LGPLv2.1')
Copy-Item -LiteralPath $provenancePath -Destination (Join-Path $OutputDirectory 'ffmpeg-provenance.json')

$packageFiles = @(Get-ChildItem -LiteralPath $OutputDirectory -File | Sort-Object Name)
$package = [ordered]@{
    worker = $workerName
    nativeLibraries = @($runtimeDlls | ForEach-Object Name)
    loaderPolicy = 'Keep FFmpeg DLLs beside the worker executable in the application-owned package directory; never add PATH entries or install globally.'
    files = @($packageFiles | ForEach-Object {
        [ordered]@{ path = $_.Name; bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
    })
}
$package | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $OutputDirectory 'worker-package-provenance.json') -Encoding utf8
Write-Output "Worker and source-built FFmpeg runtime staged beside one another in: $OutputDirectory"
Write-Output 'Do not launch the worker with a PATH-based FFmpeg DLL fallback.'
