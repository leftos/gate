# Installs the builder's toolchains, pinned versions from official release URLs, and the gate's work root, keeper and
# git config, with the sccache server and WSL keep-alive tasks. claude-config's provisioning covers the machine and
# comes first: Developer Mode, the event log ACL, sshd, the network, accounts and autologon.
# Runs elevated over ssh, as the builder user named by -User, under Windows PowerShell 5.1, before pwsh exists;
# winget cannot reach its source from an ssh session. Rerunnable: finished downloads are reused.
# -User names the builder user: the scheduled tasks run as it and the write-deny ACLs name it. It is required and
# must resolve to an account on this machine.
# -GateRoot is the gate's work root on the builder, -SccacheDir sccache's disk cache and -SccacheCapBytes its size cap.
# -Only runs just the steps whose names start with one of the given prefixes, then the version summary; an unknown
# argument fails at parameter binding, and a -Only prefix that matches no step exits 2 before anything is written.
# -Only Summary is reserved and matches no step on purpose: it runs only the version summary.
[Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSReviewUnusedParameter', 'Only', Justification = 'Invoke-Step reads it')]
[CmdletBinding()]
param(
    [string[]]$Only,
    [string]$User,
    [string]$GateRoot = 'D:\gate-remote',
    [string]$SccacheDir = 'D:\sccache',
    [long]$SccacheCapBytes = 469224652800
)
# powershell -File hands a comma list over as one word.
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
# A missing -User exits 2 here rather than prompting: an ssh session has no console to answer a prompt.
if (-not $User) {
    [Console]::Error.WriteLine('install-toolchains: -User is required: the builder user the scheduled tasks run as, e.g. -User <name>')
    exit 2
}
try {
    $userSid = (New-Object Security.Principal.NTAccount $User).Translate([Security.Principal.SecurityIdentifier]).Value
}
catch {
    [Console]::Error.WriteLine("install-toolchains: -User '$User' is not an account on this machine: $($_.Exception.Message)")
    exit 2
}
# The toolchains land in the running user's profile and the tasks run as -User, so the two must be one account.
$runningSid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
if ($runningSid -ne $userSid) {
    $running = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    [Console]::Error.WriteLine("install-toolchains: running as $running, not -User '$User'; run it as $User over ssh")
    exit 2
}
# Both folders reach a single-quoted cargo and sccache config line and a task's command line, so only a plain local
# path is taken.
foreach ($folder in @{ GateRoot = $GateRoot; SccacheDir = $SccacheDir }.GetEnumerator()) {
    if ($folder.Value -notmatch '^[A-Za-z]:\\[^''"$;]+$') {
        [Console]::Error.WriteLine(
            "install-toolchains: -$($folder.Key) '$($folder.Value)' is not a local path like D:\folder without quotes, `$ or ;")
        exit 2
    }
}
# The step names come from this script's own AST, so a new Invoke-Step needs no second list kept in step. A name that
# is a literal or an expandable string counts, taken unexpanded; any other kind exits 2 here. An unknown parameter
# never reaches here: CmdletBinding fails it at binding. A -Only prefix that matches no step exits 2 before anything
# is created or logged; the reserved prefix Summary skips that check.
$ast = [System.Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$null, [ref]$null)
$stepNames = @()
foreach ($command in $ast.FindAll({ param($node) $node -is [System.Management.Automation.Language.CommandAst] }, $true)) {
    if ($command.GetCommandName() -ne 'Invoke-Step') { continue }
    $first = if ($command.CommandElements.Count -ge 2) { $command.CommandElements[1] } else { $null }
    if ($first -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
        $stepNames += $first.Value
    }
    elseif ($first -is [System.Management.Automation.Language.ExpandableStringExpressionAst]) {
        $stepNames += $first.Value
    }
    else {
        $line = $command.Extent.StartLineNumber
        [Console]::Error.WriteLine(
            "install-toolchains: Invoke-Step at line $line has a name that is not a string; give it a literal or expandable string")
        exit 2
    }
}
if (-not $stepNames) {
    [Console]::Error.WriteLine("install-toolchains: found no Invoke-Step names in $PSCommandPath")
    exit 2
}
foreach ($prefix in $Only) {
    if ($prefix -eq 'Summary') { continue }
    if (@($stepNames | Where-Object { $_ -like "$prefix*" }).Count -eq 0) {
        [Console]::Error.WriteLine("install-toolchains: -Only '$prefix' matches no step. Steps: $($stepNames -join ', ')")
        exit 2
    }
}
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$log = 'C:\build-box\toolchains.log'
$dl = 'C:\build-box\downloads'
$scriptFiles = 'C:\build-box\gate'
$tools = 'C:\Tools\bin'
$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $elevated) {
    [Console]::Error.WriteLine('install-toolchains: not elevated; run it from an elevated session (an administrator''s ssh session is one)')
    exit 1
}
New-Item -ItemType Directory -Force $dl, $scriptFiles, $tools | Out-Null
$failed = @()

function Write-InstallLog([string]$Message) {
    $line = '{0:s} {1}' -f (Get-Date), $Message
    Add-Content -Path $log -Value $line
    Write-Output $line
}

# Registers the Application log source a task writes its events under, once: a rerun logs that it already is.
function Register-InstallEventSource([string]$Source) {
    if ([Diagnostics.EventLog]::SourceExists($Source)) {
        Write-InstallLog "event source ${Source}: already registered"
    }
    else {
        New-EventLog -LogName Application -Source $Source
        Write-InstallLog "event source ${Source}: registered in the Application log"
    }
}

# Starts a registered task and waits for the run it took: its LastTaskResult, or $null when it did not run within
# $Seconds. A fresh registration holds 267011 (has not run), so the run is recognised by its LastRunTime, not by the
# result alone.
function Wait-InstallTaskRun([string]$Name, [int]$Seconds) {
    $started = Get-Date
    Start-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $Name
    $deadline = $started.AddSeconds($Seconds)
    while ($true) {
        $state = (Get-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $Name).State
        $info = Get-ScheduledTaskInfo -TaskPath $sccacheTaskPath -TaskName $Name
        if ($state -ne 'Running' -and $state -ne 'Queued' -and $info.LastRunTime -ge $started.AddSeconds(-1)) {
            return $info.LastTaskResult
        }
        if ((Get-Date) -ge $deadline) { return $null }
        Start-Sleep -Seconds 2
    }
}

function Get-File([string]$Url) {
    $path = Join-Path $dl ([IO.Path]::GetFileName(([Uri]$Url).AbsolutePath))
    if (-not (Test-Path $path)) { Invoke-WebRequest -Uri $Url -OutFile $path -UseBasicParsing }
    return $path
}

function Invoke-Installer([string]$File, [string[]]$Arguments) {
    $p = Start-Process -FilePath $File -ArgumentList $Arguments -Wait -PassThru -NoNewWindow
    if ($p.ExitCode -notin 0, 3010) { throw "$File exited $($p.ExitCode)" }
}

function Invoke-Step([string]$Name, [scriptblock]$Action) {
    if ($Only -and -not @($Only | Where-Object { $Name -like "$_*" })) { return }
    Write-InstallLog "BEGIN $Name"
    try { & $Action; Write-InstallLog "OK $Name" }
    catch { Write-InstallLog "FAIL $Name : $($_.Exception.Message)"; $script:failed += $Name }
}

