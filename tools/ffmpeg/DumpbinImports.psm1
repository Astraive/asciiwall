function Get-DumpbinDependencies {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [AllowEmptyString()]
        [string[]] $OutputLines
    )

    $headers = [System.Collections.Generic.List[int]]::new()
    $seenSections = @{}
    $insideSection = $false
    for ($index = 0; $index -lt $OutputLines.Count; $index++) {
        $line = $OutputLines[$index]
        $isNormalHeader = [string]::Equals($line, '  Image has the following dependencies:', [System.StringComparison]::Ordinal)
        $isDelayHeader = [string]::Equals($line, '  Image has the following delay load dependencies:', [System.StringComparison]::Ordinal)
        if ($isNormalHeader -or $isDelayHeader) {
            $section = if ($isDelayHeader) { 'delay' } else { 'normal' }
            if ($seenSections.ContainsKey($section)) { throw "Duplicate dumpbin $section dependency section." }
            $seenSections[$section] = $true
            $headers.Add($index)
            $insideSection = $true
        }
        elseif ([string]::Equals($line, '  Summary', [System.StringComparison]::Ordinal)) {
            $insideSection = $false
        }
        else {
            $headerLike = [regex]::Match($line, '\A\s*Image\s+has\s+the\s+following\s+(?:delay\s+load\s+)?dependencies\s*(:)?\s*\z', [System.Text.RegularExpressions.RegexOptions]::IgnoreCase -bor [System.Text.RegularExpressions.RegexOptions]::CultureInvariant)
            $entryShaped = $line.StartsWith('    ', [System.StringComparison]::Ordinal) -and
                $line.Length -gt 4 -and $line[4] -ne ' ' -and $line[4] -ne "`t"
            if ($headerLike.Success -and ($headerLike.Groups[1].Success -or -not $insideSection -or -not $entryShaped)) {
                throw "Malformed dumpbin dependency section header: '$line'"
            }
        }
    }
    if ($headers.Count -eq 0) { throw 'Missing dumpbin dependency section.' }

    $dependencies = [System.Collections.Generic.List[string]]::new()
    foreach ($header in $headers) {
        $sectionCount = 0
        $sectionDependencies = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        for ($index = $header + 1; $index -lt $OutputLines.Count; $index++) {
            $line = $OutputLines[$index]
            if ($headers.Contains($index) -or
                [string]::Equals($line, '  Summary', [System.StringComparison]::Ordinal)) { break }
            if ($line.Length -eq 0) { continue }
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
