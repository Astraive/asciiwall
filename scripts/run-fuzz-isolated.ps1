<#
.SYNOPSIS
Runs one cargo-fuzz target with explicit time, memory, output and process caps (QA-002).

.DESCRIPTION
The fuzzer runs inside a Windows Job Object with a job memory limit, an active-process limit
and kill-on-close, so the worker and its children cannot outlive this script or exceed the
caps. Samples are only ever passed to the fuzz binary as file paths; nothing here opens,
previews or executes a sample, and the desktop shell is never involved.

Limits of this isolation, stated plainly: the Job Object bounds memory, process count and
lifetime. It does not block network or filesystem access. For anything beyond a bounded local
smoke run, use a disposable VM or CI runner. The sanitizer (default AddressSanitizer) needs the
nightly toolchain; when it is unavailable the script fails instead of silently running without
one. The script prints the tool versions, caps and result so a run can be recorded as fuzz
evidence; it records no pass for runs it did not complete.

.EXAMPLE
pwsh scripts/run-fuzz-isolated.ps1 -Target ipc_envelope -MaxTotalTimeSeconds 300

.EXAMPLE
pwsh scripts/run-fuzz-isolated.ps1 -Target author_pipeline -MaxTotalTimeSeconds 1800

The SDK-012 targets (author_css, author_ts, author_pipeline, scene13_validate_verify,
program_vm) start from their committed corpus in fuzz/corpus/<target>.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [ValidateSet('archive_inspect', 'manifest_scene', 'clip_reader', 'ipc_envelope', 'image_decode',
        'author_css', 'author_ts', 'author_pipeline', 'scene13_validate_verify', 'program_vm')]
    [string]$Target,
    [ValidateRange(1, 3600)] [int]$MaxTotalTimeSeconds = 300,
    [ValidateRange(64, 8192)] [int]$RssLimitMb = 2048,
    [ValidateRange(1, 60)] [int]$PerInputTimeoutSeconds = 10,
    [ValidateRange(64, 1048576)] [int]$MaxInputBytes = 262144,
    [ValidateRange(1024, 67108864)] [int]$OutputCapBytes = 1048576,
    [ValidateSet('address', 'none')] [string]$Sanitizer = 'address'
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$fuzzDir = Join-Path $root 'fuzz'
$regression = Join-Path $root 'tests/fixtures/ascii-package/regression'

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class FuzzJob {
    [StructLayout(LayoutKind.Sequential)] struct BASIC { public long PerProcessUserTimeLimit, PerJobUserTimeLimit; public uint LimitFlags; public UIntPtr MinWs, MaxWs; public uint ActiveProcessLimit; public UIntPtr Affinity; public uint PriorityClass, SchedulingClass; }
    [StructLayout(LayoutKind.Sequential)] struct IO { public ulong a, b, c, d, e, f; }
    [StructLayout(LayoutKind.Sequential)] struct EXT { public BASIC Basic; public IO Io; public UIntPtr ProcessMemoryLimit, JobMemoryLimit, PeakProcess, PeakJob; }
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateJobObject(IntPtr a, string name);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetInformationJobObject(IntPtr job, int cls, ref EXT info, int len);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool TerminateJobObject(IntPtr job, uint code);
    public static IntPtr Create(ulong memoryBytes, uint processes) {
        IntPtr job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
        EXT ext = new EXT();
        // ACTIVE_PROCESS (0x8) | JOB_MEMORY (0x200) | KILL_ON_JOB_CLOSE (0x2000)
        ext.Basic.LimitFlags = 0x8 | 0x200 | 0x2000;
        ext.Basic.ActiveProcessLimit = processes;
        ext.JobMemoryLimit = new UIntPtr(memoryBytes);
        if (!SetInformationJobObject(job, 9, ref ext, Marshal.SizeOf(typeof(EXT)))) throw new System.ComponentModel.Win32Exception();
        return job;
    }
    public static void Assign(IntPtr job, IntPtr process) { if (!AssignProcessToJobObject(job, process)) throw new System.ComponentModel.Win32Exception(); }
    public static void Kill(IntPtr job) { TerminateJobObject(job, 1); }
}
'@

# Seeds: copy (never open) the retained regression samples for this target into a private scratch dir.
$kinds = switch ($Target) {
    'archive_inspect' { @('archive-header', 'archive-path') }
    'manifest_scene' { @('manifest-duplicate-key', 'scene-graph') }
    'clip_reader' { @('clip-arithmetic') }
    'ipc_envelope' { @('ipc-envelope') }
    default { @() }
}
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("asciiwall-fuzz-$Target-" + [guid]::NewGuid().ToString('N'))
$seedDir = Join-Path $work 'seeds'
New-Item -ItemType Directory -Force -Path $seedDir | Out-Null
$corpus = Get-Content -Raw -LiteralPath (Join-Path $regression 'corpus.json') | ConvertFrom-Json
$seeds = 0
foreach ($entry in $corpus.fixtures | Where-Object { $_.kind -in $kinds }) {
    Copy-Item -LiteralPath (Join-Path $regression $entry.file) -Destination (Join-Path $seedDir $entry.file)
    $seeds++
}
$committed = Join-Path $fuzzDir "corpus/$Target"

