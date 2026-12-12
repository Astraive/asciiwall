$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'DumpbinImports.psm1') -Force

$header = '  Image has the following dependencies:'
$delayHeader = '  Image has the following delay load dependencies:'
$realisticOutput = @(
    'Microsoft (R) COFF/PE Dumper Version 14.00.23506.0',
    'Copyright (C) Microsoft Corporation.  All rights reserved.',
    '',
    'Dump of file sample.dll',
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
if (Compare-Object $expected $parsed) { throw "Realistic dumpbin output parsed incorrectly: $($parsed -join ', ')" }

foreach ($sectionHeader in @($header, $delayHeader)) {
    $parsed = @(Get-DumpbinDependencies -OutputLines @('', $sectionHeader, '', '    kernel32.dll', '', '  Summary', '', '        1000 .text'))
    if ($parsed.Count -ne 1 -or $parsed[0] -ne 'kernel32.dll') { throw "Single dependency section parsed incorrectly: $sectionHeader" }
}

$allowed = @('kernel32.dll')
foreach ($unexpectedName in @('runtime+helper.dll', 'runtime helper.dll')) {
    $parsed = @(Get-DumpbinDependencies -OutputLines @($header, "    $unexpectedName"))
    if ($parsed -notcontains $unexpectedName) { throw "Dumpbin parser dropped dependency name: $unexpectedName" }
    if (-not (Compare-Object $allowed $parsed)) { throw "Unexpected dependency passed exact allowlist comparison: $unexpectedName" }
}

$invalidSections = @(
    @{ name = 'empty section'; lines = @($header) },
    @{ name = 'blank section before summary'; lines = @('', $header, '', '  Summary', '', '        1000 .text') },
    @{ name = 'empty delay section before normal section'; lines = @($delayHeader, '', $header, '', '    kernel32.dll') },
    @{ name = 'empty normal section after delay section'; lines = @($delayHeader, '', '    kernel32.dll', '', $header, '', '  Summary') },
    @{ name = 'malformed unindented entry'; lines = @($header, '', 'runtime.dll') },
    @{ name = 'malformed delay entry'; lines = @($delayHeader, '', 'runtime.dll') },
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