# Runs gl-probe.ps1 in a child Windows PowerShell, killed after 60 s; its stdout and stderr go to files, so no stderr
# line reaches this session's error stream. Returns the output lines joined with ' | ' and the child's exit code.
function Get-GlProbeResult([string]$Probe) {
    $outFile = 'C:\build-box\gl-probe.out.log'
    $errFile = 'C:\build-box\gl-probe.err.log'
    $p = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $Probe) `
        -PassThru -NoNewWindow -RedirectStandardOutput $outFile -RedirectStandardError $errFile
    $null = $p.Handle
    if (-not $p.WaitForExit(60000)) {
        $p.Kill()
        return 'timed out after 60 s'
    }
    $code = $p.ExitCode
    $lines = @(Get-Content -Path $outFile) + @(Get-Content -Path $errFile)
    return "$($lines -join ' | ') (exit $code)"
}

$vswhereExe = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"

# A vswhere property of the first Visual Studio instance with the VCTools workload, or $null when vswhere or the instance
# is missing. vs_BuildTools.exe exits 1 when the workload is already installed, so the install step asks this first.
function Get-VCToolsInstanceProperty([string]$Property) {
    if (-not (Test-Path $vswhereExe)) { return $null }
    $lines = @(& $vswhereExe -products * -requires Microsoft.VisualStudio.Workload.VCTools -property $Property)
    if ($LASTEXITCODE) { throw "vswhere -property $Property exited $LASTEXITCODE" }
    return $lines | Where-Object { $_ } | Select-Object -First 1
}

# Parses the Runtimes key's Version text, which reads v14.51.36247.00 there, and returns $null for anything else.
function ConvertTo-VCRedistVersion([string]$Text) {
    if (-not $Text) { return $null }
    $clean = $Text.Trim()
    if ($clean.StartsWith('v') -or $clean.StartsWith('V')) { $clean = $clean.Substring(1) }
    $parsed = $null
    if (-not [version]::TryParse($clean, [ref]$parsed)) { return $null }
    return $parsed
}

# The installed Visual C++ x64 redistributable's version, or $null when the Runtimes key or its version value is absent.
function Get-VCRedistVersion {
    $key = 'HKLM:\SOFTWARE\Microsoft\VisualStudio\14.0\VC\Runtimes\X64'
    if (-not (Test-Path -LiteralPath $key)) { return $null }
    $item = Get-ItemProperty -LiteralPath $key -Name 'Version' -ErrorAction SilentlyContinue
    if (-not $item -or -not $item.PSObject.Properties['Version']) { return $null }
    return ConvertTo-VCRedistVersion $item.Version
}

function Sync-SessionPath {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
}

function Add-MachinePath([string]$Dir) {
    $current = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    if (($current -split ';') -notcontains $Dir) { [Environment]::SetEnvironmentVariable('Path', "$current;$Dir", 'Machine') }
}

function Remove-MachinePath {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'unattended script')]
    param([string]$Dir)
    $entries = [Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';'
    if ($entries -contains $Dir) {
        [Environment]::SetEnvironmentVariable('Path', (@($entries | Where-Object { $_ -ne $Dir }) -join ';'), 'Machine')
    }
}

# The builder user is an administrator, so a read-only grant does nothing; an inherited deny of write, append and delete
# stops an accidental write from a routed command. It is not a security boundary: the user can remove it, as a reinstall
# does. Specific rights only: icacls's W and D also carry SYNCHRONIZE, which a launch, a folder listing and a subfolder
# read need on the gate's restricted token, and a denied DELETE on an exe stops it launching. So DELETE alone (DE) is
# denied, on folders only; a file stays deletable by the user, but not writable or replaceable.
function Add-BuilderWriteDeny([string]$Dir) {
    foreach ($entry in "*${userSid}:(OI)(CI)(WD,AD,DC)", "*${userSid}:(CI)(DE)") {
        & icacls.exe $Dir /deny $entry | Out-Null
        if ($LASTEXITCODE) { throw "icacls $Dir /deny $entry exited $LASTEXITCODE" }
    }
}

function Remove-BuilderWriteDeny {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'unattended script')]
    param([string]$Dir)
    if (-not (Test-Path -LiteralPath $Dir)) { return }
    & icacls.exe $Dir /remove:d "*$userSid" | Out-Null
    if ($LASTEXITCODE) { throw "icacls $Dir /remove:d *$userSid exited $LASTEXITCODE" }
}

# Installs the browsers one Playwright release pins into the machine-wide folder every user's process finds through
# PLAYWRIGHT_BROWSERS_PATH, unless its dry run finds them all there already. $Playwright is the command that runs that
# release's CLI: npx for an npm pin, uv tool run for a Python pin, since the two version lines do not always match.
function Install-PlaywrightBrowser([string[]]$Playwright, [string[]]$Browsers) {
    Sync-SessionPath
    Remove-BuilderWriteDeny $playwrightDir
    New-Item -ItemType Directory -Force $playwrightDir | Out-Null
    $env:PLAYWRIGHT_BROWSERS_PATH = $playwrightDir
    [Environment]::SetEnvironmentVariable('PLAYWRIGHT_BROWSERS_PATH', $playwrightDir, 'Machine')
    $exe, $rest = $Playwright
    $cli = $Playwright -join ' '
    $dryRun = @(& $exe @rest install --dry-run @Browsers)
    if ($LASTEXITCODE) { throw "$cli install --dry-run exited $LASTEXITCODE" }
    $locations = @($dryRun | ForEach-Object { if ($_ -match '^\s*Install location:\s+(\S.*?)\s*$') { $Matches[1] } })
    if (-not $locations) { throw "$cli install --dry-run printed no install location: $($dryRun -join ' | ')" }
    if (@($locations | Where-Object { -not (Test-Path -LiteralPath $_) })) {
        & $exe @rest install @Browsers
        if ($LASTEXITCODE) { throw "$cli install $($Browsers -join ' ') exited $LASTEXITCODE" }
    }
    else {
        Write-InstallLog "$cli browsers found at $($locations -join ', '); install skipped"
    }
    Add-BuilderWriteDeny $playwrightDir
}

$godotRoot = 'C:\godot'
$playwrightDir = 'C:\ms-playwright'
Invoke-Step 'Git 2.56.0.2' {
    $f = Get-File 'https://github.com/git-for-windows/git/releases/download/v2.56.0.windows.2/Git-2.56.0.2-64-bit.exe'
    Invoke-Installer $f @('/VERYSILENT', '/NORESTART', '/NOCANCEL', '/SP-', '/SUPPRESSMSGBOXES')
}
Invoke-Step 'PowerShell 7.6.6' {
    $f = Get-File 'https://github.com/PowerShell/PowerShell/releases/download/v7.6.6/PowerShell-7.6.6-win-x64.msi'
    Invoke-Installer 'msiexec.exe' @('/i', "`"$f`"", '/qn', '/norestart', 'ADD_PATH=1', 'ENABLE_PSREMOTING=0')
}
# Downloads a .NET SDK installer, checks its SHA-512 before running it, and installs it quietly with no restart.
function Install-DotnetSdk([string]$Version, [string]$Sha512) {
    $name = "dotnet-sdk-$Version-win-x64.exe"
    $f = Get-File "https://builds.dotnet.microsoft.com/dotnet/Sdk/$Version/$name"
    $got = (Get-FileHash -Path $f -Algorithm SHA512).Hash
    if ($got -ne $Sha512) { throw "$name SHA-512 is $got, expected $Sha512" }
    Invoke-Installer $f @('/install', '/quiet', '/norestart')
}
# Installs a PowerShell Gallery module for every user, under PowerShell\Modules, once: its package is checked against
# $Sha256 before it is unpacked.
function Install-GalleryModule([string]$Name, [string]$Version, [string]$Sha256) {
    $module = Join-Path $env:ProgramFiles "PowerShell\Modules\$Name\$Version"
    if (Test-Path (Join-Path $module "$Name.psd1")) { Write-InstallLog "${Name}: $Version already installed"; return }
    # Expand-Archive takes only a file named .zip.
    $f = Join-Path $dl "$($Name.ToLowerInvariant()).$Version.zip"
    & curl.exe -sSfL -o $f "https://www.powershellgallery.com/api/v2/package/$Name/$Version"
    if ($LASTEXITCODE) { throw "curl.exe exited $LASTEXITCODE downloading $Name $Version" }
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $Sha256) { throw "$Name $Version SHA-256 is $got, expected $Sha256" }
    $tmp = Join-Path $dl "$($Name.ToLowerInvariant())-extract"
    if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force }
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    # The package's own records, which no installed module holds.
    foreach ($record in '_rels', 'package', '[Content_Types].xml', "$Name.nuspec") {
        Remove-Item -LiteralPath (Join-Path $tmp $record) -Recurse -Force
    }
    # Copied beside its place and renamed once whole, so an interrupted copy is never taken for an installed module.
    $partial = "$module.partial"
    foreach ($old in $partial, $module) { if (Test-Path $old) { Remove-Item $old -Recurse -Force } }
    New-Item -ItemType Directory -Force $partial | Out-Null
    Copy-Item (Join-Path $tmp '*') -Destination $partial -Recurse -Force
    Rename-Item $partial (Split-Path $module -Leaf)
    Remove-Item $tmp -Recurse -Force
}
# The hash is from Microsoft's releases.json of the 10.0 channel.
Invoke-Step '.NET SDK 10.0.405' {
    Install-DotnetSdk -Version '10.0.405' `
        -Sha512 'ec357d38b3fdc215d7742902d40253b4927384c765abe0e3e066d42e0641b7bd7aa05f0b76bf1e8887e7fcb2d8796abea447c87d245c7b801262f4a354af8be3'
}
# The hash is from Microsoft's releases.json of the 8.0 channel.
Invoke-Step '.NET SDK 8.0.428' {
    Install-DotnetSdk -Version '8.0.428' `
        -Sha512 '467d78366e61261813e1842da88bcee4fde520b851e290abda1dd2adb9b18f619a32f9bacbd129b79cd80444c13500cdcd57109f33cb35873cfa6a9dc7bdfb33'
}
# The hash is from Microsoft's releases.json of the 11.0 channel.
Invoke-Step '.NET SDK 11.0.101' {
    Install-DotnetSdk -Version '11.0.101' `
        -Sha512 'dae70914bccce3340ab9673307ea2088d930df9de7f8e79a0cadd53980951b1f379ec943429c71d48e20aae897f51b2bc1a74c9324df5d5e9441111e51899c14'
}
# UnrealBuildTool refuses to build an editor target without a .NET Framework SDK of 4.6 or later. The direct URL is where
# Microsoft's fwlink 2088517 redirects; Get-File names the download from the URL path. The installer is Authenticode-signed
# by Microsoft Corporation, and the hash pins the file.
$netFxSdkDir = 'C:\Program Files (x86)\Windows Kits\NETFXSDK\4.8'
Invoke-Step '.NET Framework 4.8 Developer Pack' {
    if (Test-Path -LiteralPath $netFxSdkDir) {
        Write-InstallLog ".NET Framework 4.8 SDK found at $netFxSdkDir; install skipped"
        return
    }
    $sha = 'B37882CDA5610B291B2A984E4C2270F67A448F79D6B1F78337736C95B35C5A7F'
    $f = Get-File 'https://download.microsoft.com/download/6/4/2/642ec242-448b-49a1-8371-5d9c202eaa46/NDP48-DevPack-ENU.exe'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "NDP48-DevPack-ENU.exe SHA-256 is $got, expected $sha" }
    Invoke-Installer $f @('/q', '/norestart')
    if (-not (Test-Path -LiteralPath $netFxSdkDir)) { throw "the Developer Pack installed but $netFxSdkDir does not exist" }
}
# dotnet picks the newest SDK where no global.json says otherwise, now 11; the workload targets SDK 10.0.405's band.
Invoke-Step '.NET workload wasm-tools' {
    $dir = Join-Path ([IO.Path]::GetTempPath()) "gate-wasm-tools-$([guid]::NewGuid().ToString('N').Substring(0, 8))"
    New-Item -ItemType Directory -Force $dir | Out-Null
    Push-Location $dir
    try {
        Set-Content -LiteralPath (Join-Path $dir 'global.json') -Value '{"sdk":{"version":"10.0.405","rollForward":"disable"}}'
        & 'C:\Program Files\dotnet\dotnet.exe' workload install wasm-tools
    }
    finally {
        Pop-Location
        Remove-Item -LiteralPath $dir -Recurse -Force
    }
    if ($LASTEXITCODE) { throw "dotnet workload install wasm-tools exited $LASTEXITCODE" }
}
Invoke-Step 'Node.js 24.20.0' {
    $f = Get-File 'https://nodejs.org/dist/v24.20.0/node-v24.20.0-x64.msi'
    Invoke-Installer 'msiexec.exe' @('/i', "`"$f`"", '/qn', '/norestart')
}
Invoke-Step 'uv 0.12.18 and prek 0.5.0' {
    foreach ($url in 'https://github.com/astral-sh/uv/releases/download/0.12.18/uv-x86_64-pc-windows-msvc.zip',
        'https://github.com/j178/prek/releases/download/v0.5.0/prek-x86_64-pc-windows-msvc.zip') {
        Expand-Archive -Path (Get-File $url) -DestinationPath $tools -Force
    }
    Get-ChildItem $tools -Recurse -Filter *.exe | Where-Object DirectoryName -ne $tools | Move-Item -Destination $tools -Force
    Add-MachinePath $tools
}
# Without a real python on the machine PATH, `python` and `python3` find the Microsoft Store alias stubs in the user's
# WindowsApps, which the machine PATH comes before. The installer makes no python3.exe, so a copy of python.exe is it.
Invoke-Step 'Python 3.14.7' {
    $f = Get-File 'https://www.python.org/ftp/python/3.14.7/python-3.14.7-amd64.exe'
    Invoke-Installer $f @('/quiet', 'InstallAllUsers=1', 'PrependPath=1', 'Include_test=0')
    $dir = Join-Path $env:ProgramFiles 'Python314'
    Copy-Item -Path (Join-Path $dir 'python.exe') -Destination (Join-Path $dir 'python3.exe') -Force
}
# An Unreal 5.8 cook refused the builder's redistributable 14.44.35211 as outdated, and Build Tools installs whatever its
# release carries. Microsoft's aka.ms/vc14 link always serves the latest supported 14.x x64 redistributable. A cached download of
# the same name could be older, so it goes before the fetch. Exit 1638 means a newer one is already installed, which
# satisfies the floor.
$vcRedistFloor = [version]'14.51.36247'
Invoke-Step 'Visual C++ Redistributable 14.51' {
    $have = Get-VCRedistVersion
    if ($null -ne $have -and $have -ge $vcRedistFloor) {
        Write-InstallLog "Visual C++ redistributable $have found; install skipped"
        return
    }
    $cached = Join-Path $dl 'vc_redist.x64.exe'
    if (Test-Path -LiteralPath $cached) { Remove-Item -LiteralPath $cached -Force }
    $f = Get-File 'https://aka.ms/vc14/vc_redist.x64.exe'
    try { Invoke-Installer $f @('/install', '/quiet', '/norestart') }
    catch {
        if ($_.Exception.Message -notmatch 'exited 1638$') { throw }
        Write-InstallLog 'Visual C++ redistributable: the installer reports a newer one already installed'
    }
    $after = Get-VCRedistVersion
    if ($null -eq $after -or $after -lt $vcRedistFloor) {
        $shown = if ($null -eq $after) { 'missing' } else { $after }
        throw "Visual C++ redistributable is $shown after the install; need $vcRedistFloor or later"
    }
}
Invoke-Step 'Visual Studio Build Tools 2022 (C++)' {
    $installed = Get-VCToolsInstanceProperty 'installationPath'
    if ($installed) {
        Write-InstallLog "Visual Studio Build Tools with VCTools found at $installed; install skipped"
        return
    }
    $f = Get-File 'https://aka.ms/vs/17/release/vs_BuildTools.exe'
    Invoke-Installer $f @('--quiet', '--wait', '--norestart', '--nocache', '--add', 'Microsoft.VisualStudio.Workload.VCTools', '--includeRecommended')
}
Invoke-Step 'Rust (stable, 1.98.1, 1.96.1, 1.89.0)' {
    $f = Get-File 'https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe'
    Invoke-Installer $f @('-y', '--default-toolchain', 'stable', '--profile', 'minimal', '-c', 'clippy', '-c', 'rustfmt')
    $rustup = Join-Path $env:USERPROFILE '.cargo\bin\rustup.exe'
    foreach ($tc in 'stable', '1.98.1', '1.96.1', '1.89.0') {
        # A self-update between two calls replaces rustup.exe under the next one, which then fails.
        & $rustup toolchain install $tc --no-self-update --profile minimal -c clippy -c rustfmt
        if ($LASTEXITCODE) { throw "rustup toolchain install $tc exited $LASTEXITCODE" }
    }
    & $rustup target add x86_64-unknown-linux-gnu
    if ($LASTEXITCODE) { throw "rustup target add exited $LASTEXITCODE" }
}
Invoke-Step 'cargo-nextest 0.9.148' {
    $f = Get-File 'https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.148/cargo-nextest-0.9.148-x86_64-pc-windows-msvc.zip'
    Expand-Archive -Path $f -DestinationPath (Join-Path $env:USERPROFILE '.cargo\bin') -Force
}
Invoke-Step 'just 1.58.0' {
    $f = Get-File 'https://github.com/casey/just/releases/download/1.58.0/just-1.58.0-x86_64-pc-windows-msvc.zip'
    $tmp = Join-Path $dl 'just-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    Copy-Item (Join-Path $tmp 'just.exe') -Destination (Join-Path $env:USERPROFILE '.cargo\bin') -Force
    Remove-Item $tmp -Recurse -Force
}
# A routed command runs under the box's restricted token, with which WSL works only when its non-elevated namespace was
# first made from the builder user's console session: a VM an elevated (ssh) caller started first makes the box's
# wsl.exe time out with Wsl/Service/0x8007274c, and a VM the box cold-starts has no drvfs mounts. This task holds a
# console-session WSL open from the user's logon on, so it has to start before any elevated wsl.exe call that starts
# the VM, and the console needs the user logged on (autologon). The VM then never idles out.
$wslKeepaliveTask = 'gate-wsl-keepalive'
function Start-WslKeepaliveTask {
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\wsl.exe" -Argument '-d Ubuntu -u root -- sleep infinity'
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $User
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -DontStopOnIdleEnd `
        -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $wslKeepaliveTask -Action $action -Trigger $trigger -Principal $principal `
        -Settings $settings -Force | Out-Null
    Start-ScheduledTask -TaskName $wslKeepaliveTask
    Start-Sleep -Seconds 3
    $task = Get-ScheduledTask -TaskName $wslKeepaliveTask
    if ($task.State -ne 'Running') {
        $result = ($task | Get-ScheduledTaskInfo).LastTaskResult
        throw ("task $wslKeepaliveTask is $($task.State) after Start-ScheduledTask (last result $result): it runs in $User's " +
            "console session, so log $User on at the console (autologon), then rerun -Only WSL")
    }
    Write-InstallLog "task $wslKeepaliveTask running: wsl.exe -d Ubuntu -u root -- sleep infinity as $User (Interactive, Limited)"
    # --list --running does not start the VM, so it can wait for the task's distro before any elevated call starts it.
    # It exits non-zero while no distro runs, so its exit code is no answer here.
    $deadline = (Get-Date).AddSeconds(120)
    while (@(& wsl.exe --list --running --quiet | ForEach-Object { $_.Trim() }) -notcontains 'Ubuntu') {
        if ((Get-Date) -gt $deadline) {
            throw "task $wslKeepaliveTask is running but Ubuntu was not listed by wsl.exe --list --running within 120 s"
        }
        Start-Sleep -Seconds 2
    }
    Write-InstallLog "Ubuntu running under task $wslKeepaliveTask"
}
# An existing Ubuntu is left alone, so a rerun only refreshes its packages; this step never reboots or shuts WSL down.
# wsl.exe --version, --list and --install --no-launch do not start the VM; the keep-alive task does, before the bash call.
Invoke-Step 'WSL Ubuntu (Linux build deps, Rust 1.96.1)' {
    $env:WSL_UTF8 = '1'
    $missing = 'wsl.exe is not installed; the box''s provisioning installs the WSL platform, then the box must reboot'
    if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) { throw $missing }
    & wsl.exe --version
    if ($LASTEXITCODE) { throw $missing }
    $distros = @(& wsl.exe --list --quiet | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($distros -notcontains 'Ubuntu') {
        & wsl.exe --install Ubuntu --no-launch
        if ($LASTEXITCODE) { throw "wsl.exe --install Ubuntu --no-launch exited $LASTEXITCODE" }
    }
    Start-WslKeepaliveTask
    $setup = Join-Path $PSScriptRoot 'wsl-setup.sh'
    if (-not (Test-Path -LiteralPath $setup)) { throw "$setup is missing; copy it to the builder beside install-toolchains.ps1" }
    $full = [IO.Path]::GetFullPath($setup)
    $unix = '/mnt/' + $full.Substring(0, 1).ToLowerInvariant() + ($full.Substring(2) -replace '\\', '/')
    & wsl.exe -d Ubuntu -u root -e bash $unix
    if ($LASTEXITCODE) { throw "wsl.exe -d Ubuntu -u root -e bash $unix exited $LASTEXITCODE" }
}
# The spellings of the key build in a cargo config.toml: bare, basic-quoted or literal-quoted.
$cargoBuildKey = '(?:build|"build"|''build'')'
# The spellings of the key $Key in a cargo config.toml, as $cargoBuildKey spells build.
function Get-CargoKeyPattern([string]$Key) {
    $k = [regex]::Escape($Key)
    return "(?:$k|`"$k`"|'$k')"
}
# Records a line of the build table: the table ends after it, and it is the line of key $At.Name when it matches $Pattern.
function Add-CargoBuildLine([hashtable]$At, [int]$Index, [string]$Line, [string]$Pattern) {
    $At.End = $Index + 1
    if ($Line -notmatch $Pattern) { return }
    if ($At.Key -ge 0) { throw "cargo config.toml sets build.$($At.Name) twice; line $($Index + 1): $Line" }
    $At.Key = $Index
}
# Records a [table] header named $Name in $At, when it is the build table.
function Add-CargoConfigSection([hashtable]$At, [int]$Index, [string]$Name) {
    if ($Name -eq 'build') { $At.Table = $true; $At.End = $Index + 1 }
}
# Reads one line of a cargo config.toml into $At under section $Section, and returns the section the line opens, or
# $Section when it opens none. Throws on a build key the merge does not rewrite, naming the line.
function Add-CargoConfigLine([hashtable]$At, [int]$Index, [string]$Line, [string]$Section) {
    if ($Line -match '^\s*\[\s*([^\]]*?)\s*\]') {
        $name = $Matches[1].Trim('"', "'")
        Add-CargoConfigSection -At $At -Index $Index -Name $name
        return $name
    }
    if ($Section -eq '' -and $Line -match "^\s*$cargoBuildKey\s*=") {
        throw "cargo config.toml line $($Index + 1) sets build as an inline table, which this step does not rewrite: $Line"
    }
    if ($Section -eq '' -and $Line -match "^\s*$cargoBuildKey\s*\.") {
        $At.Dotted = $true
        Add-CargoBuildLine $At $Index $Line "^\s*$cargoBuildKey\s*\.\s*$($At.Pattern)\s*="
        return $Section
    }
    if ($Section -eq 'build' -and $Line -match '^\s*[^#\s]') {
        Add-CargoBuildLine $At $Index $Line "^\s*$($At.Pattern)\s*="
    }
    return $Section
}
# Finds the build table of a cargo config.toml's lines, as a [build] table or as top-level build.<key> dotted keys: the
# index of its $Key line, the index after its last key line (comments and blanks before the next table stay outside
# it), and which form it has. Throws on a form the merge does not rewrite, naming the line.
function Find-CargoBuildKey([string[]]$Lines, [string]$Key) {
    $at = @{ Name = $Key; Pattern = (Get-CargoKeyPattern $Key); Key = -1; End = -1; Table = $false; Dotted = $false }
    $section = ''
    for ($i = 0; $i -lt $Lines.Count; $i++) {
        $section = Add-CargoConfigLine -At $at -Index $i -Line $Lines[$i] -Section $section
    }
    if ($at.Table -and $at.Dotted) { throw 'cargo config.toml has both a [build] table and top-level build.<key> keys' }
    return $at
}
# Returns the lines of a cargo config.toml with build.$Key set to the TOML value $Value, every other line kept: an
# existing $Key line is replaced, else the key goes after the build table's last key, else a [build] table is appended.
function Merge-CargoBuildKey([string[]]$Lines, [string]$Key, [string]$Value) {
    $at = Find-CargoBuildKey $Lines $Key
    $entry = if ($at.Dotted) { "build.$Key = $Value" } else { "$Key = $Value" }
    $merged = New-Object System.Collections.Generic.List[string]
    $merged.AddRange($Lines)
    if ($at.Key -ge 0) { $merged[$at.Key] = $entry }
    elseif ($at.End -ge 0) { $merged.Insert($at.End, $entry) }
    else {
        if ($merged.Count) { $merged.Add('') }
        $merged.AddRange([string[]]@('[build]', $entry))
    }
    return , $merged.ToArray()
}
# Returns the lines of a cargo config.toml with build.rustc-wrapper set to $Wrapper and build.incremental to false, by
# Merge-CargoBuildKey's rules. Routed cargo runs build without incremental compilation: build.incremental overrides
# every profile's incremental setting, and a run's CARGO_INCREMENTAL still overrides it.
function Merge-CargoBuildConfig([string[]]$Lines, [string]$Wrapper) {
    $withWrapper = Merge-CargoBuildKey $Lines 'rustc-wrapper' "'$Wrapper'"
    return , (Merge-CargoBuildKey $withWrapper 'incremental' 'false')
}
# Rust builds share compiled dependencies across the gate's fresh work folders through sccache's disk cache, in the
# -SccacheDir folder.
# The sccache server runs in a task of its own, so no gate run's job owns it: a client in a routed run would otherwise start
# the server inside that run's job, and the job's end would kill it under every concurrent run using it.
$sccacheTaskPath = '\build-box\'
$sccacheTaskName = 'sccache-server'
$pruneTaskName = 'gate-prune-work'
$windowsUpdateTaskName = 'gate-windows-update'
$virtualDisplayTaskName = 'gate-virtual-display'
$displayModeTaskName = 'gate-display-mode'
$virtualDisplayScript = 'C:\Program Files\gate-maintenance\virtual-display.ps1'
$windowsPowerShell = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
$sccacheServerScript = Join-Path $scriptFiles 'sccache-server.ps1'
$sccacheUserVariables = [ordered]@{
    'SCCACHE_IGNORE_SERVER_IO_ERROR' = '1'
    'SCCACHE_CLIENT_SIDE' = '1'
    'SCCACHE_BASEDIRS_GIT_ROOT' = 'true'
    'SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS' = 'CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH'
}
function Get-SccacheServerTask { return Get-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $sccacheTaskName -ErrorAction SilentlyContinue }
function Get-SccacheProcess([string]$Exe) { return @(Get-Process sccache -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $Exe }) }
# The most one-second polls a server is given to start or to end: a hang guard, not an expected time. On a busy machine a
# server that starts normally can take half a minute to appear.
$sccacheServerPolls = 300
# The processes of $Exe that listen on sccache's default server port.
function Get-SccacheListener([string]$Exe) {
    $owners = @(Get-NetTCPConnection -LocalPort 4226 -State Listen -ErrorAction SilentlyContinue | ForEach-Object { $_.OwningProcess })
    return @(Get-SccacheProcess $Exe | Where-Object { $owners -contains $_.Id })
}
# The bytes the server's log holds, 0 when there is none.
function Get-SccacheLogLength([string]$Log) { if (Test-Path -LiteralPath $Log) { return (Get-Item -LiteralPath $Log).Length } return 0 }
# Waits until a server of $Exe listens and returns its pids. Throws when the task leaves Running after it was seen there,
# when the wrapper logs a server's exit ($Log past $LogLength), and when no server listens by the last poll.
function Wait-SccacheServer([string]$Exe, [string]$Log, [long]$LogLength) {
    $ran = $false
    for ($poll = 1; $poll -le $sccacheServerPolls; $poll++) {
        $ids = @(Get-SccacheListener $Exe | ForEach-Object { $_.Id })
        if ($ids) { return $ids }
        $task = Get-SccacheServerTask
        if ($task.State -eq 'Running') { $ran = $true }
        elseif ($ran) { throw "task $sccacheTaskPath$sccacheTaskName went from Running to $($task.State) before its server listened; see $Log" }
        if ((Get-SccacheLogLength $Log) -gt $LogLength) { throw "the sccache server exited before it listened; see $Log" }
        Start-Sleep -Seconds 1
    }
    throw "hung: no $Exe server listened within $sccacheServerPolls polls of starting task $sccacheTaskPath$sccacheTaskName; see $Log"
}
# Stops the server task and every server of $Exe, so the exe can be replaced and the task's server can take the port.
function Stop-SccacheServer([string]$Exe) {
    if (Get-SccacheServerTask) { Stop-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $sccacheTaskName }
    if (-not (Test-Path $Exe)) { return }
    # It exits non-zero when no server runs; cmd keeps its stderr out of this session's error stream.
    & cmd.exe /c "`"$Exe`" --stop-server >nul 2>&1"
    for ($poll = 1; $poll -le $sccacheServerPolls -and (Get-SccacheProcess $Exe); $poll++) { Start-Sleep -Seconds 1 }
    $left = Get-SccacheProcess $Exe
    if ($left) { throw "sccache pid $(($left.Id) -join ',') still running $sccacheServerPolls polls after --stop-server; end it and rerun -Only sccache" }
}
# Registers and starts the task that keeps sccache's server running in the foreground for as long as the box is up.
function Start-SccacheServerTask([string]$Exe, [string]$Log) {
    # "SCCACHE_IDLE_TIMEOUT how long the local daemon process waits for more client requests before exiting, in seconds. Set
    # to 0 to run sccache permanently" and "SCCACHE_NO_DAEMON set to 1 to disable putting the server to the background"
    # (docs/Configuration.md). The README's foreground form is "SCCACHE_START_SERVER=1 SCCACHE_NO_DAEMON=1 sccache";
    # "sccache --start-server" alone would background the server and end the task, which then no longer tracks it.
    # The loop restarts a server that exits, so a gate run's client finds one rather than starting its own in its job.
    $wrapper = @(
        '# Written by install-toolchains.ps1: runs the sccache server in the foreground, never idling out, restarting it when it exits.'
        "`$env:SCCACHE_IDLE_TIMEOUT = '0'"
        "`$env:SCCACHE_START_SERVER = '1'"
        "`$env:SCCACHE_NO_DAEMON = '1'"
        "`$env:SCCACHE_CLIENT_SIDE = '1'"
        'while ($true) {'
        "    & '$Exe'"
        "    Add-Content -LiteralPath '$Log' -Value ('{0:s} sccache server exited {1}; restarting in 2 s' -f (Get-Date), `$LASTEXITCODE)"
        '    Start-Sleep -Seconds 2'
        '}'
    ) -join "`n"
    [IO.File]::WriteAllText($sccacheServerScript, $wrapper + "`n", (New-Object Text.UTF8Encoding $false))
    $arguments = "-NoProfile -ExecutionPolicy Bypass -File $sccacheServerScript"
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument $arguments
    # S4U runs the task as the builder user whether or not it is logged on, with no stored password; it reaches local
    # resources only, which is all the server needs. The logon trigger restarts a server that died before a logon.
    $triggers = @((New-ScheduledTaskTrigger -AtStartup), (New-ScheduledTaskTrigger -AtLogOn -User $User))
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType S4U -RunLevel Limited
    # Task Scheduler's restart interval is at least a minute; it covers the wrapper itself dying.
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -DontStopOnIdleEnd -MultipleInstances IgnoreNew `
        -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1)
    Register-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $sccacheTaskName -Action $action -Trigger $triggers -Principal $principal `
        -Settings $settings -Force | Out-Null
    $logLength = Get-SccacheLogLength $Log
    Start-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $sccacheTaskName
    $ids = @(Wait-SccacheServer $Exe $Log $logLength) -join ','
    Write-InstallLog "task $sccacheTaskPath$sccacheTaskName running: $sccacheServerScript as $User (S4U, Limited); sccache pid $ids"
}
# Sets each variable of $sccacheUserVariables at $Target ('User' in the step) and reads it back.
function Set-SccacheUserVariable([string]$Target) {
    foreach ($name in $sccacheUserVariables.Keys) {
        $want = $sccacheUserVariables[$name]
        [Environment]::SetEnvironmentVariable($name, $want, $Target)
        $value = [Environment]::GetEnvironmentVariable($name, $Target)
        if ($value -cne $want) { throw "$Target variable $name reads '$value' after setting it; expected $want" }
        Write-InstallLog "$($Target.ToLowerInvariant()) $name -> $want"
    }
}
Invoke-Step 'sccache 0.23.0' {
    # The task runs as the builder user, who cannot write C:\build-box, so its log sits in that user's own profile; -User
    # is the running account, so this LOCALAPPDATA is its. Set here, an unset LOCALAPPDATA fails only this step, and
    # first, so a refused path fails before the server is stopped or cargo is pointed at sccache.
    $sccacheServerLog = Join-Path $env:LOCALAPPDATA 'build-box\sccache-server.log'
    if ($sccacheServerLog -match "['\[\]\u2018-\u201B]") {
        $problem = 'the path holds a quote or bracket, which the wrapper script cannot carry; set a plain LOCALAPPDATA'
        throw "sccache server log ${sccacheServerLog}: $problem"
    }
    $exe = Join-Path $tools 'sccache.exe'
    # A routed run whose client finds no server while this step runs starts one inside its own job: rerun only while
    # the gate is idle.
    Stop-SccacheServer $exe
    $have = if (Test-Path $exe) { (& $exe --version 2>&1) -join ' ' } else { '' }
    if ($have -eq 'sccache 0.23.0') {
        Write-InstallLog 'sccache 0.23.0 already installed'
    }
    else {
        # From https://github.com/mozilla/sccache/releases/download/v0.23.0/sccache-v0.23.0-x86_64-pc-windows-msvc.zip.sha256
        $sha = '7C206A459043CEDD80071427AB405001DB4DC839FEF9EB39989F24246D3D201E'
        $f = Get-File 'https://github.com/mozilla/sccache/releases/download/v0.23.0/sccache-v0.23.0-x86_64-pc-windows-msvc.zip'
        $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
        if ($got -ne $sha) { throw "sccache-v0.23.0-x86_64-pc-windows-msvc.zip SHA-256 is $got, expected $sha" }
        $tmp = Join-Path $dl 'sccache-extract'
        Expand-Archive -Path $f -DestinationPath $tmp -Force
        $found = Get-ChildItem $tmp -Recurse -Filter sccache.exe | Select-Object -First 1
        if (-not $found) { throw "sccache.exe is not in $f" }
        Copy-Item $found.FullName -Destination $exe -Force
        Remove-Item $tmp -Recurse -Force
    }
    $cargoConfig = Join-Path $env:USERPROFILE '.cargo\config.toml'
    [string[]]$lines = @()
    if (Test-Path -LiteralPath $cargoConfig) { $lines = [IO.File]::ReadAllLines($cargoConfig) }
    $merged = Merge-CargoBuildConfig $lines $exe
    New-Item -ItemType Directory -Force (Split-Path $cargoConfig) | Out-Null
    [IO.File]::WriteAllText($cargoConfig, (($merged -join "`n") + "`n"), (New-Object Text.UTF8Encoding $false))
    Write-InstallLog "$cargoConfig [build] rustc-wrapper -> $exe, incremental = false"
    New-Item -ItemType Directory -Force $sccacheDir | Out-Null
    # sccache reads %APPDATA%\Mozilla\sccache\config\config on Windows when SCCACHE_CONF is unset
    # (https://github.com/mozilla/sccache/blob/v0.23.0/docs/Configuration.md). The cap is -SccacheCapBytes; its default
    # is about a quarter of the cache drive's free space when it was set.
    $sccacheConfig = Join-Path $env:APPDATA 'Mozilla\sccache\config\config'
    New-Item -ItemType Directory -Force (Split-Path $sccacheConfig) | Out-Null
    $toml = "[cache.disk]`ndir = '$sccacheDir'`nsize = $SccacheCapBytes`n"
    [IO.File]::WriteAllText($sccacheConfig, $toml, (New-Object Text.UTF8Encoding $false))
    Write-InstallLog "$sccacheConfig -> dir $sccacheDir, size $SccacheCapBytes bytes"
    # "By default, sccache will fail your build if it fails to successfully communicate with its associated server. To have
    # sccache instead gracefully failover to the local compiler without stopping, set the environment variable
    # SCCACHE_IGNORE_SERVER_IO_ERROR=1." (https://github.com/mozilla/sccache/blob/v0.23.0/README.md)
    # "SCCACHE_CLIENT_SIDE set to 1 to run the compile in the client process and use the daemon only as a gateway to the
    # cache storage" (docs/Configuration.md): rustc and a repo's proc macros then run inside the gate run's job and token.
    # "SCCACHE_BASEDIRS_GIT_ROOT set to true, on or 1 to also strip the root of the git working tree each compile belongs
    # to" (docs/Configuration.md): a crate built in one work folder is then a hit in another. SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS
    # keeps a crate that reads its own folder with env!("CARGO_MANIFEST_DIR") cached per checkout, so that path is never
    # another checkout's. Other paths a crate bakes in can be (docs/Rust.md; docs/routing-a-repo.md, "Compiler cache").
    Set-SccacheUserVariable 'User'
    New-Item -ItemType Directory -Force (Split-Path -Parent $sccacheServerLog) | Out-Null
    Start-SccacheServerTask -Exe $exe -Log $sccacheServerLog
}
# just runs recipe lines through sh, and recipes call bash, wc and tr. The user Path reaches new ssh sessions without an
# sshd restart, which a machine Path change needs; appended last, so the System32 names still win.
Invoke-Step 'Git usr\bin on the builder user Path' {
    $dir = 'C:\Program Files\Git\usr\bin'
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $dir) { [Environment]::SetEnvironmentVariable('Path', "$userPath;$dir", 'User') }
}
Invoke-Step 'Bun 1.4.2' {
    # From https://github.com/oven-sh/bun/releases/download/bun-v1.4.2/SHASUMS256.txt
    $sha = 'CE4C17497B2F29712A99D3D53F028DE28CD42E3BACB8589599E7F000E49B6405'
    $f = Get-File 'https://github.com/oven-sh/bun/releases/download/bun-v1.4.2/bun-windows-x64.zip'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "bun-windows-x64.zip SHA-256 is $got, expected $sha" }
    $tmp = Join-Path $dl 'bun-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    $exe = Get-ChildItem $tmp -Recurse -Filter bun.exe | Select-Object -First 1
    Copy-Item $exe.FullName -Destination (Join-Path $tools 'bun.exe') -Force
    Copy-Item $exe.FullName -Destination (Join-Path $tools 'bunx.exe') -Force
    Remove-Item $tmp -Recurse -Force
}
# The gate runs a repo's pinned Godot from GATE_GODOT_ROOT\<x.y.z>\Godot_console.exe, one folder per version, and refuses
# a root, version folder or exe that is a reparse point. The console exe starts its sibling Godot.exe by name.
function Install-Godot {
    param(
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$Release,
        [Parameter(Mandatory = $true)][string]$Sha512
    )
    $zip = "Godot_v${Release}_mono_win64.zip"
    $f = Get-File "https://github.com/godotengine/godot-builds/releases/download/$Release/$zip"
    $got = (Get-FileHash -Path $f -Algorithm SHA512).Hash
    if ($got -ne $Sha512) { throw "$zip SHA-512 is $got, expected $Sha512" }
    $tmp = Join-Path $dl "godot-extract-$Version"
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    $src = Get-ChildItem $tmp -Directory | Select-Object -First 1
    $versionDir = Join-Path $godotRoot $Version
    Remove-BuilderWriteDeny $godotRoot
    New-Item -ItemType Directory -Force $versionDir | Out-Null
    Copy-Item -Path (Join-Path $src.FullName '*') -Destination $versionDir -Recurse -Force -Exclude 'Godot_v*.exe'
    $exes = Get-ChildItem $src.FullName -Filter 'Godot_v*.exe'
    Copy-Item -Path ($exes | Where-Object Name -Like '*_console.exe').FullName -Destination (Join-Path $versionDir 'Godot_console.exe') -Force
    Copy-Item -Path ($exes | Where-Object Name -NotLike '*_console.exe').FullName -Destination (Join-Path $versionDir 'Godot.exe') -Force
    # The earlier layout put one install flat in the root; only the names it wrote there are deleted.
    $flat = @(Get-ChildItem $src.FullName | Where-Object Name -NotLike 'Godot_v*.exe' | ForEach-Object Name) + @('Godot.exe', 'Godot_console.exe')
    foreach ($name in $flat) {
        $path = Join-Path $godotRoot $name
        if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Recurse -Force }
    }
    Remove-Item $tmp -Recurse -Force
    Remove-MachinePath 'C:\Godot'
    $env:GATE_GODOT_ROOT = $godotRoot
    [Environment]::SetEnvironmentVariable('GATE_GODOT_ROOT', $godotRoot, 'Machine')
    foreach ($item in $godotRoot, $versionDir, (Join-Path $versionDir 'Godot_console.exe')) {
        if ((Get-Item -LiteralPath $item -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "$item is a reparse point; the gate refuses a Godot install that is one"
        }
    }
    Add-BuilderWriteDeny $godotRoot
}