$args = @('+nightly', 'fuzz', 'run', $Target, '--fuzz-dir', $fuzzDir, '--sanitizer', $Sanitizer, '--', "-max_total_time=$MaxTotalTimeSeconds", "-rss_limit_mb=$RssLimitMb", "-timeout=$PerInputTimeoutSeconds", "-max_len=$MaxInputBytes", '-print_final_stats=1')
# Seed directories come after the libFuzzer flags; the work dir collects new inputs, never the repo.
$newInputs = Join-Path $work 'new-inputs'
New-Item -ItemType Directory -Force -Path $newInputs | Out-Null
$args += $newInputs
if (Test-Path -LiteralPath $committed) { $args += $committed }
$args += $seedDir

Write-Output "target=$Target sanitizer=$Sanitizer seeds=$seeds max_total_time=${MaxTotalTimeSeconds}s rss_limit=${RssLimitMb}MB per_input_timeout=${PerInputTimeoutSeconds}s max_len=${MaxInputBytes}B output_cap=${OutputCapBytes}B"
Write-Output ("tools: " + ((cargo +nightly --version) -join ' ') + '; ' + ((cargo fuzz --version) -join ' '))

# Build outside the Job Object: optimised sanitizer builds of the workspace need more memory than the
# cap meant for the fuzzer. The capped `cargo fuzz run` below then finds everything up to date.
$previousTargetDir = $env:CARGO_TARGET_DIR
$env:CARGO_TARGET_DIR = Join-Path $fuzzDir 'target'
try {
    & cargo +nightly fuzz build $Target --fuzz-dir $fuzzDir --sanitizer $Sanitizer
    if ($LASTEXITCODE -ne 0) { throw "building fuzz target $Target failed with exit code $LASTEXITCODE" }
}
finally { $env:CARGO_TARGET_DIR = $previousTargetDir }

# MSVC AddressSanitizer binaries load their runtime DLL from PATH; it ships next to cl.exe.
$asanDir = $null
if ($Sanitizer -eq 'address') {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $asanDir = & $vswhere -latest -products * -find 'VC\Tools\MSVC\*\bin\Hostx64\x64\clang_rt.asan_dynamic-x86_64.dll' |
            Select-Object -Last 1 | Split-Path -Parent
    }
    if (-not $asanDir) { Write-Output 'NOTE: AddressSanitizer runtime DLL not found through vswhere; it must already be on PATH' }
}

$job = [FuzzJob]::Create([uint64]($RssLimitMb + 1024) * 1MB, 64)
$psi = [System.Diagnostics.ProcessStartInfo]::new('cargo')
foreach ($a in $args) { $psi.ArgumentList.Add($a) }
$psi.WorkingDirectory = $work
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.UseShellExecute = $false
$psi.Environment['CARGO_TARGET_DIR'] = Join-Path $fuzzDir 'target'
if ($asanDir) { $psi.Environment['PATH'] = $asanDir + ';' + $env:PATH }
$process = [System.Diagnostics.Process]::new()
$process.StartInfo = $psi

[void]$process.Start()
[FuzzJob]::Assign($job, $process.Handle)
$stdout = $process.StandardOutput.ReadToEndAsync()
$stderr = $process.StandardError.ReadToEndAsync()
# Wall-clock cap: fuzz time plus a bounded allowance for start-up and the final up-to-date check.
$deadlineSeconds = $MaxTotalTimeSeconds + 900
$finished = $process.WaitForExit($deadlineSeconds * 1000)
$timedOut = -not $finished
if ($timedOut) { [FuzzJob]::Kill($job); [void]$process.WaitForExit(30000) }
$out = $stdout.Result + $stderr.Result
$truncated = $out.Length -gt $OutputCapBytes
if ($truncated) { $out = $out.Substring($out.Length - $OutputCapBytes) }
Write-Output $out
if ($truncated) { Write-Output "NOTE: output truncated to the last $OutputCapBytes bytes" }
[FuzzJob]::Kill($job)

$crashes = @(Get-ChildItem -LiteralPath (Join-Path $fuzzDir "artifacts/$Target") -ErrorAction SilentlyContinue)
$result = if ($timedOut) { 'timeout' } elseif ($process.ExitCode -eq 0 -and $crashes.Count -eq 0) { 'pass' } else { 'fail' }
Write-Output "result=$result exit_code=$($process.ExitCode) crash_artifacts=$($crashes.Count) timed_out=$timedOut"
Remove-Item -Recurse -Force -LiteralPath $work
if ($result -ne 'pass') { exit 1 }
