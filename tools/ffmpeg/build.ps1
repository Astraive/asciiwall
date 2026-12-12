#Requires -Version 7.0

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $BuildRoot,
    [Parameter(Mandatory = $true)]
    [string] $InstallRoot,
    [Parameter(Mandatory = $true)]
    [string] $Msys2Root,
    [string] $CacheRoot = (Join-Path $env:LOCALAPPDATA 'Astraive\ffmpeg-cache')
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
Set-StrictMode -Version Latest

$releaseVersion = '9.1'
$releaseDirectory = "ffmpeg-$releaseVersion"
$archiveName = "$releaseDirectory.tar.xz"
$sourceArchiveSha256 = '1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433'
$signerFingerprint = 'FCF986EA15E6E293A5644F10B4322F04D67658D8'
$sourceUrl = "https://ffmpeg.org/releases/$archiveName"
$signatureUrl = "$sourceUrl.asc"
$publicKeyUrl = 'https://ffmpeg.org/ffmpeg-devel.asc'
 Import-Module (Join-Path $PSScriptRoot 'GpgStatus.psm1') -Force
 Import-Module (Join-Path $PSScriptRoot 'DumpbinImports.psm1') -Force

function Invoke-Checked([string] $Exe, [string[]] $Arguments) {
    $output = & $Exe @Arguments 2>&1
    $exitCode = $LASTEXITCODE
    if ($exitCode -ne 0) {
        throw "$Exe $($Arguments -join ' ') failed ($exitCode):`n$($output -join "`n")"
    }
    return @($output | ForEach-Object { "$_" })
}


function Get-RequiredCommand([string] $Name) {
    $command = Get-Command $Name -ErrorAction SilentlyContinue
    if (-not $command) { throw "Required isolated build tool '$Name' is not on this process PATH." }
    return $command.Source
}

function Assert-EmptyOrAbsent([string] $Path) {
    if (Test-Path -LiteralPath $Path) {
        if ((Get-ChildItem -LiteralPath $Path -Force | Measure-Object).Count -ne 0) {
            throw "Refusing to overwrite non-empty path: $Path"
        }
    } else {
        New-Item -ItemType Directory -Path $Path | Out-Null
    }
}

 $BuildRoot = [IO.Path]::GetFullPath($BuildRoot)
 $InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
 $CacheRoot = [IO.Path]::GetFullPath($CacheRoot)
 $Msys2Root = [IO.Path]::GetFullPath($Msys2Root)
 $unsafePathPattern = '[^A-Za-z0-9_./:\\-]'
 if ($BuildRoot -match $unsafePathPattern -or $InstallRoot -match $unsafePathPattern -or $Msys2Root -match $unsafePathPattern) {
     throw 'BuildRoot, InstallRoot, and Msys2Root may contain only ASCII letters, digits, underscore, dot, slash, backslash, colon, and hyphen.'
 }
 $buildPrefix = $BuildRoot.TrimEnd('\') + '\'
 $installPrefix = $InstallRoot.TrimEnd('\') + '\'
 if ($BuildRoot.Equals($InstallRoot, [StringComparison]::OrdinalIgnoreCase) -or
     $BuildRoot.StartsWith($installPrefix, [StringComparison]::OrdinalIgnoreCase) -or
     $InstallRoot.StartsWith($buildPrefix, [StringComparison]::OrdinalIgnoreCase)) {
     throw 'BuildRoot and InstallRoot must be separate, non-nested paths.'
 }
 $cl = Get-RequiredCommand 'cl.exe'
 $link = Get-RequiredCommand 'link.exe'
 $lib = Get-RequiredCommand 'lib.exe'
 $dumpbin = Get-RequiredCommand 'dumpbin.exe'
 $gpg = Get-RequiredCommand 'gpg.exe'
Assert-EmptyOrAbsent $BuildRoot
Assert-EmptyOrAbsent $InstallRoot
New-Item -ItemType Directory -Force -Path $CacheRoot | Out-Null

 $bash = Join-Path $Msys2Root 'usr\bin\bash.exe'
 $make = Join-Path $Msys2Root 'usr\bin\make.exe'
 $pacman = Join-Path $Msys2Root 'usr\bin\pacman.exe'
 $tar = Join-Path $Msys2Root 'usr\bin\tar.exe'
 $msysTools = @('bash.exe', 'sh.exe', 'make.exe', 'pacman.exe', 'tar.exe', 'cygpath.exe', 'awk.exe', 'cmp.exe', 'grep.exe', 'install.exe', 'sed.exe')
 foreach ($tool in $msysTools) {
     if (-not (Test-Path -LiteralPath (Join-Path $Msys2Root "usr\bin\$tool") -PathType Leaf)) { throw "Missing isolated MSYS2 tool: $tool" }
 }
if ($env:VCToolsVersion -ne '14.44.35207') {
    throw "Expected VS MSVC 14.44.35207, found '$($env:VCToolsVersion)'. Start the matching VS Developer PowerShell."
}
 if (-not $env:WindowsSDKVersion -or $env:WindowsSDKVersion.TrimEnd('\') -ne '10.0.26100.0' -or -not $env:WindowsSdkDir) {
     throw "Expected Windows SDK 10.0.26100.0 with WindowsSdkDir set; found '$($env:WindowsSDKVersion)'."
 }
 $windowsSdkVersion = $env:WindowsSDKVersion.TrimEnd('\')
 $windowsSdkTools = Join-Path $env:WindowsSdkDir "bin\$windowsSdkVersion\x64"
 $manifestTool = Join-Path $windowsSdkTools 'mt.exe'
 if (-not (Test-Path -LiteralPath $manifestTool -PathType Leaf)) { throw "Missing Windows SDK manifest tool: $manifestTool" }
 $compilerFileVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($cl).FileVersion
 if ($compilerFileVersion -ne '19.44.35228.0') {
     throw "Expected cl.exe file version 19.44.35228.0, found '$compilerFileVersion'."
 }
 $compilerProbeRoot = Join-Path $BuildRoot 'compiler-probe'
 New-Item -ItemType Directory -Path $compilerProbeRoot | Out-Null
 $compilerProbeSource = Join-Path $compilerProbeRoot 'version-probe.c'
 $compilerProbeObject = Join-Path $compilerProbeRoot 'version-probe.obj'
 [IO.File]::WriteAllText($compilerProbeSource, "int main(void) { return 0; }`r`n", [Text.Encoding]::ASCII)
 $compilerInfo = Invoke-Checked $cl @('/Bv', '/c', $compilerProbeSource, "/Fo$compilerProbeObject")
 if (-not (Test-Path -LiteralPath $compilerProbeObject -PathType Leaf)) { throw 'MSVC version probe did not produce its expected object file.' }
 $reportedCompilerMatch = [regex]::Match(($compilerInfo -join "`n"), '(?m)Microsoft \(R\) C/C\+\+ Optimizing Compiler Version (\d+\.\d+\.\d+(?:\.\d+)?)')
 if (-not $reportedCompilerMatch.Success) { throw "Could not parse the cl.exe compiler version from the successful probe:`n$($compilerInfo -join "`n")" }
 $reportedCompilerVersion = [version]$reportedCompilerMatch.Groups[1].Value
 $expectedCompilerVersion = [version]$compilerFileVersion
 if ($reportedCompilerVersion.Major -ne $expectedCompilerVersion.Major -or
     $reportedCompilerVersion.Minor -ne $expectedCompilerVersion.Minor -or
     $reportedCompilerVersion.Build -ne $expectedCompilerVersion.Build) {
     throw "cl.exe reported compiler version $reportedCompilerVersion but its binary file version is $compilerFileVersion."
 }
 $toolVersions = [ordered]@{
     clPath = $cl
     linkPath = $link
     libPath = $lib
     dumpbinPath = $dumpbin
     windowsSdkManifestToolPath = $manifestTool
     clFileVersion = $compilerFileVersion
     gpg = (Invoke-Checked $gpg @('--version') | Select-Object -First 1)
     gpgPath = $gpg
     msys2Packages = Invoke-Checked $pacman @('-Q', 'bash', 'coreutils', 'diffutils', 'gawk', 'grep', 'make', 'msys2-runtime', 'sed', 'tar')
     make = (Invoke-Checked $make @('--version') | Select-Object -First 1)
 }

$cachedArchive = Join-Path $CacheRoot $archiveName
if (-not (Test-Path -LiteralPath $cachedArchive -PathType Leaf)) {
    Invoke-WebRequest -Uri $sourceUrl -OutFile "$cachedArchive.partial"
    $downloadHash = (Get-FileHash -LiteralPath "$cachedArchive.partial" -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($downloadHash -ne $sourceArchiveSha256) {
        Remove-Item -LiteralPath "$cachedArchive.partial" -Force
        throw "FFmpeg source archive SHA-256 mismatch: $downloadHash"
    }
    Move-Item -LiteralPath "$cachedArchive.partial" -Destination $cachedArchive
}
# Verify and extract the same build-local copy, not a mutable shared-cache entry.
$archive = Join-Path $BuildRoot $archiveName
Copy-Item -LiteralPath $cachedArchive -Destination $archive
$archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -ne $sourceArchiveSha256) { throw "Cached FFmpeg source archive SHA-256 mismatch: $archiveHash" }

$keyHome = Join-Path $BuildRoot 'gnupg'
$keyFile = Join-Path $BuildRoot 'ffmpeg-devel.asc'
$signatureFile = Join-Path $BuildRoot "$archiveName.asc"
New-Item -ItemType Directory -Path $keyHome | Out-Null
$gpgHome = $keyHome
$gpgKeyFile = $keyFile
$gpgSignatureFile = $signatureFile
$gpgArchive = $archive
$gpgDirectory = Split-Path -Parent $gpg
if (Test-Path -LiteralPath (Join-Path $gpgDirectory 'msys-2.0.dll') -PathType Leaf) {
    # Convert with GPG's own MSYS mount table, not the separate build MSYS2 installation.
    $gpgCygpath = Join-Path $gpgDirectory 'cygpath.exe'
    if (-not (Test-Path -LiteralPath $gpgCygpath -PathType Leaf)) { throw "MSYS GnuPG requires its companion cygpath.exe: $gpgCygpath" }
    $gpgHome = (Invoke-Checked $gpgCygpath @('-u', $keyHome) | Select-Object -First 1).Trim()
    $gpgKeyFile = (Invoke-Checked $gpgCygpath @('-u', $keyFile) | Select-Object -First 1).Trim()
    $gpgSignatureFile = (Invoke-Checked $gpgCygpath @('-u', $signatureFile) | Select-Object -First 1).Trim()
    $gpgArchive = (Invoke-Checked $gpgCygpath @('-u', $archive) | Select-Object -First 1).Trim()
}
Invoke-WebRequest -Uri $publicKeyUrl -OutFile $keyFile
Invoke-WebRequest -Uri $signatureUrl -OutFile $signatureFile
$gpgOptions = @('--no-options', '--batch', '--homedir', $gpgHome, '--no-auto-key-retrieve')
Invoke-Checked $gpg ($gpgOptions + @('--import', $gpgKeyFile)) | Out-Null
$verification = Invoke-Checked $gpg ($gpgOptions + @('--status-fd', '1', '--verify', $gpgSignatureFile, $gpgArchive))
if ($verification -cmatch '^\[GNUPG:\] (?:BADSIG|ERRSIG|EXPSIG|EXPKEYSIG|REVKEYSIG|KEYEXPIRED|SIGEXPIRED)(?:\s|$)') {
    throw "GnuPG reported an invalid, expired, or revoked FFmpeg release signature:`n$($verification -join "`n")"
}
Assert-PinnedSignatureStatus -OutputLines $verification -PinnedFingerprint $signerFingerprint

 $cygpath = Join-Path $Msys2Root 'usr\bin\cygpath.exe'
 $extractRoot = Join-Path $BuildRoot 'source'
 New-Item -ItemType Directory -Path $extractRoot | Out-Null
 $tarArchive = (Invoke-Checked $cygpath @('-u', $archive) | Select-Object -First 1).Trim()
 $tarDestination = (Invoke-Checked $cygpath @('-u', $extractRoot) | Select-Object -First 1).Trim()
 $previousTarOptions = $env:TAR_OPTIONS
 try {
     Remove-Item Env:TAR_OPTIONS -ErrorAction SilentlyContinue
     # Keep tar's default path protections and extract only the pinned release directory.
     Invoke-Checked $tar @('--extract', '--xz', '--no-same-owner', '--no-same-permissions',
         '--file', $tarArchive, '--directory', $tarDestination, '--', $releaseDirectory) | Out-Null
 } finally {
     if ($null -eq $previousTarOptions) { Remove-Item Env:TAR_OPTIONS -ErrorAction SilentlyContinue } else { $env:TAR_OPTIONS = $previousTarOptions }
 }
 $source = Join-Path $extractRoot $releaseDirectory
 $bashSource = (Invoke-Checked $cygpath @('-u', $source) | Select-Object -First 1).Trim()
 $bashPrefix = (Invoke-Checked $cygpath @('-u', $InstallRoot) | Select-Object -First 1).Trim()
 $vsToolsDirectory = Split-Path -Parent $cl
 foreach ($toolPath in @($link, $lib, $dumpbin)) {
     if (-not [string]::Equals((Split-Path -Parent $toolPath), $vsToolsDirectory, [StringComparison]::OrdinalIgnoreCase)) {
         throw "MSVC tools must all come from the same pinned tool directory: $toolPath"
     }
 }
 $bashVsTools = (Invoke-Checked $cygpath @('-u', $vsToolsDirectory) | Select-Object -First 1).Trim()
 $bashSdkTools = (Invoke-Checked $cygpath @('-u', $windowsSdkTools) | Select-Object -First 1).Trim()
 $configure = @(
     './configure', '--target-os=win64', '--toolchain=msvc', '--cc=cl', '--ld=link', '--ar=lib', '--nm=dumpbin',
     "--prefix=$bashPrefix", "--bindir=$bashPrefix/bin", "--libdir=$bashPrefix/lib", "--shlibdir=$bashPrefix/bin", "--incdir=$bashPrefix/include",
     '--disable-all', '--disable-autodetect', '--disable-network', '--disable-protocols', '--disable-static', '--enable-shared', '--enable-avcodec', '--enable-avformat',
     '--disable-programs', '--disable-doc', '--disable-debug', '--disable-avdevice', '--disable-avfilter', '--disable-swresample', '--disable-swscale',
     '--disable-encoders', '--disable-muxers', '--disable-hwaccels', '--disable-devices',
     '--disable-pthreads', '--disable-w32threads', '--disable-os2threads', '--disable-x86asm', '--extra-cflags=-MT',
     '--enable-demuxer=ivf', '--enable-decoder=vp8,vp9',
     '--enable-parser=vp9', '--enable-bsf=vp9_superframe_split'
 )
 $bashScript = 'export PATH="$ASCIWALL_VS_TOOLS:$ASCIWALL_SDK_TOOLS:/usr/bin:/bin"; cd -- "$ASCIWALL_FFMPEG_SOURCE" && ./configure "$@" && make -j2 && make install'
 $bashArguments = @('--noprofile', '--norc', '-c', $bashScript, 'ffmpeg-build') + @($configure | Select-Object -Skip 1)
 $previousSource = $env:ASCIWALL_FFMPEG_SOURCE
 $previousVsTools = $env:ASCIWALL_VS_TOOLS
 $previousSdkTools = $env:ASCIWALL_SDK_TOOLS
 $previousBashEnv = $env:BASH_ENV
 $previousArgConvExcl = $env:MSYS2_ARG_CONV_EXCL
 try {
     $env:ASCIWALL_FFMPEG_SOURCE = $bashSource
     $env:ASCIWALL_VS_TOOLS = $bashVsTools
     $env:ASCIWALL_SDK_TOOLS = $bashSdkTools
     Remove-Item Env:BASH_ENV -ErrorAction SilentlyContinue
     $env:MSYS2_ARG_CONV_EXCL = '*'
     Invoke-Checked $bash $bashArguments | Out-Null
 } finally {
     if ($null -eq $previousSource) { Remove-Item Env:ASCIWALL_FFMPEG_SOURCE -ErrorAction SilentlyContinue } else { $env:ASCIWALL_FFMPEG_SOURCE = $previousSource }
     if ($null -eq $previousVsTools) { Remove-Item Env:ASCIWALL_VS_TOOLS -ErrorAction SilentlyContinue } else { $env:ASCIWALL_VS_TOOLS = $previousVsTools }
     if ($null -eq $previousSdkTools) { Remove-Item Env:ASCIWALL_SDK_TOOLS -ErrorAction SilentlyContinue } else { $env:ASCIWALL_SDK_TOOLS = $previousSdkTools }
     if ($null -eq $previousBashEnv) { Remove-Item Env:BASH_ENV -ErrorAction SilentlyContinue } else { $env:BASH_ENV = $previousBashEnv }
     if ($null -eq $previousArgConvExcl) { Remove-Item Env:MSYS2_ARG_CONV_EXCL -ErrorAction SilentlyContinue } else { $env:MSYS2_ARG_CONV_EXCL = $previousArgConvExcl }
 }
 $componentsPath = Join-Path $source 'config_components.h'
 $configPath = Join-Path $source 'config.h'
 $componentsText = Get-Content -LiteralPath $componentsPath -Raw
 $configText = Get-Content -LiteralPath $configPath -Raw
 $enabledComponents = @([regex]::Matches($componentsText, '(?m)^#define CONFIG_([A-Z0-9_]+) 1$') | ForEach-Object { $_.Groups[1].Value })
 $profileComponents = @($enabledComponents | Where-Object { $_ -match '_(DEMUXER|DECODER|PROTOCOL|ENCODER|MUXER|PARSER|BSF|HWACCEL|FILTER)$' } | Sort-Object)
 $expectedComponents = @('IVF_DEMUXER', 'VP8_DECODER', 'VP9_DECODER', 'VP9_PARSER', 'VP9_SUPERFRAME_SPLIT_BSF') | Sort-Object
 if (Compare-Object $expectedComponents $profileComponents) {
     throw "FFmpeg component closure differs from reviewed IVF+VP8/VP9 profile: $($profileComponents -join ', ')"
 }
 if ($configText -match '(?m)^#define CONFIG_(NETWORK|GPL|VERSION3|NONFREE|STATIC) 1$' -or
     $configText -match '(?m)^#define HAVE_(PTHREADS|W32THREADS|OS2THREADS) 1$' -or
     $configText -notmatch '(?m)^#define CONFIG_SHARED 1$') {
     throw 'FFmpeg generated config.h violates the no-network, no-GPL, dynamic, single-thread profile.'
 }

$required = @(
    (Join-Path $InstallRoot 'include\libavutil\mem.h'),
    (Join-Path $InstallRoot 'include\libavcodec\avcodec.h'),
    (Join-Path $InstallRoot 'include\libavformat\avformat.h')
)
foreach ($path in $required) { if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing staged FFmpeg header: $path" } }
 $expectedVersions = [ordered]@{ avutil = '61.19.100'; avcodec = '63.24.100'; avformat = '63.16.100' }
 $nativeVersions = [ordered]@{}
 foreach ($name in $expectedVersions.Keys) {
     $macro = $name.ToUpperInvariant()
     $versionHeader = Join-Path $InstallRoot "include\lib$name\version.h"
     $versionText = Get-Content -LiteralPath $versionHeader -Raw
     $majorHeader = Join-Path $InstallRoot "include\lib$name\version_major.h"
     $majorText = if (Test-Path -LiteralPath $majorHeader -PathType Leaf) { Get-Content -LiteralPath $majorHeader -Raw } else { $versionText }
     $major = [regex]::Match($majorText, "(?m)^#define LIB${macro}_VERSION_MAJOR\s+(\d+)").Groups[1].Value
     $minor = [regex]::Match($versionText, "(?m)^#define LIB${macro}_VERSION_MINOR\s+(\d+)").Groups[1].Value
     $micro = [regex]::Match($versionText, "(?m)^#define LIB${macro}_VERSION_MICRO\s+(\d+)").Groups[1].Value
     $actualVersion = "$major.$minor.$micro"
     if ($actualVersion -ne $expectedVersions[$name]) { throw "Unexpected $name ABI version $actualVersion; expected $($expectedVersions[$name])." }
     $nativeVersions[$name] = $actualVersion
 }
 $expectedNames = @('avcodec', 'avformat', 'avutil')
 $binDirectory = Join-Path $InstallRoot 'bin'
 $libDirectory = Join-Path $InstallRoot 'lib'
 $installedImports = @(Get-ChildItem -LiteralPath $binDirectory -Filter '*.lib' -File)
 if ($installedImports.Count -ne $expectedNames.Count) {
     throw "Expected three FFmpeg import libraries in bin, found $($installedImports.Count)."
 }
 foreach ($name in $expectedNames) {
     $sourceImport = Join-Path $binDirectory "$name.lib"
     if (-not (Test-Path -LiteralPath $sourceImport -PathType Leaf)) { throw "Missing installed $name import library." }
     Move-Item -LiteralPath $sourceImport -Destination (Join-Path $libDirectory "$name.lib")
 }
$imports = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'lib') -Filter '*.lib' -File | Sort-Object Name)
$dlls = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'bin') -Filter '*.dll' -File | Sort-Object Name)
if ($imports.Count -ne 3 -or $dlls.Count -ne 3) {
    throw "Expected exactly three FFmpeg import libraries and DLLs (avutil, avcodec, avformat), got $($imports.Count) and $($dlls.Count). Inspect the configure closure."
}
foreach ($name in $expectedNames) {
     if (-not ($imports | Where-Object Name -Match "^$name(-\d+)?\.lib$")) { throw "Missing $name import library" }
     if (-not ($dlls | Where-Object Name -Match "^$name-\d+\.dll$")) { throw "Missing $name runtime DLL" }
}
 $avutilMajor = ($nativeVersions['avutil'] -split '\.')[0]
 $avcodecMajor = ($nativeVersions['avcodec'] -split '\.')[0]
 $avformatMajor = ($nativeVersions['avformat'] -split '\.')[0]
 $expectedDllNames = @("avcodec-$avcodecMajor.dll", "avformat-$avformatMajor.dll", "avutil-$avutilMajor.dll")
 $actualDllNames = @($dlls | ForEach-Object Name | Sort-Object)
 if (Compare-Object @($expectedDllNames | Sort-Object) $actualDllNames) {
     throw "Unexpected FFmpeg DLL set: $($actualDllNames -join ', ')"
 }
 $windowsSystemDllAllowlist = @(
     'advapi32.dll', 'bcrypt.dll', 'combase.dll', 'crypt32.dll', 'gdi32.dll', 'imm32.dll',
     'iphlpapi.dll', 'kernel32.dll', 'msvcrt.dll', 'ntdll.dll', 'ole32.dll', 'oleaut32.dll',
     'rpcrt4.dll', 'secur32.dll', 'setupapi.dll', 'shell32.dll', 'shlwapi.dll', 'ucrtbase.dll',
     'user32.dll', 'version.dll', 'winmm.dll', 'wintrust.dll'
 )
 $windowsSystemDllNames = [System.Collections.Generic.HashSet[string]]::new(
     [string[]] $windowsSystemDllAllowlist, [StringComparer]::OrdinalIgnoreCase)
 $system32 = [Environment]::SystemDirectory
 $nativeDependencyClosure = @()
 foreach ($dll in $dlls) {
     $dumpbinOutput = Invoke-Checked $dumpbin @('/DEPENDENTS', $dll.FullName)
     $allDependencies = @(Get-DumpbinDependencies -OutputLines $dumpbinOutput)
     $dllBaseName = [regex]::Replace([IO.Path]::GetFileNameWithoutExtension($dll.Name), '-\d+$', '').ToLowerInvariant()
     $expectedDependencies = @(switch ($dllBaseName) {
         'avutil' { }
         'avcodec' { @("avutil-$avutilMajor.dll") }
         'avformat' { @("avcodec-$avcodecMajor.dll", "avutil-$avutilMajor.dll") }
         default { throw "Unexpected FFmpeg DLL: $($dll.Name)" }
     })
     $systemDependencies = @($allDependencies | Where-Object { $windowsSystemDllNames.Contains($_) })
     $allowedDependencies = $expectedDependencies + $systemDependencies
     Assert-DumpbinAllowedImports -Actual $allDependencies -Allowed $allowedDependencies
     $ffmpegDependencies = @($allDependencies | Where-Object { -not $windowsSystemDllNames.Contains($_) })
     foreach ($dependency in $systemDependencies) {
         $systemPath = Join-Path $system32 $dependency
         if (-not (Test-Path -LiteralPath $systemPath -PathType Leaf)) {
             throw "Unavailable Windows system DLL $dependency imported by $($dll.Name)"
         }
     }
     $nativeDependencyClosure += [ordered]@{ dll = $dll.Name; ffmpegDependencies = $ffmpegDependencies; windowsSystemDependencies = $systemDependencies; dumpbinOutput = $dumpbinOutput }
 }

 Copy-Item -LiteralPath (Join-Path $source 'COPYING.LGPLv2.1') -Destination (Join-Path $InstallRoot 'COPYING.LGPLv2.1')
 $artifactFiles = @($imports + $dlls + (Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'include') -File -Recurse) + (Get-Item -LiteralPath (Join-Path $InstallRoot 'COPYING.LGPLv2.1')))
 $manifest = [ordered]@{
     source = [ordered]@{ version = $releaseVersion; archiveUrl = $sourceUrl; archiveSha256 = $archiveHash; archiveBytes = (Get-Item -LiteralPath $archive).Length; archiveSignatureUrl = $signatureUrl; archiveSignerFingerprint = $signerFingerprint; archiveSignerKeyUrl = $publicKeyUrl }
     license = 'FFmpeg LGPL-2.1-or-later; GPL/nonfree disabled; preserve upstream COPYING.LGPLv2.1'
     target = 'x86_64-pc-windows-msvc'
     compiler = [ordered]@{ msvcToolsetDirectory = '14.44.35207'; clFileVersion = $compilerFileVersion; windowsSdk = '10.0.26100.0'; windowsSdkManifestToolPath = $manifestTool; clVersionOutput = $compilerInfo; buildTools = $toolVersions }
     configure = [ordered]@{ arguments = $configure; enabledComponents = $profileComponents; configH = (Get-FileHash -LiteralPath $configPath -Algorithm SHA256).Hash.ToLowerInvariant(); configComponentsH = (Get-FileHash -LiteralPath $componentsPath -Algorithm SHA256).Hash.ToLowerInvariant(); windowsSystemDllAllowlist = $windowsSystemDllAllowlist; nativeDependencyClosure = $nativeDependencyClosure }
     profile = [ordered]@{ abiVersions = $nativeVersions; demuxer = @('ivf'); decoders = @('vp8', 'vp9'); explicitParser = @('vp9'); explicitBitstreamFilter = @('vp9_superframe_split'); protocols = @(); threads = @() }
     notes = @('Build input is the pinned and signature-verified upstream release archive.', 'IVF is the only enabled demuxer; MOV is unsupported.', 'This manifest does not claim process memory or filesystem/network confinement.')
     artifacts = @($artifactFiles | ForEach-Object {
         [ordered]@{ path = $_.FullName.Substring($InstallRoot.TrimEnd('\').Length + 1).Replace('\', '/'); bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
     })
 }
 $manifestPath = Join-Path $InstallRoot 'ffmpeg-provenance.json'
 $manifestJson = ConvertTo-Json -InputObject $manifest -Depth 8
 Set-Content -LiteralPath $manifestPath -Value $manifestJson -Encoding utf8
Write-Output "FFmpeg headers/import libs: $InstallRoot"
Write-Output "FFmpeg runtime DLLs (copy beside worker executable, not PATH): $(Join-Path $InstallRoot 'bin')"
Write-Output "Source archive SHA-256: $archiveHash"
Write-Output "Verified FFmpeg $releaseVersion release archive signature, signer $signerFingerprint"