# Where the builder user's Godot looks for the export templates of $Release: 4.8-stable's folder is 4.8.stable.mono.
function Get-GodotTemplateDir([string]$Release) {
    return Join-Path $env:APPDATA "Godot\export_templates\$($Release.Replace('-', '.')).mono"
}

# Whether $Dir holds every archive entry of $Entries as a file of the entry's size.
function Test-GodotTemplateSet([string]$Dir, [object[]]$Entries) {
    foreach ($entry in $Entries) {
        $path = Join-Path $Dir $entry.Name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
        if ((Get-Item -LiteralPath $path -Force).Length -ne $entry.Length) { return $false }
    }
    return $true
}

# Throws when one of $Paths exists and is a reparse point: a recursive delete or an ACL change could follow the link.
function Assert-GodotTemplateNotLink([string[]]$Paths) {
    foreach ($item in $Paths) {
        if (-not (Test-Path -LiteralPath $item)) { continue }
        if ((Get-Item -LiteralPath $item -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "$item is a reparse point; the export templates are installed only in a real folder"
        }
    }
}

# The entries of the open template archive $Zip that make up the Windows x86_64 set. One that is missing throws, named.
function Get-GodotTemplateEntry($Zip, [string]$ArchiveName) {
    foreach ($name in 'windows_debug_x86_64.exe', 'windows_debug_x86_64_console.exe', 'windows_release_x86_64.exe',
        'windows_release_x86_64_console.exe', 'icudt_godot.dat', 'version.txt') {
        $entry = $Zip.GetEntry("templates/$name")
        if (-not $entry) { throw "$ArchiveName lacks templates/$name" }
        $entry
    }
}

# Extracts $Entries into $Tmp, checks them there and renames the set to $Target, an earlier set renamed into $Tmp first, so
# $Target never holds part of a set.
function Expand-GodotTemplateSet([object[]]$Entries, [string]$Target, [string]$Tmp) {
    $new = Join-Path $Tmp 'new'
    New-Item -ItemType Directory -Force $new | Out-Null
    foreach ($entry in $Entries) {
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $new $entry.Name))
    }
    if (-not (Test-GodotTemplateSet $new $Entries)) { throw "the export templates did not extract whole into $new" }
    if (Test-Path -LiteralPath $Target) { Move-Item -LiteralPath $Target -Destination (Join-Path $Tmp 'old') }
    Move-Item -LiteralPath $new -Destination $Target
    Remove-Item -LiteralPath $Tmp -Recurse -Force
}

