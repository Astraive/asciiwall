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

$tag = 'n9.1'
$commit = '74e4393595cf2b5857f0da925c4e0dd74ea306e5'
$sourceArchiveSha256 = '1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433'
$signerFingerprint = 'DD1EC9E8DE085C629B3E1846B18E8928B3948D64'
$sourceUrl = 'https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz'
$gitUrl = 'https://git.ffmpeg.org/ffmpeg.git'
$publicKeyUrl = 'https://ffmpeg.org/git-tag-key.asc'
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
 $git = Get-RequiredCommand 'git.exe'
 $gpg = Get-RequiredCommand 'gpg.exe'
Assert-EmptyOrAbsent $BuildRoot
Assert-EmptyOrAbsent $InstallRoot
New-Item -ItemType Directory -Force -Path $CacheRoot | Out-Null

 $bash = Join-Path $Msys2Root 'usr\bin\bash.exe'
 $make = Join-Path $Msys2Root 'usr\bin\make.exe'
 $pacman = Join-Path $Msys2Root 'usr\bin\pacman.exe'
 $msysTools = @('bash.exe', 'sh.exe', 'make.exe', 'pacman.exe', 'cygpath.exe', 'awk.exe', 'cmp.exe', 'grep.exe', 'install.exe', 'sed.exe')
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
     git = (Invoke-Checked $git @('--version') | Select-Object -First 1)
     gitPath = $git
     gpg = (Invoke-Checked $gpg @('--version') | Select-Object -First 1)
     gpgPath = $gpg
     msys2Packages = Invoke-Checked $pacman @('-Q', 'bash', 'coreutils', 'diffutils', 'gawk', 'grep', 'make', 'msys2-runtime', 'sed')
     make = (Invoke-Checked $make @('--version') | Select-Object -First 1)
 }

$archive = Join-Path $CacheRoot 'ffmpeg-9.1.tar.xz'
if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
    Invoke-WebRequest -Uri $sourceUrl -OutFile "$archive.partial"
    $downloadHash = (Get-FileHash -LiteralPath "$archive.partial" -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($downloadHash -ne $sourceArchiveSha256) {
        Remove-Item -LiteralPath "$archive.partial" -Force
        throw "FFmpeg source archive SHA-256 mismatch: $downloadHash"
    }
    Move-Item -LiteralPath "$archive.partial" -Destination $archive
}
$archiveHash = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
if ($archiveHash -ne $sourceArchiveSha256) { throw "Cached FFmpeg source archive SHA-256 mismatch: $archiveHash" }

$keyHome = Join-Path $BuildRoot 'gnupg'
$tagSource = Join-Path $BuildRoot 'tag-source'
New-Item -ItemType Directory -Path $keyHome, $tagSource | Out-Null
$keyFile = Join-Path $BuildRoot 'git-tag-key.asc'
$gpgHome = $keyHome
$gpgKeyFile = $keyFile
$gpgDirectory = Split-Path -Parent $gpg
if (Test-Path -LiteralPath (Join-Path $gpgDirectory 'msys-2.0.dll') -PathType Leaf) {
    # Convert with GPG's own MSYS mount table, not the separate build MSYS2 installation.
    $gpgCygpath = Join-Path $gpgDirectory 'cygpath.exe'
    if (-not (Test-Path -LiteralPath $gpgCygpath -PathType Leaf)) { throw "MSYS GnuPG requires its companion cygpath.exe: $gpgCygpath" }
    $gpgHome = (Invoke-Checked $gpgCygpath @('-u', $keyHome) | Select-Object -First 1).Trim()
    $gpgKeyFile = (Invoke-Checked $gpgCygpath @('-u', $keyFile) | Select-Object -First 1).Trim()
}
Invoke-WebRequest -Uri $publicKeyUrl -OutFile $keyFile
Invoke-Checked $gpg @('--batch', '--homedir', $gpgHome, '--import', $gpgKeyFile) | Out-Null
$keyListing = Invoke-Checked $gpg @('--batch', '--homedir', $gpgHome, '--with-colons', '--fingerprint', '--list-keys')
$fingerprints = @($keyListing | Where-Object { $_ -match '^fpr:' } | ForEach-Object { ($_ -split ':')[9] })
if ($fingerprints -cnotcontains $signerFingerprint) { throw 'FFmpeg Git-tag signing key fingerprint did not match the pinned upstream key.' }

