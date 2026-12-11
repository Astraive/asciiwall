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
Set-StrictMode -Version Latest

$tag = 'n9.1'
$commit = '74e4393595cf2b5857f0da925c4e0dd74ea306e5'
$sourceArchiveSha256 = '1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433'
$signerFingerprint = 'FCF986EA15E6E293A5644F10B4322F04D67658D8'
$sourceUrl = 'https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz'
$gitUrl = 'https://git.ffmpeg.org/ffmpeg.git'
$publicKeyUrl = 'https://ffmpeg.org/ffmpeg-devel.asc'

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
 if ($BuildRoot -match '\s' -or $InstallRoot -match '\s' -or $Msys2Root -match '\s') {
     throw 'BuildRoot, InstallRoot, and Msys2Root must not contain spaces (FFmpeg MSYS path constraint).'
 }
 $buildPrefix = $BuildRoot.TrimEnd('\') + '\'
 $installPrefix = $InstallRoot.TrimEnd('\') + '\'
 if ($BuildRoot.Equals($InstallRoot, [StringComparison]::OrdinalIgnoreCase) -or
     $BuildRoot.StartsWith($installPrefix, [StringComparison]::OrdinalIgnoreCase) -or
     $InstallRoot.StartsWith($buildPrefix, [StringComparison]::OrdinalIgnoreCase)) {
     throw 'BuildRoot and InstallRoot must be separate, non-nested paths.'
 }
Assert-EmptyOrAbsent $BuildRoot
Assert-EmptyOrAbsent $InstallRoot
New-Item -ItemType Directory -Force -Path $CacheRoot | Out-Null

$cl = Get-RequiredCommand 'cl.exe'
$git = Get-RequiredCommand 'git.exe'
$gpg = Get-RequiredCommand 'gpg.exe'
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
 if (-not $env:WindowsSDKVersion -or $env:WindowsSDKVersion.TrimEnd('\') -ne '10.0.26100.0') {
     throw "Expected Windows SDK 10.0.26100.0, found '$($env:WindowsSDKVersion)'."
 }
 $compilerInfo = Invoke-Checked $cl @('/Bv')
 if (($compilerInfo -join "`n") -notmatch '14\.44\.35207') {
     throw "cl.exe does not report expected MSVC 14.44.35207:`n$($compilerInfo -join "`n")"
 }
 $toolVersions = [ordered]@{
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
$keyFile = Join-Path $BuildRoot 'ffmpeg-devel.asc'
Invoke-WebRequest -Uri $publicKeyUrl -OutFile $keyFile
$env:GNUPGHOME = $keyHome
$env:GNUPG_SSH_AUTH_SOCK = ''
Invoke-Checked $gpg @('--batch', '--homedir', $keyHome, '--import', $keyFile) | Out-Null
$keyListing = Invoke-Checked $gpg @('--batch', '--homedir', $keyHome, '--with-colons', '--fingerprint', '--list-keys')
$fingerprints = @($keyListing | Where-Object { $_ -match '^fpr:' } | ForEach-Object { ($_ -split ':')[9] })
if ($fingerprints -notcontains $signerFingerprint) { throw 'FFmpeg signing key fingerprint did not match the pinned upstream key.' }

Invoke-Checked $git @('-C', $tagSource, 'init', '--quiet') | Out-Null
Invoke-Checked $git @('-C', $tagSource, 'remote', 'add', 'origin', $gitUrl) | Out-Null
Invoke-Checked $git @('-C', $tagSource, 'fetch', '--depth=1', 'origin', "refs/tags/$tag`:refs/tags/$tag") | Out-Null
$tagCommit = (Invoke-Checked $git @('-C', $tagSource, 'rev-parse', "refs/tags/$tag^{commit}") | Select-Object -First 1).Trim()
if ($tagCommit -ne $commit) { throw "Signed FFmpeg tag resolved to unexpected commit $tagCommit" }
$verification = Invoke-Checked $git @('-C', $tagSource, '-c', "gpg.program=$gpg", 'verify-tag', '--raw', "refs/tags/$tag")
$validSig = $verification | Where-Object { $_ -match '\[GNUPG:\] VALIDSIG ' }
if (-not $validSig -or ($validSig -join "`n") -notmatch [regex]::Escape($signerFingerprint)) {
    throw "FFmpeg tag signature did not validate under pinned signer $signerFingerprint.`n$($verification -join "`n")"
}
Invoke-Checked $git @('-C', $tagSource, 'checkout', '--detach', $commit) | Out-Null

 # The release archive and signed tag are authenticated independently. Build only
 # from the checked-out signed Git commit, never from an unchecked mirror/binary.
 $source = $tagSource

$bashSource = (Invoke-Checked (Join-Path $Msys2Root 'usr\bin\cygpath.exe') @('-u', $source) | Select-Object -First 1).Trim()
$bashPrefix = (Invoke-Checked (Join-Path $Msys2Root 'usr\bin\cygpath.exe') @('-u', $InstallRoot) | Select-Object -First 1).Trim()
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
$configureText = $configure -join ' '
$bashLine = "cd '$bashSource' && $configureText && make -j2 && make install"
Invoke-Checked $bash @('-lc', $bashLine) | Out-Null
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
 $dumpbin = Get-RequiredCommand 'dumpbin.exe'
 $nativeDependencyClosure = @()
 foreach ($dll in $dlls) {
     $dumpbinOutput = Invoke-Checked $dumpbin @('/DEPENDENTS', $dll.FullName)
     $ffmpegDependencies = @($dumpbinOutput | Where-Object { $_ -match '^\s+av(codec|format|util)-\d+\.dll$' } | ForEach-Object { [regex]::Replace($_.Trim(), '-\d+\.dll$', '') } | Sort-Object -Unique)
     $dllBaseName = [regex]::Replace([IO.Path]::GetFileNameWithoutExtension($dll.Name), '-\d+$', '')
     $expectedDependencies = switch ($dllBaseName) {
         'avutil' { @() }
         'avcodec' { @('avutil') }
         'avformat' { @('avcodec', 'avutil') }
         default { throw "Unexpected FFmpeg DLL: $($dll.Name)" }
     }
     if (Compare-Object @($expectedDependencies | Sort-Object) @($ffmpegDependencies | Sort-Object)) {
         throw "Unexpected FFmpeg DLL dependency closure for $($dll.Name): $($ffmpegDependencies -join ', ')"
     }
     if ($dumpbinOutput -match '(?im)^\s+(VCRUNTIME|MSVCP)\d+(_\d+)?\.dll$') {
         throw "FFmpeg DLL $($dll.Name) unexpectedly requires the Visual C++ redistributable."
     }
     $nativeDependencyClosure += [ordered]@{ dll = $dll.Name; ffmpegDependencies = $ffmpegDependencies; dumpbinOutput = $dumpbinOutput }
 }

 Copy-Item -LiteralPath (Join-Path $tagSource 'COPYING.LGPLv2.1') -Destination (Join-Path $InstallRoot 'COPYING.LGPLv2.1')
 $artifactFiles = @($imports + $dlls + (Get-ChildItem -LiteralPath (Join-Path $InstallRoot 'include') -File -Recurse) + (Get-Item -LiteralPath (Join-Path $InstallRoot 'COPYING.LGPLv2.1')))
 $manifest = [ordered]@{
     source = [ordered]@{ tag = $tag; commit = $commit; tagSignerFingerprint = $signerFingerprint; archiveUrl = $sourceUrl; archiveSha256 = $archiveHash; archiveBytes = (Get-Item -LiteralPath $archive).Length }
     license = 'FFmpeg LGPL-2.1-or-later; GPL/nonfree disabled; preserve upstream COPYING.LGPLv2.1'
     target = 'x86_64-pc-windows-msvc'
     compiler = [ordered]@{ msvc = '14.44.35207'; windowsSdk = '10.0.26100.0'; clVersionOutput = $compilerInfo; buildTools = $toolVersions }
     configure = [ordered]@{ arguments = $configure; enabledComponents = $profileComponents; configH = (Get-FileHash -LiteralPath $configPath -Algorithm SHA256).Hash.ToLowerInvariant(); configComponentsH = (Get-FileHash -LiteralPath $componentsPath -Algorithm SHA256).Hash.ToLowerInvariant(); nativeDependencyClosure = $nativeDependencyClosure }
     profile = [ordered]@{ abiVersions = $nativeVersions; demuxer = @('ivf'); decoders = @('vp8', 'vp9'); explicitParser = @('vp9'); explicitBitstreamFilter = @('vp9_superframe_split'); protocols = @(); threads = @() }
     notes = @('Build input is the independently signed upstream Git tag checkout.', 'IVF is the only enabled demuxer; MOV is unsupported.', 'This manifest does not claim process memory or filesystem/network confinement.')
     artifacts = @($artifactFiles | ForEach-Object {
         [ordered]@{ path = $_.FullName.Substring($InstallRoot.TrimEnd('\').Length + 1).Replace('\', '/'); bytes = $_.Length; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
     })
 }
Write-Output "FFmpeg headers/import libs: $InstallRoot"
Write-Output "FFmpeg runtime DLLs (copy beside worker executable, not PATH): $(Join-Path $InstallRoot 'bin')"
Write-Output "Source archive SHA-256: $archiveHash"
Write-Output "Signed tag: $tag ($commit), signer $signerFingerprint"
