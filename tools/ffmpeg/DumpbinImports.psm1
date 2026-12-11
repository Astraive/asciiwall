function Get-DumpbinDependencies {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string[]] $OutputLines
    )

    $headers = @()
    for ($index = 0; $index -lt $OutputLines.Count; $index++) {
        if ($OutputLines[$index] -match '^\s*Image has the following dependencies:\s*$') { $headers += $index }
    }
    if ($headers.Count -ne 1) { throw "Expected exactly one dumpbin dependency section, found $($headers.Count)." }

    $dependencies = [System.Collections.Generic.List[string]]::new()
    for ($index = $headers[0] + 1; $index -lt $OutputLines.Count; $index++) {
        $line = $OutputLines[$index]
        if ([string]::IsNullOrWhiteSpace($line)) {
            if ($dependencies.Count -gt 0) { break }
            continue
        }
        if ($line -notmatch '^\s+(.+?)\s*$') { throw "Malformed dumpbin dependency entry: '$line'" }
        $dependency = $matches[1].Trim()
        if ([string]::IsNullOrWhiteSpace($dependency)) { throw 'Empty dumpbin dependency entry.' }
        $dependencies.Add($dependency)
    }
    if ($dependencies.Count -eq 0) { throw 'Dumpbin dependency section is empty.' }
    return @($dependencies)
}

Export-ModuleMember -Function Get-DumpbinDependencies
