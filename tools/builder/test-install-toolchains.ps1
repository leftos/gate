#Requires -Version 7
# Case table for install-toolchains.ps1's argument handling. Copies the script into a scratch folder under the repo's
# .tmp/ with C:\build-box and C:\Tools\bin swapped for scratch paths, runs the copy under Windows PowerShell 5.1 with
# -ExecutionPolicy Bypass as the box does, and checks an unknown parameter or a -Only prefix that matches no step exits
# non-zero before creating anything. Every copy carries an exit 0 guard before its elevation check, so no case needs
# admin or can ever run a step on this PC. It also pins the step list the script reads from its own AST against a plain
# regex over the file. The gate work root checks (its owner, DACL, mandatory label and link refusal) run on their
# function definitions taken from the AST, fed SDDL strings, icacls lines and a scratch junction, and the sccache server
# log's assignment is read from the AST. The sccache step's user variables are set on the Process scope from the AST's
# assignment and function, and its call is checked at User scope. The Smart App Control step's block runs against a
# stubbed registry read and write, and the AMD graphics step's block against stubbed PnP devices and a stubbed pnputil.exe.
# The Godot export template cases run the installer's function under Windows PowerShell 5.1 on a small fake archive with
# a scratch APPDATA. The ssh shell cases run Install-SshShell, Remove-SshShellOldFile, Test-SshShell and Set-SshDefaultShell under
# Windows PowerShell 5.1 on scratch folders, a compiled C# stand-in and a scratch HKCU key, and run the step's block
# against stubs. The gallery module cases run Install-GalleryModule under Windows PowerShell 5.1 on a fake package with a
# stubbed curl.exe, the jq step's block runs against one too, and both steps' places are read from the AST. Prints ok/FAIL
# per case and exits with the failure count.
#
#   pwsh -NoProfile -File tools/builder/test-install-toolchains.ps1
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$sourceScript = Join-Path $PSScriptRoot 'install-toolchains.ps1'
$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$root = Join-Path $repoRoot ".tmp/test-install-toolchains-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
$buildBox = Join-Path $root 'build-box'
$toolsParent = Join-Path $root 'Tools'
$tools = Join-Path $toolsParent 'bin'
$copy = Join-Path $root 'install-toolchains.ps1'
# The script refuses a -User that is not the account running it, so every case runs as this test's own account.
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$userArguments = @('-User', $identity.Name)
$testElevated = ([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$script:fails = 0

function Test-Case {
    param([Parameter(Mandatory)][string]$Name, [Parameter(Mandatory)][scriptblock]$Check)
    try {
        $problem = & $Check
    }
    catch {
        $problem = "threw: $($_.Exception.Message)"
    }
    if ("$problem" -like 'skipped: *') {
        "  skip {0}: {1}" -f $Name, $problem
    }
    elseif ($problem) {
        "  FAIL {0}: {1}" -f $Name, $problem
        $script:fails++
    }
    else { "  ok   {0}" -f $Name }
}

# The step names from the script's own AST: every command named Invoke-Step whose first argument is a string literal
# or an expandable string, taken unexpanded. Any other name kind throws, as install-toolchains.ps1 refuses it.
function Get-StepName {
    param([Parameter(Mandatory)][string]$Path)
    $tokens = $null
    $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$tokens, [ref]$errors)
    if ($null -ne $errors -and $errors.Count) { throw "$Path has parse errors: $($errors[0].Message)" }
    return @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true) |
        ForEach-Object {
            if ($_.GetCommandName() -ne 'Invoke-Step') { return }
            if ($_.CommandElements.Count -lt 2) { throw "Invoke-Step at line $($_.Extent.StartLineNumber) has no name" }
            $first = $_.CommandElements[1]
            if ($first -is [System.Management.Automation.Language.StringConstantExpressionAst]) { return $first.Value }
            if ($first -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) { return $first.Value }
            throw "Invoke-Step at line $($_.Extent.StartLineNumber) has a name that is not a string"
        })
}

# Runs a scratch copy under Windows PowerShell 5.1 and returns its exit code and both streams.
function Invoke-Child {
    param([Parameter(Mandatory)][string]$Path, [string[]]$ScriptArguments)
    $tag = [guid]::NewGuid().ToString('N')
    $outFile = Join-Path $root "stdout-$tag.log"
    $errFile = Join-Path $root "stderr-$tag.log"
    $argumentList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $Path) + @($ScriptArguments)
    $p = Start-Process -FilePath 'powershell.exe' -ArgumentList $argumentList -Wait -PassThru -NoNewWindow `
        -RedirectStandardOutput $outFile -RedirectStandardError $errFile
    $stdOut = if (Test-Path -LiteralPath $outFile) { [IO.File]::ReadAllText($outFile) } else { '' }
    $stdErr = if (Test-Path -LiteralPath $errFile) { [IO.File]::ReadAllText($errFile) } else { '' }
    return [pscustomobject]@{ ExitCode = $p.ExitCode; StdOut = $stdOut; StdErr = $stdErr }
}

# What a refused run created that it must not have: the scratch build-box or the scratch Tools folder.
function Get-CreatedProblem {
    $present = @($buildBox, $toolsParent | Where-Object { Test-Path -LiteralPath $_ })
    if ($present.Count) { return "created $($present -join ', ')" }
    return ''
}

# The definitions of install-toolchains.ps1's functions $Name, taken from its AST, for the caller to dot-source; the whole
# script is never dot-sourced. A missing function throws, which fails the case.
function Get-InstallerFunctionText {
    param([Parameter(Mandatory)][string[]]$Name)
    $texts = foreach ($each in $Name) {
        $definition = $sourceAst.Find({
                param($node)
                $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $each
            }.GetNewClosure(), $true)
        if (-not $definition) { throw "install-toolchains.ps1 defines no $each" }
        $definition.Extent.Text
    }
    return $texts -join "`n"
}

# Runs install-toolchains.ps1's Get-WriteGrantProblem on an ACL whose DACL is $Sddl and returns its answer.
function Get-AclWriteProblem([string]$Sddl) {
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Get-WriteGrantProblem')))
    $acl = [System.Security.AccessControl.DirectorySecurity]::new()
    $acl.SetSecurityDescriptorSddlForm('D:' + $Sddl)
    return Get-WriteGrantProblem -Acl $acl
}

# Runs install-toolchains.ps1's Get-OwnerProblem on a security descriptor given as $Sddl and returns its answer.
function Get-AclOwnerProblem([string]$Sddl) {
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Get-OwnerProblem')))
    $acl = [System.Security.AccessControl.DirectorySecurity]::new()
    $acl.SetSecurityDescriptorSddlForm($Sddl)
    return Get-OwnerProblem -Acl $acl
}

# Runs install-toolchains.ps1's Assert-GateRootSecurity and its helpers and returns the message it threw, or '' when it
# passed.
function Invoke-GateRootSecurityCheck {
    param([Parameter(Mandatory)][string]$Sddl, [string[]]$IcaclsLines = @(), [string]$UserSid = $testUserSid)
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Assert-GateRootSecurity', 'Get-GateRootAce', 'Assert-GateRootNoLabel')))
    try {
        Assert-GateRootSecurity -Sddl $Sddl -IcaclsLines $IcaclsLines -UserSid $UserSid
        return ''
    }
    catch {
        return $_.Exception.Message
    }
}

# A gate root check that must throw: returns '' when it threw a message matching $Expect, else what went wrong.
function Get-GateRootRefusalProblem {
    param([Parameter(Mandatory)][string]$Sddl, [string[]]$IcaclsLines = @(), [Parameter(Mandatory)][string]$Expect)
    $message = Invoke-GateRootSecurityCheck -Sddl $Sddl -IcaclsLines $IcaclsLines
    if (-not $message) { return "passed $Sddl, expected a refusal" }
    if ($message -notmatch $Expect) { return "the refusal does not match '$Expect': $message" }
    return ''
}

# Makes a scratch link to a scratch folder with mklink $MklinkSwitch, grants this user read through the link with
# icacls /L and then without it, and returns '' when the target's SDDL stayed unchanged under /L and changed without it
# exactly when $PlainChangesTarget. A link this account may not create (a symbolic link without Developer Mode or
# elevation) returns a skip line.
function Get-IcaclsLinkProblem {
    param([Parameter(Mandatory)][string]$MklinkSwitch, [Parameter(Mandatory)][bool]$PlainChangesTarget)
    $tag = [guid]::NewGuid().ToString('N').Substring(0, 8)
    $target = Join-Path $root "icacls-target-$tag"
    $link = Join-Path $root "icacls-link-$tag"
    New-Item -ItemType Directory -Force $target | Out-Null
    $made = (& cmd.exe /c "mklink $MklinkSwitch `"$link`" `"$target`" 2>&1") -join ' '
    if ($LASTEXITCODE) {
        if ($MklinkSwitch -eq '/D') { return "skipped: this account cannot create a symbolic link (needs Developer Mode or elevation): $made" }
        return "mklink $MklinkSwitch exited $LASTEXITCODE`: $made"
    }
    try {
        $grant = "*$($identity.User.Value):(R)"
        $before = (Get-Acl -LiteralPath $target).Sddl
        & icacls.exe $link /L /grant $grant /q | Out-Null
        if ($LASTEXITCODE) { return "icacls /L /grant exited $LASTEXITCODE" }
        $afterL = (Get-Acl -LiteralPath $target).Sddl
        if ($afterL -ne $before) { return "icacls /L changed the link's target: $before -> $afterL" }
        & icacls.exe $link /grant $grant /q | Out-Null
        if ($LASTEXITCODE) { return "icacls /grant exited $LASTEXITCODE" }
        $changed = (Get-Acl -LiteralPath $target).Sddl -ne $before
        if ($changed -ne $PlainChangesTarget) { return "icacls without /L changed the target: $changed, expected $PlainChangesTarget" }
        return ''
    }
    finally {
        & cmd.exe /c "rmdir `"$link`"" | Out-Null
    }
}

# Runs install-toolchains.ps1's Assert-GateRootNotLink on $Path and returns the message it threw, or '' when it passed.
function Invoke-GateRootLinkCheck {
    param([Parameter(Mandatory)][string]$Path)
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Assert-GateRootNotLink')))
    try {
        Assert-GateRootNotLink -Path $Path
        return ''
    }
    catch {
        return $_.Exception.Message
    }
}

# Stand-ins for the .NET types the prune task's command calls, swapped in by name: a static .NET call cannot be stubbed.
class FakeEventLog {
    static [System.Collections.Generic.List[object]] $Entries = [System.Collections.Generic.List[object]]::new()
    static [void] WriteEntry([string]$Source, [string]$Message, [System.Diagnostics.EventLogEntryType]$Type, [int]$EventId) {
        [FakeEventLog]::Entries.Add([pscustomobject]@{ Source = $Source; Message = $Message; Type = "$Type"; EventId = $EventId })
    }
}
class FakeDriveInfo {
    [long]$AvailableFreeSpace = 10GB
    FakeDriveInfo([string]$Name) {
        if ($Name -ne 'D:') { throw "the task asked for the free space of '$Name', expected D:" }
    }
}

# The prune task step's closing and whole command strings, built by the step's own assignments for a root at
# D:\gate-remote.
function Get-PruneCommandString {
    $block = Get-StepBlock 'Work-folder prune task'
    if (-not $block) { throw 'install-toolchains.ps1 has no Work-folder prune task step' }
    $names = 'eventSource', 'gateExe', 'drive', 'closingCommand', 'pruneCommand'
    $assignments = @($block.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $node.Left.VariablePath.UserPath -in $names
            }.GetNewClosure(), $true) | Sort-Object { $_.Extent.StartOffset })
    $GateRoot = 'D:\gate-remote'
    foreach ($assignment in $assignments) { Invoke-Expression $assignment.Extent.Text }
    foreach ($name in 'closingCommand', 'pruneCommand') {
        if (-not (Get-Variable -Name $name -Scope Local -ErrorAction SilentlyContinue)) { throw "the step assigns no `$$name" }
    }
    return [pscustomobject]@{ Closing = $closingCommand; Prune = $pruneCommand }
}

# The script block of install-toolchains.ps1's step whose name starts with $Prefix, or $null when it has none.
function Get-StepBlock {
    param([Parameter(Mandatory)][string]$Prefix)
    $step = $sourceAst.Find({
            param($node)
            $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -eq 'Invoke-Step' -and
            $node.CommandElements.Count -ge 3 -and "$($node.CommandElements[1].Value)" -like "$Prefix*"
        }.GetNewClosure(), $true)
    if (-not $step) { return $null }
    return $step.CommandElements[2]
}

# The commands named $Name inside $Block.
function Get-BlockCommand {
    param([Parameter(Mandatory)]$Block, [Parameter(Mandatory)][string[]]$Name)
    return , @($Block.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.CommandAst] -and $node.GetCommandName() -in $Name
            }.GetNewClosure(), $true))
}

# The argument of $Command's parameter -$Name, or $null when the parameter is absent or a bare switch.
function Get-ParameterArgument {
    param([Parameter(Mandatory)]$Command, [Parameter(Mandatory)][string]$Name)
    $elements = $Command.CommandElements
    for ($i = 0; $i -lt $elements.Count; $i++) {
        $element = $elements[$i]
        if ($element -isnot [System.Management.Automation.Language.CommandParameterAst] -or $element.ParameterName -ne $Name) { continue }
        if ($element.Argument) { return $element.Argument }
        if ($i + 1 -lt $elements.Count -and $elements[$i + 1] -isnot [System.Management.Automation.Language.CommandParameterAst]) {
            return $elements[$i + 1]
        }
        return $null
    }
    return $null
}

# The text of $Expression and of every assignment in $Block to a variable it reads, followed to $Depth levels, with the
# names of the variables read on the way.
function Resolve-BlockExpression {
    param([Parameter(Mandatory)]$Block, [Parameter(Mandatory)]$Expression, [int]$Depth = 4)
    $texts = @($Expression.Extent.Text)
    $variables = @($Expression.FindAll({ param($node) $node -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) |
        ForEach-Object { $_.VariablePath.UserPath })
    if ($Depth -gt 0) {
        foreach ($variable in @($variables | Select-Object -Unique)) {
            $assignments = @($Block.FindAll({
                        param($node)
                        $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                        $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                        $node.Left.VariablePath.UserPath -eq $variable
                    }.GetNewClosure(), $true))
            foreach ($assignment in $assignments) {
                $inner = Resolve-BlockExpression -Block $Block -Expression $assignment.Right -Depth ($Depth - 1)
                $texts += $inner.Texts
                $variables += $inner.Variables
            }
        }
    }
    return [pscustomobject]@{ Texts = $texts; Variables = $variables }
}

# The Register-ScheduledTask call in $Block whose -TaskName argument is written $TaskName, as the AST text reads it.
function Get-RegisterCall {
    param([Parameter(Mandatory)]$Block, [Parameter(Mandatory)][string]$TaskName)
    $call = $null
    foreach ($command in (Get-BlockCommand $Block 'Register-ScheduledTask')) {
        $argument = Get-ParameterArgument $command 'TaskName'
        if ($argument -and "$($argument.Extent.Text)" -eq $TaskName) { $call = $command }
    }
    return $call
}

# The literal install-toolchains.ps1 assigns at its top level to $Name, or $null when it assigns none.
function Get-TopLevelValue([string]$Name) {
    $assignments = @($sourceAst.FindAll({
                param($node)
                $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $node.Left.VariablePath.UserPath -eq $Name
            }.GetNewClosure(), $true))
    foreach ($assignment in $assignments) {
        $right = $assignment.Right
        if ($right -is [System.Management.Automation.Language.CommandExpressionAst]) { $right = $right.Expression }
        if ($right -is [System.Management.Automation.Language.StringConstantExpressionAst]) { return $right.Value }
    }
    return $null
}

# Runs install-toolchains.ps1's cargo config merge, its functions taken from the AST and $cargoBuildKey from its top
# level, on $Lines with the wrapper $Wrapper, and returns the merged lines.
function Invoke-CargoConfigMerge([string[]]$Lines, [string]$Wrapper) {
    $cargoBuildKey = Get-TopLevelValue 'cargoBuildKey'
    if (-not $cargoBuildKey) { throw 'install-toolchains.ps1 assigns no literal to $cargoBuildKey' }
    $names = 'Merge-CargoBuildConfig', 'Merge-CargoBuildKey', 'Find-CargoBuildKey', 'Get-CargoKeyPattern',
    'Add-CargoConfigLine', 'Add-CargoConfigSection', 'Add-CargoBuildLine'
    . ([scriptblock]::Create((Get-InstallerFunctionText $names)))
    return , [string[]](Merge-CargoBuildConfig $Lines $Wrapper)
}

# What differs between the merge of $Lines and $Want, or '' when they match line for line.
function Get-CargoMergeProblem([string[]]$Lines, [string[]]$Want) {
    $got = Invoke-CargoConfigMerge $Lines 'C:\Tools\bin\sccache.exe'
    if (($got -join "`n") -ceq ($Want -join "`n")) { return '' }
    return "got [$($got -join ' | ')], expected [$($Want -join ' | ')]"
}

# The text $Block builds for $Call's -$Name parameter, the step's variable assignments followed; '' when it is absent.
function Get-StepArgumentText {
    param([Parameter(Mandatory)]$Block, [Parameter(Mandatory)]$Call, [Parameter(Mandatory)][string]$Name)
    $argument = Get-ParameterArgument $Call $Name
    if (-not $argument) { return '' }
    return (Resolve-BlockExpression -Block $Block -Expression $argument).Texts -join ' '
}

# Runs the Visual C++ Redistributable step's block against stubs in a scratch download folder: Get-VCRedistVersion
# answers $Versions in turn, Invoke-Installer throws "<file> exited <InstallerExit>" when that is not 0, Get-File records
# the URL without writing the file, and Write-InstallLog records. -Cached puts a stale vc_redist.x64.exe in the folder
# first. Returns what the stubs saw, the block's thrown message, and whether that file survived.
function Invoke-VCRedistStep {
    param([Parameter(Mandatory)][version[]]$Versions, [int]$InstallerExit = 0, [switch]$Cached)
    $block = Get-StepBlock 'Visual C++ Redistributable 14.51'
    if (-not $block) { throw 'install-toolchains.ps1 has no Visual C++ Redistributable step' }
    $dir = Join-Path $root "vc-redist-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Force $dir | Out-Null
    if ($Cached) { Set-Content -LiteralPath (Join-Path $dir 'vc_redist.x64.exe') -Value 'stale download' }
    $pending = [System.Collections.Generic.Queue[object]]::new()
    foreach ($version in $Versions) { $pending.Enqueue($version) }
    $log = [System.Collections.Generic.List[string]]::new()
    $downloads = [System.Collections.Generic.List[string]]::new()
    $installs = [System.Collections.Generic.List[object]]::new()
    function Write-InstallLog([string]$Message) { [void]$log.Add($Message) }
    function Get-VCRedistVersion { if ($pending.Count) { $pending.Dequeue() } else { $null } }
    function Get-File([string]$Url) { [void]$downloads.Add($Url); return (Join-Path $dir 'vc_redist.x64.exe') }
    function Invoke-Installer([string]$File, [string[]]$Arguments) {
        [void]$installs.Add([pscustomobject]@{ File = $File; Arguments = $Arguments })
        if ($InstallerExit) { throw "$File exited $InstallerExit" }
    }
    $dl = $dir
    $vcRedistFloor = [version]'14.51.36247'
    $errorMessage = $null
    try { $null = & ($block.ScriptBlock.GetScriptBlock()) }
    catch { $errorMessage = $_.Exception.Message }
    return [pscustomobject]@{
        Log        = @($log)
        Downloads  = @($downloads)
        Installs   = @($installs)
        Error      = $errorMessage
        CachedLeft = (Test-Path -LiteralPath (Join-Path $dir 'vc_redist.x64.exe'))
    }
}

# Runs install-toolchains.ps1's Install-DotnetSdk against stubs in a scratch download folder: Get-File answers a file
# holding "fake dotnet sdk" without downloading, Invoke-Installer records its file and arguments, and Write-InstallLog
# records. -WrongHash passes a hash that is not the file's; otherwise the file's own SHA-512. Returns the file, the hash
# passed, what the installer was asked to run and the thrown message.
function Invoke-DotnetSdkInstall {
    param([Parameter(Mandatory)][string]$Version, [switch]$WrongHash)
    $dir = Join-Path $root "dotnet-sdk-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $file = Join-Path $dir "dotnet-sdk-$Version-win-x64.exe"
    Set-Content -LiteralPath $file -Value 'fake dotnet sdk'
    $sha = (Get-FileHash -LiteralPath $file -Algorithm SHA512).Hash
    if ($WrongHash) { $sha = '0' * 128 }
    $installs = [System.Collections.Generic.List[object]]::new()
    function Get-File([string]$Url) { return $file }
    function Invoke-Installer([string]$File, [string[]]$Arguments) {
        [void]$installs.Add([pscustomobject]@{ File = $File; Arguments = $Arguments })
    }
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Install-DotnetSdk')))
    $errorMessage = $null
    try { Install-DotnetSdk -Version $Version -Sha512 $sha }
    catch { $errorMessage = $_.Exception.Message }
    return [pscustomobject]@{ File = $file; Sha512 = $sha; Installs = @($installs); Error = $errorMessage }
}

# A package zip as the PowerShell Gallery publishes one: the module's manifest beside the records no installed module holds.
function Get-FakeModuleZip {
    $path = Join-Path $root "fake-module-$([guid]::NewGuid().ToString('N').Substring(0, 8)).zip"
    $zip = [IO.Compression.ZipFile]::Open($path, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in 'Fake.psd1', 'Fake.nuspec', '_rels/.rels', 'package/x.psmdcp', '[Content_Types].xml') {
            $writer = [IO.StreamWriter]::new($zip.CreateEntry($name).Open())
            $writer.Write("fake $name")
            $writer.Dispose()
        }
    }
    finally { $zip.Dispose() }
    return $path
}

