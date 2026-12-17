# Offline scope harness for install.ps1 (#5151). Runs under Windows PowerShell 5.1 and PowerShell 7.
#
#   powershell -NoProfile -File tests/windows/install-ps1-scope.ps1 -InstallerPath install.ps1
#   pwsh       -NoProfile -File tests/windows/install-ps1-scope.ps1 -InstallerPath <old>.ps1 -ExpectLeak
#
# Each case pipes the installer text to Invoke-Expression the way `irm ... | iex` does, with the
# network replaced by Invoke-RestMethod / Invoke-WebRequest functions (functions take precedence
# over cmdlets). It asserts that the caller's $ErrorActionPreference, $ProgressPreference and
# [Net.ServicePointManager]::SecurityProtocol are unchanged, that failures throw instead of
# closing the host, and that a -File run still exits 1 with the diagnostic.
#
# Without -ExpectLeak the run passes only when every check passes. With -ExpectLeak it passes only
# when a preference leak is detected (used to reproduce the leak on the unfixed installer).
# Keep this file ASCII-only for the same reason as install.ps1.

param(
    [Parameter(Mandatory = $true)][string]$InstallerPath,
    [switch]$ExpectLeak,
    [string]$ResultPath
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$hInstallerPath = (Resolve-Path -LiteralPath $InstallerPath).ProviderPath
$hInstallerText = Get-Content -LiteralPath $hInstallerPath -Raw -Encoding UTF8
$hShellExe = (Get-Process -Id $PID).Path
$hRepo = 'Takazudo/zudo-front-builder'
$hTriple = 'x86_64-pc-windows-msvc'
$hDummyExeText = 'zfb dummy binary for install-ps1-scope'

Write-Host "Installer under test: $hInstallerPath"
Write-Host "Host: $hShellExe (PowerShell $($PSVersionTable.PSVersion), $($PSVersionTable.PSEdition))"
Write-Host "Mode: $(if ($ExpectLeak) { 'expect-leak' } else { 'expect-clean' })"

# -- Fixtures built at test time (no committed binaries) ------------------------------------------
$hRoot = Join-Path ([IO.Path]::GetTempPath()) "zfb-ps1-scope-$([Guid]::NewGuid().ToString('N'))"
$hFixtureDir = Join-Path $hRoot 'fixture'
New-Item -ItemType Directory -Path $hFixtureDir | Out-Null
$hDummyExe = Join-Path $hFixtureDir 'zfb.exe'
[IO.File]::WriteAllText($hDummyExe, $hDummyExeText)
$hZipPath = Join-Path $hFixtureDir 'fixture.zip'
Compress-Archive -Path $hDummyExe -DestinationPath $hZipPath
$hZipHash = (Get-FileHash -LiteralPath $hZipPath -Algorithm SHA256).Hash.ToLower()

# Mutable state shared with the mocks. Looked up by name through the dynamic scope chain, so the
# name must not collide with any variable the installer assigns.
$ZfbScopeHarness = @{
    Requests      = New-Object System.Collections.Generic.List[string]
    Unexpected    = New-Object System.Collections.Generic.List[string]
    BadChecksum   = $false
    ZipPath       = $hZipPath
    ZipHash       = $hZipHash
    Repo          = $hRepo
    Triple        = $hTriple
}

# -- Network mocks ----------------------------------------------------------------------------------
# [CmdletBinding()] makes any parameter the installer passes that is not declared here a binding error.
function Invoke-RestMethod {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Uri,
        [switch]$UseBasicParsing
    )
    $ZfbScopeHarness.Requests.Add("irm $Uri")
    $api = "https://api.github.com/repos/$($ZfbScopeHarness.Repo)/releases"
    if ($Uri -eq "$api/latest") {
        return [pscustomobject]@{ tag_name = 'v9.9.9'; prerelease = $false }
    }
    if ($Uri -eq "${api}?per_page=30") {
        return @(
            [pscustomobject]@{ tag_name = 'v9.9.10'; prerelease = $false },
            [pscustomobject]@{ tag_name = 'v9.9.10-next.1'; prerelease = $true },
            [pscustomobject]@{ tag_name = 'v9.9.9'; prerelease = $false }
        )
    }
    $ZfbScopeHarness.Unexpected.Add("irm $Uri")
    throw "install-ps1-scope mock: unexpected Invoke-RestMethod URL: $Uri"
}

