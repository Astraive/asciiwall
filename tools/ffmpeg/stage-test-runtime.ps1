 [CmdletBinding()]
 param(
     [Parameter(Mandatory = $true)]
     [string] $InstallRoot,
     [Parameter(Mandatory = $true)]
     [string] $WorkerExe,
     [Parameter(Mandatory = $true)]
     [string[]] $RuntimeDirectories
 )

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
$provenancePath = Join-Path $InstallRoot 'ffmpeg-provenance.json'
if (-not (Test-Path -LiteralPath $provenancePath -PathType Leaf)) { throw 'FFmpeg provenance is missing.' }
 $provenance = Get-Content -LiteralPath $provenancePath -Raw | ConvertFrom-Json
 $protocols = @($provenance.profile.protocols)
 if ($provenance.source.commit -ne '74e4393595cf2b5857f0da925c4e0dd74ea306e5' -or
     $provenance.profile.demuxer -notcontains 'ivf' -or
     $protocols.Count -ne 0 -or
     $provenance.profile.abiVersions.avutil -ne '61.19.100' -or
     $provenance.profile.abiVersions.avcodec -ne '63.24.100' -or
     $provenance.profile.abiVersions.avformat -ne '63.16.100') {
     throw 'FFmpeg provenance does not match the pinned IVF-only ABI profile.'
 }
 $dlls = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'bin') -Filter '*.dll' -File | Sort-Object Name)
 $unexpectedDlls = @($dlls | Where-Object Name -NotMatch '^av(codec|format|util)-\d+\.dll$')
 if ($dlls.Count -ne 3 -or $unexpectedDlls.Count -ne 0) {
     throw 'Expected exactly the three pinned FFmpeg runtime DLLs.'
 }
 $WorkerExe = [IO.Path]::GetFullPath($WorkerExe)
 if (-not (Test-Path -LiteralPath $WorkerExe -PathType Leaf)) { throw "Missing worker executable: $WorkerExe" }
 if ([IO.Path]::GetFileName($WorkerExe) -ne 'ascii-media-video-worker.exe') { throw 'Unexpected video-worker executable name.' }
 foreach ($directory in $RuntimeDirectories) {
     $destination = [IO.Path]::GetFullPath($directory)
     if (-not (Test-Path -LiteralPath $destination -PathType Container)) { throw "Runtime directory does not exist: $destination" }
     $filesToStage = @((Get-Item -LiteralPath $WorkerExe)) + $dlls
     foreach ($file in $filesToStage) {
         $target = Join-Path $destination $file.Name
         if ($file.Extension -ieq '.dll') {
             $artifact = @($provenance.artifacts | Where-Object { $_.path -eq "bin/$($file.Name)" })
             $sourceHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
             if ($artifact.Count -ne 1 -or $artifact[0].sha256 -ne $sourceHash) { throw "FFmpeg DLL does not match its provenance: $($file.Name)" }
         }
         if (Test-Path -LiteralPath $target -PathType Leaf) {
             $existingHash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
             $sourceHash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
             if ($existingHash -ne $sourceHash) { throw "Refusing to overwrite a different file at $target" }
         } else {
             Copy-Item -LiteralPath $file.FullName -Destination $target
         }
     }
 }
 Write-Output 'Pinned worker and FFmpeg DLLs staged beside test executable; no PATH change was made.'