# Runs install-toolchains.ps1's Install-GalleryModule for Fake 1.0.0 $Runs times in a Windows PowerShell 5.1 child, with a
# scratch ProgramFiles and download folder and a curl.exe function that copies a fake package to the -o path and records
# the call. -WrongHash passes a hash that is not the package's. Returns the log, the thrown message, the curl.exe calls of
# the last run, what Modules\Fake and Modules\Fake\1.0.0 hold, whether the extract folder is left, and the package's hash.
function Invoke-GalleryModuleInstall {
    param([int]$Runs = 1, [switch]$WrongHash)
    $zip = Get-FakeModuleZip
    $got = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    $sha = if ($WrongHash) { '0' * 64 } else { $got }
    $body = @'
$env:ProgramFiles = Join-Path $WorkDir 'pf'
$dl = Join-Path $WorkDir 'downloads'
New-Item -ItemType Directory -Force $dl | Out-Null
$calls = Join-Path $WorkDir 'curl.log'
function curl.exe {
    Add-Content -LiteralPath $calls -Value ($args -join ' ')
    Copy-Item -LiteralPath '__ZIP__' -Destination $args[[array]::IndexOf($args, '-o') + 1]
    $global:LASTEXITCODE = 0
}
foreach ($run in 1..__RUNS__) {
    if (Test-Path -LiteralPath $calls) { Remove-Item -LiteralPath $calls }
    try { Install-GalleryModule 'Fake' '1.0.0' '__SHA__' } catch { "ERROR $($_.Exception.Message)" }
}
if (Test-Path -LiteralPath $calls) { foreach ($line in Get-Content -LiteralPath $calls) { "CALL $line" } }
$fake = Join-Path $env:ProgramFiles 'PowerShell\Modules\Fake'
if (Test-Path -LiteralPath $fake) { foreach ($entry in Get-ChildItem -LiteralPath $fake -Force) { "VERSION $($entry.Name)" } }
$module = Join-Path $fake '1.0.0'
if (Test-Path -LiteralPath $module) { foreach ($entry in Get-ChildItem -LiteralPath $module -Recurse -Force) { "FILE $($entry.Name)" } }
if (Test-Path -LiteralPath (Join-Path $dl 'fake-extract')) { 'EXTRACT left' }
'@
    $body = $body.Replace('__ZIP__', $zip).Replace('__RUNS__', "$Runs").Replace('__SHA__', $sha)
    $lines = Invoke-InstallerChild -Tag 'gallery' -Functions 'Install-GalleryModule' -Body $body
    $pick = { param($prefix) @($lines | Where-Object { $_ -like "$prefix *" } | ForEach-Object { $_.Substring($prefix.Length + 1) }) }
    return [pscustomobject]@{
        Log      = @(& $pick 'LOG')
        Error    = (@(& $pick 'ERROR') -join ' ')
        Calls    = @(& $pick 'CALL')
        Versions = @(& $pick 'VERSION')
        Files    = @(& $pick 'FILE')
        Extract  = @(& $pick 'EXTRACT').Count -gt 0
        Hash     = $got
    }
}

# Runs the jq step's block with a scratch download folder and tools folder and a curl.exe that writes other bytes than the
# release's to the -o path. Returns the thrown message and whether jq.exe was left in the tools folder.
function Invoke-JqStepWithOtherByte {
    $block = Get-StepBlock 'jq 1.8.2'
    if (-not $block) { throw 'install-toolchains.ps1 has no jq 1.8.2 step' }
    $dir = Join-Path $root "jq-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    $dl = Join-Path $dir 'downloads'
    $tools = Join-Path $dir 'bin'
    New-Item -ItemType Directory -Force $dl, $tools | Out-Null
    function Write-InstallLog([string]$Message) { }
    function curl.exe {
        Set-Content -LiteralPath $args[[array]::IndexOf($args, '-o') + 1] -Value 'not jq'
        $global:LASTEXITCODE = 0
    }
    $errorMessage = $null
    try { $null = & ($block.ScriptBlock.GetScriptBlock()) }
    catch { $errorMessage = $_.Exception.Message }
    $downloaded = Join-Path $dl 'jq-1.8.2-windows-amd64.exe'
    return [pscustomobject]@{
        Error  = $errorMessage
        Hash   = if (Test-Path -LiteralPath $downloaded) { (Get-FileHash -LiteralPath $downloaded -Algorithm SHA256).Hash }
        JqLeft = (Test-Path -LiteralPath (Join-Path $tools 'jq.exe'))
    }
}

# What is wrong with the step order: $Next is not the step directly after $Previous.
function Get-StepOrderProblem([string]$Previous, [string]$Next) {
    $names = @(Get-StepName $sourceScript)
    $index = $names.IndexOf($Previous)
    if ($index -lt 0) { return "the $Previous step is missing from: $($names -join ', ')" }
    $after = @($names | Select-Object -Skip ($index + 1) -First 1)
    if ("$after" -ne $Next) { return "the step after $Previous is '$after', expected '$Next'" }
    return ''
}

# Runs the Smart App Control step's block against stubs: Get-Item answers a fake CI policy key whose GetValue returns
# $State, or $null when -NoKey; Set-ItemProperty records its arguments and throws, so a branch that would change the
# setting stops before CiTool runs; Write-InstallLog records. Returns the log, the recorded sets and the thrown message.
# Runs Wait-SccacheServer over a server that listens at poll $ListensAt (0: never) and a task whose state at each poll is
# $StateAt's answer, with a log that grows at poll $ExitsAt (0: never). Returns the pids, or 'threw: ' and the message.
function Invoke-SccacheWait {
    param([int]$ListensAt, [scriptblock]$StateAt = { 'Running' }, [int]$ExitsAt)
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Wait-SccacheServer')))
    $sccacheServerPolls = 300
    $sccacheTaskPath = '\build-box\'
    $sccacheTaskName = 'sccache-server'
    $clock = @{ Poll = 1 }
    function Start-Sleep { $clock.Poll++ }
    function Get-SccacheListener { if ($ListensAt -and $clock.Poll -ge $ListensAt) { [pscustomobject]@{ Id = 42 } } }
    function Get-SccacheServerTask { [pscustomobject]@{ State = (& $StateAt $clock.Poll) } }
    function Get-SccacheLogLength { if ($ExitsAt -and $clock.Poll -ge $ExitsAt) { 200 } else { 100 } }
    try { return "$(Wait-SccacheServer 'C:\x\sccache.exe' 'C:\x\server.log' 100)" }
    catch { return "threw: $($_.Exception.Message)" }
}

# Runs Set-SccacheUserVariable, taken from install-toolchains.ps1's AST, on the Process scope with the top-level
# $sccacheUserVariables, puts the four process variables back in a finally, and returns the values read before the restore
# and the log lines Write-InstallLog recorded.
function Invoke-SccacheVariableSet {
    $names = 'SCCACHE_IGNORE_SERVER_IO_ERROR', 'SCCACHE_CLIENT_SIDE', 'SCCACHE_BASEDIRS_GIT_ROOT',
    'SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS'
    $saved = @{}
    foreach ($name in $names) { $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
    $log = [System.Collections.Generic.List[string]]::new()
    function Write-InstallLog([string]$Message) { [void]$log.Add($Message) }
    $assignment = $sourceAst.Find({
            param($node)
            $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
            $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
            $node.Left.VariablePath.UserPath -eq 'sccacheUserVariables'
        }, $true)
    if (-not $assignment) { throw 'install-toolchains.ps1 assigns no $sccacheUserVariables' }
    try {
        . ([scriptblock]::Create($assignment.Extent.Text))
        . ([scriptblock]::Create((Get-InstallerFunctionText 'Set-SccacheUserVariable')))
        Set-SccacheUserVariable 'Process'
        $values = [ordered]@{}
        foreach ($name in $names) { $values[$name] = [Environment]::GetEnvironmentVariable($name, 'Process') }
        return [pscustomobject]@{ Values = $values; Log = @($log) }
    }
    finally {
        foreach ($name in $names) { [Environment]::SetEnvironmentVariable($name, ($saved[$name] ?? [NullString]::Value), 'Process') }
    }
}

function Invoke-SmartAppControlStep {
    param($State, [switch]$NoKey)
    $block = Get-StepBlock 'Smart App Control off'
    if (-not $block) { throw 'install-toolchains.ps1 has no Smart App Control off step' }
    $log = [System.Collections.Generic.List[string]]::new()
    $sets = [System.Collections.Generic.List[string]]::new()
    $policyKey = [pscustomobject]@{} | Add-Member -MemberType ScriptMethod -Name GetValue -Value { param($Name) $State }.GetNewClosure() -PassThru
    function Write-InstallLog([string]$Message) { [void]$log.Add($Message) }
    function Get-Item { if ($NoKey) { $null } else { $policyKey } }
    function Set-ItemProperty { [void]$sets.Add("$args"); throw 'stub: Set-ItemProperty called' }
    $errorMessage = $null
    try { $null = & ($block.ScriptBlock.GetScriptBlock()) }
    catch { $errorMessage = $_.Exception.Message }
    return [pscustomobject]@{ Log = @($log); Sets = @($sets); Error = $errorMessage }
}

# What went wrong when the Smart App Control step changed something or did not log exactly $Expect, or ''.
function Get-SmartAppControlNoChangeProblem {
    param([Parameter(Mandatory)]$Result, [Parameter(Mandatory)][string]$Expect)
    if ($Result.Sets.Count) { return "the step set $($Result.Sets -join '; ')" }
    if ($Result.Error) { return "the step threw: $($Result.Error)" }
    if (($Result.Log -join ' | ') -ne $Expect) { return "the step logged: $($Result.Log -join ' | ')" }
    return ''
}

# One display device as Get-PnpDevice answers it: its instance id, status, problem code, friendly name and driver service.
function New-TestDisplayDevice {
    param(
        [Parameter(Mandatory)][string]$InstanceId,
        [string]$Status = 'OK',
        [string]$Problem = 'CM_PROB_NONE',
        [string]$Name = 'Display',
        [string]$Service = 'nvlddmkm'
    )
    return [pscustomobject]@{
        InstanceId = $InstanceId; Status = $Status; Problem = $Problem; FriendlyName = $Name; Service = $Service
    }
}

# Runs the Unused AMD graphics off step's block against stubs: Get-PnpDevice answers $Devices for the Display class, and
# a read-back by InstanceId returns that device with Problem $ReadBackProblem (CM_PROB_DISABLED by default); pnputil.exe
# records its arguments and exits $PnputilExit without touching the machine; Disable-AmdGraphics comes from the AST;
# Write-InstallLog records and prints, as the real one does. Refuses to run when pnputil.exe does not resolve to the stub
# function. Returns the log, what the step printed, the pnputil calls, the thrown message and what pnputil.exe resolved to.
function Invoke-AmdGraphicsStep {
    param(
        [Parameter(Mandatory)][object[]]$Devices,
        [int]$PnputilExit = 0,
        [string]$ReadBackProblem = 'CM_PROB_DISABLED'
    )
    $block = Get-StepBlock 'Unused AMD graphics off'
    if (-not $block) { throw 'install-toolchains.ps1 has no Unused AMD graphics off step' }
    . ([scriptblock]::Create((Get-InstallerFunctionText 'Disable-AmdGraphics')))
    $log = [System.Collections.Generic.List[string]]::new()
    $calls = [System.Collections.Generic.List[string]]::new()
    function Write-InstallLog([string]$Message) { [void]$log.Add($Message); Write-Output $Message }
    function Get-PnpDevice {
        [CmdletBinding()]
        param([string]$Class, [switch]$PresentOnly, [string]$InstanceId)
        if (-not $InstanceId) { return @($Devices) }
        $found = @($Devices | Where-Object { $_.InstanceId -eq $InstanceId })[0]
        return [pscustomobject]@{
            InstanceId = $found.InstanceId; Status = 'Error'; Problem = $ReadBackProblem
            FriendlyName = $found.FriendlyName
        }
    }
    function pnputil.exe {
        [void]$calls.Add(($args -join ' '))
        $global:LASTEXITCODE = $PnputilExit
        Write-Output 'Microsoft PnP Utility'
    }
    $resolved = (Get-Command pnputil.exe -ErrorAction SilentlyContinue).CommandType
    if ($resolved -ne 'Function') { throw "Get-Command pnputil.exe resolved to '$resolved', not the stub function" }
    $errorMessage = $null
    $printed = @()
    try { $printed = @(& ($block.ScriptBlock.GetScriptBlock())) }
    catch { $errorMessage = $_.Exception.Message }
    return [pscustomobject]@{
        Log = @($log); Printed = $printed; Calls = @($calls); Error = "$errorMessage"; PnputilResolves = "$resolved"
    }
}

# What went wrong when the AMD graphics step's result does not match: its log must be exactly $Expect, its pnputil calls
# exactly $Calls (none by default), its thrown message exactly $Throws (none by default), and pnputil.exe must have
# resolved to the stub function. Returns '' on a match, else the problem.
function Get-AmdGraphicsProblem {
    param(
        [Parameter(Mandatory)]$Result,
        [Parameter(Mandatory)][AllowEmptyString()][string]$Expect,
        [string[]]$Calls = @(),
        [string]$Throws = ''
    )
    if ($Result.PnputilResolves -ne 'Function') {
        return "Get-Command pnputil.exe resolved to $($Result.PnputilResolves), not the stub function"
    }
    $gotCalls = @($Result.Calls) -join ' | '
    $wantCalls = $Calls -join ' | '
    if ($gotCalls -ne $wantCalls) { return "pnputil was called with '$gotCalls', expected '$wantCalls'" }
    if ($Result.Error -ne $Throws) { return "the step threw '$($Result.Error)', expected '$Throws'" }
    $gotLog = @($Result.Log) -join ' | '
    if ($gotLog -ne $Expect) { return "the step logged: '$gotLog'" }
    $printed = @($Result.Printed) -join ' | '
    if ($printed -ne $Expect) { return "the step printed '$printed', expected its log line alone" }
    return ''
}

# Writes a small stand-in for a Godot export template archive to $Path: every file the step installs except $Without, each
# holding its own name, and two files the step leaves out. Returns the archive's SHA-512.
function New-FakeTemplateArchive {
    param([Parameter(Mandatory)][string]$Path, [string[]]$Without)
    $zip = [IO.Compression.ZipFile]::Open($Path, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in @($godotTemplateNames) + @('macos.zip', 'windows_release_arm64.exe')) {
            if ($name -in $Without) { continue }
            $writer = [IO.StreamWriter]::new($zip.CreateEntry("templates/$name").Open())
            try { $writer.Write("fake $name") } finally { $writer.Dispose() }
        }
    }
    finally { $zip.Dispose() }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA512).Hash
}

