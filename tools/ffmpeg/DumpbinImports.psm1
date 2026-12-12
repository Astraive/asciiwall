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
        if ($OutputLines[$index] -cmatch '^  Image has the following (delay load )?dependencies:\z') {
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
        $sectionDependencies = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        for ($index = $header + 1; $index -lt $OutputLines.Count; $index++) {
            $line = $OutputLines[$index]
            if ($line -cmatch '^  Image has the following (delay load )?dependencies:\z' -or
                $line -ceq '  Summary') { break }
            if ($line -ceq '') { continue }
            # Dumpbin prefixes entries with four ASCII spaces. Extra ASCII
            # indentation is ambiguous with a name starting with whitespace.
            if (-not $line.StartsWith('    ', [System.StringComparison]::Ordinal) -or
                $line.Length -le 4 -or $line[4] -eq ' ' -or $line[4] -eq "`t") {
                throw "Malformed dumpbin dependency entry: '$line'"
            }
            $dependency = $line.Substring(4)
            if (-not $sectionDependencies.Add($dependency)) { throw "Duplicate dumpbin dependency entry: '$dependency'" }
            $dependencies.Add($dependency)
            $sectionCount++
        }
        if ($sectionCount -eq 0) { throw 'Dumpbin dependency section is empty.' }
    }
    return @($dependencies)
}

function Assert-DumpbinAllowedImports {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyCollection()]
        [string[]] $Actual,

        [Parameter(Mandatory = $true)]
        [AllowEmptyCollection()]
        [string[]] $Allowed
    )

    $actualSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $allowedSet = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($name in $Actual) { [void] $actualSet.Add($name) }
    foreach ($name in $Allowed) { [void] $allowedSet.Add($name) }
    if (-not $actualSet.SetEquals($allowedSet)) {
        throw "Dumpbin dependencies do not match the allowed imports. Actual: $($Actual -join ', '); allowed: $($Allowed -join ', ')"
    }
}

Export-ModuleMember -Function Get-DumpbinDependencies, Assert-DumpbinAllowedImports