Invoke-Checked $git @('-C', $tagSource, 'init', '--quiet') | Out-Null
Invoke-Checked $git @('-C', $tagSource, 'remote', 'add', 'origin', $gitUrl) | Out-Null
Invoke-Checked $git @('-C', $tagSource, 'fetch', '--depth=1', 'origin', "refs/tags/$tag`:refs/tags/$tag") | Out-Null
$tagCommit = (Invoke-Checked $git @('-C', $tagSource, 'rev-parse', "refs/tags/$tag^{commit}") | Select-Object -First 1).Trim()
if ($tagCommit -ne $commit) { throw "Signed FFmpeg tag resolved to unexpected commit $tagCommit" }
 $previousGnupgHome = $env:GNUPGHOME
 try {
    $env:GNUPGHOME = $gpgHome
     $verification = Invoke-Checked $git @('-C', $tagSource, '-c', "gpg.program=$gpg", 'verify-tag', '--raw', "refs/tags/$tag")
 } finally {
     if ($null -eq $previousGnupgHome) { Remove-Item Env:GNUPGHOME -ErrorAction SilentlyContinue } else { $env:GNUPGHOME = $previousGnupgHome }
 }
 Assert-PinnedSignatureStatus -OutputLines $verification -PinnedFingerprint $signerFingerprint
Invoke-Checked $git @('-C', $tagSource, 'checkout', '--detach', $commit) | Out-Null

 # Check the release archive checksum separately; build only from the verified
 # signed Git tag checkout, never from the archive.
 $source = $tagSource

 $cygpath = Join-Path $Msys2Root 'usr\bin\cygpath.exe'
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
     '--disable-all', '--disable-autodetect', '--disable-network', '--disable-protocols', '--disable-static', '--enable-shared',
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
 $componentsPath = Join-Path $tagSource 'config_components.h'
 $configPath = Join-Path $tagSource 'config.h'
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
     $major = [regex]::Match($versionText, "(?m)^#define LIB${macro}_VERSION_MAJOR\s+(\d+)").Groups[1].Value
     $minor = [regex]::Match($versionText, "(?m)^#define LIB${macro}_VERSION_MINOR\s+(\d+)").Groups[1].Value
     $micro = [regex]::Match($versionText, "(?m)^#define LIB${macro}_VERSION_MICRO\s+(\d+)").Groups[1].Value
     $actualVersion = "$major.$minor.$micro"
     if ($actualVersion -ne $expectedVersions[$name]) { throw "Unexpected $name ABI version $actualVersion; expected $($expectedVersions[$name])." }
     $nativeVersions[$name] = $actualVersion
 }
$imports = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'lib') -Filter '*.lib' -File | Sort-Object Name)
$dlls = @(Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'bin') -Filter '*.dll' -File | Sort-Object Name)
if ($imports.Count -ne 3 -or $dlls.Count -ne 3) {
    throw "Expected exactly three FFmpeg import libraries and DLLs (avutil, avcodec, avformat), got $($imports.Count) and $($dlls.Count). Inspect the configure closure."
}
$expectedNames = @('avcodec', 'avformat', 'avutil')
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

 Copy-Item -LiteralPath (Join-Path $tagSource 'COPYING.LGPLv2.1') -Destination (Join-Path $InstallRoot 'COPYING.LGPLv2.1')
 $artifactFiles = @($imports + $dlls + (Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'include') -File -Recurse) + (Get-Item -LiteralPath (Join-Path $InstallRoot 'COPYING.LGPLv2.1')))
 $manifest = [ordered]@{
     source = [ordered]@{ tag = $tag; commit = $commit; tagSignerFingerprint = $signerFingerprint; tagSignerKeyUrl = $publicKeyUrl; archiveUrl = $sourceUrl; archiveSha256 = $archiveHash; archiveBytes = (Get-Item -LiteralPath $archive).Length }
     license = 'FFmpeg LGPL-2.1-or-later; GPL/nonfree disabled; preserve upstream COPYING.LGPLv2.1'
     target = 'x86_64-pc-windows-msvc'
     compiler = [ordered]@{ msvcToolsetDirectory = '14.44.35207'; clFileVersion = $compilerFileVersion; windowsSdk = '10.0.26100.0'; windowsSdkManifestToolPath = $manifestTool; clVersionOutput = $compilerInfo; buildTools = $toolVersions }
     configure = [ordered]@{ arguments = $configure; enabledComponents = $profileComponents; configH = (Get-FileHash -LiteralPath $configPath -Algorithm SHA256).Hash.ToLowerInvariant(); configComponentsH = (Get-FileHash -LiteralPath $componentsPath -Algorithm SHA256).Hash.ToLowerInvariant(); windowsSystemDllAllowlist = $windowsSystemDllAllowlist; nativeDependencyClosure = $nativeDependencyClosure }
     profile = [ordered]@{ abiVersions = $nativeVersions; demuxer = @('ivf'); decoders = @('vp8', 'vp9'); explicitParser = @('vp9'); explicitBitstreamFilter = @('vp9_superframe_split'); protocols = @(); threads = @() }
     notes = @('Build input is the independently signed upstream Git tag checkout.', 'IVF is the only enabled demuxer; MOV is unsupported.', 'This manifest does not claim process memory or filesystem/network confinement.')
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
Write-Output "Signed tag: $tag ($commit), signer $signerFingerprint"