# Runs install-toolchains.ps1's Install-GodotExportTemplate $Runs times for 4.7.2-stable, in one Windows PowerShell 5.1
# child with a scratch APPDATA. Its functions come from the AST, and Get-File answers the fake archive for the release's
# own URL and throws for any other. $Arrange runs first, given the version folder's path. Returns each run's result, the
# log lines, the deny ACEs on the version folder, that folder's path and the archive's.
function Invoke-GodotTemplateInstall {
    param([string[]]$Without, [switch]$WrongHash, [int]$Runs = 1, [scriptblock]$Arrange)
    $dir = Join-Path $root "godot-templates-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    $target = Join-Path $dir 'Godot\export_templates\4.7.2.stable.mono'
    New-Item -ItemType Directory -Force $dir | Out-Null
    $archive = Join-Path $dir 'Godot_v4.7.2-stable_mono_export_templates.tpz'
    $sha = New-FakeTemplateArchive -Path $archive -Without $Without
    if ($WrongHash) { $sha = '0' * 128 }
    if ($Arrange) { & $Arrange $target }
    $functions = Get-InstallerFunctionText 'Add-BuilderWriteDeny', 'Remove-BuilderWriteDeny', 'Get-GodotTemplateDir',
        'Test-GodotTemplateSet', 'Assert-GodotTemplateNotLink', 'Get-GodotTemplateEntry', 'Expand-GodotTemplateSet',
        'Install-GodotExportTemplate'
    $child = Join-Path $dir 'run.ps1'
    Set-Content -LiteralPath $child -Value (@'
param([string]$Dir, [string]$Archive, [string]$Sha, [string]$Target, [int]$Runs)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$env:APPDATA = $Dir
# This test's PowerShell 7 hands down its own module path, on which Windows PowerShell finds no Get-FileHash.
$env:PSModulePath = Join-Path $PSHOME 'Modules'
$userSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
function Write-InstallLog([string]$Message) { "LOG $Message" }
function Get-File([string]$Url) {
    $want = 'https://github.com/godotengine/godot-builds/releases/download/4.7.2-stable/' + [IO.Path]::GetFileName($Archive)
    if ($Url -ne $want) { throw "stub: Get-File was asked for $Url" }
    return $Archive
}
'@ + "`n$functions`n" + @'
for ($i = 0; $i -lt $Runs; $i++) {
    try { Install-GodotExportTemplate -Release '4.7.2-stable' -Sha512 $Sha; 'RUN ok' }
    catch { "RUN $($_.Exception.Message)" }
}
if (Test-Path -LiteralPath $Target) {
    $rules = (New-Object IO.DirectoryInfo $Target).GetAccessControl().GetAccessRules($true, $false, [Security.Principal.SecurityIdentifier])
    "DENY $(@($rules | Where-Object { $_.AccessControlType -eq 'Deny' -and $_.IdentityReference.Value -eq $userSid }).Count)"
    Remove-BuilderWriteDeny $Target
}
'@)
    $r = Invoke-Child -Path $child -ScriptArguments @($dir, $archive, $sha, $target, "$Runs")
    if ($r.ExitCode -or $r.StdErr) { throw "the child exited $($r.ExitCode): $($r.StdErr)" }
    $lines = @($r.StdOut -split '\r?\n')
    return [pscustomobject]@{
        Runs    = @($lines -like 'RUN *' -replace '^RUN ')
        Log     = @($lines -like 'LOG *' -replace '^LOG ')
        Deny    = "$($lines -like 'DENY *' -replace '^DENY ')"
        Target  = $target
        Archive = $archive
    }
}

# What is wrong with a finished template install: a run that failed, a version folder that does not hold exactly the six
# files with the archive's content, anything left beside it, a missing write-deny or a deleted download; else ''.
function Get-GodotTemplateProblem {
    param([Parameter(Mandatory)]$Result)
    $bad = @($Result.Runs | Where-Object { $_ -ne 'ok' })
    if ($bad.Count) { return "a run failed: $($bad -join ' | ')" }
    $held = @(Get-ChildItem -LiteralPath $Result.Target -Recurse -Force | ForEach-Object Name | Sort-Object)
    $want = @($godotTemplateNames | Sort-Object)
    if (($held -join ', ') -ne ($want -join ', ')) { return "the version folder holds $($held -join ', ')" }
    foreach ($name in $want) {
        $text = [IO.File]::ReadAllText((Join-Path $Result.Target $name))
        if ($text -ne "fake $name") { return "$name holds '$text'" }
    }
    $beside = @(Get-ChildItem -LiteralPath (Split-Path -Parent $Result.Target) -Force | ForEach-Object Name)
    if ($beside.Count -ne 1) { return "export_templates holds $($beside -join ', ')" }
    if ($Result.Deny -ne '2') { return "the version folder has '$($Result.Deny)' write-deny ACEs for the user, expected 2" }
    if (-not (Test-Path -LiteralPath $Result.Archive)) { return 'the download is gone' }
    return ''
}

# Compiles a C# stand-in for ssh-shell.exe to a file under $root, once, and returns its path. It appends its raw command
# line, whether stdin was redirected and how many bytes stdin held to the file GATE_SSH_SHELL_STANDIN_LOG names, then
# answers Test-SshShell's three lines: exit 5 with no output, "gate-shell" and exit 0, exit 37. With
# GATE_SSH_SHELL_STANDIN_FAULT 'exit' the first line exits 1; with 'output' the second prints "wrong".
$script:sshShellStandIn = $null
function Get-SshShellStandIn {
    if ($script:sshShellStandIn) { return $script:sshShellStandIn }
    $source = Join-Path $root 'ssh-shell-standin.cs'
    $exe = Join-Path $root 'ssh-shell-standin.exe'
    $code = @'
using System;
using System.IO;

class SshShellStandIn {
    static int Main() {
        string log = Environment.GetEnvironmentVariable("GATE_SSH_SHELL_STANDIN_LOG");
        string fault = Environment.GetEnvironmentVariable("GATE_SSH_SHELL_STANDIN_FAULT");
        string raw = Environment.CommandLine;
        string mode = Console.IsInputRedirected ? "redirected" : "console";
        string stdin = Console.IsInputRedirected ? Console.In.ReadToEnd() : "";
        if (!string.IsNullOrEmpty(log)) {
            File.AppendAllText(log, raw + "|STDIN|" + mode + "|LEN|" + stdin.Length + "\n");
        }
        if (raw.Contains("exit 5")) { return fault == "exit" ? 1 : 5; }
        if (raw.Contains("Write-Output")) {
            Console.Out.Write(fault == "output" ? "wrong" : "gate-shell");
            return 0;
        }
        if (raw.Contains("exit 37")) { return 37; }
        return 99;
    }
}
'@
    Set-Content -LiteralPath $source -Value $code
    & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /out:"$exe" "$source" | Out-Null
    if ($LASTEXITCODE -or -not (Test-Path -LiteralPath $exe)) {
        throw "csc failed to build the ssh-shell stand-in: exit $LASTEXITCODE"
    }
    $script:sshShellStandIn = $exe
    return $exe
}

# Runs a Windows PowerShell 5.1 child over install-toolchains.ps1's functions $Functions with $Body after them, given
# $WorkDir and, when -Exe is passed, $Exe; returns the child's stdout lines. Throws when the child exited non-zero or
# wrote stderr.
function Invoke-InstallerChild {
    param(
        [Parameter(Mandatory)][string]$Tag,
        [Parameter(Mandatory)][string[]]$Functions,
        [Parameter(Mandatory)][string]$Body,
        [string]$Exe = ''
    )
    $dir = Join-Path $root "$Tag-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $child = Join-Path $dir 'run.ps1'
    $header = @'
param([string]$WorkDir, [string]$Exe = '')
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$env:PSModulePath = Join-Path $PSHOME 'Modules'
function Write-InstallLog([string]$Message) { "LOG $Message" }
'@
    $functions = Get-InstallerFunctionText $Functions
    Set-Content -LiteralPath $child -Value ($header + "`n" + $functions + "`n" + $Body)
    $r = Invoke-Child -Path $child -ScriptArguments @($dir, $Exe)
    if ($r.StdErr) { throw "the child wrote stderr: $($r.StdErr)" }
    if ($r.ExitCode) { throw "the child exited $($r.ExitCode): $($r.StdOut)" }
    return @($r.StdOut -split '\r?\n' | Where-Object { $_ -ne '' })
}

# Runs install-toolchains.ps1's Test-SshShell against the C# stand-in $Exe in a Windows PowerShell 5.1 child, with
# GATE_SSH_SHELL_STANDIN_FAULT set to $Fault, and returns the lines the stand-in logged and the message Test-SshShell
# threw ('' when it passed).
function Invoke-SshShellChild {
    param([Parameter(Mandatory)][string]$Exe, [string]$Fault = '')
    $body = @'
$log = Join-Path $WorkDir 'standin.log'
$env:GATE_SSH_SHELL_STANDIN_LOG = $log
# Process.Start opens a redirected stdin in this encoding, and a UTF-8 console's one writes a byte order mark into it.
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
$message = ''
try { Test-SshShell -Exe $Exe } catch { $message = $_.Exception.Message }
if ($message) { "ERROR $message" }
if (Test-Path -LiteralPath $log) { foreach ($line in [IO.File]::ReadAllLines($log)) { "SEEN $line" } }
'@
    $previousFault = [Environment]::GetEnvironmentVariable('GATE_SSH_SHELL_STANDIN_FAULT')
    [Environment]::SetEnvironmentVariable('GATE_SSH_SHELL_STANDIN_FAULT', $Fault)
    try { $lines = Invoke-InstallerChild -Tag 'ssh-probe' -Functions 'Test-SshShell' -Body $body -Exe $Exe }
    finally { [Environment]::SetEnvironmentVariable('GATE_SSH_SHELL_STANDIN_FAULT', $previousFault) }
    $errors = @($lines | Where-Object { $_ -like 'ERROR *' } | ForEach-Object { $_.Substring(6) })
    $seen = @($lines | Where-Object { $_ -like 'SEEN *' } | ForEach-Object { $_.Substring(5) })
    return [pscustomobject]@{ Log = $seen; Error = ($errors -join ' ') }
}

# Runs the Ssh shell step's block against stubs that record each call in order: Install-SshShell (answering
# ssh-shell-abcdef12.exe), icacls.exe, Assert-WritableOnlyByAdmins, Test-SshShell (which throws 'stub: shell test failed'
# with -TestThrows), Set-SshDefaultShell and Remove-SshShellOldFile. Write-InstallLog records the log lines. Returns the
# calls, the thrown message and the log.
function Invoke-SshShellStep {
    param([switch]$TestThrows)
    $block = Get-StepBlock 'Ssh shell'
    if (-not $block) { throw 'install-toolchains.ps1 has no Ssh shell step' }
    $calls = [System.Collections.Generic.List[string]]::new()
    $log = [System.Collections.Generic.List[string]]::new()
    $throwOnTest = [bool]$TestThrows
    function Write-InstallLog([string]$Message) { [void]$log.Add($Message) }
    function Install-SshShell {
        param([string]$Source, [string]$Dir)
        [void]$calls.Add("install $Source -> $Dir")
        return (Join-Path $Dir 'ssh-shell-abcdef12.exe')
    }
    function Assert-WritableOnlyByAdmins {
        [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseSingularNouns', '', Justification = 'stub of the installer function')]
        param([string]$Path)
        [void]$calls.Add("assert $Path")
    }
    function Test-SshShell {
        param([string]$Exe)
        [void]$calls.Add("test $Exe")
        if ($throwOnTest) { throw 'stub: shell test failed' }
    }
    function Set-SshDefaultShell {
        [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'stub')]
        param([string]$Key, [string]$Exe)
        [void]$calls.Add("registry $Key -> $Exe")
        return $true
    }
    function Remove-SshShellOldFile {
        [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'stub')]
        param([string]$Dir, [string]$Keep)
        [void]$calls.Add("remove $Dir keep $Keep")
    }
    function icacls.exe {
        [void]$calls.Add("icacls $($args -join ' ')")
        $global:LASTEXITCODE = 0
    }
    $resolved = (Get-Command icacls.exe -ErrorAction SilentlyContinue).CommandType
    if ($resolved -ne 'Function') { throw "Get-Command icacls.exe resolved to '$resolved', not the stub function" }
    # A scriptblock created from text has no $PSScriptRoot, so the block's source folder is put in as a literal.
    $text = $block.Extent.Text.Trim()
    if ($text.StartsWith('{') -and $text.EndsWith('}')) { $text = $text.Substring(1, $text.Length - 2) }
    $text = $text.Replace('$PSScriptRoot', "'C:\Program Files\gate\builder'")
    $message = ''
    try { $null = & ([scriptblock]::Create($text)) }
    catch { $message = $_.Exception.Message }
    return [pscustomobject]@{ Calls = @($calls); Error = $message; Log = @($log) }
}

$godotTemplateNames = @(
    'windows_debug_x86_64.exe', 'windows_debug_x86_64_console.exe', 'windows_release_x86_64.exe',
    'windows_release_x86_64_console.exe', 'icudt_godot.dat', 'version.txt')
New-Item -ItemType Directory -Force $root | Out-Null
$sourceText =Get-Content -LiteralPath $sourceScript -Raw
$sourceAst = [System.Management.Automation.Language.Parser]::ParseInput($sourceText, [ref]$null, [ref]$null)
# The gate root's three ACEs: SYSTEM, Administrators and a made-up builder user, full control, inherited by both.
$testUserSid = 'S-1-5-21-1-2-3-1001'
$aceSystem = '(A;OICI;FA;;;SY)'
$aceAdmins = '(A;OICI;FA;;;BA)'
$aceUser = "(A;OICI;FA;;;$testUserSid)"
$protectedTriple = "O:BAG:SYD:PAI$aceSystem$aceAdmins$aceUser"
$scratchText = $sourceText.Replace('C:\build-box', $buildBox).Replace('C:\Tools\bin', $tools)
# A missed replacement would let a case write to the real C:\build-box on this machine, so fail before any run.
if ($scratchText.Contains('C:\build-box')) { throw 'the scratch copy still names C:\build-box' }
# No case may run a step: while the parameter binding is broken an unknown parameter is silently ignored and every
# step would run on this PC. The guard sits after the param block, the -User check and the -Only validation, so they
# stay under test, and before the elevation check, so no case needs an elevated session.
$anchor = [regex]::Match($scratchText, '(?m)^\$elevated = ')
if (-not $anchor.Success) { throw 'the scratch copy has no top-level $elevated line to guard' }
$guardText = "# test guard: no step may run`nexit 0`n"
# A second copy keeps the elevation check and guards the first top-level New-Item after it instead, so an unelevated
# run shows the check's own exit, and a broken check still stops at the guard.
$writeAnchor = [regex]::Match($scratchText, '(?m)^New-Item -ItemType Directory')
if (-not $writeAnchor.Success) { throw 'the scratch copy has no top-level New-Item -ItemType Directory line to guard' }
$elevationCopy = Join-Path $root 'install-toolchains-elevation.ps1'
Set-Content -LiteralPath $elevationCopy -Value $scratchText.Insert($writeAnchor.Index, $guardText) -NoNewline
$scratchText = $scratchText.Insert($anchor.Index, $guardText)
if (@([regex]::Matches($scratchText, '(?m)^# test guard: no step may run$')).Count -ne 1) {
    throw 'the guard line was not inserted exactly once'
}
Set-Content -LiteralPath $copy -Value $scratchText -NoNewline
# A copy whose step name is neither a literal nor an expandable string, to prove the AST guard refuses it.
$badNameCopy = Join-Path $root 'install-toolchains-badname.ps1'
$badNameText = $scratchText.Replace($guardText, "Invoke-Step `$x {}`n" + $guardText)
if ($badNameText -eq $scratchText) { throw 'the bad-name line was not inserted' }
Set-Content -LiteralPath $badNameCopy -Value $badNameText -NoNewline

