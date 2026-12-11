$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'DumpbinImports.psm1') -Force

$header = '  Image has the following dependencies:'
$allowed = @('kernel32.dll')
foreach ($unexpectedName in @('runtime+helper.dll', 'runtime helper.dll')) {
    $parsed = @(Get-DumpbinDependencies -OutputLines @($header, "    $unexpectedName"))
    if ($parsed -notcontains $unexpectedName) { throw "Dumpbin parser dropped dependency name: $unexpectedName" }
    if (-not (Compare-Object $allowed $parsed)) { throw "Unexpected dependency passed exact allowlist comparison: $unexpectedName" }
}

$invalidSections = @(
    @{ name = 'empty section'; lines = @($header) },
    @{ name = 'malformed unindented entry'; lines = @($header, 'runtime.dll') },
    @{ name = 'missing section'; lines = @('Dump of file sample.dll') }
)
foreach ($case in $invalidSections) {
    $rejected = $false
    try { Get-DumpbinDependencies -OutputLines $case.lines | Out-Null }
    catch { $rejected = $true }
    if (-not $rejected) { throw "Dumpbin parser accepted $($case.name)." }
}
Write-Output 'Dumpbin dependency parser cases passed.'
