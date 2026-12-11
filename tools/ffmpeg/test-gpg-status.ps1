$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'GpgStatus.psm1') -Force

$pinned = 'FCF986EA15E6E293A5644F10B4322F04D67658D8'
$subkey = '0123456789ABCDEF0123456789ABCDEF01234567'
$goodDirect = "[GNUPG:] VALIDSIG $pinned 2025-05-01 1746057600 0 4 0 1 8 00"
$goodSubkey = "[GNUPG:] VALIDSIG $subkey 2025-05-01 1746057600 0 4 0 1 8 00 $pinned"

Assert-PinnedSignatureStatus -OutputLines @($goodDirect) -PinnedFingerprint $pinned
Assert-PinnedSignatureStatus -OutputLines @($goodSubkey) -PinnedFingerprint $pinned

$rejectedCases = @(
    @{ name = 'missing VALIDSIG'; lines = @('[GNUPG:] GOODSIG 1234FF') },
    @{ name = 'malformed VALIDSIG'; lines = @("[GNUPG:] VALIDSIG $pinned 2025-05-01 invalid 0 4 0 1 8 00") },
    @{ name = 'unrelated signer'; lines = @("[GNUPG:] VALIDSIG $subkey 2025-05-01 1746057600 0 4 0 1 8 00") },
    @{ name = 'unrelated primary signer'; lines = @("[GNUPG:] VALIDSIG $subkey 2025-05-01 1746057600 0 4 0 1 8 00 1111111111111111111111111111111111111111") },
    @{ name = 'ambiguous multiple valid signatures'; lines = @($goodDirect, $goodSubkey) }
)
foreach ($case in $rejectedCases) {
    $rejected = $false
    try { Assert-PinnedSignatureStatus -OutputLines $case.lines -PinnedFingerprint $pinned }
    catch { $rejected = $true }
    if (-not $rejected) { throw "Signature-status negative case unexpectedly accepted: $($case.name)" }
}
Write-Output 'Pinned GnuPG status cases passed.'