function Invoke-WebRequest {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$Uri,
        [Parameter(Mandatory = $true)][string]$OutFile,
        [switch]$UseBasicParsing
    )
    $ZfbScopeHarness.Requests.Add("iwr $Uri")
    $pattern = '^https://github\.com/' + [regex]::Escape($ZfbScopeHarness.Repo) +
        '/releases/download/v([^/]+)/zfb-([^/]+)-' + [regex]::Escape($ZfbScopeHarness.Triple) + '\.zip(\.sha256)?$'
    $m = [regex]::Match($Uri, $pattern)
    if (-not $m.Success -or $m.Groups[1].Value -ne $m.Groups[2].Value) {
        $ZfbScopeHarness.Unexpected.Add("iwr $Uri")
        throw "install-ps1-scope mock: unexpected Invoke-WebRequest URL: $Uri"
    }
    if ($m.Groups[3].Success) {
        $hash = $ZfbScopeHarness.ZipHash
        if ($ZfbScopeHarness.BadChecksum) { $hash = '0' * 64 }
        $name = [IO.Path]::GetFileName($Uri.Substring(0, $Uri.Length - '.sha256'.Length))
        [IO.File]::WriteAllText($OutFile, "$hash  $name`n")
    } else {
        Copy-Item -LiteralPath $ZfbScopeHarness.ZipPath -Destination $OutFile -Force
    }
}

# -- Helpers ------------------------------------------------------------------------------------------
$hEnvNames = @('ZFB_VERSION', 'ZFB_INSTALL', 'TEMP', 'TMP', 'NO_COLOR')
$hSavedEnv = @{}
foreach ($n in $hEnvNames) { $hSavedEnv[$n] = [Environment]::GetEnvironmentVariable($n, 'Process') }

function Restore-HarnessEnv {
    foreach ($n in $hEnvNames) { [Environment]::SetEnvironmentVariable($n, $hSavedEnv[$n], 'Process') }
}

function New-CaseDirs([string]$Name) {
    $caseRoot = Join-Path $hRoot $Name
    $dirs = @{
        Root    = $caseRoot
        Install = Join-Path $caseRoot 'install'
        Temp    = Join-Path $caseRoot 'temp'
    }
    New-Item -ItemType Directory -Path $dirs.Temp -Force | Out-Null
    return $dirs
}

function Set-CaseEnv($Dirs, $Version) {
    [Environment]::SetEnvironmentVariable('ZFB_INSTALL', $Dirs.Install, 'Process')
    [Environment]::SetEnvironmentVariable('TEMP', $Dirs.Temp, 'Process')
    [Environment]::SetEnvironmentVariable('TMP', $Dirs.Temp, 'Process')
    # $null removes the variable, which is the "unset" case.
    [Environment]::SetEnvironmentVariable('ZFB_VERSION', $Version, 'Process')
}

