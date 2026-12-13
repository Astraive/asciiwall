$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'DumpbinImports.psm1') -Force

$header = '  Image has the following dependencies:'
$delayHeader = '  Image has the following delay load dependencies:'
$realisticOutput = @(
    'Microsoft (R) COFF/PE Dumper Version 14.00.23506.0',
    'Copyright (C) Microsoft Corporation.  All rights reserved.',
    '',
    'Dump of file C:\Image has the following.dll',
    '',
    'File Type: DLL',
    '',
    $delayHeader,
    '',
    '    runtime+helper.dll',
    '    runtime helper.dll',
    '',
    $header,
    '',
    '    KERNEL32.dll',
    '    USER32.dll',
    '',
    '  Summary',
    '',
    '        1000 .data',
    '        2000 .text',
    ''
)
$expected = @('runtime+helper.dll', 'runtime helper.dll', 'KERNEL32.dll', 'USER32.dll')
$parsed = @(Get-DumpbinDependencies -OutputLines $realisticOutput)
if ($parsed.Count -ne $expected.Count) { throw 'Realistic dumpbin output has the wrong dependency count.' }
for ($i = 0; $i -lt $expected.Count; $i++) {
    if (-not [string]::Equals($parsed[$i], $expected[$i], [System.StringComparison]::Ordinal)) {
        throw "Realistic dumpbin output parsed incorrectly: $($parsed -join ', ')"
    }
}

foreach ($sectionHeader in @($header, $delayHeader)) {
    $parsed = @(Get-DumpbinDependencies -OutputLines @('', $sectionHeader, '', '    kernel32.dll', '', '  Summary', '', '        1000 .text'))
    if ($parsed.Count -ne 1 -or $parsed[0] -ne 'kernel32.dll') { throw "Single dependency section parsed incorrectly: $sectionHeader" }
}

$nbsp = [string][char]0x00a0
$emSpace = [string][char]0x2003
$softHyphen = [string][char]0x00ad
$oddNames = @(
    "${nbsp}kernel32.dll", "kernel32.dll${nbsp}", "${emSpace}kernel32.dll",
    "kernel32.dll${emSpace}", "kernel${softHyphen}32.dll",
    'runtime+helper.dll', 'runtime helper.dll', 'runtime.dll ', 'runtime.dll.', 'x',
    'Image has the following.dll', 'C:\Image has the following.dll',
    'Image has the following dependencies', 'Image has the following delay load dependencies'
)
foreach ($name in $oddNames) {
    $parsed = @(Get-DumpbinDependencies -OutputLines @($header, "    $name"))
    if ($parsed.Count -ne 1 -or -not [string]::Equals($parsed[0], $name, [System.StringComparison]::Ordinal)) {
        throw "Dumpbin parser changed dependency name: '$name'"
    }
    $rejected = $false
    try { Assert-DumpbinAllowedImports -Actual $parsed -Allowed @('kernel32.dll') }
    catch { $rejected = $true }
    if (-not $rejected) { throw "Unexpected dependency passed exact allowlist comparison: '$name'" }
}

$previousCulture = [System.Threading.Thread]::CurrentThread.CurrentCulture
try {
    [System.Threading.Thread]::CurrentThread.CurrentCulture = [System.Globalization.CultureInfo]::GetCultureInfo('tr-TR')
    $parsed = @(Get-DumpbinDependencies -OutputLines @($header, '    KERNEL32.dll', $delayHeader, '    kernel32.DLL'))
    Assert-DumpbinAllowedImports -Actual $parsed -Allowed @('kernel32.dll')
    Assert-DumpbinAllowedImports -Actual @() -Allowed @()
    foreach ($case in @(
        @{ actual = @("kernel${softHyphen}32.dll"); allowed = @('kernel32.dll') },
        @{ actual = @('kernel32.dll'); allowed = @('kernel32.dll', 'user32.dll') },
        @{ actual = @('kernel32.dll', 'user32.dll'); allowed = @('kernel32.dll') },
        @{ actual = @(); allowed = @('kernel32.dll') },
        @{ actual = @('kernel32.dll'); allowed = @() },
        @{ actual = @('i.dll'); allowed = @("$([char]0x130).dll") }
    )) {
        $rejected = $false
        try { Assert-DumpbinAllowedImports -Actual $case.actual -Allowed $case.allowed }
        catch { $rejected = $true }
        if (-not $rejected) { throw "Mismatched import sets were accepted: $($case.actual -join ', ')" }
    }
}
finally {
    [System.Threading.Thread]::CurrentThread.CurrentCulture = $previousCulture
}

