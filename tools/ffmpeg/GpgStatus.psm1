function Assert-PinnedSignatureStatus {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [string[]] $OutputLines,
        [Parameter(Mandatory = $true)]
        [string] $PinnedFingerprint
    )

    if ($PinnedFingerprint -notmatch '^[A-Fa-f0-9]{40}$') {
        throw 'Pinned GnuPG primary fingerprint must be exactly 40 hexadecimal characters.'
    }
    $validLines = @($OutputLines | Where-Object { $_ -match '^\[GNUPG:\] VALIDSIG(?:\s|$)' })
    if ($validLines.Count -ne 1) { throw "Expected exactly one GnuPG VALIDSIG status, found $($validLines.Count)." }
    $fields = @($validLines[0] -split '\s+')
    if ($fields.Count -notin @(11, 12) -or
        $fields[0] -ne '[GNUPG:]' -or $fields[1] -ne 'VALIDSIG' -or
        $fields[2] -notmatch '^(?:[A-Fa-f0-9]{40}|[A-Fa-f0-9]{64})$' -or
        $fields[3] -notmatch '^\d{4}-\d{2}-\d{2}$' -or
        $fields[4] -notmatch '^\d+$' -or $fields[5] -notmatch '^\d+$' -or
        $fields[6] -notmatch '^\d+$' -or $fields[7] -notmatch '^\d+$' -or
        $fields[8] -notmatch '^\d+$' -or $fields[9] -notmatch '^\d+$' -or
        $fields[10] -notmatch '^[A-Fa-f0-9]{2}$' -or
        ($fields.Count -eq 12 -and $fields[11] -notmatch '^(?:[A-Fa-f0-9]{40}|[A-Fa-f0-9]{64})$')) {
        throw 'GnuPG returned a missing or malformed VALIDSIG status.'
    }
    $directSigner = $fields[2].ToUpperInvariant()
    $primarySigner = if ($fields.Count -eq 12) { $fields[11].ToUpperInvariant() } else { $null }
    if ($directSigner -ne $PinnedFingerprint.ToUpperInvariant() -and $primarySigner -ne $PinnedFingerprint.ToUpperInvariant()) {
        throw "Signed FFmpeg tag signer did not match the pinned fingerprint: $directSigner"
    }
}

Export-ModuleMember -Function Assert-PinnedSignatureStatus
