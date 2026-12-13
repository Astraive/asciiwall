#Requires -Version 7.0

 [CmdletBinding()]
 param(
     [Parameter(Mandatory = $true)]
     [string] $InstallRoot,
    [Parameter(Mandatory = $true)]
    [string] $WorkerExe,
    [Parameter(Mandatory = $true)]
    [string[]] $RuntimeDirectories,
    [Parameter(Mandatory = $false)]
    [string] $TestExecutable
 )

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
$provenancePath = Join-Path $InstallRoot 'ffmpeg-provenance.json'
if (-not (Test-Path -LiteralPath $provenancePath -PathType Leaf)) { throw 'FFmpeg provenance is missing.' }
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
$testExecutableItem = $null
if (-not [string]::IsNullOrWhiteSpace($TestExecutable)) {
    $candidate = Get-Item -LiteralPath ([IO.Path]::GetFullPath($TestExecutable))
    if ($candidate -isnot [IO.FileInfo] -or
        $candidate.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw 'TestExecutable must be a regular non-reparse file.'
    }
    $testExecutableItem = $candidate
    $runtimePaths = @($RuntimeDirectories | ForEach-Object { [IO.Path]::GetFullPath($_) })
    if ($runtimePaths -notcontains $testExecutableItem.DirectoryName) {
        throw 'TestExecutable must be in one of the AppContainer-readable runtime directories.'
    }
}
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
    # AppContainer needs only traverse access to this directory plus non-inheriting
    # read/execute ACEs on the exact staged runtime binaries and optional test executable.
    $allAppPackagesSid = [System.Security.Principal.SecurityIdentifier]::new('S-1-15-2-1')
    $directoryAcl = Get-Acl -LiteralPath $destination
    $directoryRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
        $allAppPackagesSid,
        [System.Security.AccessControl.FileSystemRights]::Traverse,
        [System.Security.AccessControl.AccessControlType]::Allow
    )
    $directoryAcl.AddAccessRule($directoryRule)
    Set-Acl -LiteralPath $destination -AclObject $directoryAcl
    foreach ($file in $filesToStage) {
        $target = Join-Path $destination $file.Name
        $fileAcl = Get-Acl -LiteralPath $target
        $fileRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            $allAppPackagesSid,
            [System.Security.AccessControl.FileSystemRights]::ReadAndExecute,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        $fileAcl.AddAccessRule($fileRule)
        Set-Acl -LiteralPath $target -AclObject $fileAcl
    }
    if ($testExecutableItem -and [string]::Equals(
        $testExecutableItem.DirectoryName,
        $destination,
        [StringComparison]::OrdinalIgnoreCase
    )) {
        $fileAcl = Get-Acl -LiteralPath $testExecutableItem.FullName
        $fileRule = [System.Security.AccessControl.FileSystemAccessRule]::new(
            $allAppPackagesSid,
            [System.Security.AccessControl.FileSystemRights]::ReadAndExecute,
            [System.Security.AccessControl.AccessControlType]::Allow
        )
        $fileAcl.AddAccessRule($fileRule)
        Set-Acl -LiteralPath $testExecutableItem.FullName -AclObject $fileAcl
    }
 }
Write-Output 'Pinned worker and FFmpeg DLLs staged with narrow AppContainer runtime ACEs; no PATH change was made.'
