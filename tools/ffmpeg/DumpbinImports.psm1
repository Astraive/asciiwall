function Get-DumpbinDependencies {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string[]] $OutputLines
    )

    $headers = [System.Collections.Generic.List[int]]::new()
    $seenSections = @{}
    for ($index = 0; $index -lt $OutputLines.Count; $index++) {
        if ($OutputLines[$index] -match '^\s*Image has the following (delay load )?dependencies:\s*$') {
            $section = if ($matches[1]) { 'delay' } else { 'normal' }
            if ($seenSections.ContainsKey($section)) { throw "Duplicate dumpbin $section dependency section." }
            $seenSections[$section] = $true
            $headers.Add($index)
        }
    }
    if ($headers.Count -eq 0) { throw 'Missing dumpbin dependency section.' }

    $dependencies = [System.Collections.Generic.List[string]]::new()
    foreach ($header in $headers) {
        $sectionCount = 0
        for ($index = $header + 1; $index -lt $OutputLines.Count; $index++) {
            $line = $OutputLines[$index]
            if ($line -match '^\s*Image has the following (delay load )?dependencies:\s*$' -or
                $line -match '^\s{0,2}Summary\s*$') { break }
            if ([string]::IsNullOrWhiteSpace($line)) { continue }
            if ($line -notmatch '^\s+(.+?)\s*$') { throw "Malformed dumpbin dependency entry: '$line'" }
            $dependency = $matches[1].Trim()
            if ([string]::IsNullOrWhiteSpace($dependency)) { throw 'Empty dumpbin dependency entry.' }
            $dependencies.Add($dependency)
            $sectionCount++
        }
        if ($sectionCount -eq 0) { throw 'Dumpbin dependency section is empty.' }
    }
    return @($dependencies)
}

Export-ModuleMember -Function Get-DumpbinDependencies
