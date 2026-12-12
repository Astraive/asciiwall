#Requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $Root,
    [Parameter(Mandatory = $true)]
    [string] $Msys2Root,
    [string] $CacheRoot = (Join-Path $env:LOCALAPPDATA 'Astraive\llvm-cache')
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
Set-StrictMode -Version Latest
 Import-Module (Join-Path $PSScriptRoot 'DumpbinImports.psm1') -Force

$version = '20.1.8'
$archiveName = 'clang+llvm-20.1.8-x86_64-pc-windows-msvc.tar.xz'
$archiveUrl = "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/$archiveName"
$archiveSha256 = 'f229769f11d6a6edc8ada599c0cda964b7dee6ab1a08c6cf9dd7f513e85b107f'
$rootPath = [IO.Path]::GetFullPath($Root)
$cachePath = [IO.Path]::GetFullPath($CacheRoot)
if (Test-Path -LiteralPath $rootPath) {
    if ((Get-ChildItem -LiteralPath $rootPath -Force | Measure-Object).Count -ne 0) { throw "Refusing to overwrite non-empty LLVM root: $rootPath" }
} else {
    New-Item -ItemType Directory -Path $rootPath | Out-Null
}
New-Item -ItemType Directory -Force -Path $cachePath | Out-Null

$archive = Join-Path $cachePath $archiveName
if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
    Invoke-WebRequest -Uri $archiveUrl -OutFile "$archive.partial"
    $downloadHash = (Get-FileHash -LiteralPath "$archive.partial" -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($downloadHash -ne $archiveSha256) {
        Remove-Item -LiteralPath "$archive.partial" -Force
        throw "LLVM archive SHA-256 mismatch: $downloadHash"
    }
    Move-Item -LiteralPath "$archive.partial" -Destination $archive
}
$archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -ne $archiveSha256) { throw "Cached LLVM archive SHA-256 mismatch: $archiveHash" }

 $tar = Join-Path $Msys2Root 'usr\bin\tar.exe'
 $cygpath = Join-Path $Msys2Root 'usr\bin\cygpath.exe'
 if (-not (Test-Path -LiteralPath $tar -PathType Leaf)) { throw "Missing isolated MSYS2 tar: $tar" }
 if (-not (Test-Path -LiteralPath $cygpath -PathType Leaf)) { throw "Missing isolated MSYS2 cygpath: $cygpath" }
 if ($env:VCToolsVersion -ne '14.44.35207' -or -not $env:VCToolsInstallDir) {
     throw "LLVM import inspection requires the pinned MSVC 14.44.35207 Developer PowerShell environment; found '$($env:VCToolsVersion)'."
 }
 $dumpbin = Join-Path $env:VCToolsInstallDir 'bin\Hostx64\x64\dumpbin.exe'
 if (-not (Test-Path -LiteralPath $dumpbin -PathType Leaf)) { throw "Missing pinned MSVC import inspector: $dumpbin" }
 # Bindgen discovers both libclang and a clang driver for system include paths.
 # Extract both from the same verified release, along with its resource headers.
 $patterns = @(
     'clang+llvm-20.1.8-x86_64-pc-windows-msvc/bin/clang.exe',
     'clang+llvm-20.1.8-x86_64-pc-windows-msvc/bin/libclang.dll',
     'clang+llvm-20.1.8-x86_64-pc-windows-msvc/lib/clang/20/include'
 )
 $previousArgConvExcl = $env:MSYS2_ARG_CONV_EXCL
 $stagingRoot = Join-Path (Split-Path -Parent $rootPath) ('.llvm-extract-' + [Guid]::NewGuid().ToString('N'))
 try {
     $env:MSYS2_ARG_CONV_EXCL = '*'
     $archiveUnixOutput = & $cygpath -u $archive 2>&1
     if ($LASTEXITCODE -ne 0) { throw 'Could not convert verified LLVM archive path to MSYS format.' }
     $archiveUnix = ($archiveUnixOutput | Select-Object -First 1).Trim()
     $stagingUnixOutput = & $cygpath -u $stagingRoot 2>&1
     if ($LASTEXITCODE -ne 0) { throw 'Could not convert temporary LLVM extraction path to MSYS format.' }
     $stagingUnix = ($stagingUnixOutput | Select-Object -First 1).Trim()
     New-Item -ItemType Directory -Path $stagingRoot | Out-Null
     $extractArguments = @('-xJf', $archiveUnix, '-C', $stagingUnix, '--strip-components=1', '--no-same-owner', '--no-same-permissions') + $patterns
     & $tar @extractArguments
     if ($LASTEXITCODE -ne 0) { throw "Pinned LLVM resource extraction failed ($LASTEXITCODE); the verified archive was preserved." }
     foreach ($relativePath in @('bin\clang.exe', 'bin\libclang.dll', 'lib\clang\20\include')) {
         if (-not (Test-Path -LiteralPath (Join-Path $stagingRoot $relativePath))) { throw "Missing extracted pinned LLVM resource: $relativePath" }
     }
     $expectedSystemDependencies = @('advapi32.dll', 'kernel32.dll', 'ntdll.dll', 'ole32.dll', 'oleaut32.dll', 'shell32.dll', 'version.dll')
     $binaryDependencies = [ordered]@{}
     foreach ($binary in @('libclang.dll', 'clang.exe')) {
         $binaryFile = Join-Path $stagingRoot "bin\$binary"
         $dumpbinOutput = & $dumpbin '/DEPENDENTS' $binaryFile 2>&1
         if ($LASTEXITCODE -ne 0) { throw "Pinned dumpbin could not inspect $binary imports ($LASTEXITCODE)." }
         $dependencies = @(Get-DumpbinDependencies -OutputLines $dumpbinOutput)
         Assert-DumpbinAllowedImports -Actual $dependencies -Allowed $expectedSystemDependencies
         foreach ($dependency in $dependencies) {
             if (-not (Test-Path -LiteralPath (Join-Path ([Environment]::SystemDirectory) $dependency) -PathType Leaf)) {
                 throw "$binary imports an unavailable Windows system DLL: $dependency"
             }
         }
         $binaryDependencies[$binary] = $dependencies
     }
     foreach ($entry in Get-ChildItem -LiteralPath $stagingRoot -Force) {
         Move-Item -LiteralPath $entry.FullName -Destination $rootPath
     }
 } finally {
     if ($null -eq $previousArgConvExcl) { Remove-Item Env:MSYS2_ARG_CONV_EXCL -ErrorAction SilentlyContinue } else { $env:MSYS2_ARG_CONV_EXCL = $previousArgConvExcl }
     if (Test-Path -LiteralPath $stagingRoot) { Remove-Item -LiteralPath $stagingRoot -Recurse -Force }
 }
 $libclang = Join-Path $rootPath 'bin\libclang.dll'