try {
    Test-Case '-Bogus 1 exits on the binding error and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Bogus', '1'))
        if ($r.ExitCode -eq 0) { return "exit 0, the unknown parameter was ignored; stdout: $($r.StdOut)" }
        if ($r.StdErr -notmatch [regex]::Escape("parameter name 'Bogus'")) {
            return "stderr is not the binding error: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case '-Onyl Python exits on the binding error and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Onyl', 'Python'))
        if ($r.ExitCode -eq 0) { return "exit 0, the misspelled parameter was ignored; stdout: $($r.StdOut)" }
        if ($r.StdErr -notmatch [regex]::Escape("parameter name 'Onyl'")) {
            return "stderr is not the binding error: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'nothing above the $elevated line runs a step, writes, registers a task, sets an ACL or starts a process' {
        $source = [regex]::Match($sourceText, '(?m)^\$elevated = ')
        if (-not $source.Success) { return 'install-toolchains.ps1 has no top-level $elevated line' }
        $ast = [System.Management.Automation.Language.Parser]::ParseInput($sourceText, [ref]$null, [ref]$null)
        $early = @($ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true) |
            Where-Object { $_.Extent.StartOffset -lt $source.Index } |
            Where-Object { $_.GetCommandName() -match '^(Invoke-Step|New-Item|Register-.*|icacls(\.exe)?|Start-Process)$' })
        if ($early.Count) {
            $named = $early | ForEach-Object { "$($_.GetCommandName()) at line $($_.Extent.StartLineNumber)" }
            return "called before the elevation check: $($named -join ', ')"
        }
        return ''
    }

    Test-Case 'no -User exits 2 with the required line and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments @('-Only', 'Git')
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape('-User is required')) { return "stderr is not the required line: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case 'an unknown -User exits 2 naming it and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments @('-User', 'no-such-account-532')
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape("-User 'no-such-account-532' is not an account")) {
            return "stderr is not the unknown-account line: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'a -User other than the running account exits 2 and creates nothing' {
        if ($identity.User.Value -eq 'S-1-5-18') { return 'skipped: the test runs as SYSTEM, the other account it names' }
        $r = Invoke-Child -Path $copy -ScriptArguments @('-User', 'SYSTEM')
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape("not -User 'SYSTEM'; run it as SYSTEM")) {
            return "stderr is not the wrong-account line: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'a -GateRoot with a ; exits 2 and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-GateRoot', 'D:\gate;x'))
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape("-GateRoot 'D:\gate;x' is not a local path")) {
            return "stderr is not the path line: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'a relative -SccacheDir exits 2 and creates nothing' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-SccacheDir', 'sccache'))
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape("-SccacheDir 'sccache' is not a local path")) {
            return "stderr is not the path line: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'an unelevated run exits 1 at the elevation check and creates nothing' {
        if ($testElevated) { return 'skipped: the test runs elevated' }
        $r = Invoke-Child -Path $elevationCopy -ScriptArguments ($userArguments + @('-Only', 'Git'))
        if ($r.ExitCode -ne 1) { return "exit $($r.ExitCode), expected 1; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape('install-toolchains: not elevated')) {
            return "stderr is not the elevation line: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case '-Only NoSuchStep exits 2, names the prefix and lists the steps' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'NoSuchStep'))
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape('NoSuchStep')) { return "stderr does not name the prefix: $($r.StdErr)" }
        $names = @(Get-StepName $copy)
        $shown = @($names | Where-Object { $r.StdErr -match [regex]::Escape($_) })
        if ($shown.Count -lt 3) { return "stderr lists $($shown.Count) step names, expected at least 3: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only NoSuch,AlsoNot (one comma word) exits 2' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'NoSuch,AlsoNot'))
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        return ''
    }

    Test-Case 'the AST step list equals the quoted Invoke-Step names' {
        $astNames = @(Get-StepName $copy)
        if (-not $astNames.Count) { return 'the AST read found no step names' }
        $text = Get-Content -LiteralPath $copy -Raw
        $regexNames = @([regex]::Matches($text, 'Invoke-Step\s+(?:''([^'']*)''|"([^"]*)")') |
            ForEach-Object { if ($_.Groups[1].Success) { $_.Groups[1].Value } else { $_.Groups[2].Value } })
        $diff = @(Compare-Object -ReferenceObject @($regexNames | Sort-Object) -DifferenceObject @($astNames | Sort-Object))
        if ($diff.Count) {
            $shown = ($diff | ForEach-Object { "$($_.SideIndicator) $($_.InputObject)" }) -join '; '
            return "AST and regex disagree: $shown"
        }
        return ''
    }

    Test-Case '-Only Git exits 0 at the guard with no error' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Git'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only WSL exits 0 at the guard with no error' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'WSL'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only Node,.NET,keeper exits 0 at the guard' {
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Node,.NET,keeper'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only Work-folder runs only the prune task step' {
        $matched = @(Get-StepName $copy | Where-Object { $_ -like 'Work-folder*' })
        if ($matched.Count -ne 1) { return "-Only Work-folder matches $($matched.Count) steps, expected 1: $($matched -join ', ')" }
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Work-folder'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only Windows runs only the Windows Update step' {
        $matched = @(Get-StepName $copy | Where-Object { $_ -like 'Windows*' })
        if ($matched.Count -ne 1) { return "-Only Windows matches $($matched.Count) steps, expected 1: $($matched -join ', ')" }
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Windows'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case '-Only Summary is reserved, runs no step and exits 0' {
        $clash = @(Get-StepName $copy | Where-Object { $_ -like 'Summary*' })
        if ($clash.Count) { return "steps start with the reserved prefix Summary: $($clash -join ', ')" }
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Summary'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case 'an Invoke-Step name that is not a string exits 2 with the guard message' {
        $r = Invoke-Child -Path $badNameCopy -ScriptArguments $userArguments
        if ($r.ExitCode -ne 2) { return "exit $($r.ExitCode), expected 2; stderr: $($r.StdErr)" }
        if ($r.StdErr -notmatch [regex]::Escape('has a name that is not a string')) {
            return "stderr is not the not-a-string message: $($r.StdErr)"
        }
        Get-CreatedProblem
    }

    Test-Case 'gate root: the protected SYSTEM, Administrators and user triple passes' {
        $lines = @("D:\gate-remote NT AUTHORITY\SYSTEM:(OI)(CI)(F)", 'Successfully processed 1 files; Failed processing 0 files')
        Invoke-GateRootSecurityCheck -Sddl $protectedTriple -IcaclsLines $lines
    }

    Test-Case 'gate root: the triple passes in another ACE order' {
        Invoke-GateRootSecurityCheck -Sddl "O:BAG:SYD:PAI$aceUser$aceSystem$aceAdmins"
    }

    Test-Case 'gate root: the triple passes with SYSTEM and Administrators written as SIDs, under D:P' {
        Invoke-GateRootSecurityCheck -Sddl "O:S-1-5-32-544G:SYD:P(A;OICI;FA;;;S-1-5-32-544)$aceUser(A;OICI;FA;;;S-1-5-18)"
    }

    Test-Case 'gate root: the builder user as owner fails' {
        Get-GateRootRefusalProblem -Sddl "O:${testUserSid}G:SYD:PAI$aceSystem$aceAdmins$aceUser" `
            -Expect ([regex]::Escape("its owner is $testUserSid, not Administrators; rerun -Only ""Gate work root"""))
    }

    Test-Case 'gate root: a foreign owner fails' {
        Get-GateRootRefusalProblem -Sddl "O:AUG:SYD:PAI$aceSystem$aceAdmins$aceUser" -Expect ([regex]::Escape('its owner is AU, not Administrators'))
    }

    Test-Case 'gate root: an inherited ACE says to rerun' {
        Get-GateRootRefusalProblem -Sddl "$protectedTriple(A;ID;0x1301bf;;;AU)" `
            -Expect ([regex]::Escape('it is inherited; rerun -Only "Gate work root", whose icacls /inheritance:r drops it'))
    }

    Test-Case 'gate root: a deny ACE says /remove:d with its SID' {
        Get-GateRootRefusalProblem -Sddl "$protectedTriple(D;OICI;FA;;;BU)" -Expect ([regex]::Escape('/remove:d *S-1-5-32-545'))
    }

    Test-Case 'gate root: another allow ACE says /remove:g with its SID' {
        Get-GateRootRefusalProblem -Sddl "$protectedTriple(A;OICI;0x1301bf;;;AU)" -Expect ([regex]::Escape('/remove:g *S-1-5-11'))
    }

    Test-Case 'gate root: a junction is refused as a link' {
        $target = Join-Path $root 'junction-target'
        $link = Join-Path $root 'junction-link'
        New-Item -ItemType Directory -Force $target | Out-Null
        & cmd.exe /c "mklink /J `"$link`" `"$target`"" | Out-Null
        if ($LASTEXITCODE) { return "mklink /J exited $LASTEXITCODE" }
        try {
            $message = Invoke-GateRootLinkCheck -Path $link
            $expect = "gate work root ${link}: it is a link (reparse point), not a folder; remove the link and rerun -Only ""Gate work root"""
            if ($message -ne $expect) { return "expected '$expect', got '$message'" }
            return ''
        }
        finally {
            & cmd.exe /c "rmdir `"$link`"" | Out-Null
        }
    }

    # Probed on Windows 11 26200: icacls and Get-Acl act on a junction itself, /L or not, so a junction's target is never
    # touched. A directory symbolic link is followed without /L, which is what the step's /L guards against.
    Test-Case 'icacls on a junction leaves its target alone, with /L and without' {
        Get-IcaclsLinkProblem -MklinkSwitch '/J' -PlainChangesTarget $false
    }

    Test-Case 'icacls /L on a directory symbolic link leaves its target alone, and without /L changes it' {
        Get-IcaclsLinkProblem -MklinkSwitch '/D' -PlainChangesTarget $true
    }

    Test-Case 'gate root: a plain folder passes the link check' {
        $folder = Join-Path $root 'plain-folder'
        New-Item -ItemType Directory -Force $folder | Out-Null
        Invoke-GateRootLinkCheck -Path $folder
    }

    Test-Case 'gate root: an unprotected DACL fails' {
        Get-GateRootRefusalProblem -Sddl "O:BAG:SYD:AI$aceSystem$aceAdmins$aceUser" -Expect 'not protected'
    }

    Test-Case 'gate root: an inherited Authenticated Users ACE fails' {
        Get-GateRootRefusalProblem -Sddl "$protectedTriple(A;ID;0x1301bf;;;AU)" -Expect ([regex]::Escape('(A;ID;0x1301bf;;;AU)'))
    }

    Test-Case 'gate root: a Users read ACE fails' {
        Get-GateRootRefusalProblem -Sddl "$protectedTriple(A;OICI;0x1200a9;;;BU)" -Expect ([regex]::Escape('(A;OICI;0x1200a9;;;BU)'))
    }

    Test-Case 'gate root: a missing user ACE fails' {
        Get-GateRootRefusalProblem -Sddl "O:BAG:SYD:PAI$aceSystem$aceAdmins" -Expect "lacks.*$testUserSid"
    }

    Test-Case 'gate root: a read-only user ACE fails' {
        $sddl = "O:BAG:SYD:PAI$aceSystem$aceAdmins(A;OICI;0x1200a9;;;$testUserSid)"
        Get-GateRootRefusalProblem -Sddl $sddl -Expect ([regex]::Escape("(A;OICI;0x1200a9;;;$testUserSid)"))
    }

    Test-Case 'gate root: an added deny ACE fails' {
        Get-GateRootRefusalProblem -Sddl "O:BAG:SYD:PAI(D;OICI;FA;;;BU)$aceSystem$aceAdmins$aceUser" `
            -Expect ([regex]::Escape('(D;OICI;FA;;;BU)'))
    }

    Test-Case 'gate root: a mandatory label in the icacls lines fails' {
        $lines = @("D:\gate-remote NT AUTHORITY\SYSTEM:(OI)(CI)(F)", '               Mandatory Label\High Mandatory Level:(OI)(CI)(NW)')
        Get-GateRootRefusalProblem -Sddl $protectedTriple -IcaclsLines $lines -Expect 'mandatory label'
    }

    # The AST's CommandElements are what PowerShell hands the native command: a bareword /grant:r glued to a quoted
    # string arrives as one argument, so the grant never reaches SYSTEM.
    Test-Case 'the work root lock-down passes /grant:r as its own argument' {
        $block = Get-StepBlock 'Gate work root'
        if (-not $block) { return 'install-toolchains.ps1 has no Gate work root step' }
        $commands = Get-BlockCommand $block 'icacls.exe'
        $lockdown = @($commands | Where-Object { $_.Extent.Text -match '/grant:r' })
        if ($lockdown.Count -ne 1) { return "the step has $($lockdown.Count) icacls.exe calls passing /grant:r, expected 1" }
        $elements = @($lockdown[0].CommandElements | Select-Object -Skip 1 | ForEach-Object { $_.Extent.Text -replace '^[''"]|[''"]$', '' })
        $grant = [array]::IndexOf($elements, '/grant:r')
        if ($grant -lt 0) { return "no '/grant:r' element of its own; icacls receives: $($elements -join ' ')" }
        if ($grant -eq 0 -or $elements[$grant - 1] -ne '/inheritance:r') {
            return "the element before /grant:r is '$($elements[$grant - 1])', not /inheritance:r"
        }
        if ($elements.Count -lt $grant + 4) { return "/grant:r has $($elements.Count - $grant - 1) arguments, expected 3" }
        $expected = @('^\*S-1-5-18:\(OI\)\(CI\)F$', '^\*S-1-5-32-544:\(OI\)\(CI\)F$', '^\*[^:]*:\(OI\)\(CI\)F$')
        foreach ($offset in 0..2) {
            $argument = $elements[$grant + 1 + $offset]
            if ($argument -notmatch $expected[$offset]) {
                return "/grant:r's argument $($offset + 1) is '$argument', not matching $($expected[$offset])"
            }
        }
        return ''
    }

    Test-Case 'the sccache server log is set inside a step, from LOCALAPPDATA, outside C:\build-box' {
        $assignment = $sourceAst.Find({
                param($node)
                $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $node.Left.VariablePath.UserPath -eq 'sccacheServerLog'
            }, $true)
        if (-not $assignment) { return 'install-toolchains.ps1 assigns no $sccacheServerLog' }
        $value = $assignment.Right.Extent.Text
        $variables = @($assignment.Right.FindAll({ param($node) $node -is [System.Management.Automation.Language.VariableExpressionAst] }, $true) |
            ForEach-Object { $_.VariablePath.UserPath })
        # $scriptFiles, $dl and $log are the script's C:\build-box paths.
        $boxVariables = @($variables | Where-Object { $_ -in 'scriptFiles', 'dl', 'log' })
        if ($boxVariables.Count) {
            return "`$sccacheServerLog = $value builds on `$$($boxVariables[0]), a C:\build-box path the builder user cannot write"
        }
        $strings = @($assignment.Right.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.StringConstantExpressionAst] -or
                    $node -is [System.Management.Automation.Language.ExpandableStringExpressionAst]
                }, $true) | ForEach-Object { $_.Value })
        if (@($strings | Where-Object { $_ -match '^[A-Za-z]:\\build-box' }).Count) {
            return "`$sccacheServerLog = $value names C:\build-box, which the builder user cannot write"
        }
        if ('env:LOCALAPPDATA' -notin $variables) { return "`$sccacheServerLog = $value does not build on `$env:LOCALAPPDATA" }
        $step = $assignment.Parent
        while ($step -and $step -isnot [System.Management.Automation.Language.ScriptBlockExpressionAst]) { $step = $step.Parent }
        if (-not $step) { return "`$sccacheServerLog is set at top level, so an unset LOCALAPPDATA stops the whole script" }
        return ''
    }

    Test-Case 'the prune task step registers S4U Limited every 2 hours running gate box prune' {
        $block = Get-StepBlock 'Work-folder prune task'
        if (-not $block) { return 'install-toolchains.ps1 has no Work-folder prune task step' }
        $principals = Get-BlockCommand $block 'New-ScheduledTaskPrincipal'
        if ($principals.Count -ne 1) { return "the step has $($principals.Count) New-ScheduledTaskPrincipal calls, expected 1" }
        $logon = Get-ParameterArgument $principals[0] 'LogonType'
        $level = Get-ParameterArgument $principals[0] 'RunLevel'
        if ("$($logon.Extent.Text)" -ne 'S4U' -or "$($level.Extent.Text)" -ne 'Limited') {
            return "the principal is $($principals[0].Extent.Text), expected -LogonType S4U -RunLevel Limited"
        }
        $triggers = Get-BlockCommand $block 'New-ScheduledTaskTrigger'
        if ($triggers.Count -ne 1) { return "the step has $($triggers.Count) New-ScheduledTaskTrigger calls, expected 1" }
        $interval = Get-ParameterArgument $triggers[0] 'RepetitionInterval'
        if (-not $interval) { return "the trigger $($triggers[0].Extent.Text) has no -RepetitionInterval" }
        $intervalText = (Resolve-BlockExpression -Block $block -Expression $interval).Texts -join ' '
        if ($intervalText -notmatch 'New-TimeSpan\s+-Hours\s+2\b') { return "the repetition interval is $intervalText, not New-TimeSpan -Hours 2" }
        if ($triggers[0].Extent.Text -match '-RepetitionDuration') { return "the trigger $($triggers[0].Extent.Text) sets -RepetitionDuration" }
        $settings = Get-BlockCommand $block 'New-ScheduledTaskSettingsSet'
        if ($settings.Count -ne 1) { return "the step has $($settings.Count) New-ScheduledTaskSettingsSet calls, expected 1" }
        $instances = Get-ParameterArgument $settings[0] 'MultipleInstances'
        if ("$($instances.Extent.Text)" -ne 'IgnoreNew') {
            return "the settings are $($settings[0].Extent.Text), expected -MultipleInstances IgnoreNew"
        }
        $actions = Get-BlockCommand $block 'New-ScheduledTaskAction'
        if ($actions.Count -ne 1) { return "the step has $($actions.Count) New-ScheduledTaskAction calls, expected 1" }
        $argument = Get-ParameterArgument $actions[0] 'Argument'
        if (-not $argument) { return "the action $($actions[0].Extent.Text) has no -Argument" }
        $resolved = Resolve-BlockExpression -Block $block -Expression $argument
        $text = $resolved.Texts -join ' '
        foreach ($wanted in 'C:\Program Files\gate\bin\gate.exe', 'box prune --root') {
            if (-not $text.Contains($wanted)) { return "the action argument does not name $wanted`: $text" }
        }
        if ('GateRoot' -notin $resolved.Variables) { return "the action argument does not build on `$GateRoot: $text" }
        return ''
    }

    Test-Case 'the prune task closing event is Information on exit 0 and Warning on another exit or none' {
        $closing = (Get-PruneCommandString).Closing
        foreach ($type in '[System.Diagnostics.EventLog]::', '[System.IO.DriveInfo]::') {
            if (-not $closing.Contains($type)) { return "the closing command does not call $type`: $closing" }
        }
        $closing = $closing.Replace('[System.Diagnostics.EventLog]::', '[FakeEventLog]::').Replace('[System.IO.DriveInfo]::', '[FakeDriveInfo]::')
        $cases = @(
            @{ Code = 0; Type = 'Information'; Message = 'gate box prune exited 0; D: free 10 GB' }
            @{ Code = 3; Type = 'Warning'; Message = 'gate box prune exited 3; D: free 10 GB' }
            @{ Code = $null; Type = 'Warning'; Message = 'gate box prune exited (no exit code); D: free 10 GB' }
        )
        foreach ($case in $cases) {
            [FakeEventLog]::Entries.Clear()
            & {
                $LASTEXITCODE = $case.Code
                Invoke-Expression $closing
            }
            $events = [FakeEventLog]::Entries.ToArray()
            if ($events.Count -ne 1) { return "exit '$($case.Code)' wrote $($events.Count) events, expected 1" }
            if ($events[0].Source -ne 'gate-prune' -or $events[0].EventId -ne 1) {
                return "exit '$($case.Code)' wrote source '$($events[0].Source)' event $($events[0].EventId), expected gate-prune event 1"
            }
            if ($events[0].Type -ne $case.Type -or $events[0].Message -ne $case.Message) {
                return "exit '$($case.Code)' wrote $($events[0].Type) '$($events[0].Message)', expected $($case.Type) '$($case.Message)'"
            }
        }
        return ''
    }

    Test-Case 'the prune task command turns module auto-loading off and calls no module cmdlet' {
        $prune = (Get-PruneCommandString).Prune
        if (-not $prune.StartsWith("`$PSModuleAutoLoadingPreference = 'None';")) {
            return "the task command does not start by turning module auto-loading off: $prune"
        }
        $errors = $null
        $commandAst = [System.Management.Automation.Language.Parser]::ParseInput($prune, [ref]$null, [ref]$errors)
        if ($null -ne $errors -and $errors.Count) { return "the task command does not parse: $($errors[0].Message): $prune" }
        # ForEach-Object is in Microsoft.PowerShell.Core, which is loaded from the PowerShell install, never auto-loaded.
        $called = @($commandAst.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true) |
            ForEach-Object { $_.GetCommandName() })
        $others = @($called | Where-Object { $_ -notin 'C:\Program Files\gate\bin\gate.exe', 'ForEach-Object' })
        if ($others.Count) { return "the task command calls $($others -join ', '), which may auto-load a module: $prune" }
        return ''
    }

    Test-Case 'the prune task writes no script file' {
        $block = Get-StepBlock 'Work-folder prune task'
        if (-not $block) { return 'install-toolchains.ps1 has no Work-folder prune task step' }
        $writes = (Get-BlockCommand $block 'Set-Content', 'Out-File', 'Add-Content') + @($block.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and
                    "$($node.Member.Extent.Text)" -in 'WriteAllText', 'WriteAllLines', 'WriteAllBytes'
                }, $true))
        foreach ($write in $writes) {
            $text = (Resolve-BlockExpression -Block $block -Expression $write).Texts -join ' '
            if ($text -match '\.ps1\b') { return "the step writes a script file: $($write.Extent.Text)" }
        }
        return ''
    }

    Test-Case 'the Windows Update step registers S4U Highest daily at 03:00 running the installed script' {
        $block = Get-StepBlock 'Windows Update drained install'
        if (-not $block) { return 'install-toolchains.ps1 has no Windows Update drained install step' }
        $principals = Get-BlockCommand $block 'New-ScheduledTaskPrincipal'
        if ($principals.Count -ne 1) { return "the step has $($principals.Count) New-ScheduledTaskPrincipal calls, expected 1" }
        $logon = Get-ParameterArgument $principals[0] 'LogonType'
        $level = Get-ParameterArgument $principals[0] 'RunLevel'
        if ("$($logon.Extent.Text)" -ne 'S4U' -or "$($level.Extent.Text)" -ne 'Highest') {
            return "the principal is $($principals[0].Extent.Text), expected -LogonType S4U -RunLevel Highest"
        }
        $triggers = Get-BlockCommand $block 'New-ScheduledTaskTrigger'
        if ($triggers.Count -ne 1) { return "the step has $($triggers.Count) New-ScheduledTaskTrigger calls, expected 1" }
        $daily = @($triggers[0].CommandElements | Where-Object {
                $_ -is [System.Management.Automation.Language.CommandParameterAst] -and $_.ParameterName -eq 'Daily' })
        if ($daily.Count -ne 1) { return "the trigger $($triggers[0].Extent.Text) has no -Daily" }
        $at = Get-ParameterArgument $triggers[0] 'At'
        if ("$($at.Extent.Text)" -ne '3am') { return "the trigger $($triggers[0].Extent.Text) is not -At 3am" }
        $settings = Get-BlockCommand $block 'New-ScheduledTaskSettingsSet'
        if ($settings.Count -ne 1) { return "the step has $($settings.Count) New-ScheduledTaskSettingsSet calls, expected 1" }
        $instances = Get-ParameterArgument $settings[0] 'MultipleInstances'
        if ("$($instances.Extent.Text)" -ne 'IgnoreNew') {
            return "the settings are $($settings[0].Extent.Text), expected -MultipleInstances IgnoreNew"
        }
        $limit = Get-ParameterArgument $settings[0] 'ExecutionTimeLimit'
        if (-not $limit) { return "the settings $($settings[0].Extent.Text) set no -ExecutionTimeLimit" }
        $limitText = (Resolve-BlockExpression -Block $block -Expression $limit).Texts -join ' '
        if ($limitText -notmatch 'New-TimeSpan\s+-Hours\s+12\b') {
            return "the execution time limit is $limitText, not New-TimeSpan -Hours 12"
        }
        $actions = Get-BlockCommand $block 'New-ScheduledTaskAction'
        if ($actions.Count -ne 1) { return "the step has $($actions.Count) New-ScheduledTaskAction calls, expected 1" }
        $argument = Get-ParameterArgument $actions[0] 'Argument'
        if (-not $argument) { return "the action $($actions[0].Extent.Text) has no -Argument" }
        $resolved = Resolve-BlockExpression -Block $block -Expression $argument
        $text = $resolved.Texts -join ' '
        foreach ($wanted in 'C:\Program Files\gate-maintenance\windows-update.ps1', '-File') {
            if (-not $text.Contains($wanted)) { return "the action argument does not name $wanted`: $text" }
        }
        if ('GateRoot' -in $resolved.Variables) { return "the action argument builds on `$GateRoot: $text" }
        return ''
    }

    Test-Case 'the Windows Update step sets the download-only policy and the active hours' {
        $block = Get-StepBlock 'Windows Update drained install'
        if (-not $block) { return 'install-toolchains.ps1 has no Windows Update drained install step' }
        $text = $block.Extent.Text
        if (-not $text.Contains('SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate')) {
            return 'the step does not write the Windows Update policy keys'
        }
        foreach ($policy in @(
                @{ Name = 'NoAutoUpdate'; Value = '0' }
                @{ Name = 'AUOptions'; Value = '3' }
                @{ Name = 'NoAutoRebootWithLoggedOnUsers'; Value = '1' }
                @{ Name = 'SetActiveHours'; Value = '1' }
                @{ Name = 'ActiveHoursStart'; Value = '3' }
                @{ Name = 'ActiveHoursEnd'; Value = '21' })) {
            if ($text -notmatch "\b$($policy.Name)\s*=\s*$($policy.Value)\b") {
                return "the step does not set $($policy.Name) to $($policy.Value)"
            }
        }
        if (-not $text.Contains('AutoAdminLogon')) { return 'the step does not read AutoAdminLogon' }
        if ($text -notmatch 'no autologon, so Windows may restart by itself') {
            return 'the step does not warn when autologon is off'
        }
        return ''
    }

    Test-Case 'a registry value that does not exist reads as null, not a throw' {
        . ([scriptblock]::Create((Get-InstallerFunctionText 'Get-RegistryValue')))
        $value = Get-RegistryValue -Key 'HKCU:\Software' -Name 'gate-test-no-such-value'
        if ($null -ne $value) { return "a missing value read back '$value', expected null" }
        if ($null -eq (Get-RegistryValue -Key 'HKCU:\Console' -Name 'FontSize') -and
            $null -eq (Get-RegistryValue -Key 'HKCU:\Control Panel\Desktop' -Name 'WallPaper')) {
            return 'no present value read back; expected HKCU:\Control Panel\Desktop WallPaper to be found'
        }
        $steps = Get-StepBlock 'Windows Update drained install'
        if ($steps.Extent.Text -match 'Get-ItemPropertyValue') { return 'the Windows Update step still calls Get-ItemPropertyValue' }
        return ''
    }

    Test-Case 'the Windows Update folder check refuses only identities that may write it' {
        $trustedInstaller = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
        $fullAccess = '(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;' + $trustedInstaller + ')'
        $rows = @(
            @{ Sddl = '(A;OICI;0x1200a9;;;BU)'; Problem = $false }
            @{ Sddl = '(A;;0x2;;;BU)'; Problem = $true }
            @{ Sddl = '(A;;GW;;;BU)'; Problem = $true }
            @{ Sddl = '(A;OICIIO;GA;;;CO)'; Problem = $false }
            @{ Sddl = $fullAccess; Problem = $false }
            @{ Sddl = '(A;;0x1301bf;;;AU)'; Problem = $true }
        )
        foreach ($row in $rows) {
            $problem = Get-AclWriteProblem -Sddl $row.Sddl
            if ($row.Problem -and -not $problem) { return "it passed $($row.Sddl)" }
            if (-not $row.Problem -and $problem) { return "it refused $($row.Sddl), naming $problem" }
        }
        return ''
    }

    Test-Case 'the Windows Update folder check refuses an owner that is not SYSTEM, Administrators or TrustedInstaller' {
        foreach ($sddl in 'O:BA', 'O:SY', 'O:S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464') {
            $problem = Get-AclOwnerProblem -Sddl $sddl
            if ($problem) { return "it refused $sddl, naming $problem" }
        }
        $problem = Get-AclOwnerProblem -Sddl 'O:S-1-5-21-1-2-3-1001'
        if (-not $problem) { return 'it passed a folder the builder user owns' }
        if ($problem -notmatch 'S-1-5-21-1-2-3-1001') { return "it named '$problem'" }
        return ''
    }

    Test-Case 'the Windows Update folder check names the identity that may write it' {
        $problem = Get-AclWriteProblem -Sddl '(A;;0x2;;;BU)'
        if (-not $problem) { return 'it passed a folder Users may write' }
        if ($problem -notmatch 'BUILTIN\\Users|S-1-5-32-545') { return "it named '$problem'" }
        return ''
    }

    Test-Case 'the Windows Update step checks the folder and both files in it' {
        $block = Get-StepBlock 'Windows Update drained install'
        if (-not $block) { return 'install-toolchains.ps1 has no Windows Update drained install step' }
        $calls = Get-BlockCommand $block 'Assert-WritableOnlyByAdmins'
        if ($calls.Count -ne 3) { return "the step checks $($calls.Count) paths, expected 3" }
        $resolved = @()
        foreach ($call in $calls) {
            $argument = Get-ParameterArgument $call 'Path'
            if (-not $argument) { return "the call $($call.Extent.Text) names no -Path" }
            $resolved += (Resolve-BlockExpression -Block $block -Expression $argument).Texts -join ' '
        }
        foreach ($name in 'maintenanceDir', 'maintenanceScript', 'maintenanceRoot') {
            $pattern = '\$' + $name + '\b'
            if (-not @($resolved | Where-Object { $_ -match $pattern }).Count) {
                return "the step never checks `$$name`: $($resolved -join ' | ')"
            }
        }
        return ''
    }

    Test-Case 'the virtual display step registers a SYSTEM task at startup and every 5 minutes running ensure' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $name = Get-TopLevelValue 'virtualDisplayTaskName'
        if ($name -ne 'gate-virtual-display') { return "`$virtualDisplayTaskName reads '$name'" }
        $call = Get-RegisterCall -Block $block -TaskName '$virtualDisplayTaskName'
        if (-not $call) { return 'no Register-ScheduledTask in the step names $virtualDisplayTaskName' }
        $path = Get-ParameterArgument $call 'TaskPath'
        if (-not $path -or "$($path.Extent.Text)" -ne '$sccacheTaskPath') { return "the task path is not `$sccacheTaskPath" }
        $principal = Get-StepArgumentText -Block $block -Call $call -Name 'Principal'
        foreach ($wanted in "-UserId 'SYSTEM'", '-LogonType ServiceAccount', '-RunLevel Highest') {
            if (-not $principal.Contains($wanted)) { return "the principal is $principal, expected $wanted" }
        }
        $trigger = Get-StepArgumentText -Block $block -Call $call -Name 'Trigger'
        foreach ($wanted in '-AtStartup', '-Once', '-RepetitionInterval', 'New-TimeSpan -Minutes 5') {
            if (-not $trigger.Contains($wanted)) { return "the triggers are $trigger, expected $wanted" }
        }
        $installed = Get-TopLevelValue 'virtualDisplayScript'
        if ($installed -ne 'C:\Program Files\gate-maintenance\virtual-display.ps1') {
            return "`$virtualDisplayScript reads '$installed'"
        }
        $action = Get-StepArgumentText -Block $block -Call $call -Name 'Action'
        foreach ($wanted in '-Action ensure', '$virtualDisplayScript', '$windowsPowerShell') {
            if (-not $action.Contains($wanted)) { return "the action is $action, expected $wanted" }
        }
        return ''
    }

    Test-Case 'the virtual display step registers a Limited Interactive logon task for the builder user running mode' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $name = Get-TopLevelValue 'displayModeTaskName'
        if ($name -ne 'gate-display-mode') { return "`$displayModeTaskName reads '$name'" }
        $call = Get-RegisterCall -Block $block -TaskName '$displayModeTaskName'
        if (-not $call) { return 'no Register-ScheduledTask in the step names $displayModeTaskName' }
        $path = Get-ParameterArgument $call 'TaskPath'
        if (-not $path -or "$($path.Extent.Text)" -ne '$sccacheTaskPath') { return "the task path is not `$sccacheTaskPath" }
        $principal = Get-StepArgumentText -Block $block -Call $call -Name 'Principal'
        foreach ($wanted in '-UserId $User', '-LogonType Interactive', '-RunLevel Limited') {
            if (-not $principal.Contains($wanted)) { return "the principal is $principal, expected $wanted" }
        }
        $trigger = Get-StepArgumentText -Block $block -Call $call -Name 'Trigger'
        if (-not $trigger.Contains('-AtLogOn')) { return "the trigger is $trigger, expected -AtLogOn" }
        $installed = Get-TopLevelValue 'virtualDisplayScript'
        if ($installed -ne 'C:\Program Files\gate-maintenance\virtual-display.ps1') {
            return "`$virtualDisplayScript reads '$installed'"
        }
        $action = Get-StepArgumentText -Block $block -Call $call -Name 'Action'
        foreach ($wanted in '-Action mode', '$virtualDisplayScript', '$windowsPowerShell') {
            if (-not $action.Contains($wanted)) { return "the action is $action, expected $wanted" }
        }
        return ''
    }

    Test-Case 'the virtual display step checks the folder and the script in it' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $calls = Get-BlockCommand $block 'Assert-WritableOnlyByAdmins'
        if ($calls.Count -ne 2) { return "the step checks $($calls.Count) paths, expected 2" }
        $resolved = @()
        foreach ($call in $calls) {
            $argument = Get-ParameterArgument $call 'Path'
            if (-not $argument) { return "the call $($call.Extent.Text) names no -Path" }
            $resolved += (Resolve-BlockExpression -Block $block -Expression $argument).Texts -join ' '
        }
        foreach ($name in 'maintenanceDir', 'virtualDisplayScript') {
            $pattern = '\$' + $name + '\b'
            if (-not @($resolved | Where-Object { $_ -match $pattern }).Count) {
                return "the step never checks `$${name}: $($resolved -join ' | ')"
            }
        }
        return ''
    }

    Test-Case 'the virtual display step sets the AC display timeout to never' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $calls = Get-BlockCommand $block 'powercfg.exe'
        if ($calls.Count -ne 1) { return "the step has $($calls.Count) powercfg.exe calls, expected 1" }
        $text = $calls[0].Extent.Text
        if (-not $text.Contains('/change monitor-timeout-ac 0')) { return "the call is $text" }
        if ("$($block.Extent.Text)" -notmatch 'AC display timeout set to never') {
            return 'the step logs nothing about the AC display timeout'
        }
        return ''
    }

    Test-Case 'the virtual display step refuses a builder without the usbmmidd driver' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        if ("$($block.Extent.Text)" -notmatch '-Class\s+Display') { return 'the step never reads the Display class' }
        $throws = @($block.FindAll({ param($node) $node -is [System.Management.Automation.Language.ThrowStatementAst] }, $true))
        $named = @($throws | Where-Object { $_.Extent.Text -match 'usbmmidd' })
        if (-not $named.Count) {
            $shown = @($throws | ForEach-Object { $_.Extent.Text }) -join ' | '
            return "no throw names usbmmidd: $shown"
        }
        return ''
    }

    Test-Case 'the virtual display step starts the ensure task instead of running ensure itself' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $waits = @()
        foreach ($wait in (Get-BlockCommand $block 'Wait-InstallTaskRun')) {
            $argument = Get-ParameterArgument $wait 'Name'
            if ($argument -and "$($argument.Extent.Text)" -eq '$virtualDisplayTaskName') { $waits += $wait }
        }
        if ($waits.Count -ne 1) { return "the step waits on `$virtualDisplayTaskName $($waits.Count) time(s), expected 1" }
        $seconds = Get-StepArgumentText -Block $block -Call $waits[0] -Name 'Seconds'
        if ($seconds -ne '300') { return "the ensure wait is -Seconds $seconds, expected 300" }
        if ("$($block.Extent.Text)" -notmatch 'did not run within 300 s') {
            return 'the step never throws when the ensure task did not run'
        }
        $runs = ([regex]::Matches("$($block.Extent.Text)", [regex]::Escape('-Action ensure'))).Count
        if ($runs -ne 1) { return "the step names -Action ensure $runs time(s), expected only the task's argument" }
        $helper = Get-InstallerFunctionText 'Wait-InstallTaskRun'
        foreach ($wanted in 'Start-ScheduledTask', 'LastRunTime', 'LastTaskResult') {
            if (-not $helper.Contains($wanted)) { return "Wait-InstallTaskRun never reads $wanted" }
        }
        return ''
    }

    Test-Case 'the virtual display step waits for the mode task and fails on its non-zero result' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $waits = @()
        foreach ($wait in (Get-BlockCommand $block 'Wait-InstallTaskRun')) {
            $argument = Get-ParameterArgument $wait 'Name'
            if ($argument -and "$($argument.Extent.Text)" -eq '$displayModeTaskName') { $waits += $wait }
        }
        if ($waits.Count -ne 1) { return "the step waits on `$displayModeTaskName $($waits.Count) time(s), expected 1" }
        $seconds = Get-StepArgumentText -Block $block -Call $waits[0] -Name 'Seconds'
        if ($seconds -ne '360') { return "the mode wait is -Seconds $seconds, expected 360" }
        $text = "$($block.Extent.Text)"
        foreach ($wanted in 'did not run (is the builder user logged on at the console?)',
            'set the console display to 1920x1080') {
            if (-not $text.Contains($wanted)) { return "the step never logs '$wanted'" }
        }
        $throws = @($block.FindAll({ param($node) $node -is [System.Management.Automation.Language.ThrowStatementAst] }, $true))
        $named = @($throws | Where-Object { $_.Extent.Text -match 'displayModeTaskName' -and $_.Extent.Text -match 'ended with' })
        if (-not $named.Count) { return 'no throw names a non-zero display mode result' }
        return ''
    }

    Test-Case 'the virtual display step reads back an indefinite 5-minute repetition' {
        $block = Get-StepBlock 'Virtual display'
        if (-not $block) { return 'install-toolchains.ps1 has no Virtual display step' }
        $text = "$($block.Extent.Text)"
        foreach ($wanted in 'MSFT_TaskBootTrigger', "'PT5M'", '$repetition.Duration') {
            if (-not $text.Contains($wanted)) { return "the step never reads back $wanted" }
        }
        $throws = @($block.FindAll({ param($node) $node -is [System.Management.Automation.Language.ThrowStatementAst] }, $true))
        if (-not @($throws | Where-Object { $_.Extent.Text -match 'repetition interval' }).Count) {
            return 'no throw names the repetition interval it read back'
        }
        return ''
    }

    Test-Case '-Only Virtual runs only the virtual display step' {
        $matched = @(Get-StepName $copy | Where-Object { $_ -like 'Virtual*' })
        if ($matched.Count -ne 1) { return "-Only Virtual matches $($matched.Count) steps, expected 1: $($matched -join ', ')" }
        $r = Invoke-Child -Path $copy -ScriptArguments ($userArguments + @('-Only', 'Virtual'))
        if ($r.ExitCode -ne 0) { return "exit $($r.ExitCode), expected 0; stderr: $($r.StdErr)" }
        if ($r.StdErr) { return "stderr: $($r.StdErr)" }
        Get-CreatedProblem
    }

    Test-Case 'the Windows Update step makes Administrators the owner of the folder and both files' {
        $block = Get-StepBlock 'Windows Update drained install'
        if (-not $block) { return 'install-toolchains.ps1 has no Windows Update drained install step' }
        $calls = Get-BlockCommand $block 'icacls.exe'
        if ($calls.Count -ne 1) { return "the step has $($calls.Count) icacls calls, expected 1 in a loop over the paths" }
        $text = $calls[0].Extent.Text
        if (-not $text.Contains('/setowner')) { return "the icacls call sets no owner: $text" }
        if (-not $text.Contains('*S-1-5-32-544')) { return "the icacls call does not name Administrators: $text" }
        $loop = $calls[0].Parent
        while ($loop -and $loop -isnot [System.Management.Automation.Language.ForEachStatementAst]) { $loop = $loop.Parent }
        if (-not $loop) { return 'the icacls call is outside a foreach over the paths' }
        $names = @($loop.Condition.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.VariableExpressionAst]
                }, $true) | ForEach-Object { $_.VariablePath.UserPath })
        foreach ($name in 'maintenanceDir', 'maintenanceScript', 'maintenanceRoot') {
            if ($name -notin $names) { return "the owner loop never names `$$name`: $($names -join ', ')" }
        }
        return ''
    }

    Test-Case 'the Windows Update step writes the root file and copies the script from beside the installer' {
        $block = Get-StepBlock 'Windows Update drained install'
        if (-not $block) { return 'install-toolchains.ps1 has no Windows Update drained install step' }
        $copies = Get-BlockCommand $block 'Copy-Item'
        if ($copies.Count -ne 1) { return "the step has $($copies.Count) Copy-Item calls, expected 1" }
        $source = Get-ParameterArgument $copies[0] 'LiteralPath'
        if (-not $source -and $copies[0].CommandElements.Count -ge 2) { $source = $copies[0].CommandElements[1] }
        if (-not $source) { return "the Copy-Item call names no source: $($copies[0].Extent.Text)" }
        $resolved = Resolve-BlockExpression -Block $block -Expression $source
        $text = $resolved.Texts -join ' '
        if (-not $text.Contains('windows-update.ps1')) { return "the copy source is not the script: $text" }
        if ('PSScriptRoot' -notin $resolved.Variables) { return "the copy source is not beside the installer: $text" }
        $writes = @($block.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.InvokeMemberExpressionAst] -and
                    "$($node.Member.Extent.Text)" -eq 'WriteAllText'
                }, $true))
        if ($writes.Count -ne 1) { return "the step has $($writes.Count) WriteAllText calls, expected 1" }
        $writeText = (Resolve-BlockExpression -Block $block -Expression $writes[0]).Texts -join ' '
        if (-not $writeText.Contains('windows-update.root')) { return "the write does not name windows-update.root: $writeText" }
        if (-not $writeText.Contains('$GateRoot')) { return "the write does not write `$GateRoot: $writeText" }
        return ''
    }

    Test-Case 'ConvertTo-VCRedistVersion parses the registry version text and refuses the rest' {
        . ([scriptblock]::Create((Get-InstallerFunctionText 'Get-VCRedistVersion', 'ConvertTo-VCRedistVersion')))
        $cases = @(
            @{ Text = 'v14.51.36247.00'; Want = [version]'14.51.36247.0' }
            @{ Text = 'v14.44.35211.00'; Want = [version]'14.44.35211.0' }
            @{ Text = ''; Want = $null }
            @{ Text = 'garbage'; Want = $null }
        )
        foreach ($case in $cases) {
            $got = ConvertTo-VCRedistVersion $case.Text
            if ($null -eq $case.Want) {
                if ($null -ne $got) { return "'$($case.Text)' gave '$got', expected null" }
            }
            elseif ($got -ne $case.Want) { return "'$($case.Text)' gave '$got', expected $($case.Want)" }
        }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step comes directly before the Visual Studio Build Tools step' {
        $names = @(Get-StepName $sourceScript)
        $index = $names.IndexOf('Visual C++ Redistributable 14.51')
        if ($index -lt 0) { return "the step is missing from: $($names -join ', ')" }
        $next = if ($index + 1 -lt $names.Count) { $names[$index + 1] } else { '' }
        if ($next -ne 'Visual Studio Build Tools 2022 (C++)') {
            return "the step after it is '$next', expected 'Visual Studio Build Tools 2022 (C++)'"
        }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step downloads Microsoft''s link and installs it quietly' {
        $block = Get-StepBlock 'Visual C++ Redistributable 14.51'
        if (-not $block) { return 'install-toolchains.ps1 has no Visual C++ Redistributable step' }
        $fetches = Get-BlockCommand $block 'Get-File'
        if ($fetches.Count -ne 1) { return "the step has $($fetches.Count) Get-File calls, expected 1" }
        $url = (Resolve-BlockExpression -Block $block -Expression $fetches[0].CommandElements[1]).Texts -join ' '
        if ($url -notmatch 'https://aka\.ms/vc14/vc_redist\.x64\.exe') { return "the step fetches '$url'" }
        $installs = Get-BlockCommand $block 'Invoke-Installer'
        if ($installs.Count -ne 1) { return "the step has $($installs.Count) Invoke-Installer calls, expected 1" }
        $arguments = Get-ParameterArgument $installs[0] 'Arguments'
        if (-not $arguments) {
            $arrays = @($installs[0].CommandElements | Select-Object -Skip 1 |
                Where-Object { $_ -is [System.Management.Automation.Language.ArrayExpressionAst] })
            if ($arrays.Count -ne 1) { return "the Invoke-Installer call gives no argument array: $($installs[0].Extent.Text)" }
            $arguments = $arrays[0]
        }
        $text = (Resolve-BlockExpression -Block $block -Expression $arguments).Texts -join ' '
        foreach ($wanted in '/install', '/quiet', '/norestart') {
            if (-not $text.Contains("'$wanted'")) { return "the Invoke-Installer arguments do not name '$wanted': $text" }
        }
        return ''
    }

    Test-Case 'the Visual C++ redistributable floor is 14.51.36247 and the step compares against it' {
        $pin = $sourceAst.Find({
                param($node)
                $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $node.Right.Extent.Text -match "^\[version\]'14\.51\.36247'$"
            }, $true)
        if (-not $pin) { return 'install-toolchains.ps1 pins no [version]''14.51.36247'' value' }
        $block = Get-StepBlock 'Visual C++ Redistributable 14.51'
        if (-not $block) { return 'install-toolchains.ps1 has no Visual C++ Redistributable step' }
        $reads = @($block.FindAll({
                    param($node)
                    $node -is [System.Management.Automation.Language.VariableExpressionAst] -and
                    $node.VariablePath.UserPath -eq 'vcRedistFloor'
                }, $true))
        if (-not $reads.Count) { return 'the step block does not read $vcRedistFloor' }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step skips the download and the installer at the floor' {
        $r = Invoke-VCRedistStep -Versions 14.51.36247
        if ($r.Downloads.Count) { return "the step downloaded $($r.Downloads -join ', ') at the floor" }
        if ($r.Installs.Count) { return "the step ran the installer at the floor" }
        if ($r.Error) { return "the step threw: $($r.Error)" }
        if ($r.Log -notcontains 'Visual C++ redistributable 14.51.36247 found; install skipped') {
            return "the step logged: $($r.Log -join ' | ')"
        }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step accepts the installer''s 1638 for a newer one' {
        $r = Invoke-VCRedistStep -Versions 14.44.35211, 14.51.36247 -InstallerExit 1638 -Cached
        if ($r.Error) { return "the step threw: $($r.Error)" }
        if ($r.Installs.Count -ne 1) { return "the step ran the installer $($r.Installs.Count) times, expected 1" }
        if ($r.Log -notcontains 'Visual C++ redistributable: the installer reports a newer one already installed') {
            return "the step logged: $($r.Log -join ' | ')"
        }
        if ($r.CachedLeft) { return 'the step left the cached vc_redist.x64.exe in the download folder' }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step re-throws an installer exit other than 1638' {
        $r = Invoke-VCRedistStep -Versions 14.44.35211 -InstallerExit 1603
        if (-not $r.Error) { return 'the step swallowed the installer''s exit 1603' }
        if ($r.Error -notmatch 'exited 1603$') { return "the step threw: $($r.Error)" }
        return ''
    }

    Test-Case 'the Visual C++ redistributable step throws when the version after the install is below the floor' {
        $r = Invoke-VCRedistStep -Versions 14.44.35211, 14.44.35211
        if (-not $r.Error) { return 'the step passed with 14.44.35211 installed after the install' }
        if ($r.Error -notmatch 'need 14\.51\.36247 or later') { return "the step threw: $($r.Error)" }
        return ''
    }

    Test-Case 'the Smart App Control step comes directly after the Git system config step' {
        $names = @(Get-StepName $sourceScript)
        $index = $names.IndexOf('Git system config for gate runs')
        if ($index -lt 0) { return "the Git system config step is missing from: $($names -join ', ')" }
        $next = if ($index + 1 -lt $names.Count) { $names[$index + 1] } else { '' }
        if ($next -ne 'Smart App Control off') { return "the step after it is '$next', expected 'Smart App Control off'" }
        return ''
    }

    Test-Case 'the Smart App Control step logs not present and changes nothing without the CI policy key' {
        Get-SmartAppControlNoChangeProblem -Result (Invoke-SmartAppControlStep -NoKey) -Expect 'Smart App Control: not present'
    }

    Test-Case 'the Smart App Control step logs not present and changes nothing without the state value' {
        Get-SmartAppControlNoChangeProblem -Result (Invoke-SmartAppControlStep -State $null) -Expect 'Smart App Control: not present'
    }

    Test-Case 'the Smart App Control step logs already off and changes nothing at state 0' {
        Get-SmartAppControlNoChangeProblem -Result (Invoke-SmartAppControlStep -State 0) -Expect 'Smart App Control: already off'
    }

    Test-Case 'the Smart App Control step sets the state to 0 from evaluation' {
        $r = Invoke-SmartAppControlStep -State 2
        if ($r.Sets.Count -ne 1) { return "the step set $($r.Sets.Count) values, expected 1" }
        if ($r.Sets[0] -notmatch 'VerifiedAndReputablePolicyState' -or $r.Sets[0] -notmatch '-Value 0$') {
            return "the step set: $($r.Sets[0])"
        }
        if ($r.Log -notcontains 'Smart App Control: state 2 (1 on, 2 evaluation); turning it off') {
            return "the step logged: $($r.Log -join ' | ')"
        }
        return ''
    }

    $amdRyzen = 'PCI\VEN_1002&DEV_13C0&SUBSYS_00000000&REV_C1\4&1A2B3C4D&0&0041'
    $nvidiaGpu = 'PCI\VEN_10DE&DEV_2684&SUBSYS_16C21043&REV_A1\4&2B3C4D5E&0&0008'
    $amdOther = 'PCI\VEN_1002&DEV_7551&SUBSYS_00000000&REV_00\4&3C4D5E6F&0&0042'
    $rootDisplay = 'ROOT\DISPLAY\0000'
    $amdLeftOn = 'AMD graphics: left on, no other working GPU here; its driver leaks memory for every process that runs'

    Test-Case 'the AMD graphics step disables the Ryzen GPU when an NVIDIA card is working' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Name 'NVIDIA GeForce RTX 4060')
        )
        if ($r.PnputilResolves -ne 'Function') {
            return "Get-Command pnputil.exe resolved to $($r.PnputilResolves), not the stub function"
        }
        Get-AmdGraphicsProblem -Result $r -Expect 'AMD graphics: disabled AMD Radeon(TM) Graphics' `
            -Calls "/disable-device $amdRyzen"
    }

    Test-Case 'the AMD graphics step leaves an already disabled Ryzen GPU alone with no other GPU' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdRyzen -Problem 'CM_PROB_DISABLED' -Name 'AMD Radeon(TM) Graphics')
        )
        Get-AmdGraphicsProblem -Result $r -Expect 'AMD graphics: already disabled'
    }

    Test-Case 'the AMD graphics step leaves the Ryzen GPU on when only the virtual display is beside it' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $rootDisplay -Name 'usbmmidd')
        )
        Get-AmdGraphicsProblem -Result $r -Expect $amdLeftOn
    }

    Test-Case 'the AMD graphics step leaves the Ryzen GPU on when the other GPU reports an error' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Status 'Error' -Name 'NVIDIA GeForce RTX 4060')
        )
        Get-AmdGraphicsProblem -Result $r -Expect $amdLeftOn
    }

    Test-Case 'the AMD graphics step leaves the Ryzen GPU on when the other GPU runs on the basic display driver' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Service 'BasicDisplay' -Name 'Microsoft Basic Display Adapter')
        )
        Get-AmdGraphicsProblem -Result $r -Expect $amdLeftOn
    }

    Test-Case 'the AMD graphics step does nothing for another AMD device id' {
        $r = Invoke-AmdGraphicsStep -Devices @(
            (New-TestDisplayDevice $amdOther -Name 'AMD Radeon RX 7600')
            (New-TestDisplayDevice $nvidiaGpu -Name 'NVIDIA GeForce RTX 4060')
        )
        Get-AmdGraphicsProblem -Result $r -Expect 'AMD graphics: no Ryzen integrated GPU (1002:13C0) here; nothing to do'
    }

    Test-Case 'the AMD graphics step logs the pending reboot when pnputil exits 3010' {
        $r = Invoke-AmdGraphicsStep -PnputilExit 3010 -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Name 'NVIDIA GeForce RTX 4060')
        )
        Get-AmdGraphicsProblem -Result $r -Expect 'AMD graphics: disabled after the next reboot; it waits for the owner' `
            -Calls "/disable-device $amdRyzen"
    }

    Test-Case 'the AMD graphics step throws when pnputil fails with another exit code' {
        $r = Invoke-AmdGraphicsStep -PnputilExit 5 -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Name 'NVIDIA GeForce RTX 4060')
        )
        Get-AmdGraphicsProblem -Result $r -Expect '' -Calls "/disable-device $amdRyzen" `
            -Throws "pnputil /disable-device $amdRyzen exited 5"
    }

    Test-Case 'the AMD graphics step throws when the device reads back as not disabled' {
        $r = Invoke-AmdGraphicsStep -ReadBackProblem 'CM_PROB_NONE' -Devices @(
            (New-TestDisplayDevice $amdRyzen -Name 'AMD Radeon(TM) Graphics')
            (New-TestDisplayDevice $nvidiaGpu -Name 'NVIDIA GeForce RTX 4060')
        )
        Get-AmdGraphicsProblem -Result $r -Expect '' -Calls "/disable-device $amdRyzen" `
            -Throws "$amdRyzen reads back as CM_PROB_NONE after pnputil /disable-device, expected CM_PROB_DISABLED"
    }

    Test-Case 'the Playwright 1.64.1, 1.65.1, 1.60.0 and 1.66.1 steps come directly after the Playwright 1.63.0 step' {
        $names = @(Get-StepName $sourceScript)
        $index = $names.IndexOf('Playwright 1.63.0 browsers')
        if ($index -lt 0) { return "the Playwright 1.63.0 step is missing from: $($names -join ', ')" }
        $expected = @('Playwright 1.64.1 browsers', 'Playwright 1.65.1 browsers', 'Playwright 1.60.0 browsers', 'Playwright 1.66.1 browsers')
        $after = @($names | Select-Object -Skip ($index + 1) -First $expected.Count)
        if (($after -join ' | ') -ne ($expected -join ' | ')) {
            return "the steps after it are '$($after -join ''', ''')', expected '$($expected -join ''', ''')'"
        }
        return ''
    }

    Test-Case 'the Playwright 1.64.1 step installs chromium only' {
        $block = Get-StepBlock 'Playwright 1.64.1 browsers'
        if (-not $block) { return 'install-toolchains.ps1 has no Playwright 1.64.1 browsers step' }
        $text = $block.Extent.Text
        foreach ($wanted in 'playwright@1.64.1', 'chromium') {
            if (-not $text.Contains($wanted)) { return "the step does not name '$wanted'" }
        }
        if ($text.Contains('webkit')) { return 'the step names webkit' }
        return ''
    }

    Test-Case 'the Playwright 1.65.1 step installs chromium only' {
        $block = Get-StepBlock 'Playwright 1.65.1 browsers'
        if (-not $block) { return 'install-toolchains.ps1 has no Playwright 1.65.1 browsers step' }
        $text = $block.Extent.Text
        foreach ($wanted in 'playwright==1.65.1', 'chromium') {
            if (-not $text.Contains($wanted)) { return "the step does not name '$wanted'" }
        }
        if ($text.Contains('webkit')) { return 'the step names webkit' }
        return ''
    }

    foreach ($version in '1.60.0', '1.66.1') {
        Test-Case "the Playwright $version step installs chromium only" {
            $block = Get-StepBlock "Playwright $version browsers"
            if (-not $block) { return "install-toolchains.ps1 has no Playwright $version browsers step" }
            $text = $block.Extent.Text
            foreach ($wanted in "playwright==$version", 'chromium') {
                if (-not $text.Contains($wanted)) { return "the step does not name '$wanted'" }
            }
            if ($text.Contains('webkit')) { return 'the step names webkit' }
            return ''
        }
    }

    $wrapperLine = "rustc-wrapper = 'C:\Tools\bin\sccache.exe'"
    Test-Case 'with no cargo config the merge writes a [build] table with rustc-wrapper and incremental = false' {
        Get-CargoMergeProblem @() @('[build]', $wrapperLine, 'incremental = false')
    }

    Test-Case 'a cargo config with only rustc-wrapper gets the wrapper replaced and incremental = false after it' {
        Get-CargoMergeProblem @('[build]', "rustc-wrapper = 'old.exe'") @('[build]', $wrapperLine, 'incremental = false')
    }

    Test-Case 'an existing incremental = true is replaced in place and every other line kept' {
        $lines = @('# mine', '[build]', 'incremental = true', 'jobs = 4', '', '[net]', 'retry = 2')
        $want = @('# mine', '[build]', 'incremental = false', 'jobs = 4', $wrapperLine, '', '[net]', 'retry = 2')
        Get-CargoMergeProblem $lines $want
    }

    Test-Case 'top-level dotted build keys get dotted rustc-wrapper and incremental keys' {
        $problem = Get-CargoMergeProblem @('build.jobs = 4', '[net]', 'retry = 2') @(
            'build.jobs = 4', "build.$wrapperLine", 'build.incremental = false', '[net]', 'retry = 2')
        if ($problem) { return "added: $problem" }
        $problem = Get-CargoMergeProblem @('build . incremental = true', 'build.jobs = 4') @(
            'build.incremental = false', 'build.jobs = 4', "build.$wrapperLine")
        if ($problem) { return "replaced: $problem" }
        return ''
    }

    Test-Case 'basic- and literal-quoted build and incremental keys are found and replaced' {
        $problem = Get-CargoMergeProblem @('["build"]', '"incremental" = true', "'rustc-wrapper' = 'old.exe'") @(
            '["build"]', 'incremental = false', $wrapperLine)
        if ($problem) { return "table: $problem" }
        $problem = Get-CargoMergeProblem @("`"build`".'incremental' = true", "'build'.`"rustc-wrapper`" = 'old.exe'") @(
            'build.incremental = false', "build.$wrapperLine")
        if ($problem) { return "dotted: $problem" }
        return ''
    }

    Test-Case 'a cargo config that sets build.incremental twice is refused' {
        try {
            $got = Invoke-CargoConfigMerge @('[build]', 'incremental = true', '"incremental" = false') 'C:\x.exe'
            return "merged to [$($got -join ' | ')]"
        }
        catch {
            $message = $_.Exception.Message
            if ($message -notlike '*sets build.incremental twice; line 3: "incremental" = false*') { return "threw: $message" }
            return ''
        }
    }

    Test-Case 'Wait-SccacheServer waits for a server that is slow to listen, its task queued first' {
        $got = Invoke-SccacheWait -ListensAt 28 -StateAt { param($poll) if ($poll -lt 5) { 'Queued' } else { 'Running' } }
        if ($got -ne '42') { return "got: $got" }
        return ''
    }

    Test-Case 'Wait-SccacheServer throws when the task leaves Running, when a server exits and when none ever listens' {
        $got = Invoke-SccacheWait -StateAt { param($poll) if ($poll -lt 3) { 'Running' } else { 'Ready' } }
        if ($got -notlike 'threw: *went from Running to Ready*') { return "task ended: $got" }
        $got = Invoke-SccacheWait -ExitsAt 4 -ListensAt 9
        if ($got -notlike 'threw: the sccache server exited before it listened*') { return "server exited: $got" }
        $got = Invoke-SccacheWait
        if ($got -notlike 'threw: hung: *') { return "never listened: $got" }
        return ''
    }

    Test-Case 'the sccache step merges the cargo config and its log line names both keys' {
        $block = Get-StepBlock 'sccache 0.23.0'
        if (-not $block) { return 'install-toolchains.ps1 has no sccache 0.23.0 step' }
        $text = $block.Extent.Text
        if (-not $text.Contains('Merge-CargoBuildConfig $lines $exe')) { return 'the step does not call Merge-CargoBuildConfig' }
        if (-not $text.Contains('[build] rustc-wrapper -> $exe, incremental = false"')) { return 'the log line does not name both keys' }
        return ''
    }

    Test-Case 'the sccache step sets each user variable to its own value' {
        $r = Invoke-SccacheVariableSet
        $want = [ordered]@{
            'SCCACHE_IGNORE_SERVER_IO_ERROR' = '1'
            'SCCACHE_CLIENT_SIDE' = '1'
            'SCCACHE_BASEDIRS_GIT_ROOT' = 'true'
            'SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS' = 'CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH'
        }
        foreach ($name in $want.Keys) {
            if ($r.Values[$name] -cne $want[$name]) { return "$name reads '$($r.Values[$name])'; expected $($want[$name])" }
        }
        if ($r.Log -ccontains 'process SCCACHE_BASEDIRS_GIT_ROOT -> true') { return '' }
        return "the log does not hold 'process SCCACHE_BASEDIRS_GIT_ROOT -> true': [$($r.Log -join ' | ')]"
    }

    Test-Case 'the sccache step sets the user variables at User scope' {
        $block = Get-StepBlock 'sccache 0.23.0'
        if (-not $block) { return 'install-toolchains.ps1 has no sccache 0.23.0 step' }
        $calls = Get-BlockCommand $block 'Set-SccacheUserVariable'
        if ($calls.Count -ne 1) { return "the step has $($calls.Count) Set-SccacheUserVariable commands" }
        $elements = $calls[0].CommandElements
        if ($elements.Count -ne 2 -or $elements[1] -isnot [System.Management.Automation.Language.StringConstantExpressionAst] -or
            $elements[1].Value -cne 'User') {
            return "Set-SccacheUserVariable arguments: $($calls[0].Extent.Text)"
        }
        return ''
    }

    Test-Case 'Godot export templates: the six files land in the version folder and nothing else of the archive does' {
        Get-GodotTemplateProblem (Invoke-GodotTemplateInstall)
    }

    Test-Case 'Godot export templates: a wrong hash fails and leaves no target' {
        $r = Invoke-GodotTemplateInstall -WrongHash
        if ("$($r.Runs)" -notlike '*_mono_export_templates.tpz SHA-512 is *, expected 000*') { return "the run said: $($r.Runs)" }
        if (Test-Path -LiteralPath $r.Target) { return 'the version folder exists' }
        return ''
    }

    Test-Case 'Godot export templates: an archive that lacks a file fails naming it and leaves no target' {
        $r = Invoke-GodotTemplateInstall -Without 'icudt_godot.dat'
        if ("$($r.Runs)" -notlike '*lacks templates/icudt_godot.dat') { return "the run said: $($r.Runs)" }
        if (Test-Path -LiteralPath $r.Target) { return 'the version folder exists' }
        return ''
    }

    Test-Case 'Godot export templates: a leftover temporary folder and an incomplete version folder are replaced' {
        Get-GodotTemplateProblem (Invoke-GodotTemplateInstall -Arrange {
                param($Target)
                foreach ($stale in "$Target.partial\new", $Target) {
                    New-Item -ItemType Directory -Force $stale | Out-Null
                    Set-Content -LiteralPath (Join-Path $stale 'version.txt') -Value 'stale and of another size'
                }
            })
    }

    Test-Case 'Godot export templates: a second run over a finished folder passes and leaves it alone' {
        $r = Invoke-GodotTemplateInstall -Runs 2
        if ($r.Runs.Count -ne 2) { return "$($r.Runs.Count) runs reported, expected 2" }
        if (@($r.Log -like '*already installed*').Count -ne 1) { return "the log says: $($r.Log -join ' | ')" }
        Get-GodotTemplateProblem $r
    }

    Test-Case 'Install-DotnetSdk throws on a wrong SHA-512 and starts no installer' {
        $r = Invoke-DotnetSdkInstall -Version '11.0.101' -WrongHash
        $got = (Get-FileHash -LiteralPath $r.File -Algorithm SHA512).Hash
        $want = "dotnet-sdk-11.0.101-win-x64.exe SHA-512 is $got, expected $($r.Sha512)"
        if ($r.Error -ne $want) { return "it threw '$($r.Error)', expected '$want'" }
        if ($r.Installs.Count) { return "it ran the installer $($r.Installs.Count) time(s), expected none" }
        return ''
    }

    Test-Case 'Install-DotnetSdk starts the installer with the three arguments when the SHA-512 matches' {
        $r = Invoke-DotnetSdkInstall -Version '11.0.101'
        if ($r.Error) { return "it threw: $($r.Error)" }
        if ($r.Installs.Count -ne 1) { return "it ran the installer $($r.Installs.Count) time(s), expected 1" }
        if ($r.Installs[0].File -ne $r.File) { return "it ran $($r.Installs[0].File), expected $($r.File)" }
        if (($r.Installs[0].Arguments -join ' ') -ne '/install /quiet /norestart') {
            return "it passed the installer: $($r.Installs[0].Arguments -join ' ')"
        }
        return ''
    }

    Test-Case 'Install-GalleryModule installs a package without its own records' {
        $r = Invoke-GalleryModuleInstall
        if ($r.Error) { return "it threw: $($r.Error)" }
        if ($r.Calls.Count -ne 1) { return "curl.exe ran $($r.Calls.Count) time(s), expected 1" }
        if (($r.Files -join ', ') -ne 'Fake.psd1') { return "Modules\Fake\1.0.0 holds '$($r.Files -join ', ')', expected Fake.psd1" }
        if (($r.Versions -join ', ') -ne '1.0.0') { return "Modules\Fake holds '$($r.Versions -join ', ')', expected 1.0.0" }
        if ($r.Extract) { return 'the extract folder is left' }
        return ''
    }

    Test-Case 'Install-GalleryModule throws on a wrong SHA-256 and installs nothing' {
        $r = Invoke-GalleryModuleInstall -WrongHash
        $want = "Fake 1.0.0 SHA-256 is $($r.Hash), expected $('0' * 64)"
        if ($r.Error -ne $want) { return "it threw '$($r.Error)', expected '$want'" }
        if ($r.Versions.Count) { return "Modules\Fake holds '$($r.Versions -join ', ')', expected nothing" }
        return ''
    }

    Test-Case 'Install-GalleryModule downloads nothing for an installed module' {
        $r = Invoke-GalleryModuleInstall -Runs 2
        if ($r.Error) { return "it threw: $($r.Error)" }
        if ($r.Calls.Count) { return "the second run ran curl.exe $($r.Calls.Count) time(s), expected none" }
        if ($r.Log -notcontains 'Fake: 1.0.0 already installed') { return "the log says: $($r.Log -join ' | ')" }
        return ''
    }

    Test-Case 'the gallery module steps install the module and version their names have, Pester after PSScriptAnalyzer' {
        foreach ($step in 'PSScriptAnalyzer 1.25.0', 'Pester 5.9.2') {
            $block = Get-StepBlock $step
            if (-not $block) { return "install-toolchains.ps1 has no $step step" }
            $calls = Get-BlockCommand $block 'Install-GalleryModule'
            if ($calls.Count -ne 1) { return "the $step step calls Install-GalleryModule $($calls.Count) time(s), expected 1" }
            $passed = "$($calls[0].CommandElements[1].Value) $($calls[0].CommandElements[2].Value)"
            if ($passed -ne $step) { return "the $step step installs '$passed'" }
        }
        Get-StepOrderProblem 'PSScriptAnalyzer 1.25.0' 'Pester 5.9.2'
    }

    Test-Case 'the jq step throws on a wrong SHA-256 and puts no jq.exe in the tools folder' {
        $r = Invoke-JqStepWithOtherByte
        $want = "jq-windows-amd64.exe 1.8.2 SHA-256 is $($r.Hash), expected A6FC67FEDAF9128A3309A1E2EBB8B986AECCF70122EE46D2CB4849E423F0C627"
        if ($r.Error -ne $want) { return "it threw '$($r.Error)', expected '$want'" }
        if ($r.JqLeft) { return 'jq.exe is in the tools folder' }
        return ''
    }

    Test-Case 'the jq 1.8.2 step comes directly after the zstd 1.5.7 step' {
        Get-StepOrderProblem 'zstd 1.5.7' 'jq 1.8.2'
    }

    Test-Case 'Install-SshShell copies a new source into a missing folder under its hash name and returns that path' {
        $body = @'
$src = Join-Path $WorkDir 'src'
New-Item -ItemType Directory -Force $src | Out-Null
$source = Join-Path $src 'ssh-shell.exe'
Set-Content -LiteralPath $source -Value 'version one'
$hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.Substring(0, 8).ToLower()
$dir = Join-Path $WorkDir 'ssh-shell'
$got = Install-SshShell -Source $source -Dir $dir
$want = Join-Path $dir "ssh-shell-$hash.exe"
if ($got -ne $want) { throw "it returned '$got', expected '$want'" }
if (-not (Test-Path -LiteralPath $want)) { throw 'the installed exe is missing' }
if ((Get-Content -LiteralPath $want -Raw).Trim() -ne 'version one') { throw 'the installed exe holds the wrong content' }
'INSTALLED'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-first' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'INSTALLED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Install-SshShell leaves a file that already holds the source''s SHA-256 alone on a rerun' {
        $body = @'
$source = Join-Path $WorkDir 'ssh-shell.exe'
Set-Content -LiteralPath $source -Value 'same version'
$dir = Join-Path $WorkDir 'ssh-shell'
$installed = Install-SshShell -Source $source -Dir $dir
$old = (Get-Date).AddDays(-3).ToUniversalTime()
(Get-Item -LiteralPath $installed).LastWriteTimeUtc = $old
$again = Install-SshShell -Source $source -Dir $dir
if ($again -ne $installed) { throw "the second run returned '$again', expected '$installed'" }
$after = (Get-Item -LiteralPath $installed).LastWriteTimeUtc
if ($after -ne $old) { throw "the second run rewrote the exe: last write $after, was $old" }
$files = @(Get-ChildItem -LiteralPath $dir -File)
if ($files.Count -ne 1) { throw "the folder holds $($files.Name -join ', ')" }
'LEFT'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-same' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'LEFT') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Install-SshShell puts a new source in a second file and leaves the first file''s bytes as they were' {
        $body = @'
$dir = Join-Path $WorkDir 'ssh-shell'
$one = Join-Path $WorkDir 'one.exe'
Set-Content -LiteralPath $one -Value 'version one'
$first = Install-SshShell -Source $one -Dir $dir
$firstIs = (Get-FileHash -LiteralPath $first -Algorithm SHA256).Hash
$firstWrite = (Get-Item -LiteralPath $first).LastWriteTimeUtc
$two = Join-Path $WorkDir 'two.exe'
Set-Content -LiteralPath $two -Value 'version two'
$second = Install-SshShell -Source $two -Dir $dir
if ($second -eq $first) { throw "both versions installed to '$first'" }
if ((Get-Content -LiteralPath $second -Raw).Trim() -ne 'version two') { throw 'the second file holds the wrong content' }
if ((Get-FileHash -LiteralPath $first -Algorithm SHA256).Hash -ne $firstIs) { throw 'the first file bytes changed' }
if ((Get-Item -LiteralPath $first).LastWriteTimeUtc -ne $firstWrite) { throw 'the first file was rewritten' }
$files = @(Get-ChildItem -LiteralPath $dir -File)
if ($files.Count -ne 2) { throw "the folder holds $($files.Count) files: $($files.Name -join ', ')" }
'BESIDE'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-beside' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'BESIDE') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Install-SshShell copies over a cut-short file at the new name and checks the copy''s hash' {
        $body = @'
$dir = Join-Path $WorkDir 'ssh-shell'
New-Item -ItemType Directory -Force $dir | Out-Null
$source = Join-Path $WorkDir 'ssh-shell.exe'
Set-Content -LiteralPath $source -Value 'complete version'
$hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash.Substring(0, 8).ToLower()
$target = Join-Path $dir "ssh-shell-$hash.exe"
Set-Content -LiteralPath $target -Value 'cut short'
$got = Install-SshShell -Source $source -Dir $dir
if ($got -ne $target) { throw "it returned '$got', expected '$target'" }
if ((Get-Content -LiteralPath $target -Raw).Trim() -ne 'complete version') { throw 'the cut-short file was not replaced' }
if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ne (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash) {
    throw 'the installed file hash differs from the source'
}
'REPLACED'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-cut' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'REPLACED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Install-SshShell throws when the copied file''s hash differs from the source''s' {
        $body = @'
$dir = Join-Path $WorkDir 'ssh-shell'
$source = Join-Path $WorkDir 'ssh-shell.exe'
Set-Content -LiteralPath $source -Value 'good bytes'
function Copy-Item {
    param([string]$LiteralPath, [string]$Destination, [switch]$Force)
    Set-Content -LiteralPath $Destination -Value 'tampered bytes'
}
$message = ''
try { $null = Install-SshShell -Source $source -Dir $dir } catch { $message = $_.Exception.Message }
if ($message -notlike '*after the copy*') { throw "it threw '$message', expected a hash mismatch after the copy" }
'TAMPERED'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-tampered' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'TAMPERED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Install-SshShell throws the build hint when the source is missing' {
        $body = @'
$missing = Join-Path $WorkDir 'absent\ssh-shell.exe'
$dir = Join-Path $WorkDir 'ssh-shell'
$want = "$missing is missing; build it with cargo build -p ssh-shell --release and copy it to the builder beside install-toolchains.ps1"
$message = ''
try { $null = Install-SshShell -Source $missing -Dir $dir } catch { $message = $_.Exception.Message }
if ($message -ne $want) { throw "it threw '$message', expected '$want'" }
'THREW'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-missing' -Functions 'Install-SshShell', 'Remove-SshShellOldFile' -Body $body
        if ($lines -notcontains 'THREW') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Remove-SshShellOldFile keeps the live file and removes the rest, leaving one a login runs' {
        $body = @'
$dir = Join-Path $WorkDir 'ssh-shell'
New-Item -ItemType Directory -Force $dir | Out-Null
$keep = Join-Path $dir 'ssh-shell-11111111.exe'
$plain = Join-Path $dir 'ssh-shell.exe'
$other = Join-Path $dir 'ssh-shell-22222222.exe'
$running = Join-Path $dir 'ssh-shell-33333333.exe'
$unrelated = Join-Path $dir 'notes.txt'
Copy-Item -LiteralPath 'C:\Windows\System32\ping.exe' -Destination $running
foreach ($file in $keep, $plain, $other, $unrelated) { Set-Content -LiteralPath $file -Value 'x' }
$p = Start-Process -FilePath $running -ArgumentList '-n 30 127.0.0.1' -PassThru -WindowStyle Hidden
try {
    Remove-SshShellOldFile -Dir $dir -Keep $keep
    if (-not (Test-Path -LiteralPath $keep)) { throw 'the kept file was removed' }
    if (Test-Path -LiteralPath $plain) { throw 'the plain ssh-shell.exe was not removed' }
    if (Test-Path -LiteralPath $other) { throw 'the other version was not removed' }
    if (-not (Test-Path -LiteralPath $unrelated)) { throw 'an unrelated file was removed' }
    if (-not (Test-Path -LiteralPath $running)) { throw 'the running file is gone' }
}
finally {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
    [void]$p.WaitForExit(10000)
}
Remove-SshShellOldFile -Dir $dir -Keep $keep
if (Test-Path -LiteralPath $running) { throw 'the next run left the old running file' }
'KEPT'
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-remove' -Functions 'Remove-SshShellOldFile' -Body $body
        $logLine = 'LOG ssh shell: old ssh-shell-33333333.exe is still running; it stays for the next run'
        if ($lines -notcontains $logLine) { return "the child did not log '$logLine': $($lines -join ' | ')" }
        if ($lines -notcontains 'KEPT') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'a failed proof leaves DefaultShell and the first file as they were' {
        $standIn = Get-SshShellStandIn
        $body = @'
$key = 'HKCU:\Software\gate-test-' + [guid]::NewGuid().ToString('N')
$dir = Join-Path $WorkDir 'ssh-shell'
try {
    $first = Install-SshShell -Source $Exe -Dir $dir
    Test-SshShell -Exe $first
    $null = Set-SshDefaultShell -Key $key -Exe $first
    Remove-SshShellOldFile -Dir $dir -Keep $first
    $firstHash = (Get-FileHash -LiteralPath $first -Algorithm SHA256).Hash
    $bad = Join-Path $WorkDir 'bad-source.exe'
    Set-Content -LiteralPath $bad -Value 'not a program'
    $second = Install-SshShell -Source $bad -Dir $dir
    if ($second -eq $first) { throw "both sources installed to '$first'" }
    $proved = $true
    try { Test-SshShell -Exe $second } catch { $proved = $false }
    if ($proved) { throw 'the proof passed for a source that is no program' }
    $named = Get-RegistryValue -Key $key -Name 'DefaultShell'
    if ($named -ne $first) { throw "DefaultShell reads '$named', expected '$first'" }
    if ((Get-FileHash -LiteralPath $first -Algorithm SHA256).Hash -ne $firstHash) { throw 'the first file bytes changed' }
    if (-not (Test-Path -LiteralPath $second)) { throw 'the rejected second file is gone' }
    'HELD'
} finally { if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force } }
'@
        $functions = 'Install-SshShell', 'Test-SshShell', 'Set-SshDefaultShell', 'Get-RegistryValue',
        'Remove-SshShellOldFile'
        $lines = Invoke-InstallerChild -Tag 'ssh-failed-proof' -Functions $functions -Body $body -Exe $standIn
        if ($lines -notcontains 'HELD') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Test-SshShell runs the three sshd lines with the raw -c argument string and an empty redirected stdin' {
        $r = Invoke-SshShellChild -Exe (Get-SshShellStandIn)
        if ($r.Error) { return "it threw: $($r.Error)" }
        $want = @(
            '"C:\Program Files\PowerShell\7\pwsh.exe" -NoProfile -NonInteractive -Command exit 5'
            "Write-Output ('gate' + '-shell')"
            'cmd /d /c exit 37'
        )
        if ($r.Log.Count -ne $want.Count) { return "the stand-in ran $($r.Log.Count) time(s), expected $($want.Count)" }
        for ($i = 0; $i -lt $want.Count; $i++) {
            $parts = $r.Log[$i] -split '\|STDIN\|'
            if ($parts.Count -ne 2) { return "the stand-in logged: $($r.Log[$i])" }
            $tail = '-c "' + $want[$i] + '"'
            if (-not $parts[0].EndsWith($tail)) {
                return "line $($i + 1) had argument string '$($parts[0])', expected it to end with '$tail'"
            }
            if ($parts[1] -ne 'redirected|LEN|0') { return "line $($i + 1) had stdin '$($parts[1])', expected an empty redirected file" }
        }
        return ''
    }

    Test-Case 'Test-SshShell throws naming the line, exit status and output when a line exits wrong' {
        $r = Invoke-SshShellChild -Exe (Get-SshShellStandIn) -Fault 'exit'
        $line = '"C:\Program Files\PowerShell\7\pwsh.exe" -NoProfile -NonInteractive -Command exit 5'
        if (-not $r.Error) { return 'it passed with the first line exiting 1' }
        foreach ($wanted in $line, 'exit 1') {
            if (-not $r.Error.Contains($wanted)) { return "the error does not name '$wanted': $($r.Error)" }
        }
        if ($r.Log.Count -ne 1) { return "it ran $($r.Log.Count) line(s), expected to stop at the first" }
        return ''
    }

    Test-Case 'Test-SshShell throws naming the line, exit status and output when a line answers wrong' {
        $r = Invoke-SshShellChild -Exe (Get-SshShellStandIn) -Fault 'output'
        $line = "Write-Output ('gate' + '-shell')"
        if (-not $r.Error) { return 'it passed with the second line answering wrong' }
        foreach ($wanted in $line, 'exit 0', "'wrong'") {
            if (-not $r.Error.Contains($wanted)) { return "the error does not name '$wanted': $($r.Error)" }
        }
        if ($r.Log.Count -ne 2) { return "it ran $($r.Log.Count) line(s), expected to stop at the second" }
        return ''
    }

    Test-Case 'Set-SshDefaultShell sets the escape value, removes the command option and sets DefaultShell on an empty key' {
        $body = @'
$key = 'HKCU:\Software\gate-test-' + [guid]::NewGuid().ToString('N')
$exe = Join-Path $WorkDir 'ssh-shell.exe'
try {
    $changed = Set-SshDefaultShell -Key $key -Exe $exe
    if (-not $changed) { throw 'it reported no change from an empty key' }
    $item = Get-Item -LiteralPath $key
    if ($item.GetValueKind('DefaultShellEscapeArguments').ToString() -ne 'DWord') { throw 'the escape value is not a DWord' }
    if ($item.GetValue('DefaultShellEscapeArguments') -ne 0) { throw 'the escape value is not 0' }
    if ($item.GetValueKind('DefaultShell').ToString() -ne 'String') { throw 'DefaultShell is not a String' }
    if ($item.GetValue('DefaultShell') -ne $exe) { throw "DefaultShell is '$($item.GetValue('DefaultShell'))', expected '$exe'" }
    if ($null -ne (Get-RegistryValue -Key $key -Name 'DefaultShellCommandOption')) { throw 'DefaultShellCommandOption is present' }
    'SET'
} finally { if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force } }
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-reg-empty' -Functions 'Get-RegistryValue', 'Set-SshDefaultShell' -Body $body
        if ($lines -notcontains 'SET') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Set-SshDefaultShell removes an existing DefaultShellCommandOption' {
        $body = @'
$key = 'HKCU:\Software\gate-test-' + [guid]::NewGuid().ToString('N')
$exe = Join-Path $WorkDir 'ssh-shell.exe'
try {
    New-Item -Path $key -Force | Out-Null
    New-ItemProperty -LiteralPath $key -Name 'DefaultShellCommandOption' -PropertyType String -Value '/c' -Force | Out-Null
    $changed = Set-SshDefaultShell -Key $key -Exe $exe
    if (-not $changed) { throw 'it reported no change with the command option present' }
    if ($null -ne (Get-RegistryValue -Key $key -Name 'DefaultShellCommandOption')) { throw 'DefaultShellCommandOption is still there' }
    if ((Get-RegistryValue -Key $key -Name 'DefaultShellEscapeArguments') -ne 0) { throw 'the escape value is not 0' }
    if ((Get-RegistryValue -Key $key -Name 'DefaultShell') -ne $exe) { throw 'DefaultShell is not the exe' }
    'REMOVED'
} finally { if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force } }
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-reg-option' -Functions 'Get-RegistryValue', 'Set-SshDefaultShell' -Body $body
        if ($lines -notcontains 'REMOVED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Set-SshDefaultShell reports no change on a second run' {
        $body = @'
$key = 'HKCU:\Software\gate-test-' + [guid]::NewGuid().ToString('N')
$exe = Join-Path $WorkDir 'ssh-shell.exe'
try {
    $first = Set-SshDefaultShell -Key $key -Exe $exe
    $second = Set-SshDefaultShell -Key $key -Exe $exe
    if (-not $first) { throw 'the first run reported no change' }
    if ($second) { throw 'the second run reported a change' }
    if ((Get-RegistryValue -Key $key -Name 'DefaultShell') -ne $exe) { throw 'DefaultShell changed' }
    'UNCHANGED'
} finally { if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force } }
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-reg-again' -Functions 'Get-RegistryValue', 'Set-SshDefaultShell' -Body $body
        if ($lines -notcontains 'UNCHANGED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'Set-SshDefaultShell writes DefaultShellEscapeArguments before DefaultShell' {
        $body = @'
$key = 'HKCU:\Software\gate-test-' + [guid]::NewGuid().ToString('N')
$exe = Join-Path $WorkDir 'ssh-shell.exe'
function New-ItemProperty {
    param([string]$LiteralPath, [string]$Name, [string]$PropertyType, $Value, [switch]$Force)
    if ($Name -eq 'DefaultShellEscapeArguments') { throw 'stub: escape write' }
    Microsoft.PowerShell.Management\New-ItemProperty -LiteralPath $LiteralPath -Name $Name `
        -PropertyType $PropertyType -Value $Value -Force
}
try {
    $message = ''
    try { $null = Set-SshDefaultShell -Key $key -Exe $exe } catch { $message = $_.Exception.Message }
    if ($message -ne 'stub: escape write') { throw "it threw '$message', expected the stub error" }
    if ($null -ne (Get-RegistryValue -Key $key -Name 'DefaultShell')) { throw 'DefaultShell was written first' }
    'ORDERED'
} finally { if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force } }
'@
        $lines = Invoke-InstallerChild -Tag 'ssh-reg-order' -Functions 'Get-RegistryValue', 'Set-SshDefaultShell' -Body $body
        if ($lines -notcontains 'ORDERED') { return "the child printed: $($lines -join ' | ')" }
        return ''
    }

    Test-Case 'the Ssh shell step comes directly after the Unused AMD graphics off step' {
        $names = @(Get-StepName $sourceScript)
        $index = $names.IndexOf('Unused AMD graphics off')
        if ($index -lt 0) { return "the Unused AMD graphics off step is missing from: $($names -join ', ')" }
        $next = if ($index + 1 -lt $names.Count) { $names[$index + 1] } else { '' }
        if ($next -ne 'Ssh shell') { return "the step after it is '$next', expected 'Ssh shell'" }
        return ''
    }

    Test-Case 'the Ssh shell step installs, checks ownership and writers, tests, sets the registry, then removes old files' {
        $r = Invoke-SshShellStep
        if ($r.Error) { return "the step threw: $($r.Error)" }
        $calls = $r.Calls
        $kinds = @($calls | ForEach-Object { ($_ -split ' ')[0] })
        $installAt = [array]::IndexOf($kinds, 'install')
        $testAt = [array]::IndexOf($kinds, 'test')
        $registryAt = [array]::IndexOf($kinds, 'registry')
        $removeAt = [array]::IndexOf($kinds, 'remove')
        if ($installAt -ne 0) { return "the first call is not install: $($calls -join ' | ')" }
        $owners = @(0..($calls.Count - 1) | Where-Object { $kinds[$_] -in 'icacls', 'assert' })
        if ($owners.Count -lt 4) { return "the step made $($owners.Count) owner/writer calls, expected 4: $($calls -join ' | ')" }
        if (@($owners | Where-Object { $_ -lt $installAt -or $_ -gt $testAt }).Count) {
            return "owner or writer checks are out of order: $($calls -join ' | ')"
        }
        if ($testAt -lt 0 -or $registryAt -lt 0 -or $removeAt -lt 0 -or $testAt -gt $registryAt -or
            $registryAt -gt $removeAt -or $removeAt -ne $calls.Count - 1) {
            return "test, registry and removal are out of order: $($calls -join ' | ')"
        }
        if ($calls[0] -notmatch 'ssh-shell\.exe -> C:\\build-box\\ssh-shell$') { return "the install call is: $($calls[0])" }
        foreach ($icaclsCall in @($calls | Where-Object { $_ -like 'icacls *' })) {
            foreach ($wanted in '/setowner', '*S-1-5-32-544', '/q') {
                if (-not $icaclsCall.Contains($wanted)) { return "the icacls call does not name '$wanted': $icaclsCall" }
            }
        }
        $exe = 'C:\build-box\ssh-shell\ssh-shell-abcdef12.exe'
        foreach ($path in 'C:\build-box\ssh-shell', $exe) {
            if ($calls -notcontains "assert $path") { return "the step never checks `$path: $($calls -join ' | ')" }
        }
        if ($calls[$testAt] -ne "test $exe") { return "the test call is: $($calls[$testAt])" }
        if ($calls[$registryAt] -ne "registry HKLM:\SOFTWARE\OpenSSH -> $exe") {
            return "the registry call is: $($calls[$registryAt])"
        }
        if ($calls[$removeAt] -ne "remove C:\build-box\ssh-shell keep $exe") { return "the removal call is: $($calls[$removeAt])" }
        if ($r.Log.Count -ne 1 -or $r.Log[0] -notmatch 'login shell') { return "the step logged: $($r.Log -join ' | ')" }
        return ''
    }

    Test-Case 'a failing Test-SshShell stops the Ssh shell step before the registry and the removal' {
        $r = Invoke-SshShellStep -TestThrows
        if ($r.Error -ne 'stub: shell test failed') { return "the step threw '$($r.Error)', expected the stub's error" }
        foreach ($kind in 'registry', 'remove') {
            if (@($r.Calls | Where-Object { $_ -like "$kind *" }).Count) {
                return "the step still ran $kind`: $($r.Calls -join ' | ')"
            }
        }
        if ($r.Log.Count) { return "the step logged: $($r.Log -join ' | ')" }
        return ''
    }
}
finally {
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}

"`n$($script:fails) failure(s)"
exit $script:fails