# Installs the Windows x86_64 export templates of one Godot release for the builder user, and no other platform's.
function Install-GodotExportTemplate {
    param(
        [Parameter(Mandatory = $true)][string]$Release,
        [Parameter(Mandatory = $true)][string]$Sha512
    )
    $tpz = "Godot_v${Release}_mono_export_templates.tpz"
    $f = Get-File "https://github.com/godotengine/godot-builds/releases/download/$Release/$tpz"
    $got = (Get-FileHash -Path $f -Algorithm SHA512).Hash
    if ($got -ne $Sha512) { throw "$tpz SHA-512 is $got, expected $Sha512" }
    $target = Get-GodotTemplateDir $Release
    $tmp = "$target.partial"
    Assert-GodotTemplateNotLink (Split-Path -Parent $target), $target, $tmp
    if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
    # Windows PowerShell's Expand-Archive refuses the .tpz extension, and only some entries of the archive are wanted.
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($f)
    try {
        $entries = @(Get-GodotTemplateEntry $zip $tpz)
        Remove-BuilderWriteDeny $target
        if (Test-GodotTemplateSet $target $entries) { Write-InstallLog "Godot export templates: already installed in $target" }
        else { Expand-GodotTemplateSet $entries $target $tmp }
    }
    finally { $zip.Dispose() }
    Add-BuilderWriteDeny $target
}
Invoke-Step 'Godot 4.7.2 mono' {
    # From https://github.com/godotengine/godot-builds/releases/download/4.7.2-stable/SHA512-SUMS.txt
    Install-Godot -Version '4.7.2' -Release '4.7.2-stable' `
        -Sha512 '79229FD112B0C9CBEAB82363A4EF7BE18EA70F1CAF86BF912789335B136FBE7E01DB0053A33461438C5DA1C680C17BBB10040BD09BEDC51221CD4423D0367757'
}
Invoke-Step 'Godot 4.8.0 mono' {
    # From https://github.com/godotengine/godot-builds/releases/download/4.8-stable/SHA512-SUMS.txt
    Install-Godot -Version '4.8.0' -Release '4.8-stable' `
        -Sha512 '949D5E8CB5C6E59D6C62BA925E41EB944500A11F5BF3F1959BFC6ADF7B416B61229814DE9A9AB6F834F40DB6324C7A7DD76C16BDD631A7829D1E128C234FCA79'
}
Invoke-Step 'Godot 4.7.2 export templates' {
    # From https://github.com/godotengine/godot-builds/releases/download/4.7.2-stable/SHA512-SUMS.txt
    Install-GodotExportTemplate -Release '4.7.2-stable' `
        -Sha512 'bb5c41d72370ed743660361f6228006f808ab04ca33abdc545d740b044f3fe057f32ae8cb7873a1bc86ddcd82ae683b9f6dfdfe4179852f2c0f1acde2ff6bd5a'
}
Invoke-Step 'Godot 4.8.0 export templates' {
    # From https://github.com/godotengine/godot-builds/releases/download/4.8-stable/SHA512-SUMS.txt
    Install-GodotExportTemplate -Release '4.8-stable' `
        -Sha512 '50110c0834c8a5bd183aba85842d6836798084f22f25874d8289f2a4605e2192b732aba35d9298deb46314765f36f8461526fa655f0660fc58495535b130992c'
}
# Godot falls back to its Dummy audio driver when no audio render endpoint is active, and the builder's sound cards have
# nothing plugged in, so a routed Godot run would hear nothing. VB-CABLE adds a virtual render endpoint that is active
# whatever is plugged in. VB-Audio publishes no checksum: this is the pack's SHA-256 as first fetched for this step.
Invoke-Step 'VB-CABLE 45 virtual audio output' {
    if (Get-CimInstance Win32_SoundDevice | Where-Object Name -Like 'VB-Audio*') { Write-InstallLog 'VB-CABLE: already installed'; return }
    $sha = 'B950E39F01AF1D04EA623C8F6D8EB9B6EA5C477C637295FABF20631C85116BFB'
    $f = Get-File 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "VBCABLE_Driver_Pack45.zip SHA-256 is $got, expected $sha" }
    $tmp = Join-Path $dl 'vbcable-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    # The setup has no documented exit codes and may wait on a dialog nobody sees, so the device decides, not its status.
    $setup = Start-Process -FilePath (Join-Path $tmp 'VBCABLE_Setup_x64.exe') -ArgumentList '-i', '-h' -PassThru
    if (-not $setup.WaitForExit(300000)) { $setup.Kill(); throw 'VBCABLE_Setup_x64.exe -i -h did not finish in 300 s' }
    Restart-Service AudioEndpointBuilder -Force
    Restart-Service Audiosrv -Force
    Remove-Item $tmp -Recurse -Force
    if (-not (Get-CimInstance Win32_SoundDevice | Where-Object Name -Like 'VB-Audio*')) {
        throw "VBCABLE_Setup_x64.exe exited $($setup.ExitCode) and no VB-Audio sound device is present"
    }
}
# Routed headless Blender jobs read the chosen blender.exe from a variable their `.gate/toolchain.toml` `[env]` names, which the
# box finds under GATE_BLENDER_ROOT; the builder keeps the PC's folder so a job that names the path still runs.
# download.blender.org answers scripted requests 403, so this comes from a mirror the Blender project lists, with the hash it
# publishes.
Invoke-Step 'Blender 5.3.1' {
    $sha = '7545C1E6E505297E8BA63D2CD6939DAEBA6C90C91946A8F6B7EF741E334B8005'
    $f = Get-File 'https://mirrors.ocf.berkeley.edu/blender/release/Blender5.3/blender-5.3.1-windows-x64.zip'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "blender-5.3.1-windows-x64.zip SHA-256 is $got, expected $sha" }
    $tmp = Join-Path $dl 'blender-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    $src = Get-ChildItem $tmp -Directory | Select-Object -First 1
    $blenderDir = 'C:\Program Files\Blender Foundation\Blender 5.3'
    New-Item -ItemType Directory -Force $blenderDir | Out-Null
    Copy-Item -Path (Join-Path $src.FullName '*') -Destination $blenderDir -Recurse -Force
    Remove-Item $tmp -Recurse -Force
    $blenderRoot = 'C:\Program Files\Blender Foundation'
    $env:GATE_BLENDER_ROOT = $blenderRoot
    [Environment]::SetEnvironmentVariable('GATE_BLENDER_ROOT', $blenderRoot, 'Machine')
    foreach ($item in $blenderRoot, $blenderDir, (Join-Path $blenderDir 'blender.exe')) {
        if ((Get-Item -LiteralPath $item -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "$item is a reparse point; the gate refuses a Blender install that is one"
        }
    }
}
Invoke-Step 'FFmpeg 9.0.2' {
    $sha = '759D0A9831C436A0EB331AD36F236C06CB04AAA0005DA46571F0E9D3D9206F6B'
    $f = Get-File 'https://github.com/GyanD/codexffmpeg/releases/download/9.0.2/ffmpeg-9.0.2-full_build.zip'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "ffmpeg-9.0.2-full_build.zip SHA-256 is $got, expected $sha" }
    $tmp = Join-Path $dl 'ffmpeg-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    $src = Get-ChildItem $tmp -Directory | Select-Object -First 1
    foreach ($exe in 'ffmpeg.exe', 'ffprobe.exe') { Copy-Item (Join-Path $src.FullName "bin\$exe") -Destination $tools -Force }
    Remove-Item $tmp -Recurse -Force
}
# zstd lets an ad-hoc copy to the builder stream tar | zstd | ssh | zstd -d | tar; the gate's own transfers compress
# without it. Upstream publishes no checksum for the zip; this one matches the winget manifest Meta.Zstandard 1.5.7.
Invoke-Step 'zstd 1.5.7' {
    $sha = 'ACB4E8111511749DC7A3EBEDCA9B04190E37A17AFEB73F55D4425DBF0B90FAD9'
    $f = Get-File 'https://github.com/facebook/zstd/releases/download/v1.5.7/zstd-v1.5.7-win64.zip'
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "zstd-v1.5.7-win64.zip SHA-256 is $got, expected $sha" }
    $tmp = Join-Path $dl 'zstd-extract'
    Expand-Archive -Path $f -DestinationPath $tmp -Force
    $exe = Get-ChildItem $tmp -Recurse -Filter 'zstd.exe' | Select-Object -First 1
    if (-not $exe) { throw 'zstd-v1.5.7-win64.zip holds no zstd.exe' }
    Copy-Item $exe.FullName -Destination $tools -Force
    Remove-Item $tmp -Recurse -Force
}
# Shell scripts and hooks of routed repos call jq in Git Bash. The file name carries the version, so a later pin never
# meets this one's download; the hash is the digest GitHub publishes for the release asset.
Invoke-Step 'jq 1.8.2' {
    $sha = 'A6FC67FEDAF9128A3309A1E2EBB8B986AECCF70122EE46D2CB4849E423F0C627'
    $f = Join-Path $dl 'jq-1.8.2-windows-amd64.exe'
    & curl.exe -sSfL -o $f 'https://github.com/jqlang/jq/releases/download/jq-1.8.2/jq-windows-amd64.exe'
    if ($LASTEXITCODE) { throw "curl.exe exited $LASTEXITCODE downloading jq-windows-amd64.exe 1.8.2" }
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "jq-windows-amd64.exe 1.8.2 SHA-256 is $got, expected $sha" }
    Copy-Item $f -Destination (Join-Path $tools 'jq.exe') -Force
}
# rustling-tulip's rt.ps1 installer packages its release exes with makensis, which it looks for under the default
# install folder before PATH. Upstream publishes no checksum; this one matches the winget manifest NSIS.NSIS 3.13.
$makensis = Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'
Invoke-Step 'NSIS 3.13' {
    if ((Test-Path $makensis) -and ((& $makensis /VERSION) -eq 'v3.13')) { Write-InstallLog 'NSIS: v3.13 already installed'; return }
    $sha = 'DB9A1038BBC0E53FEF24F423FD609979BD578E942F1BE1198DB186D1C42652A3'
    # SourceForge answers Invoke-WebRequest with its HTML download page; curl.exe gets the installer itself.
    $f = Join-Path $dl 'nsis-3.13-setup.exe'
    & curl.exe -sSfL -o $f 'https://downloads.sourceforge.net/project/nsis/NSIS%203/3.13/nsis-3.13-setup.exe'
    if ($LASTEXITCODE) { throw "curl.exe exited $LASTEXITCODE downloading nsis-3.13-setup.exe" }
    $got = (Get-FileHash -Path $f -Algorithm SHA256).Hash
    if ($got -ne $sha) { throw "nsis-3.13-setup.exe SHA-256 is $got, expected $sha" }
    Invoke-Installer $f @('/S')
    if (-not (Test-Path $makensis)) { throw "nsis-3.13-setup.exe /S exited 0 and left no $makensis" }
}
Sync-SessionPath
Invoke-Step 'pnpm 12.5.1' {
    & npm.cmd install -g pnpm@12.5.1
    if ($LASTEXITCODE) { throw "npm install -g pnpm exited $LASTEXITCODE" }
}
# The routed repos' PowerShell hooks run Invoke-ScriptAnalyzer in pwsh, which finds its modules for every user below
# PowerShell\Modules. The hash is of the PowerShell Gallery's package, checked against the SHA-512 the gallery publishes.
Invoke-Step 'PSScriptAnalyzer 1.25.0' {
    Install-GalleryModule 'PSScriptAnalyzer' '1.25.0' '14E634C828EB98EFB9F40B2918BA90F139ED5ECCDF663A2A747736D996995D60'
}
# Routed repos' PowerShell tests run on Pester 5, and Windows itself ships only Pester 3.4.0, which cannot run them. The
# hash is of the PowerShell Gallery's package, checked against the SHA-512 the gallery publishes.
Invoke-Step 'Pester 5.9.2' {
    Install-GalleryModule 'Pester' '5.9.2' '98EC757703D92D1A487DBE0F3F76FE3492F2AB3081C095448EA3F93DB3DBF1BB'
}
# A routed repo pins @playwright/test 1.63.0.
Invoke-Step 'Playwright 1.63.0 browsers' { Install-PlaywrightBrowser @('npx.cmd', '-y', 'playwright@1.63.0') @('chromium', 'webkit') }
# A user tool gate push syncs from claude-config pins playwright 1.64.1.
Invoke-Step 'Playwright 1.64.1 browsers' { Install-PlaywrightBrowser @('npx.cmd', '-y', 'playwright@1.64.1') @('chromium') }
# dnd's pytest browser tests pin Python playwright 1.65.1, a release npm does not have, and launch headless Chromium.
Invoke-Step 'Playwright 1.65.1 browsers' {
    Install-PlaywrightBrowser @('uv', 'tool', 'run', '--from', 'playwright==1.65.1', 'playwright') @('chromium')
}
# zoa-reference-cli's pytest browser tests skip, never fail, without the Chromium of the Python playwright they pin; its
# branches pin 1.60.0 or 1.66.1.
Invoke-Step 'Playwright 1.60.0 browsers' {
    Install-PlaywrightBrowser @('uv', 'tool', 'run', '--from', 'playwright==1.60.0', 'playwright') @('chromium')
}
Invoke-Step 'Playwright 1.66.1 browsers' {
    Install-PlaywrightBrowser @('uv', 'tool', 'run', '--from', 'playwright==1.66.1', 'playwright') @('chromium')
}