$files = @(Get-ChildItem -LiteralPath $rootPath -File -Recurse | Sort-Object FullName)
$manifest = [ordered]@{
    version = $version
    releaseTag = "llvmorg-$version"
    url = $archiveUrl
    archiveSha256 = $archiveHash
    archiveBytes = (Get-Item -LiteralPath $archive).Length
    use = 'Pinned clang driver and libclang for bindgen; FFmpeg is compiled with the pinned MSVC toolchain.'
    libclangPath = $libclang
    clangPath = (Join-Path $rootPath 'bin\clang.exe')
    dependencyInspector = $dumpbin
    windowsDependencies = $binaryDependencies
    files = @($files | ForEach-Object {
        [ordered]@{ path = [IO.Path]::GetRelativePath($rootPath, $_.FullName).Replace('\', '/'); bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
    })
}
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $rootPath 'llvm-provenance.json') -Encoding utf8
Write-Output "Pinned LLVM 20.1.8 bindgen resources: $rootPath"
Write-Output "Set LIBCLANG_PATH=$(Join-Path $rootPath 'bin') and CLANG_PATH=$(Join-Path $rootPath 'bin\clang.exe') for Cargo/bindgen."
Write-Output "Verified archive SHA-256: $archiveHash; compressed archive bytes: $((Get-Item -LiteralPath $archive).Length)"