# Runs $Text through Invoke-Expression inside a fresh child scope seeded with sentinels, and reports
# that scope's preference and TLS state afterwards. An `exit` reached inside the text would end this
# whole harness run, which then fails because the summary never prints exit 0.
function Invoke-IexInSentinelScope([string]$Text) {
    & {
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]0
        } catch {
            Write-Host "note: could not set SecurityProtocol to SystemDefault; using the current value"
        }
        $hTlsBefore = [Net.ServicePointManager]::SecurityProtocol
        $ErrorActionPreference = 'Continue'
        $ProgressPreference = 'Continue'

        foreach ($cmdName in @('Invoke-RestMethod', 'Invoke-WebRequest')) {
            $resolved = @(Get-Command -Name $cmdName)[0]
            if ($resolved.CommandType -ne 'Function') {
                throw "install-ps1-scope: $cmdName resolves to $($resolved.CommandType), not the mock function"
            }
        }

        $hCaught = $null
        try {
            $null = Invoke-Expression -Command $Text
        } catch {
            $hCaught = $_
        }
        $hHostSurvived = $true

        $state = [pscustomobject]@{
            ErrorActionPreference = "$ErrorActionPreference"
            ProgressPreference    = "$ProgressPreference"
            TlsBefore             = "$hTlsBefore"
            TlsAfter              = "$([Net.ServicePointManager]::SecurityProtocol)"
            HostSurvived          = $hHostSurvived
            Caught                = $hCaught
        }
        $ErrorActionPreference = 'Continue'
        [Net.ServicePointManager]::SecurityProtocol = $hTlsBefore
        return $state
    }
}

function Get-StateFindings($State) {
    $leaks = New-Object System.Collections.Generic.List[string]
    $other = New-Object System.Collections.Generic.List[string]
    if ($State.ErrorActionPreference -ne 'Continue') {
        $leaks.Add("ErrorActionPreference leaked into the caller: Continue -> $($State.ErrorActionPreference)")
    }
    if ($State.ProgressPreference -ne 'Continue') {
        $leaks.Add("ProgressPreference leaked into the caller: Continue -> $($State.ProgressPreference)")
    }
    if ($State.TlsAfter -ne $State.TlsBefore) {
        $other.Add("SecurityProtocol not restored: $($State.TlsBefore) -> $($State.TlsAfter)")
    }
    if (-not $State.HostSurvived) {
        $other.Add('marker after the catch was not reached')
    }
    return [pscustomobject]@{ Leaks = $leaks; Other = $other }
}

function Get-ErrorText($ErrorRecord) {
    if ($null -eq $ErrorRecord) { return '' }
    return "$($ErrorRecord.Exception.Message)`n$ErrorRecord"
}

$hCases = New-Object System.Collections.Generic.List[object]

function Invoke-IexCase {
    param(
        [string]$Name,
        $Version,
        [string]$ExpectedTag,
        [string]$ExpectedError,
        [switch]$BadChecksum
    )
    Write-Host ""
    Write-Host "=== iex case: $Name (ZFB_VERSION=$(if ($null -eq $Version) { '<unset>' } else { $Version })) ==="
    $dirs = New-CaseDirs $Name
    $ZfbScopeHarness.Requests.Clear()
    $ZfbScopeHarness.Unexpected.Clear()
    $ZfbScopeHarness.BadChecksum = [bool]$BadChecksum
    Set-CaseEnv $dirs $Version
    try {
        $state = Invoke-IexInSentinelScope $hInstallerText
    } finally {
        Restore-HarnessEnv
    }

    $findings = Get-StateFindings $state
    $other = $findings.Other
    $exe = Join-Path $dirs.Install 'bin\zfb.exe'
    $installed = Test-Path -LiteralPath $exe
    $errorText = Get-ErrorText $state.Caught

    if ($ExpectedError) {
        if ($null -eq $state.Caught) {
            $other.Add("expected a thrown error containing '$ExpectedError', but nothing was thrown")
        } elseif (-not $errorText.Contains($ExpectedError)) {
            $other.Add("thrown error does not contain '$ExpectedError': $errorText")
        }
        if ($installed) { $other.Add("zfb.exe was installed despite the failure: $exe") }
    } else {
        if ($null -ne $state.Caught) { $other.Add("unexpected error: $errorText") }
        if (-not $installed) {
            $other.Add("zfb.exe was not installed at $exe")
        } elseif ([IO.File]::ReadAllText($exe) -ne $hDummyExeText) {
            $other.Add("installed zfb.exe is not the served fixture")
        }
    }
    if ($ExpectedTag) {
        $wanted = "iwr https://github.com/$hRepo/releases/download/$ExpectedTag/zfb-$($ExpectedTag.Substring(1))-$hTriple.zip"
        if (-not $ZfbScopeHarness.Requests.Contains($wanted)) {
            $other.Add("archive for $ExpectedTag was not requested; requests: $($ZfbScopeHarness.Requests -join ', ')")
        }
    }
    foreach ($u in $ZfbScopeHarness.Unexpected) { $other.Add("unexpected network request: $u") }
    $leftover = @(Get-ChildItem -LiteralPath $dirs.Temp -Force | Where-Object { $_.Name -like 'zfb-install-*' })
    if ($leftover.Count -gt 0) {
        $other.Add("installer temp directory left behind: $($leftover[0].FullName)")
    }

    $hCases.Add([pscustomobject]@{
        name      = $Name
        kind      = 'iex'
        installed = [bool]$installed
        error     = $errorText
        leaks     = @($findings.Leaks)
        failures  = @($other)
    })
}