$gitSystemConfig = [ordered]@{ 'core.autocrlf' = 'false'; 'core.longpaths' = 'true'; 'gc.pruneExpire' = 'never' }
$gateWorkSafeDir = ($GateRoot.TrimEnd('\') -replace '\\', '/') + '/work/*'
Invoke-Step 'Git system config for gate runs' {
    foreach ($key in $gitSystemConfig.Keys) {
        & git config --system $key $gitSystemConfig[$key]
        if ($LASTEXITCODE) { throw "git config --system $key exited $LASTEXITCODE" }
    }
    # The gate's work folders are owned by Administrators (the gate runs elevated) while git runs as the builder user.
    if (@(& git config --system --get-all safe.directory) -notcontains $gateWorkSafeDir) {
        & git config --system --add safe.directory $gateWorkSafeDir
        if ($LASTEXITCODE) { throw "git config --system --add safe.directory exited $LASTEXITCODE" }
    }
}
Invoke-Step 'Smart App Control off' {
    # Smart App Control in evaluation mode asks the cloud for the reputation of every unsigned image the first time it is
    # mapped, whatever the Defender exclusions, so each freshly built exe in the work root waits on that query before its
    # first start. Evaluation mode never blocks anything; it ends in Off or, by Windows' own choice, On, which would refuse
    # every unsigned build output. Off leaves Defender's real-time, cloud and behaviour protection as they are.
    $ciPolicyKey = 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy'
    # A missing value read through Get-ItemProperty trips strict mode, so it is read with GetValue, $null when absent.
    $state = $null
    $policyKey = Get-Item -LiteralPath $ciPolicyKey -ErrorAction SilentlyContinue
    if ($policyKey) { $state = $policyKey.GetValue('VerifiedAndReputablePolicyState') }
    if ($null -eq $state) { Write-InstallLog 'Smart App Control: not present'; return }
    if ($state -eq 0) { Write-InstallLog 'Smart App Control: already off'; return }
    Write-InstallLog "Smart App Control: state $state (1 on, 2 evaluation); turning it off"
    Set-ItemProperty -LiteralPath $ciPolicyKey -Name VerifiedAndReputablePolicyState -Type DWord -Value 0
    & "$env:SystemRoot\System32\CiTool.exe" --refresh --json | Out-Null
    if ($LASTEXITCODE) { throw "CiTool --refresh exited $LASTEXITCODE" }
    $active = @((& "$env:SystemRoot\System32\CiTool.exe" --list-policies --json | ConvertFrom-Json).Policies |
            Where-Object { $_.IsEnforced -and $_.FriendlyName -like 'VerifiedAndReputableDesktop*' })
    if ($active) {
        $names = $active.FriendlyName -join ', '
        $retry = 'restart the drained builder and rerun -Only "Smart App Control"'
        throw "Smart App Control policies still enforced after CiTool --refresh: $names; $retry"
    }
    Write-InstallLog 'Smart App Control: off (VerifiedAndReputablePolicyState 0, policies refreshed)'
}
# An sh.exe killed in the first moments of its start leaves the builder's shared MSYS section locked for every later one,
# unless an MSYS process from before stays alive. Rerunning the step restarts the task, as a Git for Windows update needs.
$keeperTask = 'build-box-msys-keeper'
$keeperExe = 'C:\Program Files\Git\usr\bin\sleep.exe'
Invoke-Step "keeper: MSYS sleep task $keeperTask" {
    if (-not (Test-Path -LiteralPath $keeperExe)) { throw "$keeperExe does not exist; install Git for Windows first" }
    $action = New-ScheduledTaskAction -Execute $keeperExe -Argument 'infinity'
    $trigger = New-ScheduledTaskTrigger -AtStartup
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType S4U -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -DontStopOnIdleEnd
    Register-ScheduledTask -TaskName $keeperTask -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force |
        Out-Null
    Stop-ScheduledTask -TaskName $keeperTask
    for ($try = 1; $try -le 10 -and (Get-ScheduledTask -TaskName $keeperTask).State -eq 'Running'; $try++) { Start-Sleep -Seconds 1 }
    Start-ScheduledTask -TaskName $keeperTask
    Start-Sleep -Seconds 2
    $task = Get-ScheduledTask -TaskName $keeperTask
    if ($task.State -ne 'Running') {
        $result = ($task | Get-ScheduledTaskInfo).LastTaskResult
        throw "task $keeperTask is $($task.State) after Start-ScheduledTask (last result $result)"
    }
    Write-InstallLog "task $keeperTask running: $keeperExe infinity as $User (S4U, Limited)"
}
# Every MSYS program of one user in one session shares one section, and the keeper above lives in session 0. Desktop
# runs hand their commands to the console session, where several session-only runs may now start MSYS programs at once,
# so a second keeper holds that session's section open from the console logon on.
$consoleKeeperTask = 'build-box-msys-console-keeper'
Invoke-Step "keeper: MSYS console sleep task $consoleKeeperTask" {
    if (-not (Test-Path -LiteralPath $keeperExe)) { throw "$keeperExe does not exist; install Git for Windows first" }
    $action = New-ScheduledTaskAction -Execute $keeperExe -Argument 'infinity'
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $User
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) `
        -ExecutionTimeLimit ([TimeSpan]::Zero) -DontStopOnIdleEnd -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskName $consoleKeeperTask -Action $action -Trigger $trigger -Principal $principal `
        -Settings $settings -Force | Out-Null
    Stop-ScheduledTask -TaskName $consoleKeeperTask
    for ($try = 1; $try -le 10 -and (Get-ScheduledTask -TaskName $consoleKeeperTask).State -eq 'Running'; $try++) {
        Start-Sleep -Seconds 1
    }
    Start-ScheduledTask -TaskName $consoleKeeperTask
    Start-Sleep -Seconds 2
    $task = Get-ScheduledTask -TaskName $consoleKeeperTask
    if ($task.State -ne 'Running') {
        $result = ($task | Get-ScheduledTaskInfo).LastTaskResult
        throw ("task $consoleKeeperTask is $($task.State) after Start-ScheduledTask (last result $result): it runs in $User's " +
            "console session, so log $User on at the console (autologon), then rerun -Only ""keeper: MSYS console""")
    }
    Write-InstallLog "task $consoleKeeperTask running: $keeperExe infinity as $User (Interactive, Limited)"
}
# Throws unless $Path is a plain folder: New-Item -Force returns an existing junction or symbolic link, and icacls and
# Get-Acl would then act on its target.
function Assert-GateRootNotLink([string]$Path) {
    $attributes = (Get-Item -LiteralPath $Path -Force).Attributes
    if ($attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "gate work root ${Path}: it is a link (reparse point), not a folder; remove the link and rerun -Only ""Gate work root"""
    }
    if (-not ($attributes -band [IO.FileAttributes]::Directory)) {
        throw "gate work root ${Path}: it is a file, not a folder; remove it and rerun -Only ""Gate work root"""
    }
}
# One ACE of an SDDL, its text without parentheses as $Body: Normal is it with the SID aliases SY, BA, AU and BU written
# as SIDs, Fix the way to remove it when it does not belong.
function Get-GateRootAce([string]$Body, [string]$Retry) {
    $aliases = @{ SY = 'S-1-5-18'; BA = 'S-1-5-32-544'; AU = 'S-1-5-11'; BU = 'S-1-5-32-545' }
    $fields = $Body -split ';'
    $sid = if ($fields.Count -eq 6) { $fields[5] } else { '' }
    if ($aliases.ContainsKey($sid)) { $sid = $aliases[$sid] }
    $fix = if ($fields[1] -match 'ID') { "it is inherited; $Retry, whose icacls /inheritance:r drops it" }
    elseif ($fields[0] -eq 'D') { "remove it with icacls on the root, /remove:d *$sid, and $Retry" }
    else { "remove it with icacls on the root, /remove:g *$sid, and $Retry" }
    return [pscustomobject]@{ Normal = (@($fields[0..4]) + $sid) -join ';'; Fix = $fix }
}
# Throws when icacls's listing of the root shows a mandatory label.
function Assert-GateRootNoLabel([string[]]$IcaclsLines, [string]$Retry) {
    $label = @($IcaclsLines | Where-Object { $_ -like '*Mandatory Label\*' })
    if ($label.Count) {
        $shown = $label[0].Trim()
        throw "icacls shows a mandatory label on it, '$shown', which the root must not carry; clear the label (the ML ACE in its SACL) and $Retry"
    }
}
# The gate work root's security: Administrators as owner, a protected DACL of exactly SYSTEM, Administrators and the builder user $UserSid, each
# full control inherited by objects and containers, and no mandatory label. $Sddl is Get-Acl's SDDL for the root and
# $IcaclsLines icacls's listing of it, the only one of the two that shows a label. Throws naming what it found and the fix.
function Assert-GateRootSecurity([string]$Sddl, [string[]]$IcaclsLines, [string]$UserSid) {
    $retry = 'rerun -Only "Gate work root"'
    # An owner can always rewrite the DACL, so only Administrators may own the root.
    $owner = [regex]::Match($Sddl, '^O:(S-1(?:-\d+)+|[A-Z]{2})').Groups[1].Value
    if ($owner -notin 'BA', 'S-1-5-32-544') { throw "its owner is $owner, not Administrators; $retry" }
    $dacl =[regex]::Match($Sddl, 'D:(?<flags>[A-Z]*)(?<aces>(?:\([^()]*\))*)(?:S:|$)')
    if (-not $dacl.Success) { throw "its security descriptor $Sddl holds no DACL this check can read; $retry" }
    $flags = $dacl.Groups['flags'].Value
    if ($flags -notmatch 'P') {
        throw "its DACL is not protected (flags '$flags'), so it takes its parent's ACEs; $retry, whose icacls /inheritance:r protects it"
    }
    $wanted = @('A;OICI;FA;;;S-1-5-18', 'A;OICI;FA;;;S-1-5-32-544', "A;OICI;FA;;;$UserSid")
    $found = @()
    foreach ($match in [regex]::Matches($dacl.Groups['aces'].Value, '\(([^()]*)\)')) {
        $ace = Get-GateRootAce -Body $match.Groups[1].Value -Retry $retry
        if ($ace.Normal -notin $wanted) {
            throw "its DACL holds $($match.Value), which is not SYSTEM, Administrators or $UserSid full control; $($ace.Fix)"
        }
        $found += $ace.Normal
    }
    foreach ($ace in $wanted) {
        if ($ace -notin $found) { throw "its DACL lacks ($ace), full control for $($ace.Split(';')[-1]); $retry, whose icacls /grant:r adds it" }
    }
    Assert-GateRootNoLabel -IcaclsLines $IcaclsLines -Retry $retry
}
# Reads the root's security with Get-Acl and icacls and returns what Assert-GateRootSecurity finds wrong, or ''.
function Get-GateRootSecurityProblem([string]$Root, [string]$UserSid) {
    $sddl = (Get-Acl -LiteralPath $Root).Sddl
    $icaclsLines = @(& icacls.exe $Root /L)
    if ($LASTEXITCODE) { throw "icacls $Root exited $LASTEXITCODE reading its security" }
    try {
        Assert-GateRootSecurity -Sddl $sddl -IcaclsLines $icaclsLines -UserSid $UserSid
        return ''
    }
    catch {
        return $_.Exception.Message
    }
}
# The root's owner, DACL and label are set only when the check finds them wrong, so a rerun leaves a correct tree alone.
Invoke-Step "Gate work root $GateRoot" {
    $drive = Split-Path -Qualifier $GateRoot
    if (-not (Test-Path "$drive\")) { throw "drive $drive does not exist; the gate work root $GateRoot belongs on a Dev Drive" }
    New-Item -ItemType Directory -Force $GateRoot | Out-Null
    Assert-GateRootNotLink -Path $GateRoot
    $before = Get-GateRootSecurityProblem -Root $GateRoot -UserSid $userSid
    if (-not $before) {
        Write-InstallLog "gate work root ${GateRoot}: already protected"
        return
    }
    Write-InstallLog "gate work root ${GateRoot}: $before; setting its owner and DACL"
    # /L: icacls acts on a link itself, never its target, and the read-back below refuses a link swapped in meanwhile.
    Assert-GateRootNotLink -Path $GateRoot
    & icacls.exe $GateRoot /L /setowner '*S-1-5-32-544' /q | Out-Null
    if ($LASTEXITCODE) { throw "icacls $GateRoot /setowner exited $LASTEXITCODE" }
    # No /t: the root's children take the change by inheritance, and its protected children keep their own security.
    & icacls.exe $GateRoot /L /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' "*${userSid}:(OI)(CI)F" /q | Out-Null
    if ($LASTEXITCODE) { throw "icacls $GateRoot /inheritance:r /grant:r exited $LASTEXITCODE" }
    Assert-GateRootNotLink -Path $GateRoot
    $after = Get-GateRootSecurityProblem -Root $GateRoot -UserSid $userSid
    if ($after) { throw "gate work root ${GateRoot}: $after" }
    Write-InstallLog "gate work root ${GateRoot}: protected DACL SYSTEM, Administrators, $User full control; no label"
}
# Every 2 hours a task runs gate box prune on the work root and writes its lines to the Application event log. The whole
# command sits in the task's own action, which only an administrator can change, so no script file backs it. The task is
# not started here: gate.exe arrives with the gate push that follows this installer.
Invoke-Step 'Work-folder prune task' {
    $eventSource = 'gate-prune'
    Register-InstallEventSource $eventSource
    $gateExe = 'C:\Program Files\gate\bin\gate.exe'
    $drive = Split-Path -Qualifier $GateRoot
    # The closing event is Information on exit 0 and Warning on any other exit, or on none when gate.exe did not run.
    $closingCommand = "`$code = `$LASTEXITCODE; " +
        "`$free = [math]::Round([System.IO.DriveInfo]::new('$drive').AvailableFreeSpace / 1GB, 1); " +
        "`$type = if (`$code -eq 0) { [System.Diagnostics.EventLogEntryType]::Information } " +
        "else { [System.Diagnostics.EventLogEntryType]::Warning }; " +
        "`$shown = if (`$null -eq `$code) { '(no exit code)' } else { `$code }; " +
        "[System.Diagnostics.EventLog]::WriteEntry('$eventSource', 'gate box prune exited ' + `$shown + '; $drive free ' + `$free + ' GB', `$type, 1)"
    # Windows PowerShell auto-loads a module for a cmdlet from the user's module path, which the builder user (and so a
    # routed command) can write. Auto-loading is off and the events and free space come from .NET calls, so the task runs
    # no code from there. $GateRoot and $drive are refused above when they hold a quote, so single quotes keep them whole.
    $pruneCommand = "`$PSModuleAutoLoadingPreference = 'None'; " +
        "& '$gateExe' box prune --root '$GateRoot' 2>&1 | ForEach-Object { `$line = [string]`$_; if (`$line) { " +
        "[System.Diagnostics.EventLog]::WriteEntry('$eventSource', `$line, [System.Diagnostics.EventLogEntryType]::Information, 1) } }; " +
        $closingCommand
    $arguments = "-NoProfile -NonInteractive -Command `"$pruneCommand`""
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument $arguments
    # No -RepetitionDuration: the repetition runs indefinitely, which the read-back below confirms.
    $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).Date.AddMinutes(17) -RepetitionInterval (New-TimeSpan -Hours 2)
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType S4U -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Hours 2) -MultipleInstances IgnoreNew -StartWhenAvailable
    Register-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $pruneTaskName -Action $action -Trigger $trigger -Principal $principal `
        -Settings $settings -Force | Out-Null
    $repetition = @((Get-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $pruneTaskName).Triggers)[0].Repetition
    if ($repetition.Interval -ne 'PT2H' -or $repetition.Duration) {
        throw ("task $sccacheTaskPath$pruneTaskName reads back with repetition interval '$($repetition.Interval)' and duration " +
            "'$($repetition.Duration)', expected PT2H and none (indefinite)")
    }
    Write-InstallLog "task $sccacheTaskPath$pruneTaskName registered: every 2 h, gate box prune --root $GateRoot as $User (S4U, Limited)"
    if (-not (Test-Path -LiteralPath $gateExe)) {
        Write-InstallLog "task $sccacheTaskPath$pruneTaskName will fail until a gate push installs $gateExe"
    }
}

# The identity among an ACL's allow rules that may change or remove what it guards, or $null when only SYSTEM,
# Administrators and TrustedInstaller can. Only the bits that write, delete or change permissions count, never the read
# and execute ones a folder under Program Files inherits. An inherit-only rule grants nothing to the folder itself:
# Program Files' CREATOR OWNER rule is one, and it stays out.
function Get-WriteGrantProblem([System.Security.AccessControl.FileSystemSecurity]$Acl) {
    $allowed = @(
        'S-1-5-18'
        'S-1-5-32-544'
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
    )
    # WriteData, AppendData, WriteExtendedAttributes, DeleteSubdirectoriesAndFiles, WriteAttributes, Delete,
    # ChangePermissions, TakeOwnership, GENERIC_WRITE and GENERIC_ALL.
    $writeMask = 0x2 -bor 0x4 -bor 0x10 -bor 0x40 -bor 0x100 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor
        0x40000000 -bor 0x10000000
    foreach ($rule in $Acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -ne 'Allow') { continue }
        if ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) { continue }
        $rights = ([int64][int]$rule.FileSystemRights) -band 0xFFFFFFFFL
        if (($rights -band $writeMask) -eq 0) { continue }
        if ($rule.IdentityReference.Value -in $allowed) { continue }
        try { return $rule.IdentityReference.Translate([Security.Principal.NTAccount]).Value }
        catch { return $rule.IdentityReference.Value }
    }
    return $null
}

# The owner of an ACL when it is not SYSTEM, Administrators or TrustedInstaller, else $null. An owner holds WRITE_DAC with
# no ACE at all, and the installer runs elevated as the builder user, so the owner matters as much as the ACEs.
function Get-OwnerProblem([System.Security.AccessControl.FileSystemSecurity]$Acl) {
    $allowed = @(
        'S-1-5-18'
        'S-1-5-32-544'
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
    )
    $owner = $Acl.GetOwner([Security.Principal.SecurityIdentifier])
    if ($null -eq $owner) { return '(no owner)' }
    if ($owner.Value -in $allowed) { return $null }
    try { return $owner.Translate([Security.Principal.NTAccount]).Value }
    catch { return $owner.Value }
}

# Throws unless only SYSTEM, Administrators and TrustedInstaller own or may write $Path: a routed command runs unelevated
# as the builder user, and must not be able to replace a script an elevated task runs.
function Assert-WritableOnlyByAdmins([string]$Path) {
    $acl = Get-Acl -LiteralPath $Path
    $owner = Get-OwnerProblem -Acl $acl
    if ($owner) { throw "$Path is owned by $owner; only SYSTEM, Administrators or TrustedInstaller may own it" }
    $writer = Get-WriteGrantProblem -Acl $acl
    if ($writer) {
        throw "$Path gives $writer write access; only SYSTEM, Administrators and TrustedInstaller may write there"
    }
}

# Sets the DWORD policy values that differ under $Key, creating the key when it is missing, then reads every value back
# and throws on a mismatch. Returns whether anything changed.
# A registry value under $Key, or $null when the value is missing. Get-ItemPropertyValue throws on a missing value
# whatever its -ErrorAction, so this reads it through Get-ItemProperty.
function Get-RegistryValue([string]$Key, [string]$Name) {
    $item = Get-ItemProperty -LiteralPath $Key -Name $Name -ErrorAction SilentlyContinue
    if ($null -eq $item) { return $null }
    return $item.$Name
}

function Set-PolicyValues([string]$Key, [System.Collections.IDictionary]$Values) {
    if (-not (Test-Path -LiteralPath $Key)) { New-Item -Path $Key -Force | Out-Null }
    $changed = $false
    foreach ($name in $Values.Keys) {
        $current = Get-RegistryValue -Key $Key -Name $name
        if ($current -eq $Values[$name]) { continue }
        New-ItemProperty -LiteralPath $Key -Name $name -PropertyType DWord -Value $Values[$name] -Force | Out-Null
        $changed = $true
    }
    foreach ($name in $Values.Keys) {
        $current = Get-RegistryValue -Key $Key -Name $name
        if ($current -ne $Values[$name]) { throw "Windows Update policy $name reads back '$current', expected $($Values[$name])" }
    }
    return $changed
}

# Windows Update downloads on its own and installs only on request: a policy of AUOptions 3 (download and notify),
# NoAutoUpdate 0 and NoAutoRebootWithLoggedOnUsers 1. The daily task drains the builder, installs what was downloaded,
# never restarts the box and lifts the drain. The script sits under C:\Program Files, which a routed command cannot
# replace, and the work root reaches it through a file beside it rather than the task's command line, which the box's
# drain judge would count as live work.
Invoke-Step 'Windows Update drained install' {
    Register-InstallEventSource 'gate-windows-update'
    $maintenanceDir = 'C:\Program Files\gate-maintenance'
    $maintenanceScript = 'C:\Program Files\gate-maintenance\windows-update.ps1'
    $maintenanceRoot = 'C:\Program Files\gate-maintenance\windows-update.root'
    $source = Join-Path $PSScriptRoot 'windows-update.ps1'
    if (-not (Test-Path -LiteralPath $source)) { throw "$source is missing; copy it to the builder beside install-toolchains.ps1" }
    if (-not (Test-Path -LiteralPath $maintenanceDir)) { New-Item -ItemType Directory -Force $maintenanceDir | Out-Null }
    Copy-Item -LiteralPath $source -Destination $maintenanceScript -Force
    [IO.File]::WriteAllText($maintenanceRoot, $GateRoot)
    # The installer runs elevated as the builder user, so it could leave the folder and files owned by that user, and an
    # owner holds WRITE_DAC with no ACE at all. Administrators own them instead, as they own the gate work root.
    foreach ($path in @($maintenanceDir, $maintenanceScript, $maintenanceRoot)) {
        & icacls.exe $path /setowner '*S-1-5-32-544' /q | Out-Null
        if ($LASTEXITCODE) { throw "icacls $path /setowner exited $LASTEXITCODE" }
    }
    Assert-WritableOnlyByAdmins -Path $maintenanceDir
    Assert-WritableOnlyByAdmins -Path $maintenanceScript
    Assert-WritableOnlyByAdmins -Path $maintenanceRoot
    Write-InstallLog ("windows update script $maintenanceScript for work root ${GateRoot}: writable only by SYSTEM, " +
        'Administrators and TrustedInstaller')
    # Download only, and the longest active-hours span Windows allows, 03:00 to 21:00, covering the install window.
    $policyKey = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate'
    $autoUpdate = [ordered]@{ NoAutoUpdate = 0; AUOptions = 3; NoAutoRebootWithLoggedOnUsers = 1 }
    $activeHours = [ordered]@{ SetActiveHours = 1; ActiveHoursStart = 3; ActiveHoursEnd = 21 }
    if (Set-PolicyValues -Key "$policyKey\AU" -Values $autoUpdate) {
        Write-InstallLog 'Windows Update policy: set download-only (AUOptions 3, no automatic reboot)'
    }
    else { Write-InstallLog 'Windows Update policy: already download-only' }
    if (Set-PolicyValues -Key $policyKey -Values $activeHours) {
        Write-InstallLog 'Windows Update policy: set active hours 03:00 to 21:00, 18 hours'
    }
    else { Write-InstallLog 'Windows Update policy: active hours already 03:00 to 21:00' }
    # The no-restart policy holds only while a user is logged on, which the prep's autologon step keeps true.
    $autoLogon = Get-RegistryValue -Key 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' -Name 'AutoAdminLogon'
    if ("$autoLogon" -ne '1') {
        Write-InstallLog ("Windows Update policy: no autologon, so Windows may restart by itself after an install leaves " +
            "a reboot pending; run the prep's autologon step")
    }
    $taskArguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$maintenanceScript`""
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument $taskArguments
    $trigger = New-ScheduledTaskTrigger -Daily -At 3am
    $principal = New-ScheduledTaskPrincipal -UserId $User -LogonType S4U -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Hours 12) -MultipleInstances IgnoreNew -StartWhenAvailable
    Register-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $windowsUpdateTaskName -Action $action -Trigger $trigger `
        -Principal $principal -Settings $settings -Force | Out-Null
    Write-InstallLog ("task $sccacheTaskPath$windowsUpdateTaskName registered: daily at 03:00, a drained Windows Update " +
        "install that never reboots, as $User (S4U, Highest)")
    $gateExe = 'C:\Program Files\gate\bin\gate.exe'
    if (-not (Test-Path -LiteralPath $gateExe)) {
        Write-InstallLog "task $sccacheTaskPath$windowsUpdateTaskName will fail until a gate push installs $gateExe"
    }
}

# The builder has no physical display: its only monitor is the usbmmidd driver's virtual one, which the driver adds
# only when asked, so after a reboot the console session has no attached display and a capture records a flat frame.
# A SYSTEM task plugs one in at boot and every 5 minutes. The driver first brings a monitor up at 1024x768; once a task
# sets 1920x1080 at the builder user's logon, Windows keeps it for that monitor, and a monitor plugged in again comes
# back at it.
Invoke-Step 'Virtual display' {
    Register-InstallEventSource 'gate-virtual-display'
    $adapters = @(Get-PnpDevice -Class Display -PresentOnly -ErrorAction SilentlyContinue |
        Where-Object { $_.HardwareID -contains 'usbmmidd' })
    if (-not $adapters.Count) {
        throw ("the usbmmidd virtual display driver is not installed; the machine's provisioning installs RustDesk, " +
            'which brings it')
    }
    $maintenanceDir = 'C:\Program Files\gate-maintenance'
    $source = Join-Path $PSScriptRoot 'virtual-display.ps1'
    if (-not (Test-Path -LiteralPath $source)) {
        throw "$source is missing; copy it to the builder beside install-toolchains.ps1"
    }
    if (-not (Test-Path -LiteralPath $maintenanceDir)) { New-Item -ItemType Directory -Force $maintenanceDir | Out-Null }
    Copy-Item -LiteralPath $source -Destination $virtualDisplayScript -Force
    # The installer runs elevated as the builder user, so it could leave the folder and the script owned by that user,
    # and an owner holds WRITE_DAC with no ACE at all. Administrators own them instead, as they own the work root.
    foreach ($path in @($maintenanceDir, $virtualDisplayScript)) {
        & icacls.exe $path /setowner '*S-1-5-32-544' /q | Out-Null
        if ($LASTEXITCODE) { throw "icacls $path /setowner exited $LASTEXITCODE" }
    }
    Assert-WritableOnlyByAdmins -Path $maintenanceDir
    Assert-WritableOnlyByAdmins -Path $virtualDisplayScript
    # A monitor Windows turns off after an idle period has nothing to capture, so the AC timeout goes away entirely.
    & powercfg.exe /change monitor-timeout-ac 0
    if ($LASTEXITCODE) { throw "powercfg /change monitor-timeout-ac exited $LASTEXITCODE" }
    Write-InstallLog 'virtual display: AC display timeout set to never'
    $ensureArguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$virtualDisplayScript`" -Action ensure"
    $ensureAction = New-ScheduledTaskAction -Execute $windowsPowerShell -Argument $ensureArguments
    $ensureTriggers = @(
        (New-ScheduledTaskTrigger -AtStartup)
        (New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 5))
    )
    $ensurePrincipal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $ensureSettings = New-ScheduledTaskSettingsSet -StartWhenAvailable -ExecutionTimeLimit (New-TimeSpan -Minutes 5) `
        -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    Register-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $virtualDisplayTaskName -Action $ensureAction `
        -Trigger $ensureTriggers -Principal $ensurePrincipal -Settings $ensureSettings -Force | Out-Null
    Write-InstallLog ("task $sccacheTaskPath$virtualDisplayTaskName registered: plugs in a virtual monitor at startup " +
        'and every 5 minutes, as SYSTEM')
    $triggers = @((Get-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $virtualDisplayTaskName).Triggers)
    $boot = @($triggers | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_TaskBootTrigger' })
    $timed = @($triggers | Where-Object { $_.Repetition -and $_.Repetition.Interval })
    if ($triggers.Count -ne 2 -or $boot.Count -ne 1 -or $timed.Count -ne 1) {
        throw ("task $sccacheTaskPath$virtualDisplayTaskName reads back $($triggers.Count) trigger(s), $($boot.Count) at " +
            "boot and $($timed.Count) timed, expected 2: one at boot and one repeating")
    }
    $repetition = $timed[0].Repetition
    if ($repetition.Interval -ne 'PT5M' -or $repetition.Duration) {
        throw ("task $sccacheTaskPath$virtualDisplayTaskName reads back with repetition interval '$($repetition.Interval)' " +
            "and duration '$($repetition.Duration)', expected PT5M and none (indefinite)")
    }
    # No repeat trigger on this one: a window flashing on the console desktop every few minutes would land in the
    # recordings it serves.
    $modeArguments = ("-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File " +
        "`"$virtualDisplayScript`" -Action mode")
    $modeAction = New-ScheduledTaskAction -Execute $windowsPowerShell -Argument $modeArguments
    $modeTrigger = New-ScheduledTaskTrigger -AtLogOn -User $User
    $modePrincipal = New-ScheduledTaskPrincipal -UserId $User -LogonType Interactive -RunLevel Limited
    $modeSettings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Minutes 10) -MultipleInstances IgnoreNew
    Register-ScheduledTask -TaskPath $sccacheTaskPath -TaskName $displayModeTaskName -Action $modeAction `
        -Trigger $modeTrigger -Principal $modePrincipal -Settings $modeSettings -Force | Out-Null
    Write-InstallLog ("task $sccacheTaskPath$displayModeTaskName registered: sets the virtual monitor to 1920x1080 at " +
        "the builder user's logon, as $User (Interactive, Limited)")
    # The task is started rather than ensure being run here: its IgnoreNew setting keeps a second ensure out while one
    # is running, and two runs that each saw no monitor would each plug one in.
    $result = Wait-InstallTaskRun -Name $virtualDisplayTaskName -Seconds 300
    if ($null -eq $result) { throw "task $sccacheTaskPath$virtualDisplayTaskName did not run within 300 s" }
    if ($result -ne 0) {
        throw ("task $sccacheTaskPath$virtualDisplayTaskName ended with $result; see the Application log under " +
            'gate-virtual-display')
    }
    # The mode task waits up to 300 s of its own for the monitor to reach this session, so the wait here covers it.
    # Task Scheduler may refuse to start an interactive task outright when its user has no console logon, which is the
    # same case as a task that never ran.
    try { $result = Wait-InstallTaskRun -Name $displayModeTaskName -Seconds 360 }
    catch {
        Write-InstallLog "virtual display: the mode task did not start: $($_.Exception.Message)"
        $result = $null
    }
    if ($null -eq $result) {
        Write-InstallLog ("virtual display: the mode task did not run (is the builder user logged on at the console?); " +
            'it runs at their next logon')
    }
    elseif ($result -ne 0) {
        throw ("task $sccacheTaskPath$displayModeTaskName ended with $result; see the Application log under " +
            'gate-virtual-display')
    }
    else { Write-InstallLog 'virtual display: the mode task set the console display to 1920x1080' }
}

# Disables one display device with pnputil and reads it back as disabled. When pnputil asks for a restart (exit 3010) the
# device stays on until the owner reboots, since the installer never does. Throws on any other exit code or read-back.
function Disable-AmdGraphics([string]$Id) {
    & pnputil.exe /disable-device $Id | Out-Null
    if ($LASTEXITCODE -eq 3010) {
        Write-InstallLog 'AMD graphics: disabled after the next reboot; it waits for the owner'
        return
    }
    if ($LASTEXITCODE) { throw "pnputil /disable-device $Id exited $LASTEXITCODE" }
    $device = Get-PnpDevice -InstanceId $Id -ErrorAction Stop
    if ("$($device.Problem)" -ne 'CM_PROB_DISABLED') {
        throw "$Id reads back as $($device.Problem) after pnputil /disable-device, expected CM_PROB_DISABLED"
    }
    Write-InstallLog "AMD graphics: disabled $($device.FriendlyName)"
}

# AMD's display driver leaks one file object and one name buffer in its process callback, gigabytes within weeks on a
# builder that starts millions of processes; the builder renders on its NVIDIA card and nothing uses the Ryzen
# integrated GPU, so the unused device is disabled and its driver's callback stops running.
Invoke-Step 'Unused AMD graphics off' {
    $displays = @(Get-PnpDevice -Class Display -PresentOnly -ErrorAction Stop)
    $amd = @($displays | Where-Object { $_.InstanceId -like 'PCI\VEN_1002&DEV_13C0&*' })
    if (-not $amd.Count) {
        Write-InstallLog 'AMD graphics: no Ryzen integrated GPU (1002:13C0) here; nothing to do'
        return
    }
    $enabled = @($amd | Where-Object { "$($_.Problem)" -ne 'CM_PROB_DISABLED' })
    if (-not $enabled.Count) { Write-InstallLog 'AMD graphics: already disabled'; return }
    # A card without its vendor driver runs on BasicDisplay and still reads OK, but renders nothing in hardware.
    $others = @($displays | Where-Object {
            $_.InstanceId -like 'PCI\*' -and $_.InstanceId -notlike 'PCI\VEN_1002&DEV_13C0&*' -and $_.Status -eq 'OK' -and
            $_.Service -ne 'BasicDisplay'
        })
    if (-not $others.Count) {
        Write-InstallLog 'AMD graphics: left on, no other working GPU here; its driver leaks memory for every process that runs'
        return
    }
    foreach ($device in $enabled) { Disable-AmdGraphics -Id $device.InstanceId }
}

# Removes every ssh-shell*.exe in $Dir other than $Keep, which is the file DefaultShell now names and is never touched.
# One that is still running, because a login session runs it, cannot go yet and stays for the next run, which the log
# records.
function Remove-SshShellOldFile {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'unattended script')]
    param([string]$Dir, [string]$Keep)
    foreach ($stale in @(Get-ChildItem -LiteralPath $Dir -Filter 'ssh-shell*.exe' -File)) {
        if ($stale.FullName -eq $Keep) { continue }
        try { Remove-Item -LiteralPath $stale.FullName -Force -ErrorAction Stop }
        catch { Write-InstallLog "ssh shell: old $($stale.Name) is still running; it stays for the next run" }
    }
}

# Installs ssh-shell.exe from $Source into $Dir as ssh-shell-<first 8 hex of the source's SHA-256, lower case>.exe and
# returns that path. sshd reads DefaultShell for every connection, so a new version lands beside the live one and only
# takes over once proven. A file there holding the source's hash is left alone; one holding other bytes (a copy cut
# short) is copied over, and after a copy the file's hash is checked against the source's.
function Install-SshShell([string]$Source, [string]$Dir) {
    if (-not (Test-Path -LiteralPath $Source)) {
        throw ("$Source is missing; build it with cargo build -p ssh-shell --release and copy it to the builder beside " +
            'install-toolchains.ps1')
    }
    if (-not (Test-Path -LiteralPath $Dir)) { New-Item -ItemType Directory -Force $Dir | Out-Null }
    $sourceHash = (Get-FileHash -LiteralPath $Source -Algorithm SHA256).Hash
    $installed = Join-Path $Dir ('ssh-shell-{0}.exe' -f $sourceHash.Substring(0, 8).ToLowerInvariant())
    $same = $false
    if (Test-Path -LiteralPath $installed) {
        $same = (Get-FileHash -LiteralPath $installed -Algorithm SHA256).Hash -eq $sourceHash
    }
    if (-not $same) {
        Copy-Item -LiteralPath $Source -Destination $installed -Force
        $copied = (Get-FileHash -LiteralPath $installed -Algorithm SHA256).Hash
        if ($copied -ne $sourceHash) {
            throw "ssh-shell $installed holds hash $copied after the copy, expected $sourceHash"
        }
    }
    return $installed
}

# Starts ssh-shell.exe once per line as sshd does without a terminal: argument string -c "LINE" with LINE raw, standard
# input redirected and closed empty (a console would change how the exe reads the line), stdout and stderr captured and
# 60 s to finish. Throws on the first wrong exit status or output, naming the line, the exit status and the output.
function Test-SshShell([string]$Exe) {
    $probes = @(
        @{
            Line = '"C:\Program Files\PowerShell\7\pwsh.exe" -NoProfile -NonInteractive -Command exit 5'
            Exit = 5
            Output = ''
        }
        @{
            Line = "Write-Output ('gate' + '-shell')"
            Exit = 0
            Output = 'gate-shell'
        }
        @{
            Line = 'cmd /d /c exit 37'
            Exit = 37
            Output = ''
        }
    )
    foreach ($probe in $probes) {
        # Not Start-Process: under Windows PowerShell 5.1 it adds a blank after the argument string, which sshd does
        # not, and hands back no exit code. ProcessStartInfo passes the argument string through verbatim.
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = ('-c "{0}"' -f $probe.Line)
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardInput = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $p = [System.Diagnostics.Process]::Start($psi)
        try {
            $p.StandardInput.Close()
            $outTask = $p.StandardOutput.ReadToEndAsync()
            $errTask = $p.StandardError.ReadToEndAsync()
            if (-not $p.WaitForExit(60000)) {
                $p.Kill()
                throw "ssh-shell $Exe did not finish '$($probe.Line)' within 60 s"
            }
            $p.WaitForExit()
            $stdout = $outTask.GetAwaiter().GetResult().Trim()
            $stderr = $errTask.GetAwaiter().GetResult().Trim()
            $shown = "$stdout $stderr".Trim()
            if ($p.ExitCode -ne $probe.Exit -or $stdout -ne $probe.Output) {
                throw ("ssh-shell $Exe answered '$($probe.Line)' with exit $($p.ExitCode) and output '$shown', " +
                    "expected exit $($probe.Exit) and output '$($probe.Output)'")
            }
        }
        finally {
            $p.Dispose()
        }
    }
}

# Makes ssh-shell.exe sshd's login shell under $Key, creating the key when missing. DefaultShellEscapeArguments is set
# to 0 first, because without it sshd escapes the quotes inside gate's lines and they fail; any old
# DefaultShellCommandOption is removed; DefaultShell is set last, since sshd reads the values for every connection. It
# writes nothing that already holds the wanted value, reads all three back and throws on a mismatch, and returns whether
# anything changed.
function Set-SshDefaultShell {
    [Diagnostics.CodeAnalysis.SuppressMessageAttribute('PSUseShouldProcessForStateChangingFunctions', '', Justification = 'unattended script')]
    param([string]$Key, [string]$Exe)
    $changed = $false
    if (-not (Test-Path -LiteralPath $Key)) {
        New-Item -Path $Key -Force | Out-Null
        $changed = $true
    }
    if ((Get-RegistryValue -Key $Key -Name 'DefaultShellEscapeArguments') -ne 0) {
        New-ItemProperty -LiteralPath $Key -Name 'DefaultShellEscapeArguments' -PropertyType DWord -Value 0 -Force |
            Out-Null
        $changed = $true
    }
    if ($null -ne (Get-RegistryValue -Key $Key -Name 'DefaultShellCommandOption')) {
        Remove-ItemProperty -LiteralPath $Key -Name 'DefaultShellCommandOption'
        $changed = $true
    }
    if ((Get-RegistryValue -Key $Key -Name 'DefaultShell') -ne $Exe) {
        New-ItemProperty -LiteralPath $Key -Name 'DefaultShell' -PropertyType String -Value $Exe -Force | Out-Null
        $changed = $true
    }
    $escape = Get-RegistryValue -Key $Key -Name 'DefaultShellEscapeArguments'
    if ($escape -ne 0) { throw "DefaultShellEscapeArguments under $Key reads '$escape', expected 0" }
    $option = Get-RegistryValue -Key $Key -Name 'DefaultShellCommandOption'
    if ($null -ne $option) { throw "DefaultShellCommandOption under $Key is still present ('$option')" }
    $shell = Get-RegistryValue -Key $Key -Name 'DefaultShell'
    if ($shell -ne $Exe) { throw "DefaultShell under $Key reads '$shell', expected '$Exe'" }
    return $changed
}

# Installs ssh-shell.exe beside the installer as sshd's login shell: install, hand the folder and exe to Administrators,
# prove it on three lines sshd would start it with, and only then point OpenSSH's DefaultShell at it, so a failure
# before that leaves the registry as it was. Older copies go last, once sshd names the proven file, so a login still
# running one is never cut off.
Invoke-Step 'Ssh shell' {
    $source = Join-Path $PSScriptRoot 'ssh-shell.exe'
    $dir = 'C:\build-box\ssh-shell'
    $key = 'HKLM:\SOFTWARE\OpenSSH'
    $exe = Install-SshShell -Source $source -Dir $dir
    # The installer runs elevated as the builder user, so it could leave the folder and the exe owned by that user, and
    # an owner holds WRITE_DAC with no ACE at all. Administrators own them instead, as they own the work root.
    foreach ($path in @($dir, $exe)) {
        & icacls.exe $path /setowner '*S-1-5-32-544' /q | Out-Null
        if ($LASTEXITCODE) { throw "icacls $path /setowner exited $LASTEXITCODE" }
    }
    Assert-WritableOnlyByAdmins -Path $dir
    Assert-WritableOnlyByAdmins -Path $exe
    Test-SshShell -Exe $exe
    if (Set-SshDefaultShell -Key $key -Exe $exe) {
        Write-InstallLog "ssh shell: sshd login shell changed to $exe"
    }
    else { Write-InstallLog "ssh shell: sshd login shell already set to $exe" }
    Remove-SshShellOldFile -Dir $dir -Keep $exe
}

Sync-SessionPath
$env:Path += ';' + (Join-Path $env:USERPROFILE '.cargo\bin')
Write-InstallLog '--- versions'
$godotConsole472 = Join-Path $godotRoot '4.7.2\Godot_console.exe'
$godotConsole480 = Join-Path $godotRoot '4.8.0\Godot_console.exe'
$checks = [ordered]@{
    'git' = @('--version'); 'pwsh' = @('--version'); 'dotnet' = @('--list-sdks'); 'node' = @('--version')
    'pnpm.cmd' = @('--version'); 'uv' = @('--version'); 'prek' = @('--version')
    'python' = @('--version'); 'python3' = @('--version'); 'rustup' = @('toolchain', 'list')
    'cargo' = @('--version'); 'cargo-nextest' = @('nextest', '--version'); 'just' = @('--version')
    $godotConsole472 = @('--version', '--headless'); $godotConsole480 = @('--version', '--headless')
    'ffmpeg' = @('-version'); 'ffprobe' = @('-version'); 'zstd' = @('--version'); 'jq' = @('--version'); 'bun' = @('--revision')
    'sccache' = @('--version')
    $makensis = @('/VERSION'); 'C:\Program Files\Blender Foundation\Blender 5.3\blender.exe' = @('--version')
}
foreach ($exe in $checks.Keys) {
    $out = try { (& $exe @($checks[$exe]) 2>&1) -join ' | ' } catch { "error: $($_.Exception.Message)" }
    Write-InstallLog "$exe $($checks[$exe] -join ' ') -> $out"
}
foreach ($release in '4.7.2-stable', '4.8-stable') {
    $versionFile = Join-Path (Get-GodotTemplateDir $release) 'version.txt'
    $out = try {
        if (Test-Path -LiteralPath $versionFile) { (Get-Content -LiteralPath $versionFile) -join ' | ' } else { 'missing' }
    }
    catch { "error: $($_.Exception.Message)" }
    Write-InstallLog "Godot export templates $versionFile -> $out"
}
$out = try {
    $task = Get-ScheduledTask -TaskName $wslKeepaliveTask -ErrorAction SilentlyContinue
    if ($task) { $task.State } else { 'not registered' }
}
catch { "error: $($_.Exception.Message)" }
Write-InstallLog "task $wslKeepaliveTask -> $out"
# This elevated wsl.exe call would start the VM itself when the keep-alive task has not, so it runs only after the task.
$out = try {
    $env:WSL_UTF8 = '1'
    $distros = @(& wsl.exe --list --quiet | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if ($distros -notcontains 'Ubuntu') { 'not installed' }
    elseif ((Get-ScheduledTask -TaskName $wslKeepaliveTask -ErrorAction SilentlyContinue).State -ne 'Running') {
        "not run: task $wslKeepaliveTask is not running"
    }
    else { (@(& wsl.exe -d Ubuntu -u root -- bash -lc '. ~/.cargo/env && cargo --version && uname -r') -join ' | ') }
}
catch { "error: $($_.Exception.Message)" }
Write-InstallLog "WSL Ubuntu -> $out"
$out = try { $task = Get-SccacheServerTask; if ($task) { $task.State } else { 'not registered' } } catch { "error: $($_.Exception.Message)" }
Write-InstallLog "task $sccacheTaskPath$sccacheTaskName -> $out"
# --show-stats starts a server when none answers, so it runs only while the task's server is up.
$out = try {
    $task = Get-SccacheServerTask
    if ($task -and $task.State -eq 'Running') { (@(& sccache --show-stats 2>&1) -match '^Cache location') -join ' | ' }
    else { 'not run: the server task is not running' }
}
catch { "error: $($_.Exception.Message)" }
Write-InstallLog "sccache --show-stats -> $out"
$out = try { @(Get-Process sccache -ErrorAction SilentlyContinue | ForEach-Object { $_.Id }) -join ',' } catch { "error: $($_.Exception.Message)" }
Write-InstallLog "sccache server pid -> $out"
$out = try {
    if (-not (Test-Path -LiteralPath $virtualDisplayScript)) { 'not installed' }
    else {
        $status = (@(& $windowsPowerShell -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $virtualDisplayScript `
                -Action status) -join ' | ')
        if ($LASTEXITCODE -ne 0) {
            if (-not $status) { $status = '(no output)' }
            "$status (exit $LASTEXITCODE)"
        }
        else { $status }
    }
}
catch { "error: $($_.Exception.Message)" }
Write-InstallLog "virtual display -> $out"
foreach ($name in $sccacheUserVariables.Keys) {
    $out = try { [Environment]::GetEnvironmentVariable($name, 'User') } catch { "error: $($_.Exception.Message)" }
    Write-InstallLog "user $name -> $out"
}
$out = try { (& dotnet workload list 2>&1) -join ' | ' } catch { "error: $($_.Exception.Message)" }
Write-InstallLog "dotnet workload list -> $out"
$out = try {
    $vcVersion = Get-VCToolsInstanceProperty 'installationVersion'
    if ($vcVersion) { $vcVersion } else { 'no instance with VCTools' }
}
catch { "error: $($_.Exception.Message)" }
Write-InstallLog "vswhere VCTools installationVersion -> $out"
foreach ($key in $gitSystemConfig.Keys) {
    $out = try { (& git config --system --get $key 2>&1) -join ' | ' } catch { "error: $($_.Exception.Message)" }
    Write-InstallLog "git config --system --get $key -> $out"
}
$out = try { (& git config --system --get-all safe.directory 2>&1) -join ' | ' } catch { "error: $($_.Exception.Message)" }
Write-InstallLog "git config --system --get-all safe.directory -> $out"
Write-InstallLog "Test-Path $GateRoot -> $(Test-Path $GateRoot)"
Write-InstallLog "Test-Path $netFxSdkDir -> $(Test-Path -LiteralPath $netFxSdkDir)"
$glProbe = 'C:\build-box\gl-probe.ps1'
if (Test-Path $glProbe) {
    $out = try { Get-GlProbeResult $glProbe } catch { "error: $($_.Exception.Message) (exit n/a)" }
    Write-InstallLog "GL probe -> $out"
}
else {
    Write-InstallLog "GL probe -> skipped: $glProbe does not exist (the box's provisioning copies it)"
}
Write-InstallLog ("COMPLETE failed={0} {1}" -f $failed.Count, ($failed -join ', '))
