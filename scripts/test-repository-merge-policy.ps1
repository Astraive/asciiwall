#requires -Version 7.0
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Load only the pure configuration functions from the AST. The configurator's
# top-level GitHub CLI and report-writing flow is never executed by this test.
$configureScript = Join-Path $PSScriptRoot 'configure-github.ps1'
$tokens = $null
$parseErrors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($configureScript, [ref]$tokens, [ref]$parseErrors)
if ($parseErrors.Count) {
    throw "Syntax errors parsing '$configureScript': $($parseErrors -join '; ')"
}

$functionNames = @(
    'Get-RepositoryDefinitions',
    'New-RepositorySettingsPayload',
    'New-OfflineRepositorySettingsOperation'
)
$loaded = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
foreach ($functionAst in $ast.FindAll({ $args[0] -is [Management.Automation.Language.FunctionDefinitionAst] }, $true)) {
    if ($functionAst.Name -in $functionNames) {
        . ([scriptblock]::Create($functionAst.Extent.Text))
        [void]$loaded.Add($functionAst.Name)
    }
}
foreach ($name in $functionNames) {
    if (-not $loaded.Contains($name)) {
        throw "Missing expected configuration function '$name'."
    }
}

function Assert([bool] $Condition, [string] $Message) {
    if (-not $Condition) { throw $Message }
}

function Assert-RepositoryPolicy($RepositoryDefinition,[bool] $AllowSquash,[bool] $AllowMergeCommit,[bool] $AllowRebase) {
    $operation = New-OfflineRepositorySettingsOperation $RepositoryDefinition
    Assert ($operation.name -ceq 'repository:settings') "Unexpected offline settings operation for $($RepositoryDefinition.slug)."
    Assert ($operation.target -ceq $RepositoryDefinition.slug) "Offline settings operation targets the wrong repository for $($RepositoryDefinition.slug)."
    Assert ($operation.state -ceq 'planned') "Offline settings operation is not planned for $($RepositoryDefinition.slug)."

    $current = [pscustomobject]@{
        description = $RepositoryDefinition.description
        has_discussions = $true
        allow_squash_merge = $AllowSquash
        allow_merge_commit = $AllowMergeCommit
        allow_rebase_merge = $AllowRebase
        delete_branch_on_merge = $true
        allow_forking = $true
        web_commit_signoff_required = $false
        has_issues = $true
    }
    $payload = New-RepositorySettingsPayload $RepositoryDefinition $current
    foreach ($settings in @(
        @{name='allow_squash_merge';value=$AllowSquash},
        @{name='allow_merge_commit';value=$AllowMergeCommit},
        @{name='allow_rebase_merge';value=$AllowRebase}
    )) {
        $name = $settings.name
        $expected = [bool]$settings.value
        Assert ([bool]$operation.desired[$name] -eq $expected) "Offline plan has the wrong $name setting for $($RepositoryDefinition.slug)."
        Assert ([bool]$payload.desired[$name] -eq $expected) "Apply desired payload has the wrong $name setting for $($RepositoryDefinition.slug)."
        Assert ([bool]$payload.patch[$name] -eq $expected) "Apply PATCH payload has the wrong $name setting for $($RepositoryDefinition.slug)."
        Assert ([bool]$payload.observed[$name] -eq $expected) "Observed settings payload has the wrong $name value for $($RepositoryDefinition.slug)."
    }
    Assert ($payload.desired.allow_forking -eq $current.allow_forking -and $payload.desired.has_issues -eq $current.has_issues) "Apply desired payload must preserve unconfigured repository settings for $($RepositoryDefinition.slug)."
}

$repositories = @(Get-RepositoryDefinitions 'Astraive' 'asciiwall' 'asciiwall-library')
Assert ($repositories.Count -eq 2) 'Repository definitions must contain the application and community library exactly once.'
$app = @($repositories | Where-Object { $_.slug -ceq 'Astraive/asciiwall' })
$library = @($repositories | Where-Object { $_.slug -ceq 'Astraive/asciiwall-library' })
Assert ($app.Count -eq 1 -and $library.Count -eq 1) 'Repository definitions must target the expected application and community library repositories.'

Assert-RepositoryPolicy $app[0] $false $false $true
Assert-RepositoryPolicy $library[0] $true $false $false

Write-Output 'PASS: repository merge policy plans and settings payloads differ as required; AST-only regression made no network calls or GitHub mutations.'