function Invoke-FileCase {
    param([string]$Name, [string]$Version, [string]$ExpectedDiagnostic)
    Write-Host ""
    Write-Host "=== -File case: $Name (ZFB_VERSION=$Version) ==="
    $dirs = New-CaseDirs $Name
    $stdout = Join-Path $dirs.Root 'stdout.txt'
    $stderr = Join-Path $dirs.Root 'stderr.txt'
    Set-CaseEnv $dirs $Version
    [Environment]::SetEnvironmentVariable('NO_COLOR', '1', 'Process')
    try {
        $proc = Start-Process -FilePath $hShellExe -NoNewWindow -Wait -PassThru `
            -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$hInstallerPath`"" `
            -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    } finally {
        Restore-HarnessEnv
    }
    $text = "$(Get-Content -LiteralPath $stdout -Raw)`n$(Get-Content -LiteralPath $stderr -Raw)"
    Write-Host "exit code: $($proc.ExitCode)"
    Write-Host "--- output ---"
    Write-Host $text
    Write-Host "--------------"

    $other = New-Object System.Collections.Generic.List[string]
    if ($proc.ExitCode -ne 1) { $other.Add("expected exit code 1, got $($proc.ExitCode)") }
    # Error views wrap long messages and prefix continuation lines ('|' in 7, '+' in 5.1), and may
    # add ANSI color; compare with those removed.
    $flat = ($text -replace '\x1b\[[0-9;?]*[A-Za-z]', '') -replace '[\s|+]', ''
    $needle = $ExpectedDiagnostic -replace '[\s|+]', ''
    if (-not $flat.Contains($needle)) {
        $other.Add("diagnostic '$ExpectedDiagnostic' not found in the process output")
    }
    if (Test-Path -LiteralPath (Join-Path $dirs.Install 'bin\zfb.exe')) {
        $other.Add('zfb.exe was installed despite the failure')
    }

    $hCases.Add([pscustomobject]@{
        name      = $Name
        kind      = 'file'
        installed = $false
        exitCode  = $proc.ExitCode
        error     = $text
        leaks     = @()
        failures  = @($other)
    })
}

# -- Detector self-check --------------------------------------------------------------------------------
# The same sentinel scope and findings must report a leak for a leaky script and none for a scoped one.
$hSelfCheckFailures = New-Object System.Collections.Generic.List[string]
$hLeaky = Get-StateFindings (Invoke-IexInSentinelScope @'
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
'@)
if ($hLeaky.Leaks.Count -ne 2) {
    $hSelfCheckFailures.Add("detector missed the inline leaky script (found $($hLeaky.Leaks.Count) of 2 leaks)")
}
$hScoped = Get-StateFindings (Invoke-IexInSentinelScope @'
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
}
'@)
if ($hScoped.Leaks.Count -ne 0 -or $hScoped.Other.Count -ne 0) {
    $hSelfCheckFailures.Add("detector flagged the inline scoped script: $(@($hScoped.Leaks) + @($hScoped.Other) -join '; ')")
}
Write-Host "Detector self-check: $(if ($hSelfCheckFailures.Count -eq 0) { 'ok' } else { $hSelfCheckFailures -join '; ' })"

# -- Cases ----------------------------------------------------------------------------------------------
try {
    Invoke-IexCase -Name 'success-unset' -Version $null -ExpectedTag 'v9.9.9'
    Invoke-IexCase -Name 'success-latest' -Version 'latest' -ExpectedTag 'v9.9.9'
    Invoke-IexCase -Name 'success-pinned' -Version 'v1.2.3' -ExpectedTag 'v1.2.3'
    Invoke-IexCase -Name 'success-latest-prerelease' -Version 'latest-prerelease' -ExpectedTag 'v9.9.10-next.1'
    Invoke-IexCase -Name 'failure-checksum-mismatch' -Version 'v1.2.3' -BadChecksum -ExpectedError 'Checksum mismatch!'
    Invoke-IexCase -Name 'failure-version-without-v' -Version '9.9.9' `
        -ExpectedError "ZFB_VERSION must start with 'v' (e.g. v0.2.0). Got: 9.9.9"
    Invoke-FileCase -Name 'file-version-without-v' -Version '9.9.9' `
        -ExpectedDiagnostic "ZFB_VERSION must start with 'v' (e.g. v0.2.0). Got: 9.9.9"
} finally {
    Restore-HarnessEnv
    Remove-Item -LiteralPath $hRoot -Recurse -Force -ErrorAction SilentlyContinue
}

# -- Summary ----------------------------------------------------------------------------------------------
$hLeakCount = 0
$hFailureCount = 0
Write-Host ""
Write-Host "=== Summary ==="
foreach ($c in $hCases) {
    $hLeakCount += @($c.leaks).Count
    $hFailureCount += @($c.failures).Count
    $status = if (@($c.leaks).Count + @($c.failures).Count -eq 0) { 'clean' } else { 'FINDINGS' }
    Write-Host "[$status] $($c.name) installed=$($c.installed)"
    foreach ($l in $c.leaks) { Write-Host "    leak: $l" }
    foreach ($f in $c.failures) { Write-Host "    fail: $f" }
}

if ($ResultPath) {
    try {
        $hResultCases = [object[]]$hCases.ToArray()
        $hResultSelfCheck = [string[]]$hSelfCheckFailures.ToArray()
        $hResult = New-Object psobject
        $hResult | Add-Member -NotePropertyName installer -NotePropertyValue ([string]$hInstallerPath)
        $hResult | Add-Member -NotePropertyName psVersion -NotePropertyValue "$($PSVersionTable.PSVersion)"
        $hResult | Add-Member -NotePropertyName expectLeak -NotePropertyValue ([bool]$ExpectLeak)
        $hResult | Add-Member -NotePropertyName selfCheck -NotePropertyValue $hResultSelfCheck
        $hResult | Add-Member -NotePropertyName cases -NotePropertyValue $hResultCases
        $hResult | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $ResultPath -Encoding UTF8
    } catch {
        Write-Host "RESULT: FAIL - could not write $ResultPath`: $($_.Exception.Message)"
        Write-Host $_.InvocationInfo.PositionMessage
        exit 1
    }
}

if ($hSelfCheckFailures.Count -gt 0) {
    Write-Host "RESULT: FAIL - the leak detector self-check failed"
    exit 1
}
if ($ExpectLeak) {
    if ($hLeakCount -gt 0) {
        Write-Host "RESULT: PASS - expected preference leak detected ($hLeakCount findings)"
        exit 0
    }
    Write-Host "RESULT: FAIL - -ExpectLeak was given but no preference leak was detected"
    exit 1
}
if ($hLeakCount + $hFailureCount -gt 0) {
    Write-Host "RESULT: FAIL - $hLeakCount leak(s), $hFailureCount other failure(s)"
    exit 1
}
Write-Host "RESULT: PASS - no leaks, no failures"
exit 0