$invalidSections = @(
    @{ name = 'empty section'; lines = @($header) },
    @{ name = 'blank section before summary'; lines = @('', $header, '', '  Summary', '', '        1000 .text') },
    @{ name = 'empty delay section before normal section'; lines = @($delayHeader, '', $header, '', '    kernel32.dll') },
    @{ name = 'empty normal section after delay section'; lines = @($delayHeader, '', '    kernel32.dll', '', $header, '', '  Summary') },
    @{ name = 'malformed unindented entry'; lines = @($header, '', 'runtime.dll') },
    @{ name = 'malformed delay entry'; lines = @($delayHeader, '', 'runtime.dll') },
    @{ name = 'malformed first delay header hiding import'; lines = @(" $delayHeader", '    unexpected.dll', $header, '    kernel32.dll') },
    @{ name = 'malformed first normal header hiding import'; lines = @("`t$header", '    unexpected.dll', $delayHeader, '    kernel32.dll') },
    @{ name = 'malformed header after summary'; lines = @($header, '    kernel32.dll', '  Summary', " $delayHeader", '    unexpected.dll') },
    @{ name = 'colon-bearing header with entry indentation'; lines = @('    Image has the following dependencies:', '    unexpected.dll', $header, '    kernel32.dll') },
    @{ name = 'colonless non-entry header'; lines = @('  Image has the following delay load dependencies', '    unexpected.dll', $header, '    kernel32.dll') },
    @{ name = 'colonless entry-shaped first header hiding import'; lines = @('    Image has the following delay load dependencies', '    unexpected.dll', $header, '    kernel32.dll') },
    @{ name = 'colonless entry-shaped header after summary'; lines = @($header, '    kernel32.dll', '  Summary', '    Image has the following delay load dependencies', '    unexpected.dll') },
    @{ name = 'culture-ignorable unindented entry'; lines = @($header, '    kernel32.dll', $softHyphen) },
    @{ name = 'culture-ignorable malformed summary'; lines = @($header, '    kernel32.dll', "  Summary${softHyphen}") },
    @{ name = 'ambiguous five-space indentation'; lines = @($header, '     kernel32.dll') },
    @{ name = 'ambiguous tab indentation'; lines = @($header, "    `tkernel32.dll") },
    @{ name = 'tab instead of formatting spaces'; lines = @($header, "`tkernel32.dll") },
    @{ name = 'formatting without a name'; lines = @($header, '    ') },
    @{ name = 'whitespace-only ambiguous entry'; lines = @($header, '     ') },
    @{ name = 'duplicate entry within section'; lines = @($header, '    kernel32.dll', '    KERNEL32.DLL') },
    @{ name = 'malformed summary indentation'; lines = @($header, '    kernel32.dll', ' Summary') },
    @{ name = 'duplicate normal section'; lines = @($header, '    kernel32.dll', '', $header, '    user32.dll') },
    @{ name = 'duplicate delay section'; lines = @($delayHeader, '    kernel32.dll', '', $delayHeader, '    user32.dll') },
    @{ name = 'missing section'; lines = @('', 'Dump of file sample.dll', '') }
)
foreach ($case in $invalidSections) {
    $rejected = $false
    try { Get-DumpbinDependencies -OutputLines $case.lines | Out-Null }
    catch { $rejected = $true }
    if (-not $rejected) { throw "Dumpbin parser accepted $($case.name)." }
}
Write-Output 'Dumpbin dependency parser cases passed.'
