//! `gate push`: copies this PC's installed `%LOCALAPPDATA%\gate\bin\gate.exe` and the desktop helper beside it to every
//! builder `remote.json` names, one after another, into the builder's admin-owned `C:\Program Files\gate\bin`, and
//! registers the desktop task there. Each builder gets one ssh call
//! whose line is a short PowerShell bootstrap, [`BOOTSTRAP`], sent encoded; ssh's stdin carries the install script,
//! [`SCRIPT`], as one line of base64, then the exe compressed with gzip, as one line of base64, then the helper the same
//! way, then the user tools the builder syncs the same way. The bootstrap reads the script's line and runs it in the
//! bootstrap's scope; the script reads the other three lines and decompresses all three, checks the SHA-256 of the exe
//! and of the helper and installs each on the builder the way `tools/install.ps1` installs a file here, with the old
//! file set aside. The order differs: `tools/install.ps1` places the helper first, while the
//! builder places gate.exe first and the helper after it, so a helper that cannot be placed still leaves the builder's
//! gate updated; the version skew a push leaves between the two shows as `desktop` refusals, which is accepted. Last
//! it runs the installed gate's `box register-desktop`, and says what it did on `gate-push: ` lines, which this side
//! reads into the `push: ` lines. Every builder is tried; one whose install failed makes the exit 1, and a
//! registration that failed is said on that builder's line alone.
//!
//! After them, each macOS `builders` entry builds its own `gate-box` from the commit `source.json` beside the installed
//! gate names: one ssh call runs [`MAC_SCRIPT`]'s prepare, which reports the installed box's version, then, unless that
//! is the installed gate's own, git pushes the commit to `<root>/gate-push/src.git` and a second ssh call runs the
//! script's build, which builds the box with the gate's build id and renames it into `<root>/bin/gate-box`.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use gate_args::{PruneRequest, PruneSeams, PushRequest};
use gate_router::{BuilderOs, Config, UsedTool, UserTool, escaped, is_unix_root};
use gate_win32::{EnvironmentBlock, Job, LaunchError, PipedConsole, PipedFed, PipedLaunch, Running};
use gate_wire::slots::{MOST_LINE_BYTES, MOST_SLOTS};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT};

use crate::answer::FAILED_STATUS;
use crate::console::Console;
use crate::installed::{self, VERSION_BOUND, installed_gate, local_version};
use crate::prune_cmd;
use crate::remote::git;
use crate::remote::transport::ssh::{BUILDER_ROOT, Ssh, git_ssh_command};
use crate::remote::transport::{Transport, Wire, ssh_words};
use crate::resolve::Environment;
use crate::route::read_remote_json;
use crate::user_tool::{self, Print};

/// How long one builder's call may take before it is killed.
const BOUND: Duration = Duration::from_secs(300);
/// What starts each of the builder script's lines this side reads.
const MARK: &str = "gate-push: ";
/// What starts a builder script's `note` line.
const NOTE_MARK: &str = "gate-push: note ";
/// The most `gate-push: ` lines kept of one call; once they are full, a later note takes the last note's place and any
/// other line the last note's, else the last place, so the facts and the call's last line are kept ([`Kept::mark`]).
const MARKED_CAP: usize = 16;
/// The most bytes kept of one line of a call's output; the rest of a longer line is skipped.
const LINE_CAP: u64 = MOST_LINE_BYTES as u64;
/// What the builder's cmd runs: pwsh with [`BOOTSTRAP`], as UTF-16LE base64, its one other word.
const PWSH: &str = "pwsh -NoProfile -NonInteractive -OutputFormat Text -EncodedCommand ";
/// The Win32 error of an open refused because another handle shares nothing.
const ERROR_SHARING_VIOLATION: i32 = 32;
/// The stand-in for the exe's SHA-256, as upper-case hex, in [`SCRIPT`].
const SHA_SLOT: &str = "@SHA@";
/// The stand-in for the desktop helper's SHA-256, as upper-case hex, in [`SCRIPT`].
const HELPER_SHA_SLOT: &str = "@HSHA@";
/// The stand-in for the expression that registers the desktop task in [`SCRIPT`]: it gives the script's `Reg` answer, a
/// table of the exit status `c` and output lines `r`, else the seconds `t` it was killed at, else why it could not run, `x`.
const REGISTER_SLOT: &str = "@REGISTER@";
/// How the builder registers the desktop task: the installed gate's `box register-desktop`, killed with its process tree
/// after 60 s.
const REGISTER: &str = "Reg $g 'box register-desktop' 60";
/// The stand-in for the PowerShell expression that gives the install folder in [`SCRIPT`].
const DIR_SLOT: &str = "@DIR@";
/// The stand-in for the Program Files folder the builder must have in [`SCRIPT`]; empty, it skips that pin and the
/// trust checks of the install folder and the installed files.
const PROGRAM_FILES_SLOT: &str = "@PF@";
/// The stand-in for the PowerShell expression that gives the builder's remote root, where the slot count is written,
/// in [`SCRIPT`].
const ROOT_SLOT: &str = "@ROOT@";
/// The stand-in for the builder's slot count in [`SCRIPT`].
const COUNT_SLOT: &str = "@COUNT@";
/// The stand-in for the program [`SCRIPT`] installs a user tool's packages with.
const PNPM_SLOT: &str = "@PNPM@";
/// What a builder installs a user tool's packages with, found along the `PATH` the script sets: pnpm's own shim.
const PNPM: &str = "pnpm.cmd";
/// How long a builder's install of one user tool's packages may take before it is killed with its process tree.
const PNPM_BOUND: Duration = Duration::from_secs(180);
/// The stand-in for [`PNPM_BOUND`] in whole seconds in [`SCRIPT`].
const PNPM_SECONDS_SLOT: &str = "@PNPM_SECONDS@";
/// Where a builder's push installs: its admin-owned `C:\Program Files\gate\bin`, on a builder whose Program Files folder
/// is `C:\Program Files`; the slot count goes to each builder's own root.
const PROGRAM_FILES: Place<'static> = Place {
    dir: r"'C:\Program Files\gate\bin'",
    program_files: r"C:\Program Files",
    root: None,
};
/// Where a push through the `--test-push-ssh` seam installs: each fake builder's `%LOCALAPPDATA%\gate\bin`, with no
/// Program Files pin and no trust check of the folder or the files; its slot count goes to `%LOCALAPPDATA%\gate-remote`.
const PER_USER: Place<'static> = Place {
    dir: r"(Join-Path $env:LOCALAPPDATA 'gate\bin')",
    program_files: "",
    root: Some(r"(Join-Path $env:LOCALAPPDATA 'gate-remote')"),
};

/// What the push line runs: it reads stdin's first line, [`SCRIPT`] as base64 of its UTF-8, and runs it dot-sourced,
/// so the script's variables, `$lock` among them, and its functions live in one scope, the bootstrap's. Both read
/// through `[Console]::In`, one buffered reader, so the script reads on from where the bootstrap's line ended.
const BOOTSTRAP: &str = "$l=[Console]::In.ReadLine();. ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($l))))";

/// The builder script, run by [`BOOTSTRAP`], as `tools/install.ps1` installs: on a pwsh older than 7.2, whose .NET lacks
/// what its file checks call, it says `failed` and touches nothing. It reads the next line of stdin, the exe as base64 of
/// its gzip, decompresses it, and refuses bytes whose SHA-256 is not the one this side put in for [`SHA_SLOT`]; then the
/// next line, the desktop helper the same way, checked against [`HELPER_SHA_SLOT`]; then the next, the user tools line
/// [`tools_line`] makes, which fails the push as `the user tools could not be read` and why when it does not decode to a
/// `tools` list. It then adds its file checks, a
/// small C# type, and fails before anything is touched when that cannot be done. Every line it says has its line breaks
/// made spaces, so no text can say a second fact. Its install folder is [`DIR_SLOT`]'s, `C:\Program Files\gate\bin` on a
/// builder. Before reading stdin it refuses a builder whose Program Files known folder is not [`PROGRAM_FILES_SLOT`]'s,
/// `C:\Program Files`. It makes the `gate` folder above the install folder when missing, refuses it when it is a link and
/// judges it, then makes the install folder when missing, refuses it when it is a link and judges it. Judging an object
/// refuses it when it is owned by anyone but SYSTEM, Administrators or `TrustedInstaller`, when its access list has a
/// conditional or object allow entry, which the push does not judge, or when it lets anyone else change it: for a
/// folder, add files or folders to it, delete from it, delete, re-permission or take it; for a file, write, append to,
/// change the extended attributes or attributes of, delete, re-permission or take it, as `gate_win32::trust` judges each.
/// With [`PROGRAM_FILES_SLOT`] empty, as the `--test-push-ssh` seam leaves it, no object is judged, no `gate` folder is
/// made first, and the folder is the per-user `%LOCALAPPDATA%\gate\bin`.
///
/// In the folder it first holds `push.lock` open, unshared, to its end, so a second push to the builder at once says
/// `failed` and touches nothing. `push.lock` is opened without following a link and refused as a link when it is one, a
/// second name of another file, a folder or a junction; the plain file is left in place, since the open handle is the
/// lock. It deletes each `gate.exe.<pid>.tmp` and `gate-desktop-helper.exe.<pid>.tmp` of another pid that no process
/// holds, saying `note` and why for one it cannot delete. With a `gate.exe` of the same SHA-256 it judges it, failing on a
/// refusal, then says `same` and its version; else it writes `gate.exe.<pid>.tmp` afresh and reads its file id, the volume
/// serial number and the 128-bit id within the volume, from the handle that wrote it; the rename into place keeps the id.
/// It judges the temp, which carries the folder's inherited access list, and on a refusal deletes it and fails with nothing
/// moved. It moves the old exe aside to `gate.exe.<yyyyMMddHHmmss>.<pid>.old` and the temp into place, never by force,
/// checks the installed copy's SHA-256, then holds it open, shared for reading only, checks the SHA-256 again through that
/// handle and, while it is held, that it answers `--version` with `gate <version>`, and on a failure, the check's own
/// included, moves the aside copy back, or removes the installed copy when there was no old exe, but only while `gate.exe`
/// is missing or still the push's own file, the one with the temp copy's file id. An id it cannot read is tried three
/// times, 300 ms apart, and a file gone at any try or 300 ms after the last counts as missing. Over a missing one it moves
/// never by force: one another process placed is left as it is. Then it says `replaced` and the old version when it read
/// one, and `installed` and the new one. Only an installed gate that answers lets it delete the `gate.exe.*.old` and
/// `gate-desktop-helper.exe.*.old` copies no process holds, its own aside copy kept, with the same `note` for one it cannot
/// delete or a folder it cannot list; a push that ends with no such gate, a failed one included, keeps every aside copy,
/// and says `kept` and their number when there are any and it ends with `gate.exe` missing or one it could not verify in
/// place. With `gate.exe` in place, installed or the same, it writes the slot count, [`COUNT_SLOT`]'s, into the remote
/// root [`ROOT_SLOT`]'s expression gives, the whole step in one `try`: when the root is a folder and no link, and its
/// `slots.json` is missing or a plain file, it deletes every `slots.json.*.tmp` there, which `push.lock` lets no other
/// push hold, writes `{"v":1,"slots":N}` to a fresh `slots.json.<pid>.tmp` and moves it over `slots.json` with
/// `[IO.File]::Move`, the one move by force, and says `slots` and the count; for a root that does not exist yet, its
/// drive missing included, it says a `note` that a routed run makes it, and for a root that is a link or no folder, a
/// `slots.json` that is a folder or a link, or any other error, a `note` and why, deletes its temp, and goes on. Then it
/// installs the helper beside gate.exe as `gate-desktop-helper.exe` unless that holds the same bytes already, which it
/// then judges, failing on a refusal: it writes `gate-desktop-helper.exe.<pid>.tmp` afresh and reads its file id from the handle that wrote it,
/// judges it and on a refusal deletes it and fails with nothing moved, moves an old helper aside to
/// `gate-desktop-helper.exe.<yyyyMMddHHmmss>.<pid>.old`, moves the temp into place, never by force, checks that the helper
/// in place has the temp's file id and the pushed SHA-256, and says `helper-installed`. A move into place or a check that
/// fails puts the old helper back, or removes the push's own copy when there was none, but leaves a helper another process
/// placed as it is, and says where the old one is when it cannot be put back; the failure says, after its reason, that
/// gate.exe was installed, and where its previous copy is, or that it was there already; a refusal of the helper says the
/// same. Last it holds `gate.exe` open, shared for reading only, checks its SHA-256 through that handle, and while it is
/// held runs [`REGISTER_SLOT`]'s command, killed with its process tree after 60 s: it says `registered` and the task and
/// user when the command said `gate-register: registered ` and exited 0, else `unregistered` and the command's
/// `gate-register: failed: ` text, else its last line, else `exit` and its status, or that gate.exe changed before
/// registration, that it did not finish in its time, or why it could not run; either way it exits 0. A failure says
/// `failed` and why, and exits 1, a failed helper install included, which tries no registration. Each version read is
/// bounded at 30 s, and a version read that is killed at its bound is waited for up to 10 s more; one that cannot be
/// stopped says `note` and why.
///
/// After the registration it syncs each user tool the tools line lists, its home `USERPROFILE`, failing when that is
/// empty and there is a tool. It first checks every tool: a path must be `~/` and then `/`-separated names, none empty,
/// `.` or `..`, and none holding `\` or `:`, else the push fails with `<path> is not a home-relative folder`; each file's
/// path must be such names alone, else `<path>: <file> is not a relative path`; so a refused tool writes nothing. Then,
/// for each tool in turn, it makes the folder the path names under the home when it is missing and refuses it when it
/// is a link. It reads the second token of the copy's `.installed-from`, the lock hash the last sync recorded, and the
/// copy's `.installed-files`, the manifest of the files the last sync wrote, one `/`-separated path a line, failing
/// with `<path>: .installed-files names <line>, which is not a relative path` for a line the file rule refuses; then it
/// deletes the record, so a sync that stops halfway leaves none. It deletes each file the old manifest names and the
/// new list does not, when it is a plain file and no link and no folder on its way down from the copy is a link, and
/// each folder above it that this leaves empty, up to but never the copy itself, never a `node_modules` and never a
/// link; it walks no folder, so a copy with no manifest loses nothing. It then writes the manifest of the old and the
/// new names together, so a sync that fails partway still lists every file it wrote, and writes each file's bytes as
/// they came, in the order the tool lists them, leaving a plain file there untouched when its name has the listed case
/// and its bytes already match (the same length, then the same SHA-256), so a file a running process holds is not
/// rewritten; else deleting a plain file there first so the name takes the listed case, making its folders, and failing for
/// a file with a link on its way down (`<folder> is a link on the builder`), whose path is a folder there (`<file> is
/// a folder on the builder`) or whose parent is a file (`<parent> is a file on the builder`); then it writes the new
/// list as the manifest. Each manifest write goes through `.installed-files.<pid>.tmp` and a move. A name below U+0020
/// in a path, a file path or a manifest line fails as one the file rule refuses. When the tool has a lock (not `-`) that differs
/// from the recorded one, or the copy has no `node_modules`, it sets `PATH` to the machine's then the user's and runs
/// [`PNPM_SLOT`]'s program, `pnpm.cmd`, as `install --frozen-lockfile` in the copy, killed with its process tree after
/// [`PNPM_BOUND`] ([`PNPM_SECONDS_SLOT`]); each such tool adds that bound to the call's ([`builder_bound`]). Last it writes
/// `<fingerprint> <lock>` as one ASCII line to `.installed-from.<pid>.tmp`, moves it over `.installed-from` by force,
/// and says `user-tool`, the path and the fingerprint's first 12 hex digits, with `packages installed` after them when
/// pnpm ran. A sync that fails says `failed`, the tool's path and why, a pnpm that exited non-zero with its status and
/// its last line that is not blank, then that gate.exe is installed, as a helper failure does, and exits 1; nothing of
/// the install is undone and no later tool is synced.
const SCRIPT: &str = r#"$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue'
function Say($k,$t){$t="$t" -replace '[\r\n]+',' ';[Console]::Out.WriteLine("gate-push: $k $t")}
function Tally{try{$n=@(Get-ChildItem -LiteralPath $dir -File|?{$_.Name -like 'gate.exe.*.old'}).Count;if($n){Say kept $n}}
catch{Say note "could not list ${dir}: $($_.Exception.Message)"}}
function Fail($t){if($locked -and ($st.u -or !(Test-Path -LiteralPath $g))){Tally};Say failed $t;exit 1}
function Ver($p){try{$x=[Diagnostics.Process]::Start([Diagnostics.ProcessStartInfo]@{FileName=$p;Arguments='--version'
RedirectStandardOutput=1;RedirectStandardError=1;UseShellExecute=0})}catch{return ''}
$o=$x.StandardOutput.ReadToEndAsync();$e=$x.StandardError.ReadToEndAsync()
if(!$x.WaitForExit(30000)){try{$x.Kill($true)}catch{Say note "could not stop the version read of ${p}: $($_.Exception.Message)"}
[void]$x.WaitForExit(10000);return ''}
if(($o.Result -split '\r?\n')[0] -notmatch '^gate\s+(.+?)\s*$'){return ''};$Matches[1]}
function Held($p){try{[IO.File]::Open($p,'Open','ReadWrite','None').Dispose();$false}catch{$_.Exception.GetBaseException().HResult -eq -2147024864}}
function Drop($p){Remove-Item -LiteralPath $p -Force -EA Ignore}
function Purge($p){try{Remove-Item -LiteralPath $p -Force}catch{if(!(Held $p)){Say note "could not delete ${p}: $($_.Exception.Message)"}}}
function Clean{try{$fs=@(Get-ChildItem -LiteralPath $dir -File|?{($_.Name -like 'gate.exe.*.old' -or
$_.Name -like 'gate-desktop-helper.exe.*.old') -and (Join-Path $dir $_.Name) -ne $a})}
catch{Say note "could not delete the aside copies in ${dir}: $($_.Exception.Message)";return}
foreach($f in $fs){Purge $f.FullName}}
function Mine{foreach($i in 1..3){if(!(Test-Path -LiteralPath $g)){return 'missing'}
try{if([GateFile]::Of($g) -eq $st.i){return 'mine'};return 'foreign'}
catch{if($_.Exception.GetBaseException() -is [IO.FileNotFoundException]){return 'missing'};Start-Sleep -Milliseconds 300}}
if(Test-Path -LiteralPath $g){'foreign'}else{'missing'}}
function Placed($m){$st.u=1;$t="$m; another gate.exe was placed meanwhile and was left as it is"
if($a){$t+=", the previous gate.exe is at $a"};Fail $t}
function Back($m){$w=Mine;if($w -eq 'foreign'){Placed $m}
if(!$a){if($w -eq 'mine'){
try{Remove-Item -LiteralPath $g -Force}catch{Fail "$m; the copy at $g could not be removed: $($_.Exception.Message)"}}
Fail "$m; the copy was removed and no earlier gate.exe existed"}
try{if($w -eq 'mine'){Move-Item -LiteralPath $a -Destination $g -Force}else{Move-Item -LiteralPath $a -Destination $g}}
catch{if($w -eq 'missing' -and (Test-Path -LiteralPath $g)){Placed $m};Fail "$m; the previous gate.exe is at $a"}
$st.u=0;Fail "$m; the previous gate.exe is back in place"}
$pv=$PSVersionTable.PSVersion;if([version]"$($pv.Major).$($pv.Minor)" -lt [version]'7.2'){Fail "the builder needs pwsh 7.2 or later (it has $pv)"}
$pin='@PF@'
if($pin){$pf=[Environment]::GetFolderPath('ProgramFiles');if($pf -ne $pin){Fail "the builder's Program Files folder is $pf, not $pin"}}
elseif(!$env:LOCALAPPDATA){Fail 'LOCALAPPDATA is not set'}
$ts=@('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
$fm=0x2 -bor 0x4 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
$xm=0x2 -bor 0x4 -bor 0x10 -bor 0x100 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
function Who($s){try{([Security.Principal.SecurityIdentifier]$s).Translate([Security.Principal.NTAccount]).Value}catch{$s}}
function Judge($p,$w,$x){$sid=[Security.Principal.SecurityIdentifier]
try{$acl=Get-Acl -LiteralPath $p;$o="$($acl.GetOwner($sid))";$d=(($acl.GetSecurityDescriptorSddlForm('All') -csplit 'D:',2)[1] -csplit 'S:',2)[0]}
catch{return "could not read who may change ${p}: $($_.Exception.Message)"}
if($o -notin $ts){return "$p is owned by $(Who $o), not SYSTEM, Administrators or TrustedInstaller"}
if($d -match '\((XA|ZA|OA);'){return "$p has a conditional access entry, which this push does not judge"}
try{$rs=@($acl.GetAccessRules($true,$true,$sid))}catch{return "could not read who may change ${p}: $($_.Exception.Message)"}
foreach($r in $rs){$s=$r.IdentityReference.Value
if($r.AccessControlType -eq 'Allow' -and !$r.PropagationFlags.HasFlag([Security.AccessControl.PropagationFlags]::InheritOnly) -and
$s -notin $ts -and ([int]$r.FileSystemRights -band $w)){return "$p lets $(Who $s) $x"}}}
function Trust($p,$w,$x){$t=Judge $p $w $x;if($t){Fail $t}}
$dir=@DIR@;$g=Join-Path $dir 'gate.exe';$a=$null;$ci="could not install ${g}:";$st=@{u=0;i=''}
function Unzip($t){$u=[IO.MemoryStream]::new();$z=[IO.MemoryStream]::new([Convert]::FromBase64String($t))
[IO.Compression.GZipStream]::new($z,[IO.Compression.CompressionMode]::Decompress).CopyTo($u);,$u.ToArray()}
function Sha($x){[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($x))}
function Hash($s){[Convert]::ToHexString([Security.Cryptography.SHA256]::Create().ComputeHash($s))}
function Reg($p,$w,$n){try{$x=[Diagnostics.Process]::Start([Diagnostics.ProcessStartInfo]@{FileName=$p;Arguments=$w
RedirectStandardOutput=1;RedirectStandardError=1;UseShellExecute=0})}
catch{return @{x="could not run ${p}: $($_.Exception.Message)"}}
$o=$x.StandardOutput.ReadToEndAsync();$e=$x.StandardError.ReadToEndAsync()
if(!$x.WaitForExit($n*1000)){try{$x.Kill($true)}catch{Say note "could not stop the registration: $($_.Exception.Message)"}
[void]$x.WaitForExit(10000);return @{t=$n}}
$x.WaitForExit();@{c=$x.ExitCode;r=@("$($o.Result)`n$($e.Result)" -split '\r?\n')}}
try{$b=Unzip ([Console]::In.ReadLine())}catch{Fail "the copy could not be read: $($_.Exception.Message)"}
if((Sha $b) -ne '@SHA@'){Fail 'the copy arrived damaged'}
try{$hb=Unzip ([Console]::In.ReadLine())}catch{Fail "the desktop helper's copy could not be read: $($_.Exception.Message)"}
if((Sha $hb) -ne '@HSHA@'){Fail "the desktop helper's copy arrived damaged"}
try{$ut=([Text.Encoding]::UTF8.GetString((Unzip ([Console]::In.ReadLine())))|ConvertFrom-Json).tools
if($ut -isnot [array]){throw 'it holds no tools list'}}catch{Fail "the user tools could not be read: $($_.Exception.Message)"}
try{Add-Type -TypeDefinition 'using System;using System.ComponentModel;using System.IO;using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class GateFile{const uint ReadWrite=0xC0000000,OpenAlways=4,NoFollow=0x200080,Folder=0x10,Link=0x400;
const int Busy=-2147024864,FileIdInfo=18;
[DllImport("kernel32.dll",SetLastError=true,CharSet=CharSet.Unicode)]
static extern SafeFileHandle CreateFileW(string n,uint a,uint s,IntPtr p,uint d,uint f,IntPtr t);
[DllImport("kernel32.dll",SetLastError=true,CharSet=CharSet.Unicode)]static extern uint GetFileAttributesW(string n);
[DllImport("kernel32.dll",SetLastError=true)]static extern bool GetFileInformationByHandle(SafeFileHandle h,[Out] uint[] i);
[DllImport("kernel32.dll",SetLastError=true)]static extern bool GetFileInformationByHandleEx(SafeFileHandle h,int c,[Out] byte[] i,uint n);
static IOException Error(string t){int e=Marshal.GetLastPInvokeError();
return new IOException(t+new Win32Exception(e).Message,unchecked((int)0x80070000)|e);}
public static string Id(SafeFileHandle h){var i=new byte[24];
if(!GetFileInformationByHandleEx(h,FileIdInfo,i,24)){throw Error("the file id could not be read: ");}return Convert.ToHexString(i);}
public static string Of(string p){using(var h=File.OpenHandle(p,FileMode.Open,FileAccess.Read,FileShare.ReadWrite|FileShare.Delete)){return Id(h);}}
public static FileStream OpenLock(string p){var h=CreateFileW(p,ReadWrite,0,IntPtr.Zero,OpenAlways,NoFollow,IntPtr.Zero);
if(h.IsInvalid){var x=Error("");h.Dispose();var a=GetFileAttributesW(p);
if(x.HResult!=Busy&&a!=uint.MaxValue&&(a&(Folder|Link))!=0){return null;}throw x;}
var i=new uint[13];if(!GetFileInformationByHandle(h,i)){var x=Error("");h.Dispose();throw x;}
if((i[0]&Link)!=0||i[10]!=1){h.Dispose();return null;}
return new FileStream(h,FileAccess.ReadWrite);}}'}catch{Fail "could not prepare the install: $($_.Exception.Message)"}
if($pin){$q=Split-Path $dir;try{New-Item -ItemType Directory -Path $q -Force|Out-Null}catch{Fail "could not create ${q}: $($_.Exception.Message)"}
if((Get-Item -LiteralPath $q).LinkType){Fail "$q is a link"};Trust $q $fm 'change what is in it'}
try{New-Item -ItemType Directory -Path $dir -Force|Out-Null}catch{Fail "could not create ${dir}: $($_.Exception.Message)"}
if((Get-Item -LiteralPath $dir).LinkType){Fail "$dir is a link"}
if($pin){Trust $dir $fm 'change what is in it'}
$pl=Join-Path $dir 'push.lock'
try{$lock=[GateFile]::OpenLock($pl)}catch{$x=$_.Exception.GetBaseException()
if($x.HResult -eq -2147024864){Fail 'another gate push is installing on this builder'};Fail "could not lock ${dir}: $($x.Message)"}
if($null -eq $lock){Fail "$pl is a link"}
$locked=1
foreach($f in Get-ChildItem -LiteralPath $dir -File|?{$_.Name -match '^gate(-desktop-helper)?\.exe\.(\d+)\.tmp$' -and
$Matches[2] -ne $PID}){Purge $f.FullName}
if((Test-Path -LiteralPath $g) -and (Get-FileHash -LiteralPath $g).Hash -eq '@SHA@'){if($pin){Trust $g $xm 'change it'}
$v=Ver $g;if($v){Clean}else{Tally};Say same $v
$gs=if($v){"; gate $v was already installed"}else{'; the same gate.exe was already installed'}}else{
$tmp="$g.$PID.tmp";Drop $tmp
try{$s=[IO.File]::Open($tmp,'CreateNew','Write','None');try{$s.Write($b,0,$b.Length);$st.i=[GateFile]::Id($s.SafeFileHandle)}finally{$s.Dispose()}}
catch{Drop $tmp;Fail "$ci $($_.Exception.Message)"}
if($pin){$t=Judge $tmp $xm 'change it';if($t){Drop $tmp;Fail $t}}
$old=''
if(Test-Path -LiteralPath $g){$old=Ver $g;$a="$g.$(Get-Date -Format yyyyMMddHHmmss).$PID.old"
try{Move-Item -LiteralPath $g -Destination $a -Force}catch{Drop $tmp;Fail "$ci $($_.Exception.Message)"}}
try{Move-Item -LiteralPath $tmp -Destination $g}catch{$m=$_.Exception.Message;Drop $tmp
if(!$a){Fail "$ci $m; nothing was installed and no earlier gate.exe existed"};Back "$ci $m"}
$st.u=1
try{$h=(Get-FileHash -LiteralPath $g).Hash}catch{Back "$ci $($_.Exception.Message)"}
if($h -ne '@SHA@'){Back 'the installed copy does not match'}
try{$gh=[IO.File]::Open($g,'Open','Read','Read');try{$h=Hash $gh;if($h -eq '@SHA@'){$v=Ver $g}}finally{$gh.Dispose()}}
catch{Back "$ci $($_.Exception.Message)"}
if($h -ne '@SHA@'){Back 'the installed copy does not match'}
if(!$v){Back 'the installed gate.exe does not run'}
Clean
if($old){Say replaced $old}
Say installed $v
$gs=if($a){"; gate $v is installed and its previous copy is at $a"}else{"; gate $v is installed"}}
$sw='no slot count written:';$sn=$null
try{$sr=@ROOT@;if(!(Test-Path -LiteralPath $sr)){
Say note "$sw $sr does not exist yet; a routed run makes it, and the next push writes the count"}else{
$si=Get-Item -LiteralPath $sr -Force
if($si.Attributes.HasFlag([IO.FileAttributes]::ReparsePoint)){throw "$sr is a link"}
if(!$si.PSIsContainer){throw "$sr is not a folder"}
$sj=Join-Path $sr 'slots.json';$sk=Get-Item -LiteralPath $sj -Force -EA Ignore
if($sk -and ($sk.Attributes -band ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::ReparsePoint))){throw "$sj is not a plain file"}
foreach($f in Get-ChildItem -LiteralPath $sr -File -Force -Filter 'slots.json.*.tmp'){Drop $f.FullName}
$sn="$sj.$PID.tmp";$sc=[Text.Encoding]::UTF8.GetBytes('{"v":1,"slots":@COUNT@}')
$s=[IO.File]::Open($sn,'CreateNew','Write','None');try{$s.Write($sc,0,$sc.Length)}finally{$s.Dispose()}
[IO.File]::Move($sn,$sj,$true);Say slots @COUNT@}}
catch{if($sn){Drop $sn};Say note "$sw $($_.Exception.Message)"}
$st.u=0;$hp=Join-Path $dir 'gate-desktop-helper.exe';$hc="could not install ${hp}:";$ha=$null;$hi=''
function HFail($t){Fail "$t$gs"}
function HMine{if(!(Test-Path -LiteralPath $hp)){return 'missing'};try{if([GateFile]::Of($hp) -eq $hi){'mine'}else{'foreign'}}catch{'foreign'}}
function HBack($m){$w=HMine
if($w -eq 'foreign'){$t="$m; another desktop helper was placed meanwhile and was left as it is"
if($ha){$t+=", the previous desktop helper is at $ha"};HFail $t}
if(!$ha){if($w -eq 'mine'){try{Remove-Item -LiteralPath $hp -Force}catch{HFail "$m; the copy at $hp could not be removed: $($_.Exception.Message)"}}
HFail "$m; no earlier desktop helper existed"}
try{if($w -eq 'mine'){Move-Item -LiteralPath $ha -Destination $hp -Force}else{Move-Item -LiteralPath $ha -Destination $hp}}
catch{HFail "$m; the previous desktop helper is at $ha"}
HFail "$m; the previous desktop helper is back in place"}
try{$hs=if(Test-Path -LiteralPath $hp){Sha ([IO.File]::ReadAllBytes($hp))}else{''}}catch{HFail "$hc $($_.Exception.Message)"}
if($hs -ne '@HSHA@'){$ht="$hp.$PID.tmp";Drop $ht
try{$s=[IO.File]::Open($ht,'CreateNew','Write','None');try{$s.Write($hb,0,$hb.Length);$hi=[GateFile]::Id($s.SafeFileHandle)}finally{$s.Dispose()}}
catch{Drop $ht;HFail "$hc $($_.Exception.Message)"}
if($pin){$t=Judge $ht $xm 'change it';if($t){Drop $ht;HFail $t}}
if($hs){$ha="$hp.$(Get-Date -Format yyyyMMddHHmmss).$PID.old"
try{Move-Item -LiteralPath $hp -Destination $ha -Force}catch{Drop $ht;HFail "$hc $($_.Exception.Message)"}}
try{Move-Item -LiteralPath $ht -Destination $hp}catch{$m=$_.Exception.Message;Drop $ht;HBack "$hc $m"}
$ok=$false
try{$hh=[IO.File]::Open($hp,'Open','Read','Read')
try{$ok=([GateFile]::Id($hh.SafeFileHandle) -eq $hi) -and ((Hash $hh) -eq '@HSHA@')}finally{$hh.Dispose()}}
catch{HBack "$hc $($_.Exception.Message)"}
if(!$ok){HBack "$hc the installed copy does not match"}
Say helper-installed}elseif($pin){$t=Judge $hp $xm 'change it';if($t){HFail $t}}
$rg=$null
try{$gh=[IO.File]::Open($g,'Open','Read','Read')
try{if((Hash $gh) -eq '@SHA@'){$rg=@REGISTER@}else{Say unregistered 'gate.exe changed before registration'}}finally{$gh.Dispose()}}
catch{Say unregistered "gate.exe could not be held: $($_.Exception.Message)"}
if($rg){$f=@($rg.r|?{$_ -like 'gate-register: *'});$l=@($rg.r|?{"$_".Trim()})
if($rg.t){Say unregistered "it did not finish in $($rg.t) s"}
elseif($null -ne $rg.x){Say unregistered $rg.x}
elseif($rg.c -eq 0 -and $f.Count -and $f[-1] -match '^gate-register: registered (.+)$'){Say registered $Matches[1]}
elseif($f.Count -and $f[-1] -match '(?s)^gate-register: failed: (.*)$'){Say unregistered $Matches[1]}
elseif($l.Count){Say unregistered $l[-1]}else{Say unregistered "exit $($rg.c)"}}
function Seg($p){"$p" -ne '' -and !@("$p" -split '/'|?{!$_ -or $_ -in '.','..' -or $_ -match '[\\:\x00-\x1f]'}).Count}
function Under($b,$p){foreach($n in $p -split '/'){$b=[IO.Path]::Combine($b,$n)};$b}
function Lk($p){$i=Get-Item -LiteralPath $p -Force -EA Ignore;$i -and ($i.Attributes -band [IO.FileAttributes]::ReparsePoint)}
function Hop($tg,$m){$s=@("$m" -split '/');$q=$tg
for($j=0;$j -lt $s.Count-1;$j++){$q=[IO.Path]::Combine($q,$s[$j]);if(Lk $q){return ($s[0..$j] -join '/')}};''}
function Mfw($mf,$l){$mt="$mf.$PID.tmp";[IO.File]::WriteAllText($mt,(@($l|%{"$_`n"}) -join ''),[Text.UTF8Encoding]::new($false))
[IO.File]::Move($mt,$mf,$true)}
function Gone($tg,$m){if(Hop $tg $m){return};$mp=Under $tg $m;$it=Get-Item -LiteralPath $mp -Force -EA Ignore
if(!$it -or $it.PSIsContainer -or ($it.Attributes -band [IO.FileAttributes]::ReparsePoint)){return};Remove-Item -LiteralPath $mp -Force
$q=[IO.Path]::GetDirectoryName($mp)
while($q.Length -gt $tg.Length -and [IO.Path]::GetFileName($q) -ne 'node_modules' -and !(Lk $q) -and !@(Get-ChildItem -LiteralPath $q -Force).Count){
Remove-Item -LiteralPath $q -Force;$q=[IO.Path]::GetDirectoryName($q)}}
function Put($tg,$f){$fp=Under $tg $f.path;$s=@("$($f.path)" -split '/');$h=Hop $tg $f.path;if($h){throw "$h is a link on the builder"};$q=$tg
for($j=0;$j -lt $s.Count-1;$j++){$q=[IO.Path]::Combine($q,$s[$j])
if(Test-Path -LiteralPath $q -PathType Leaf){throw "$($s[0..$j] -join '/') is a file on the builder"}}
if(Test-Path -LiteralPath $fp -PathType Container){throw "$($f.path) is a folder on the builder"}
$b=[Convert]::FromBase64String($f.bytes)
if(Test-Path -LiteralPath $fp -PathType Leaf){if(Same $fp $b){return};[IO.File]::Delete($fp)}
[void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($fp));[IO.File]::WriteAllBytes($fp,$b)}
function Same($fp,$b){$d=[IO.Path]::GetDirectoryName($fp);$n=[IO.Path]::GetFileName($fp)
if(@([IO.Directory]::GetFiles($d,$n)|%{[IO.Path]::GetFileName($_)}) -cnotcontains $n){return $false}
if((Get-Item -LiteralPath $fp -Force).Length -ne $b.Length){return $false}
$o=[Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($fp))
[Convert]::ToHexString($o) -eq [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($b))}
function Pn($d){$w='pnpm install --frozen-lockfile'
try{$x=[Diagnostics.Process]::Start([Diagnostics.ProcessStartInfo]@{FileName='@PNPM@';Arguments='install --frozen-lockfile'
WorkingDirectory=$d;RedirectStandardOutput=1;RedirectStandardError=1;UseShellExecute=0})}catch{return "could not run pnpm: $($_.Exception.Message)"}
$o=$x.StandardOutput.ReadToEndAsync();$e=$x.StandardError.ReadToEndAsync()
if(!$x.WaitForExit(@PNPM_SECONDS@*1000)){try{$x.Kill($true)}catch{Say note "could not stop pnpm: $($_.Exception.Message)"}
[void]$x.WaitForExit(10000);return "$w did not finish in @PNPM_SECONDS@ s"}
$x.WaitForExit();if($x.ExitCode){$l=@("$($o.Result)`n$($e.Result)" -split '\r?\n'|?{"$_".Trim()});"$w exited $($x.ExitCode): $(if($l){$l[-1]})"}}
function Sync($t){$p=$t.path;$tg=Under $hr $p.Substring(2)
if(!(Test-Path -LiteralPath $tg)){[void][IO.Directory]::CreateDirectory($tg)}
if((Get-Item -LiteralPath $tg -Force).Attributes -band [IO.FileAttributes]::ReparsePoint){throw "$tg is a link"}
$rc=Join-Path $tg '.installed-from';$mf=Join-Path $tg '.installed-files';$ol='';$om=@()
if(Test-Path -LiteralPath $rc -PathType Leaf){$ol="$(@(-split "$(Get-Content -LiteralPath $rc -Raw)")[1])"}
if(Test-Path -LiteralPath $mf -PathType Leaf){$om=@([IO.File]::ReadAllLines($mf)|?{$_ -ne ''})}
foreach($m in $om){if(!(Seg $m)){throw ".installed-files names $m, which is not a relative path"}}
[IO.File]::Delete($rc);$nw=@{};foreach($f in @($t.files)){$nw["$($f.path)"]=1}
foreach($m in $om){if(!$nw.ContainsKey($m)){Gone $tg $m}}
$nl=@($t.files|%{"$($_.path)"});Mfw $mf @(@($om)+$nl|Sort-Object -Unique)
foreach($f in @($t.files)){Put $tg $f}
Mfw $mf $nl;$pi=''
if($t.lock -ne '-' -and ($t.lock -ne $ol -or !(Test-Path -LiteralPath (Join-Path $tg 'node_modules')))){
$env:Path=[Environment]::GetEnvironmentVariable('Path','Machine')+';'+[Environment]::GetEnvironmentVariable('Path','User')
$r=Pn $tg;if($r){throw $r};$pi=' packages installed'}
$tm="$rc.$PID.tmp";[IO.File]::WriteAllText($tm,"$($t.fingerprint) $($t.lock)",[Text.Encoding]::ASCII);[IO.File]::Move($tm,$rc,$true)
Say user-tool "$p $("$($t.fingerprint)".Substring(0,12))$pi"}
if($ut.Count){$hr=$env:USERPROFILE;if(!$hr){HFail 'USERPROFILE is not set'}}
foreach($t in $ut){$p="$($t.path)";if(!($p -match '^~/' -and (Seg $p.Substring(2)))){HFail "$p is not a home-relative folder"}
foreach($f in @($t.files)){if(!(Seg $f.path)){HFail "${p}: $($f.path) is not a relative path"}}}
foreach($t in $ut){try{Sync $t}catch{HFail "$($t.path): $($_.Exception.Message)"}}
exit 0
"#;

/// What a macOS builder's ssh line starts with: `/bin/sh` reading [`MAC_SCRIPT`] from stdin, the words after `--` its
/// arguments.
const MAC_SH: &str = "/bin/sh -s --";
/// How long [`MAC_SCRIPT`]'s `cargo build` may run before it and every process it started are killed: a cold build of
/// the box takes minutes.
const CARGO_BOUND: Duration = Duration::from_mins(30);
/// How long a macOS builder's build call may take before it is killed: [`CARGO_BOUND`] and 10 minutes more for the
/// checkout, the `--version` reads and the install around the build, so the script's own line for a build past its
/// bound reaches the PC.
const BUILD_BOUND: Duration = CARGO_BOUND.saturating_add(Duration::from_mins(10));
/// The file beside the installed gate that names the repo, commit and build id it was built from.
const SOURCE_FILE: &str = "source.json";
/// The ref a macOS builder's push lands the commit as, in `<root>/gate-push/src.git`.
const PUSHED_REF: &str = "refs/gate-push/src";
/// Why a macOS builder is not pushed to when there is no `source.json`.
const NO_SOURCE: &str = "no source.json beside the installed gate; reinstall it with tools/install.ps1";
/// Why a macOS builder is not pushed to when `source.json` says the installed gate was built from a dirty tree.
const DIRTY: &str = "the installed gate was built from uncommitted changes; commit them and reinstall";

/// The macOS builder script, POSIX sh run as `/bin/sh -s -- prepare <root> <count>` or `/bin/sh -s -- build <root> <sha>
/// <id> <version>` with this text on stdin. Its body is one function called on the last line, so a stream cut short runs
/// nothing; it reads nothing more from stdin, ignores `SIGPIPE` and `SIGHUP`, so a PC that went away never stops it
/// midway, runs in the C locale, and says what it did on `gate-push: ` lines whose write failures it ignores. It checks
/// every argument again, refuses a builder without `/usr/bin/perl`, removes every `GIT_*` variable, sets
/// `GIT_CEILING_DIRECTORIES` to the root, points git at no global or system config and at no replace refs, and reads
/// the login shell's `PATH` as the box does; the file tools it runs (`stat`, `mv`, `find`, `cp`, `rm`, `mkdir`,
/// `chmod`) are named by their macOS paths, so a GNU tool first on that `PATH` is never taken. It refuses a builder
/// without git, cc or cargo, a git or cc in `/usr/bin` counting only when `xcode-select -p` finds the developer tools
/// those stubs run. It makes the root 0700 when missing and judges it as the box does, makes `<root>/bin` and
/// `<root>/gate-push` 0700 when missing, and takes `gate-push/push.lock` with `/usr/bin/lockf` on descriptor 9, not
/// waiting. `push.lock`, `build.log` and `building` are each refused when they are anything but a plain file with one
/// name. Every git call closes descriptor 9 and runs with no automatic gc or maintenance, no file-system monitor and no
/// hooks, so nothing git leaves running holds the lock. Every bounded call runs in a process group of its own, killed
/// whole at its bound, and is said as status 142 then.
///
/// Both steps make the bare `gate-push/src.git` when missing, its files 0600, and judge it as every push folder; one
/// that is there but not a bare repository, as an interrupted `git init --bare` leaves it, `prepare` makes again with a
/// note and `build` fails on. Both delete the ref locks under `src.git/refs` and its `packed-refs.lock`, `HEAD.lock`
/// and `config.lock` older than 30 minutes, which a git push or a config write cut short leaves, and turn off its
/// automatic gc, writing each setting only when it differs, so no gc a git push starts prunes objects the checkout
/// borrows. `prepare`, whose count must be a whole number 1 to 64, removes every `<root>/slots.json.*.tmp`, then, unless
/// `<root>/slots.json` is a folder or a link, which it says in a `note` and leaves, writes `{"v":1,"slots":<count>}` to
/// `<root>/slots.json.<pid>.tmp`, 0600 by the umask, and moves it over `<root>/slots.json` by force, saying `slots` and
/// the count, or for a write or move that fails a `note` after removing its temp; it then says `version` and the
/// installed `gate-box`'s version, empty when there is none or it is a link, then `ready`. `build`, under the lock to
/// its end, refuses a `bin/gate-box` that is a link or a folder, sweeps `bin/gate-box.*.tmp`, wipes `gate-push/target`
/// when the `building` marker a build killed by something but its own bound left is there, and readies the checkout `gate-push/src`: it makes its
/// `.git` afresh, a repo borrowing `src.git`'s objects, then
/// fetches, checks out and cleans the pushed ref, and on a failure of those says a note, removes the checkout and
/// readies it once more. It checks the checkout is `<sha>` and differs from it in no file, then builds `gate-box-unix`
/// from `/`, so no cargo config or toolchain file above the checkout is read, with `GATE_BUILD_ID=<id>` into
/// `gate-push/target`, with no features, the user's `RUSTFLAGS` and wrappers set empty, which overrides cargo's config,
/// and no `CARGO_BUILD_*`, bounded at [`CARGO_BOUND`]. It copies the binary cargo names to a fresh
/// `bin/gate-box.<pid>.tmp`, requires its `--version` to be `gate <version>`, and renames it over `bin/gate-box`
/// without following a link there, saying `replaced` and the old version when one answered, then `installed`. Every
/// `--version` read is bounded at 30 s.
const MAC_SCRIPT: &str = r#"
main() {
exec </dev/null
trap '' PIPE HUP
umask 077
LC_ALL=C
export LC_ALL
say() { printf 'gate-push: %s\n' "$*" 2>/dev/null || :; }
fail() { say "failed $*"; exit 1; }
bounded() {
/usr/bin/perl -e '
my $t = shift; my $p = fork; defined $p or exit 127;
if (!$p) { setpgrp(0, 0); exec { $ARGV[0] } @ARGV or exit 127 }
setpgrp($p, $p);
$SIG{ALRM} = sub { kill "KILL", -$p; waitpid $p, 0; exit 142 };
alarm $t; waitpid $p, 0; alarm 0;
exit($? & 127 ? 128 + ($? & 127) : $? >> 8)' "$@"
}
version_of() {
if [ -L "$1" ] || [ ! -f "$1" ]; then return 0; fi
l=$(bounded 30 "$1" --version 9>&- 2>/dev/null | head -n 1)
case $l in 'gate '*) printf '%s' "${l#gate }";; esac
}
folder() {
if [ -L "$1" ]; then fail "could not create the folder $1: it is a symbolic link"; fi
if [ ! -e "$1" ]; then /bin/mkdir -m 700 "$1" || fail "could not create the folder $1"; fi
[ -d "$1" ] || fail "could not create the folder $1: it is not a folder"
owned "$1" || fail "could not create the folder $1: it is not owned by $user"
}
owned() { [ -n "$(/usr/bin/find "$1" -prune -user "$uid" 2>/dev/null)" ]; }
plain() {
if [ -L "$1" ]; then fail "$1 is a link"; fi
if [ -e "$1" ]; then
[ -f "$1" ] || fail "$1 is not a plain file"
[ "$(/usr/bin/stat -f %l "$1" 2>/dev/null)" = 1 ] || fail "$1 is a link"
fi
}
# No user-writable config or template reaches the fresh src/.git, so a script-text test alone pins core.hooksPath here.
g() { git -c gc.auto=0 -c maintenance.auto=false -c core.fsmonitor=false -c core.hooksPath=/dev/null "$@" 9>&-; }
tool() {
t=$(command -v "$1") || fail "the builder has no $1; $2"
case $t in /usr/bin/*) xcode-select -p >/dev/null 2>&1 || fail "the builder has no $1; $2";; esac
}
locks() { f=$1; shift; if [ -d "$f" ]; then /usr/bin/find "$f" "$@" -type f -exec /bin/rm -f {} + 2>>build.log; fi; }
setting() {
[ "$(g --git-dir=src.git config --local --get "$1" 2>>build.log)" = "$2" ] ||
g --git-dir=src.git config --local "$1" "$2" >>build.log 2>&1
}
readied() {
folder "$gp/src"
if [ -L src/.git ] || { [ -e src/.git ] && [ ! -d src/.git ]; }; then fail "$gp/src/.git is not a plain folder"; fi
why="could not remove $gp/src/.git"
/bin/rm -rf src/.git || return 1
why="git init $gp/src failed"
g init -q src >>build.log 2>&1 || return 1
why="could not write $gp/src/.git/objects/info/alternates"
printf '%s\n' ../../../src.git/objects >src/.git/objects/info/alternates || return 1
why="git fetch into $gp/src failed"
g -C src fetch -q --no-tags ../src.git '+refs/gate-push/src:refs/gate-push/src' >>build.log 2>&1 || return 1
why="git checkout in $gp/src failed"
g -C src -c core.autocrlf=false checkout -q -f --detach refs/gate-push/src >>build.log 2>&1 || return 1
why="git clean in $gp/src failed"
g -C src clean -q -ffdx >>build.log 2>&1
}
clt='install the Xcode Command Line Tools (xcode-select --install)'
case ${1-} in
prepare) [ "$#" = 3 ] || fail "the push sent $# words, not 3";;
build) [ "$#" = 5 ] || fail "the push sent $# words, not 5";;
*) fail 'the push sent no step this script knows';;
esac
mode=$1 root=$2
case $root in /*) ;; *) fail "the root $root is not an absolute path";; esac
case $root in */|*//*|*/./*|*/../*|*/.|*/..|*[!A-Za-z0-9._/-]*) fail "the root $root is not one a macOS builder may have";; esac
if [ "$mode" = build ]; then
sha=$3 id=$4 version=$5
case $sha in *[!0-9a-f]*) fail "the commit $sha is not 40 lower-case hex digits";; esac
[ "${#sha}" = 40 ] || fail "the commit $sha is not 40 lower-case hex digits"
case $id in ''|*[!0-9a-f]*) fail "the build id $id does not start the commit $sha";; esac
case $sha in "$id"*) ;; *) fail "the build id $id does not start the commit $sha";; esac
[ "${#id}" -ge 12 ] || fail "the build id $id does not start the commit $sha"
num=${version%"+$id"}
case $num in *[!0-9.]*|.*|*.|*..*|*.*.*.*) num='';; *.*.*) ;; *) num='';; esac
[ -n "$num" ] && [ "$num+$id" = "$version" ] || fail "the version $version is not <x.y.z>+$id"
else
count=$3
case $count in ''|0*|*[!0-9]*) fail "the slot count $count is not a whole number from 1 to 64";; esac
[ "$count" -le 64 ] 2>/dev/null || fail "the slot count $count is not a whole number from 1 to 64"
fi
[ -x /usr/bin/perl ] || fail 'the builder has no /usr/bin/perl'
for v in $(env | sed -n 's/^\(GIT_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
GIT_CEILING_DIRECTORIES=$root
GIT_CONFIG_GLOBAL=/dev/null
GIT_CONFIG_NOSYSTEM=1
GIT_NO_REPLACE_OBJECTS=1
# No replace ref reaches a fresh src/.git fetching one sha, so a script-text test alone pins this export.
export GIT_CEILING_DIRECTORIES GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM GIT_NO_REPLACE_OBJECTS
user=$(id -un)
uid=$(id -u)
# shellcheck disable=SC2016 # the login shell expands its own PATH
p=$(bounded 30 "${SHELL:-/bin/zsh}" -l -c 'printf "\n@gate-path@%s@gate-path@\n" "$PATH"' 2>/dev/null |
sed -n 's/^@gate-path@\(.*\)@gate-path@$/\1/p' | tail -n 1)
if [ -n "$p" ]; then PATH=$p; export PATH; else say "note could not read the login shell's PATH; using the ssh PATH"; fi
tool git "$clt"
tool cc "$clt"
tool cargo 'run install-macos.sh --only "Rust"'
if [ -L "$root" ]; then fail "$root is a symbolic link"; fi
if [ ! -e "$root" ]; then /bin/mkdir -p -m 700 "$root" || fail "could not create the folder $root"; fi
[ -d "$root" ] || fail "$root is not a folder"
m=$(/usr/bin/stat -f %Lp "$root") || fail "could not read $root"
case $m in *00) ;; *) fail "$root is not owned by $user or is open to others";; esac
owned "$root" || fail "$root is not owned by $user or is open to others"
folder "$root/bin"
gp=$root/gate-push
folder "$gp"
lock=$gp/push.lock
plain "$lock"
[ -x /usr/bin/lockf ] || fail 'the builder needs macOS 15 or later (/usr/bin/lockf)'
command exec 9>>"$lock" || fail "could not lock $gp"
/usr/bin/lockf -s -t 0 9
case $? in 0) ;; 75) fail 'another gate push is installing on this builder';; *) fail "could not lock $gp";; esac
cd "$gp" || fail "could not enter $gp"
plain "$gp/build.log"
plain "$gp/building"
box=$root/bin/gate-box
if [ ! -e src.git ] && [ ! -L src.git ]; then
g init -q --bare --shared=0600 src.git >>build.log 2>&1 || fail "git init --bare $gp/src.git failed; see $gp/build.log"
fi
folder "$gp/src.git"
if [ "$(g --git-dir=src.git rev-parse --is-bare-repository 2>>build.log)" != true ]; then
[ "$mode" = prepare ] || fail "$gp/src.git is not a repository"
say "note $gp/src.git is not a repository; making it again"
/bin/rm -rf src.git || fail "could not remove $gp/src.git"
g init -q --bare --shared=0600 src.git >>build.log 2>&1 || fail "git init --bare $gp/src.git failed; see $gp/build.log"
fi
locks src.git/refs -name '*.lock' -mmin +30
locks src.git -maxdepth 1 '(' -name packed-refs.lock -o -name HEAD.lock -o -name config.lock ')' -mmin +30
{ setting receive.autogc false && setting gc.auto 0; } || fail "could not turn off gc in $gp/src.git; see $gp/build.log"
if [ "$mode" = prepare ]; then
sj=$root/slots.json
st=$root/slots.json.$$.tmp
/bin/rm -f "$root"/slots.json.*.tmp
if [ -d "$sj" ] || [ -L "$sj" ]; then say "note no slot count written: $sj is not a plain file"
elif printf '{"v":1,"slots":%s}\n' "$count" >"$st" && /bin/mv -f "$st" "$sj"; then say "slots $count"
else /bin/rm -f "$st"; say "note no slot count written: could not write $sj"; fi
say "version $(version_of "$box")"
say ready
exit 0
fi
true >build.log || fail "could not write $gp/build.log"
if [ -L "$box" ]; then fail "$box is a symbolic link"; fi
if [ -d "$box" ]; then fail "$box is a folder"; fi
/bin/rm -f "$root"/bin/gate-box.*.tmp
if [ -e building ]; then /bin/rm -rf target || fail "could not wipe $gp/target after an interrupted build"; fi
if ! readied; then
say "note $why; making $gp/src again"
/bin/rm -rf src || fail "could not remove $gp/src after: $why"
readied || fail "$why; see $gp/build.log"
fi
g -C src update-index -q --refresh >>build.log 2>&1
g -C src diff-index --quiet HEAD -- 2>>build.log || fail "the checkout in $gp/src differs from its commit; see $gp/build.log"
head=$(g -C src rev-parse HEAD 2>>build.log) || fail "git rev-parse in $gp/src failed; see $gp/build.log"
[ "$head" = "$sha" ] || fail "the pushed commit is $head, not $sha"
plain "$gp/building"
true >building || fail "could not write $gp/building"
RUSTFLAGS='' RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER=''
export RUSTFLAGS RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER
unset CARGO_ENCODED_RUSTFLAGS
for v in $(env | sed -n 's/^\(CARGO_BUILD_[A-Za-z0-9_]*\)=.*/\1/p'); do unset "$v"; done
GATE_BUILD_ID=$id
export GATE_BUILD_ID
out=$(cd / && bounded 1800 cargo build --release --locked --manifest-path "$gp/src/Cargo.toml" -p gate-box-unix \
--target-dir "$gp/target" --message-format=json 2>>"$gp/build.log")
rc=$?
printf '%s\n' "$out" >>build.log
if [ "$rc" -lt 128 ] || [ "$rc" = 142 ]; then /bin/rm -f building; fi
if [ "$rc" = 142 ]; then fail "cargo build did not finish in 1800 s; see $gp/build.log"; fi
[ "$rc" = 0 ] || fail "cargo build exited $rc; see $gp/build.log"
exe=$(printf '%s\n' "$out" | grep '"reason":"compiler-artifact"' | grep '"name":"gate-box"' |
sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | tail -n 1)
case $exe in "$gp/target/"*) ;; *) fail "cargo named no gate-box under $gp/target; see $gp/build.log";; esac
[ -f "$exe" ] || fail "cargo named $exe, which is not a file"
tmp=$root/bin/gate-box.$$.tmp
trap '/bin/rm -f "$tmp"' EXIT
/bin/rm -f "$tmp"
/bin/cp "$exe" "$tmp" || fail "could not copy $exe to $tmp"
/bin/chmod 700 "$tmp" || fail "could not make $tmp runnable"
new=$(version_of "$tmp")
[ "$new" = "$version" ] || fail "the built gate-box says gate $new, not gate $version"
old=$(version_of "$box")
/bin/mv -fh "$tmp" "$box" || fail "could not move $tmp to $box"
if [ -n "$old" ]; then say "replaced $old"; fi
say "installed $new"
exit 0
}
main "$@"
"#;

/// Runs `gate push` and returns its exit status.
pub(crate) fn push(request: &PushRequest, environment: &Environment, console: &mut Console) -> u32 {
    let variables: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let prepared = match prepared(environment, &variables, request.seams.register_ok, place(request.seams.ssh.is_some())) {
        Ok(prepared) => prepared,
        Err(line) => {
            console.err(&line);
            return u32::from(FAILED_STATUS);
        }
    };
    let ssh = match &request.seams.ssh {
        Some(stub) => std::path::absolute(stub).map_err(|error| format!("cannot run {}: {error}", stub.display())),
        None => prepared.ssh.clone(),
    };
    let bound = request.seams.bound_ms.map_or(BOUND, Duration::from_millis);
    let tools = Tools::read(&prepared.config, console);
    let mut status = if tools.failed { u32::from(FAILED_STATUS) } else { 0 };
    let windows_bound = builder_bound(request.seams.bound_ms, &tools.prints);
    for builder in &prepared.builders {
        let input = prepared.input_of(builder, &tools);
        if windows_pushed(&prepared, builder, (&ssh, &variables, windows_bound), &input, console) {
            status = u32::from(FAILED_STATUS);
        }
    }
    let paths = tools.paths();
    if !paths.is_empty() {
        for mac in &prepared.macs {
            let host = &mac.alias;
            console.err(&format!(
                "push: {host}: user tools are not synced to macOS builders: {}",
                paths.join(", ")
            ));
        }
    }
    if let Some(source) = prepared.source {
        let source = source.and_then(|source| held(&source, &variables).map(|()| source));
        let push = MacPush {
            ssh: &ssh,
            source: &source,
            variables: &variables,
            version: &prepared.raw_version,
            bound,
            build_bound: request.seams.bound_ms.map_or(BUILD_BOUND, Duration::from_millis),
        };
        for mac in &prepared.macs {
            if mac_pushed(mac, &push, console) {
                status = u32::from(FAILED_STATUS);
            }
        }
    }
    clear_push_pending(&prepared.bin, &prepared.raw_version, console);
    swept(&ssh, environment, console);
    status
}

/// How often the push-pending marker's clear tries `push.lock` again while an install holds it, and for how long.
const CLEAR_LOCK_RETRY: Duration = Duration::from_millis(200);
const CLEAR_LOCK_BOUND: Duration = Duration::from_secs(10);

/// Clears the push-pending marker in `bin` ([`installed::PUSH_PENDING_FILE`]) once a push of the gate `raw_version` has
/// sent it to every builder, before the prune sweep, under `bin`'s `push.lock`, tried again every [`CLEAR_LOCK_RETRY`]
/// for up to [`CLEAR_LOCK_BOUND`] while an install holds it: a marker naming that version goes, saying nothing; one
/// naming another build, a later install's, stays, said; none is nothing. A marker that cannot be read or removed, or a
/// lock never taken, is said and left to expire. The push's status is never changed by any of it.
fn clear_push_pending(bin: &Path, raw_version: &str, console: &mut Console) {
    let cleared = lock_to_clear(bin).and_then(|lock| {
        let ended = cleared_under_lock(bin, raw_version, console);
        drop(lock);
        ended
    });
    if let Err(why) = cleared {
        console.err(&format!(
            "push: could not clear the push-pending marker: {why}; it expires within 10 minutes"
        ));
    }
}

/// `bin`'s `push.lock` for the push-pending marker's clear, tried again every [`CLEAR_LOCK_RETRY`] for up to
/// [`CLEAR_LOCK_BOUND`] while an install holds it; else why it was not taken.
fn lock_to_clear(bin: &Path) -> Result<File, String> {
    let begun = std::time::Instant::now();
    loop {
        match local_lock(bin) {
            Ok(lock) => return Ok(lock),
            Err(Unlocked::Installing) if begun.elapsed() < CLEAR_LOCK_BOUND => thread::sleep(CLEAR_LOCK_RETRY),
            Err(unlocked) => return Err(unlocked.why()),
        }
    }
}

/// The push-pending marker in `bin`, `push.lock` held: removed when it names `raw_version`, said and kept when it names
/// another build, nothing when there is none; else why it could not be read or removed.
fn cleared_under_lock(bin: &Path, raw_version: &str, console: &mut Console) -> Result<(), String> {
    let path = bin.join(installed::PUSH_PENDING_FILE);
    match installed::read_push_pending(&path)? {
        None => Ok(()),
        Some(marker) if marker.version == raw_version => fs::remove_file(&path).map_err(|error| format!("cannot remove {}: {error}", path.display())),
        Some(other) => {
            console.err(&format!(
                "push: left the push-pending marker for gate {}: this push sent gate {raw_version}",
                escaped(&other.version)
            ));
            Ok(())
        }
    }
}

/// Pushes `prepared` to the Windows builder `builder` through `ssh`, each call with `variables` as its environment and
/// bounded at `bound`, fed `input`, saying its lines; whether it failed.
fn windows_pushed(
    prepared: &Prepared,
    builder: &Windows,
    (ssh, variables, bound): (&Result<PathBuf, String>, &[(OsString, OsString)], Duration),
    input: &str,
    console: &mut Console,
) -> bool {
    let host = &builder.alias;
    console.out(&format!("push: {host}: sending gate {}", prepared.version));
    let heard = match ssh {
        Ok(program) => called(&Call {
            program,
            args: ssh_words(host, &prepared.line, Wire::Plain),
            input: input.as_bytes(),
            variables,
            bound,
        }),
        Err(why) => Heard::failed(why.clone()),
    };
    let said = said(host, &prepared.version, &heard, bound);
    for line in &said.notes {
        console.err(line);
    }
    for line in &said.out {
        console.out(line);
    }
    if let Some(line) = &said.failure {
        console.err(line);
        return true;
    }
    false
}

/// The prune sweep after a push, quiet when there is no worktree record, through the ssh the push called its builders
/// with; its status is dropped, as it never changes the push's.
fn swept(ssh: &Result<PathBuf, String>, environment: &Environment, console: &mut Console) {
    let request = PruneRequest {
        seams: PruneSeams::default(),
        quiet: true,
    };
    let transport = |_: &Config| {
        ssh.clone()
            .map(|program| Box::new(Ssh { program }) as Box<dyn Transport>)
            .map_err(|why| format!("gate: prune: {why}"))
    };
    prune_cmd::prune_through(&request, environment, transport, console);
}

/// What every builder is sent: the Windows builders, what [`SCRIPT`]'s slots hold but the root and the count, which are
/// each builder's own, the exe and the helper as every call is fed them, the exe's version as shown and as read, and the
/// ssh line; then the macOS builders and, when there are any, what `source.json` says the installed gate was built
/// from, or why it cannot be used; the ssh the routing file names ([`Config::ssh`]), else the one found along the
/// gate's own `PATH`, or why it cannot be used or found; and the routing file as read.
struct Prepared {
    builders: Vec<Windows>,
    ssh: Result<PathBuf, String>,
    sha: String,
    helper_sha: String,
    register: String,
    place: Place<'static>,
    payload: Payload,
    version: String,
    line: String,
    raw_version: String,
    macs: Vec<Mac>,
    source: Option<Result<Source, String>>,
    config: Config,
    /// The installed gate's folder, which holds `push.lock` and the push-pending marker.
    bin: PathBuf,
}

impl Prepared {
    /// What the Windows builder `builder`'s call is fed: [`pushed_input`] with its root and its count in the slots, and
    /// the user tools line of `tools` ([`Tools::line`]), the same for every builder.
    fn input_of(&self, builder: &Windows, tools: &Tools<'_>) -> String {
        let root = root_expression(self.place, &builder.root);
        let slots = Slots {
            sha: &self.sha,
            helper_sha: &self.helper_sha,
            register: &self.register,
            place: self.place,
            root: &root,
            count: builder.count,
        };
        pushed_input(&slots, &self.payload, &tools.line())
    }
}

/// The PowerShell expression [`ROOT_SLOT`] holds for a builder whose root is `root`, installed into `place`: the
/// place's own root when it has one, else `root` as a single-quoted string, each `'` in it doubled.
fn root_expression(place: Place<'_>, root: &str) -> String {
    place.root.map_or_else(|| format!("'{}'", root.replace('\'', "''")), str::to_owned)
}

/// The builders a push reaches: `host` and each `hosts` entry, Windows builders, then the macOS `builders` entries; and
/// the ssh the routing file names, else the one found along the gate's own `PATH`, or why it cannot be used or found;
/// and the routing file itself.
struct Listed {
    hosts: Vec<Windows>,
    macs: Vec<Mac>,
    ssh: Result<PathBuf, String>,
    config: Config,
}

/// A Windows builder the push installs gate on: its alias, its remote root and its slot count.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Windows {
    alias: String,
    root: String,
    count: u32,
}

/// A macOS `builders` entry the push builds `gate-box` on: its alias, its root and its slot count.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mac {
    alias: String,
    root: String,
    count: u32,
}

/// What the installed gate was built from, as `source.json` says it: the repo, the commit and the build id, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    repo_root: PathBuf,
    commit: String,
    build_id: String,
}

/// What every macOS builder's push uses: the ssh found or why there is none, the source or why it cannot be used, the
/// environment of every call, the installed gate's version as read, and the bounds of the prepare and git calls and of
/// the build call.
struct MacPush<'a> {
    ssh: &'a Result<PathBuf, String>,
    source: &'a Result<Source, String>,
    variables: &'a [(OsString, OsString)],
    version: &'a str,
    bound: Duration,
    build_bound: Duration,
}

/// The push's builders, exe, desktop helper and line, read from `LOCALAPPDATA`, the exe's version read with `variables`
/// as its environment, each builder's registration done as [`register_command`] says for `register_ok`, installed into
/// `place`; else the line saying why there is nothing to push or nowhere to push it.
fn prepared(
    environment: &Environment,
    variables: &[(OsString, OsString)],
    register_ok: Option<bool>,
    place: Place<'static>,
) -> Result<Prepared, String> {
    let no_folder = || "push: no remote.json: LOCALAPPDATA is not an absolute folder".to_owned();
    // `<LOCALAPPDATA>\gate\bin\gate.exe`: its folder is `bin`, and that folder's is the gate's.
    let exe = installed_gate(environment).ok_or_else(no_folder)?;
    let bin = exe.parent().ok_or_else(no_folder)?;
    let gate = bin.parent().ok_or_else(no_folder)?;
    let Listed {
        hosts: builders,
        macs,
        ssh,
        config,
    } = builders(&gate.join("remote.json"))?;
    // The lock tools/install.ps1 holds while it replaces and checks the exe and the helper, held for their reads and the
    // version only; with no bin folder there is no exe, which the read says.
    let lock = if bin.is_dir() {
        Some(local_lock(bin).map_err(|unlocked| unlocked.line())?)
    } else {
        None
    };
    let bytes = installed(&exe)?;
    let helper = installed_helper(&bin.join(gate_desktop::HELPER_FILE))?;
    let raw_version = local_version(&exe, variables).map_err(|why| format!("push: {why}"))?;
    let source = (!macs.is_empty()).then(|| source_of(&bin.join(SOURCE_FILE), &raw_version));
    let version = shown(&raw_version);
    drop(lock);
    Ok(Prepared {
        builders,
        ssh,
        sha: sha256_hex(&bytes),
        helper_sha: sha256_hex(&helper),
        register: register_command(register_ok),
        place,
        payload: Payload::of(&bytes, &helper),
        line: push_line(),
        version,
        raw_version,
        macs,
        source,
        config,
        bin: bin.to_owned(),
    })
}

/// What [`SCRIPT`]'s slots hold for one builder's push: the exe's SHA-256, the desktop helper's, the command that
/// registers the desktop task, where the builder installs them, the expression of its remote root ([`ROOT_SLOT`]) and
/// its slot count ([`COUNT_SLOT`]).
struct Slots<'a> {
    sha: &'a str,
    helper_sha: &'a str,
    register: &'a str,
    place: Place<'a>,
    root: &'a str,
    count: u32,
}

/// Where [`SCRIPT`] installs, each as its slot's text: the folder's expression ([`DIR_SLOT`]) and the Program Files
/// folder the builder must have, or empty for none ([`PROGRAM_FILES_SLOT`]); and the expression of the remote root
/// every builder's slot count goes to, `None` for each builder's own root ([`root_expression`]).
#[derive(Clone, Copy)]
struct Place<'a> {
    dir: &'a str,
    program_files: &'a str,
    root: Option<&'a str>,
}

/// The exe and the desktop helper as every builder's call is fed them, each [`gzipped`] once for the whole push.
struct Payload {
    exe: String,
    helper: String,
}

impl Payload {
    fn of(exe: &[u8], helper: &[u8]) -> Payload {
        Payload {
            exe: gzipped(exe),
            helper: gzipped(helper),
        }
    }
}

/// Where a push installs: [`PER_USER`] when `ssh_seam`, the `--test-push-ssh` seam, stands in for ssh, else
/// [`PROGRAM_FILES`].
fn place(ssh_seam: bool) -> Place<'static> {
    if ssh_seam { PER_USER } else { PROGRAM_FILES }
}

/// What a builder's call is fed for the exe and the helper of `payload`, whose SHA-256s `slots` holds: [`script_line`],
/// then the gzipped exe, then the gzipped helper, then `tools`, the builder's user tools line ([`tools_line`]), each on
/// a line of its own.
fn pushed_input(slots: &Slots<'_>, payload: &Payload, tools: &str) -> String {
    format!("{}\n{}\n{}\n{tools}", script_line(slots), payload.exe, payload.helper)
}

/// The user tools line a builder is fed for `tools`, each a home-relative path and this PC's print of it: the UTF-8 JSON
/// `{"tools":[{"path","fingerprint","lock","files":[{"path","bytes"}]}]}`, each file's bytes as base64, [`gzipped`].
/// Each tool's files keep the print's order, which is the order the builder writes them in, so an installed tool's
/// `current` lands last. It always holds `tools`, empty for a builder that syncs none.
fn tools_line(tools: &[(&str, &Print)]) -> String {
    let tools: Vec<Value> = tools
        .iter()
        .map(|(path, print)| {
            let files: Vec<Value> = print
                .files
                .iter()
                .map(|(file, bytes)| json!({ "path": file, "bytes": STANDARD.encode(bytes) }))
                .collect();
            json!({ "path": path, "fingerprint": print.fingerprint, "lock": print.lock, "files": files })
        })
        .collect();
    gzipped(json!({ "tools": tools }).to_string().as_bytes())
}

/// How long one Windows builder's call may take when it syncs the user tools of `prints`: [`BOUND`], and
/// [`PNPM_BOUND`] more for each tool with a lock, whose packages the call may install; `bound_ms`, the
/// `--test-push-bound-ms` seam's, in place of the whole when it is given.
fn builder_bound(bound_ms: Option<u64>, prints: &[(String, Print)]) -> Duration {
    bound_ms.map_or_else(
        || {
            let locked = prints.iter().filter(|(_, print)| print.lock != "-").count();
            BOUND + PNPM_BOUND * u32::try_from(locked).unwrap_or(u32::MAX)
        },
        Duration::from_millis,
    )
}

/// The routing file's user tools as a push syncs them: its `userTools` table, empty when it cannot be used, this PC's
/// print of each of its paths that could be read, and whether the table or a print failed, which fails the push.
struct Tools<'a> {
    table: &'a [(String, Vec<UserTool>)],
    prints: Vec<(String, Print)>,
    failed: bool,
}

impl<'a> Tools<'a> {
    /// The user tools of `config`, each path printed once, saying on stderr a table that cannot be used and each copy on
    /// this PC that cannot be read.
    fn read(config: &'a Config, console: &mut Console) -> Tools<'a> {
        let mut tools = Tools {
            table: &[],
            prints: Vec::new(),
            failed: false,
        };
        match config.all_user_tools() {
            Ok(table) => tools.table = table,
            Err(problem) => {
                console.err(&format!("push: remote.json userTools cannot be used: {problem}; no user tool synced"));
                tools.failed = true;
                return tools;
            }
        }
        for tool in tools.used() {
            match tool_print(&tool) {
                Ok(print) => tools.prints.push((tool.path, print)),
                Err(why) => {
                    console.err(&format!("push: cannot read this PC's {}: {why}; not synced", escaped(&tool.path)));
                    tools.failed = true;
                }
            }
        }
        tools
    }

    /// Every distinct path of the table with its kind, in table order ([`Tools::paths`]); a usable table gives one path
    /// one kind.
    fn used(&self) -> Vec<UsedTool> {
        let table = self.table.iter().flat_map(|(_, tools)| tools);
        self.paths()
            .into_iter()
            .filter_map(|path| table.clone().find(|tool| tool.path == path))
            .map(|tool| UsedTool {
                path: tool.path.clone(),
                kind: tool.kind,
            })
            .collect()
    }

    /// Every distinct path of the table, in table order.
    fn paths(&self) -> Vec<&'a str> {
        let mut paths: Vec<&'a str> = Vec::new();
        for tool in self.table.iter().flat_map(|(_, tools)| tools) {
            if !paths.contains(&tool.path.as_str()) {
                paths.push(&tool.path);
            }
        }
        paths
    }

    /// The user tools line every Windows builder is fed ([`tools_line`]): each tool of the table this PC's copy of
    /// could be printed, in table order. A run pinned to any Windows builder checks its copies, so each gets them all.
    fn line(&self) -> String {
        let chosen: Vec<(&str, &Print)> = self.prints.iter().map(|(path, print)| (path.as_str(), print)).collect();
        tools_line(&chosen)
    }
}

/// This PC's print of the user tool `tool` by its kind ([`user_tool::shipped`]): a git folder's tracked files as `git
/// ls-files -z` run in its folder lists them, git found from that folder and bounded at [`VERSION_BOUND`], or an
/// installed folder's layout in its shipping order; else why it cannot be read.
fn tool_print(tool: &UsedTool) -> Result<Print, String> {
    user_tool::shipped(tool, |folder| {
        git::Git::find(folder)?
            .output_bytes_within(&git::Call::plain(folder, &["ls-files", "-z"], VERSION_BOUND), git::OUTPUT_CAP)
            .map_err(String::from)
    })
}

/// [`SCRIPT`] with `slots` put in, and [`PNPM`] for [`PNPM_SLOT`].
fn filled(slots: &Slots<'_>) -> String {
    filled_with(slots, PNPM)
}

/// [`SCRIPT`] with `slots` put in, and `pnpm` for [`PNPM_SLOT`]: only a unit test gives another program.
fn filled_with(slots: &Slots<'_>, pnpm: &str) -> String {
    SCRIPT
        .replace(PNPM_SECONDS_SLOT, &PNPM_BOUND.as_secs().to_string())
        .replace(PNPM_SLOT, pnpm)
        .replace(SHA_SLOT, slots.sha)
        .replace(HELPER_SHA_SLOT, slots.helper_sha)
        .replace(REGISTER_SLOT, slots.register)
        .replace(DIR_SLOT, slots.place.dir)
        .replace(PROGRAM_FILES_SLOT, slots.place.program_files)
        .replace(ROOT_SLOT, slots.root)
        .replace(COUNT_SLOT, &slots.count.to_string())
}

/// [`filled`] as base64 of its UTF-8: one line, as [`BOOTSTRAP`] reads it.
fn script_line(slots: &Slots<'_>) -> String {
    STANDARD.encode(filled(slots))
}

/// The command the builder registers the desktop task with: [`REGISTER`], or, given `register_ok` by the
/// `--test-push-register` seam, the same with the box's `--test-box-register` seam before the verb, so no test reaches
/// the Task Scheduler.
fn register_command(register_ok: Option<bool>) -> String {
    match register_ok {
        None => REGISTER.to_owned(),
        Some(ok) => format!("Reg $g 'box --test-box-register {} register-desktop' 60", if ok { "ok" } else { "fail" }),
    }
}

/// `exe`'s gzip at the best level, as base64 text.
#[expect(clippy::expect_used, reason = "gzip written into a Vec has no write that can fail")]
fn gzipped(exe: &[u8]) -> String {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(exe).expect("writing into a Vec cannot fail");
    let gzip = encoder.finish().expect("finishing into a Vec cannot fail");
    STANDARD.encode(gzip)
}

/// The builders the routing file at `path` names, read as routing reads it; else the line saying it is missing or why
/// it is ignored, a bad `hosts` included.
fn builders(path: &Path) -> Result<Listed, String> {
    let ignored = |reason: &str| format!("push: ignored {}: {reason}", path.display());
    match read_remote_json(path) {
        Ok(None) => Err(format!("push: no remote.json at {}", path.display())),
        Err(problem) => Err(ignored(&problem.reason)),
        Ok(Some(config)) => {
            let hosts = config.builders().map(<[String]>::to_vec).map_err(ignored)?;
            let macs = macs_of(&config, &hosts);
            let hosts = hosts.into_iter().map(|alias| windows_of(&config, alias)).collect();
            let ssh = Ssh::find(config.ssh()).map(|ssh| ssh.program);
            Ok(Listed { hosts, macs, ssh, config })
        }
    }
}

/// The Windows builder `alias`, `host` or a `hosts` entry of `config`: the count and root of the builder `config` names
/// by it ([`Config::named_builder`]), the top-level `slots` and [`BUILDER_ROOT`] when it gives none.
fn windows_of(config: &Config, alias: String) -> Windows {
    let builder = config.named_builder(&alias).ok().flatten();
    let count = builder.as_ref().map_or_else(|| config.slots(), |builder| builder.slots);
    let root = builder.and_then(|builder| builder.root).unwrap_or_else(|| BUILDER_ROOT.to_owned());
    Windows { alias, root, count }
}

/// The `builders` entries of `config` with `os: macos`, in file order, each alias `hosts` (the Windows builders, `host`
/// first) holds in any letter case left out; the routing file refuses an alias two entries name.
fn macs_of(config: &Config, hosts: &[String]) -> Vec<Mac> {
    config
        .builder_entries()
        .filter(|builder| builder.os == BuilderOs::Macos && !hosts.iter().any(|host| host.eq_ignore_ascii_case(&builder.alias)))
        // The routing file refuses a macOS entry with no root, so every one read has its own.
        .filter_map(|builder| {
            builder.root.as_ref().map(|root| Mac {
                alias: builder.alias.clone(),
                root: root.clone(),
                count: builder.slots,
            })
        })
        .collect()
}

/// What `source.json` at `path` says the installed gate, whose version is `version`, was built from; else why a macOS
/// builder is not pushed to: the file is missing or unreadable, not an object with a string `repoRoot`, `commit` and
/// `buildId` and a boolean `dirty`, its commit is not 40 lower-case hex digits, it was built from a dirty tree, its
/// build id is empty or not the version's, its build id does not start its commit, or its repo is no absolute path.
fn source_of(path: &Path, version: &str) -> Result<Source, String> {
    let SourceFile {
        repo_root,
        commit,
        build_id,
        dirty,
    } = source_file(path)?;
    if !is_commit(&commit) {
        return Err(unreadable("commit is not 40 lower-case hex digits"));
    }
    if dirty {
        return Err(DIRTY.to_owned());
    }
    if build_id.is_empty() || version_id(version) != Some(build_id.as_str()) {
        return Err(format!(
            "source.json does not match the installed gate ({} vs {}); reinstall it with tools/install.ps1",
            shown(&build_id),
            shown(version)
        ));
    }
    if !is_build_id(&build_id, &commit) {
        return Err(unreadable(&format!("buildId {} does not start commit {commit}", shown(&build_id))));
    }
    let repo_root = PathBuf::from(repo_root);
    if !repo_root.is_absolute() {
        return Err(unreadable("repoRoot is not an absolute path"));
    }
    Ok(Source { repo_root, commit, build_id })
}

/// The fields of `source.json`, read but not judged.
struct SourceFile {
    repo_root: String,
    commit: String,
    build_id: String,
    dirty: bool,
}

/// The fields of `source.json` at `path`; else why they cannot be read: the file is missing or unreadable, or not an
/// object with a string `repoRoot`, `commit` and `buildId` and a boolean `dirty`.
fn source_file(path: &Path) -> Result<SourceFile, String> {
    let bytes = match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(NO_SOURCE.to_owned()),
        Err(error) => return Err(unreadable(&error.to_string())),
        Ok(bytes) => bytes,
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| unreadable(&error.to_string()))?;
    let object = value.as_object().ok_or_else(|| unreadable("it is not a JSON object"))?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| unreadable(&format!("{key} is missing or not a string")))
    };
    let (repo_root, commit, build_id) = (text("repoRoot")?, text("commit")?, text("buildId")?);
    let dirty = object
        .get("dirty")
        .and_then(Value::as_bool)
        .ok_or_else(|| unreadable("dirty is missing or not true or false"))?;
    Ok(SourceFile {
        repo_root,
        commit,
        build_id,
        dirty,
    })
}

/// Why `source.json` cannot be used when it says something it should not: `why`.
fn unreadable(why: &str) -> String {
    format!("source.json is unreadable: {why}")
}

/// Whether `text` is all lower-case hex digits.
fn is_lower_hex(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether `sha` is a whole commit id: 40 lower-case hex digits.
fn is_commit(sha: &str) -> bool {
    sha.len() == 40 && is_lower_hex(sha)
}

/// Whether `id` is a build id of the commit `sha`: 12 to 40 lower-case hex digits that start it.
fn is_build_id(id: &str, sha: &str) -> bool {
    (12..=40).contains(&id.len()) && is_lower_hex(id) && sha.starts_with(id)
}

/// What follows the `+` of `version` when what comes before it is three numbers of ASCII digits joined by `.`.
fn version_id(version: &str) -> Option<&str> {
    let (number, id) = version.split_once('+')?;
    let parts: Vec<&str> = number.split('.').collect();
    let numbered = parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    numbered.then_some(id)
}

/// `root` when a macOS builder may have it ([`is_unix_root`]), else why it is refused.
fn checked_root(root: &str) -> Result<(), String> {
    if is_unix_root(root) {
        Ok(())
    } else {
        Err(format!("the root {} is not one a macOS builder may have", shown(root)))
    }
}

/// The line that runs [`MAC_SCRIPT`]'s prepare on a macOS builder whose root is `root` and slot count `count`; else why
/// `root` or `count`, a whole number 1 to [`MOST_SLOTS`], is refused.
fn mac_prepare_line(root: &str, count: u32) -> Result<String, String> {
    checked_root(root)?;
    if !(1..=MOST_SLOTS).contains(&count) {
        return Err(format!("the slot count {count} is not a whole number from 1 to {MOST_SLOTS}"));
    }
    Ok(format!("{MAC_SH} prepare {root} {count}"))
}

/// The line that runs [`MAC_SCRIPT`]'s build on a macOS builder whose root is `root`, of the commit `sha` with the build
/// id `id`, whose box must say `version`; else why a word is refused: every word is one no shell splits or expands.
fn mac_build_line(root: &str, sha: &str, id: &str, version: &str) -> Result<String, String> {
    checked_root(root)?;
    if !is_commit(sha) {
        return Err(format!("the commit {} is not 40 lower-case hex digits", shown(sha)));
    }
    if !is_build_id(id, sha) {
        return Err(format!("the build id {} does not start the commit {sha}", shown(id)));
    }
    if version_id(version) != Some(id) {
        return Err(format!("the version {} is not <x.y.z>+{id}", shown(version)));
    }
    Ok(format!("{MAC_SH} build {root} {sha} {id} {version}"))
}

/// A git call in the repo `repo`, set up as the client's git calls are ([`git::Git::command`]): git found along the
/// gate's own `PATH`, its first words (`-C <repo>`, no file-system monitor, no hook a config names), and `variables`
/// with that setup's variables removed and set; else why git cannot be found.
struct GitCall {
    program: PathBuf,
    args: Vec<OsString>,
    variables: Vec<(OsString, OsString)>,
}

impl GitCall {
    fn new(repo: &Path, variables: &[(OsString, OsString)]) -> Result<GitCall, String> {
        let folder = std::env::current_dir().map_err(|error| format!("cannot read the working directory: {error}"))?;
        let command = git::Git::find(&folder)?.command(repo);
        let mut kept: Vec<(OsString, OsString)> = variables.to_vec();
        for (name, value) in command.get_envs() {
            kept.retain(|(kept_name, _)| !kept_name.eq_ignore_ascii_case(name));
            if let Some(value) = value {
                kept.push((name.to_owned(), value.to_owned()));
            }
        }
        Ok(GitCall {
            program: PathBuf::from(command.get_program()),
            args: command.get_args().map(OsStr::to_owned).collect(),
            variables: kept,
        })
    }
}

/// Whether the repo `source` names holds its commit, asked of git with `variables` as its environment; else why not.
fn held(source: &Source, variables: &[(OsString, OsString)]) -> Result<(), String> {
    let GitCall {
        program,
        mut args,
        variables,
    } = GitCall::new(&source.repo_root, variables)?;
    args.extend(["cat-file".into(), "-e".into(), format!("{}^{{commit}}", source.commit).into()]);
    let heard = called(&Call {
        program: &program,
        args,
        input: b"",
        variables: &variables,
        bound: VERSION_BOUND,
    });
    match heard.end {
        End::Exited(0) => Ok(()),
        End::Exited(_) => Err(format!(
            "the repo {} does not hold commit {}",
            shown(&source.repo_root.display().to_string()),
            source.commit
        )),
        End::TimedOut => Err(format!("git cat-file did not answer in {} s", VERSION_BOUND.as_secs())),
        End::Failed(why) => Err(why),
    }
}

/// Pushes to the macOS builder `mac` as `push` says, saying its lines; whether it failed.
fn mac_pushed(mac: &Mac, push: &MacPush<'_>, console: &mut Console) -> bool {
    let alias = &mac.alias;
    console.out(&format!("push: {alias}: sending gate-box {}", shown(push.version)));
    match mac_installed(mac, push, console) {
        Ok(lines) => {
            for line in &lines {
                console.out(line);
            }
            false
        }
        Err(reason) => {
            console.err(&format!("push: {alias} failed: {reason}"));
            true
        }
    }
}

/// The lines after the sending line of a push to `mac`, its notes said on stderr as they come: the box already
/// installed, else after the git push and the build what it replaced and installed; else why it failed. Nothing reaches
/// the builder when the source or ssh cannot be used, and a builder whose box already says the version gets no git push
/// and no build.
fn mac_installed(mac: &Mac, push: &MacPush<'_>, console: &mut Console) -> Result<Vec<String>, String> {
    let source = push.source.as_ref().map_err(Clone::clone)?;
    let ssh = push.ssh.as_ref().map_err(Clone::clone)?;
    let (alias, version) = (&mac.alias, shown(push.version));
    let prepare = mac_prepare_line(&mac.root, mac.count)?;
    let build = mac_build_line(&mac.root, &source.commit, &source.build_id, push.version)?;
    let heard = mac_called(ssh, alias, &prepare, push, push.bound);
    let facts = mac_facts(alias, &heard, console);
    mac_ended(&heard, &facts, push.bound)?;
    if !facts.contains(&Fact::Ready) {
        return Err(no_answer(&heard));
    }
    let counted = slot_line(alias, &facts);
    if facts.contains(&Fact::Version(push.version.to_owned())) {
        let same = format!("push: {alias}: gate-box {version} already installed");
        return Ok(std::iter::once(same).chain(counted).collect());
    }
    match mac_built(mac, (ssh, source, &build), push, console) {
        Ok(mut lines) => {
            lines.extend(counted);
            Ok(lines)
        }
        Err(reason) => {
            // The prepare call wrote the count before the build failed: the push still says it.
            if let Some(line) = counted {
                console.out(&line);
            }
            Err(reason)
        }
    }
}

/// The lines of the push of `source` to `mac` through `ssh` after its prepare call: the git push, then the `build` line's
/// call, and what it replaced and installed; else why it failed.
fn mac_built(mac: &Mac, (ssh, source, build): (&Path, &Source, &str), push: &MacPush<'_>, console: &mut Console) -> Result<Vec<String>, String> {
    let (alias, version) = (&mac.alias, shown(push.version));
    sent(mac, ssh, source, push)?;
    console.out(&format!("push: {alias}: building gate-box {version}"));
    let heard = mac_called(ssh, alias, build, push, push.build_bound);
    let facts = mac_facts(alias, &heard, console);
    mac_ended(&heard, &facts, push.build_bound)?;
    installed_lines(alias, "gate-box", &version, &facts).ok_or_else(|| no_answer(&heard))
}

/// The line saying the slot count a push to `host` wrote there, when its `facts` say it wrote one.
fn slot_line(host: &str, facts: &[Fact]) -> Option<String> {
    facts.iter().find_map(|fact| match fact {
        Fact::Slots(count) => Some(format!("push: {host}: slot count {}", shown(count))),
        _ => None,
    })
}

/// The call of `line` on the macOS builder `alias` through `ssh`, fed [`MAC_SCRIPT`], bounded at `bound`.
fn mac_called(ssh: &Path, alias: &str, line: &str, push: &MacPush<'_>, bound: Duration) -> Heard {
    called(&Call {
        program: ssh,
        args: ssh_words(alias, line, Wire::Plain),
        input: MAC_SCRIPT.as_bytes(),
        variables: push.variables,
        bound,
    })
}

/// The facts the call `heard` stated, each note said on stderr as `push: <alias>: <note>` first.
fn mac_facts(alias: &str, heard: &Heard, console: &mut Console) -> Vec<Fact> {
    let facts: Vec<Fact> = heard.marked.iter().filter_map(|line| fact(line)).collect();
    for fact in &facts {
        if let Fact::Note(text) = fact {
            console.err(&format!("push: {alias}: {}", shown(text)));
        }
    }
    facts
}

/// Why the macOS builder's call `heard`, bounded at `bound`, failed, its `facts` read: its bound, why it could not be
/// made, the script's `failed` reason, or for any status but 0 ssh's last stderr line; `Ok` when it exited 0.
fn mac_ended(heard: &Heard, facts: &[Fact], bound: Duration) -> Result<(), String> {
    if status_of(heard, facts, bound)? == 0 {
        Ok(())
    } else {
        Err(no_answer(heard))
    }
}

/// The exit status of the call `heard`, bounded at `bound`, whose `facts` were read; else why it failed: its bound, why
/// it could not be made, or the `failed` reason it said, whatever its status.
fn status_of(heard: &Heard, facts: &[Fact], bound: Duration) -> Result<u32, String> {
    let status = match &heard.end {
        End::TimedOut => return Err(format!("timed out after {} s", bound.as_millis().div_ceil(1000))),
        End::Failed(why) => return Err(why.clone()),
        End::Exited(status) => *status,
    };
    match facts.iter().find_map(|fact| match fact {
        Fact::Failed(reason) => Some(reason),
        _ => None,
    }) {
        Some(reason) => Err(shown(reason)),
        None => Ok(status),
    }
}

/// Why a call that said nothing usable failed: its last stderr line, else the problem feeding or reading it, else
/// `no answer`.
fn no_answer(heard: &Heard) -> String {
    let reason = heard.last_error.as_deref().map(shown).or_else(|| heard.problem.clone());
    reason.unwrap_or_else(|| "no answer".to_owned())
}

/// The lines of a push to `host` whose builder said it installed `what` (`gate` or `gate-box`), `version` when it said
/// no version: `replaced` when it said the version it replaced, then `installed`; `None` when it said it installed
/// nothing.
fn installed_lines(host: &str, what: &str, version: &str, facts: &[Fact]) -> Option<Vec<String>> {
    let installed = facts.iter().find_map(|fact| match fact {
        Fact::Installed(new) => Some(new),
        _ => None,
    })?;
    let new = if installed.is_empty() { version.to_owned() } else { shown(installed) };
    let replaced = facts.iter().find_map(|fact| match fact {
        Fact::Replaced(old) if !old.is_empty() => Some(format!("push: {host}: replaced {what} {}", shown(old))),
        _ => None,
    });
    Some(replaced.into_iter().chain([format!("push: {host}: installed {what} {new}")]).collect())
}

/// Pushes the commit `source` names from its repo to `<root>/gate-push/src.git` on `mac` as [`PUSHED_REF`], forced, git
/// reaching the builder through `ssh`, bounded at the push's call bound; else why it failed.
fn sent(mac: &Mac, ssh: &Path, source: &Source, push: &MacPush<'_>) -> Result<(), String> {
    let GitCall {
        program,
        mut args,
        mut variables,
    } = GitCall::new(&source.repo_root, push.variables)?;
    variables.retain(|(name, _)| !["GIT_SSH_COMMAND", "GIT_ALLOW_PROTOCOL"].iter().any(|set| name.eq_ignore_ascii_case(set)));
    variables.push(("GIT_SSH_COMMAND".into(), git_ssh_command(ssh).into()));
    variables.push(("GIT_ALLOW_PROTOCOL".into(), "ssh".into()));
    let url = format!("{}:{}/gate-push/src.git", mac.alias, mac.root);
    let refspec = format!("+{}:{PUSHED_REF}", source.commit);
    let words = [
        "-c",
        "push.gpgSign=false",
        "push",
        "--no-verify",
        "--no-recurse-submodules",
        "--",
        &url,
        &refspec,
    ];
    args.extend(words.map(OsString::from));
    let heard = called(&Call {
        program: &program,
        args,
        input: b"",
        variables: &variables,
        bound: push.bound,
    });
    match heard.end {
        End::Exited(0) => Ok(()),
        End::Exited(_) => Err(format!("git push failed: {}", no_answer(&heard))),
        End::TimedOut => Err(format!("git push timed out after {} s", push.bound.as_millis().div_ceil(1000))),
        End::Failed(why) => Err(why),
    }
}

/// Why [`local_lock`] could not take `push.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unlocked {
    /// Another process holds it, as an install does.
    Installing,
    /// It is a link, or could not be taken, as this says.
    Refused(String),
}

impl Unlocked {
    /// Why, as a clause.
    fn why(&self) -> String {
        match self {
            Unlocked::Installing => "an install is in progress on this PC".to_owned(),
            Unlocked::Refused(why) => why.clone(),
        }
    }

    /// The line a push that sends nothing for it says.
    fn line(&self) -> String {
        format!("push: {}; nothing was sent", self.why())
    }
}

/// `bin`'s `push.lock`, held open unshared until the file is dropped, as the builder script and `tools/install.ps1`
/// hold it; else why not: an install holds it, it is a link, or why it could not be taken. It is opened without
/// following a link there and kept only when the opened handle is a plain file with one name, so a link, a hard link
/// included, is refused, and nothing can swap the file between the check and the open. One that cannot be opened is
/// looked at without following a link: a link or a folder there, which no file open takes, is refused as a link too.
fn local_lock(bin: &Path) -> Result<File, Unlocked> {
    let path = bin.join("push.lock");
    let linked = || Unlocked::Refused(format!("{} is a link", path.display()));
    let unlocked = |error: &io::Error| Unlocked::Refused(format!("could not lock {}: {error}", bin.display()));
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)
        .map_err(|error| {
            if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                Unlocked::Installing
            } else if is_link_or_folder(&path) {
                linked()
            } else {
                unlocked(&error)
            }
        })?;
    match gate_win32::check_plain_file(&file) {
        Ok(()) => Ok(file),
        // A refusal carries no system error code; a handle that could not be inspected carries the system's.
        Err(error) if error.raw_os_error().is_none() => Err(linked()),
        Err(error) => Err(unlocked(&error)),
    }
}

/// Whether `path`, looked at without following a link, is a link or a folder; `false` when it cannot be looked at.
fn is_link_or_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0)
}

/// The installed exe's bytes; else the line saying there is none or it cannot be read.
fn installed(exe: &Path) -> Result<Vec<u8>, String> {
    if !fs::metadata(exe).is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!("push: no installed gate at {}; run tools/install.ps1", exe.display()));
    }
    fs::read(exe).map_err(|error| format!("push: cannot read {}: {error}", exe.display()))
}

/// The installed desktop helper's bytes; else the line saying there is none or it cannot be read.
fn installed_helper(helper: &Path) -> Result<Vec<u8>, String> {
    if !fs::metadata(helper).is_ok_and(|metadata| metadata.is_file()) {
        return Err(format!(
            "push: no installed desktop helper at {}; run tools/install.ps1",
            helper.display()
        ));
    }
    fs::read(helper).map_err(|error| format!("push: cannot read {}: {error}", helper.display()))
}

/// `bytes`' SHA-256 as upper-case hex, as `Get-FileHash` and `Convert.ToHexString` write it.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut hex, byte| {
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02X}");
        hex
    })
}

/// The line each builder's cmd runs: pwsh with [`BOOTSTRAP`] encoded as UTF-16LE base64, a form cmd passes on with no
/// quoting.
fn push_line() -> String {
    encoded_line(BOOTSTRAP)
}

/// The line that runs `script` through pwsh, encoded as UTF-16LE base64.
fn encoded_line(script: &str) -> String {
    let wide: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("{PWSH}{}", STANDARD.encode(wide))
}

/// One call: the program, its words, what it is fed on stdin, its whole environment and how long it may take.
pub(crate) struct Call<'a> {
    pub program: &'a Path,
    pub args: Vec<OsString>,
    pub input: &'a [u8],
    pub variables: &'a [(OsString, OsString)],
    pub bound: Duration,
}

/// How a call ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// It exited with this status.
    Exited(u32),
    /// The bound ended it.
    TimedOut,
    /// It could not be made or waited for, for this reason.
    Failed(String),
}

/// What a call said: how it ended, the first line of its standard output, up to [`MARKED_CAP`] of its `gate-push: `
/// lines as [`Kept::mark`] keeps them, its last standard error line that is not blank, and the first problem feeding or
/// reading it. Every line is cut to [`LINE_CAP`] bytes.
#[derive(Debug)]
pub(crate) struct Heard {
    pub end: End,
    pub first: Option<String>,
    marked: Vec<String>,
    last_error: Option<String>,
    problem: Option<String>,
}

impl Heard {
    /// A call that could not be made, for `why`.
    fn failed(why: String) -> Heard {
        Heard {
            end: End::Failed(why),
            first: None,
            marked: Vec::new(),
            last_error: None,
            problem: None,
        }
    }
}

/// Makes `call` in an anonymous job that ends every process in it once the call ends: its stdin fed, its two streams
/// read, and the whole job ended at the bound.
pub(crate) fn called(call: &Call<'_>) -> Heard {
    started(call).unwrap_or_else(Heard::failed)
}

fn started(call: &Call<'_>) -> Result<Heard, String> {
    let shown = call.program.display().to_string();
    let job = Job::anonymous_kill_on_close().map_err(|error| format!("cannot make a job for {shown}: {error}"))?;
    let cannot_start = |error: LaunchError| format!("cannot start {shown}: {error}");
    let PipedFed {
        suspended,
        stdin,
        stdout,
        stderr,
    } = launch(call)
        .map_err(|error| format!("cannot start {shown}: {error}"))?
        .start_suspended_within_fed(&job)
        .map_err(cannot_start)?;
    let running = suspended.assign_and_resume(&job).map_err(cannot_start)?;
    thread::scope(|scope| {
        let fed = scope.spawn(|| fed(stdin, call.input));
        let out = scope.spawn(|| kept(stdout));
        let err = scope.spawn(|| kept(stderr));
        let end = waited(&running, call.bound, &shown);
        // Closing the job's one handle ends every process left in it, so no pipe stays open past here.
        drop(job);
        let out = joined(out.join());
        let err = joined(err.join());
        let fed_problem = fed.join().map_or_else(|_| Some("the feeding thread panicked".to_owned()), Result::err);
        Ok(Heard {
            end,
            first: out.first,
            marked: out.marked,
            last_error: err.last,
            problem: fed_problem.or(out.problem).or(err.problem),
        })
    })
}

/// How the call `running`, shown as `shown`, ended: within `bound`, or at it.
fn waited(running: &Running, bound: Duration, shown: &str) -> End {
    match running.wait(bound) {
        Ok(Some(status)) => End::Exited(status),
        Ok(None) => End::TimedOut,
        Err(error) => End::Failed(format!("cannot wait for {shown}: {error}")),
    }
}

/// The launch of `call` on a hidden console of its own, in the working folder.
fn launch(call: &Call<'_>) -> io::Result<PipedLaunch> {
    let words: Vec<Vec<u16>> = std::iter::once(call.program.as_os_str())
        .chain(call.args.iter().map(OsString::as_os_str))
        .map(|word| word.encode_wide().collect())
        .collect();
    Ok(PipedLaunch {
        application: call.program.to_path_buf(),
        command_line: gate_args::command_line(&words),
        directory: std::env::current_dir()?,
        environment: EnvironmentBlock::new(call.variables.iter().cloned())?,
        console: PipedConsole::Hidden,
        token: None,
    })
}

/// Writes `input` and a line break to the call's stdin, then closes it; why it could not.
fn fed(mut stdin: File, input: &[u8]) -> Result<(), String> {
    stdin
        .write_all(input)
        .and_then(|()| stdin.write_all(b"\n"))
        .map_err(|error| format!("cannot feed the call: {error}"))
}

/// What one stream of a call kept: its first line, its `gate-push: ` lines up to [`MARKED_CAP`] as [`Kept::mark`]
/// keeps them, its last line that is not blank, and the problem that ended the reading early.
#[derive(Debug, Default)]
struct Kept {
    first: Option<String>,
    marked: Vec<String>,
    last: Option<String>,
    problem: Option<String>,
}

impl Kept {
    fn keep(&mut self, line: String) {
        if self.first.is_none() {
            self.first = Some(line.clone());
        }
        if line.starts_with(MARK) {
            self.mark(line.clone());
        }
        if !line.trim().is_empty() {
            self.last = Some(line);
        }
    }

    /// Keeps the `gate-push: ` line `line` within [`MARKED_CAP`] lines: once they are full, a note takes the last note's
    /// place and is dropped when none is kept, and any other line takes the last note's place, else the last place, so
    /// notes never push out a fact.
    fn mark(&mut self, line: String) {
        if self.marked.len() >= MARKED_CAP {
            let last_note = self.marked.iter().rposition(|kept| kept.starts_with(NOTE_MARK));
            match last_note {
                Some(at) => {
                    self.marked.remove(at);
                }
                None if line.starts_with(NOTE_MARK) => return,
                None => {
                    self.marked.pop();
                }
            }
        }
        self.marked.push(line);
    }
}

/// What `stream` kept, read to its end a line at a time, each line cut to [`LINE_CAP`] bytes.
fn kept(stream: impl Read) -> Kept {
    let mut reader = BufReader::new(stream);
    let mut kept = Kept::default();
    loop {
        match next_line(&mut reader) {
            Ok(Some(line)) => kept.keep(line),
            Ok(None) => return kept,
            Err(error) => {
                kept.problem = Some(format!("cannot read the call's output: {error}"));
                return kept;
            }
        }
    }
}

/// The next line of `reader` without its line break, cut to [`LINE_CAP`] bytes with the rest of it skipped; `None` at
/// the end.
pub(crate) fn next_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    if reader.by_ref().take(LINE_CAP).read_until(b'\n', &mut bytes)? == 0 {
        return Ok(None);
    }
    if bytes.last() != Some(&b'\n') {
        reader.skip_until(b'\n')?;
    }
    Ok(Some(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r']).to_owned()))
}

/// A reader thread's lines and problem; a panicked one kept none.
fn joined(read: thread::Result<Kept>) -> Kept {
    read.unwrap_or_else(|_| Kept {
        problem: Some("a reading thread panicked".to_owned()),
        ..Kept::default()
    })
}

/// One fact a `gate-push: ` line states.
#[derive(Debug, PartialEq, Eq)]
enum Fact {
    Note(String),
    /// The number of aside copies a push that ended with no verified gate kept.
    Kept(String),
    Same(String),
    Replaced(String),
    Installed(String),
    /// The desktop helper's bytes changed.
    HelperInstalled,
    /// The desktop task was registered.
    Registered,
    /// The desktop task was not registered, for this reason.
    Unregistered(String),
    /// The builder's slot count was written: this count.
    Slots(String),
    /// A user tool was synced: its path, its fingerprint's first 12 hex digits, and whether its packages were installed.
    UserTool(String),
    Failed(String),
    /// A macOS builder's installed box says this version, empty for none.
    Version(String),
    /// A macOS builder is ready for the git push.
    Ready,
}

/// The fact `line` states, `None` for a line that states none.
fn fact(line: &str) -> Option<Fact> {
    let rest = line.strip_prefix(MARK)?;
    let (kind, text) = rest.split_once(' ').unwrap_or((rest, ""));
    let text = text.trim().to_owned();
    match kind {
        "note" => Some(Fact::Note(text)),
        "kept" => Some(Fact::Kept(text)),
        "same" => Some(Fact::Same(text)),
        "replaced" => Some(Fact::Replaced(text)),
        "installed" => Some(Fact::Installed(text)),
        "helper-installed" => Some(Fact::HelperInstalled),
        "registered" => Some(Fact::Registered),
        "unregistered" => Some(Fact::Unregistered(text)),
        "slots" => Some(Fact::Slots(text)),
        "user-tool" => Some(Fact::UserTool(text)),
        "failed" => Some(Fact::Failed(text)),
        "version" => Some(Fact::Version(text)),
        "ready" => Some(Fact::Ready),
        _ => None,
    }
}

/// What a builder's push says: the notes for stderr, the lines for stdout, and the failure line for stderr when it
/// failed.
#[derive(Debug, PartialEq, Eq)]
struct Said {
    notes: Vec<String>,
    out: Vec<String>,
    failure: Option<String>,
}

/// What the push to `host` of the gate `version` says after its call was `heard`, limited by `bound`: each note the
/// builder gave, whatever the push's end, the end, the slot count it wrote said by a failed push too, and after its
/// stdout lines the aside copies it kept, whatever the push's end.
fn said(host: &str, version: &str, heard: &Heard, bound: Duration) -> Said {
    let facts: Vec<Fact> = heard.marked.iter().filter_map(|line| fact(line)).collect();
    let notes = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::Note(text) => Some(format!("push: {host}: {}", shown(text))),
            _ => None,
        })
        .collect();
    let kept = facts.iter().filter_map(|fact| match fact {
        Fact::Kept(count) => Some(format!("push: {host}: kept {} aside copies: gate.exe is not verified", shown(count))),
        _ => None,
    });
    // A push that failed after it wrote the count or synced a user tool still says what it left there.
    let (mut out, failure) = match ended(host, version, heard, &facts, bound) {
        Ok(out) => (out, None),
        Err(reason) => (
            slot_line(host, &facts).into_iter().chain(tool_lines(host, &facts)).collect(),
            Some(format!("push: {host} failed: {reason}")),
        ),
    };
    out.extend(kept);
    Said { notes, out, failure }
}

/// The stdout lines of a push that succeeded, else why it failed.
fn ended(host: &str, version: &str, heard: &Heard, facts: &[Fact], bound: Duration) -> Result<Vec<String>, String> {
    if status_of(heard, facts, bound)? == 0
        && let Some(out) = succeeded(host, version, facts)
    {
        return Ok(out);
    }
    Err(no_answer(heard))
}

/// The lines of a push whose builder said it holds `version` already, or installed it, then what it did with the
/// desktop helper and task ([`desktop`]), then the slot count it wrote ([`slot_line`]), then each user tool it synced
/// ([`tool_lines`]): `None` when it said neither. A version the builder could not read is said as `version`, this PC's.
fn succeeded(host: &str, version: &str, facts: &[Fact]) -> Option<Vec<String>> {
    let mut out = gate_lines(host, version, facts)?;
    out.extend(desktop(host, facts));
    out.extend(slot_line(host, facts));
    out.extend(tool_lines(host, facts));
    Some(out)
}

/// The lines saying each user tool a push to `host` synced, in the order the builder said them.
fn tool_lines<'a>(host: &'a str, facts: &'a [Fact]) -> impl Iterator<Item = String> + 'a {
    facts.iter().filter_map(move |fact| match fact {
        Fact::UserTool(text) => Some(format!("push: {host}: user tool {}", shown(text))),
        _ => None,
    })
}

/// The lines saying the desktop helper was installed and whether the desktop task was registered, in the order the
/// builder said them.
fn desktop<'a>(host: &'a str, facts: &'a [Fact]) -> impl Iterator<Item = String> + 'a {
    facts.iter().filter_map(move |fact| match fact {
        Fact::HelperInstalled => Some(format!("push: {host}: installed the desktop helper")),
        Fact::Registered => Some(format!("push: {host}: registered the desktop task")),
        Fact::Unregistered(why) => Some(format!("push: {host}: desktop task not registered: {}", shown(why))),
        _ => None,
    })
}

/// The lines of a push whose builder said it holds `version` already, or installed it: `None` when it said neither.
fn gate_lines(host: &str, version: &str, facts: &[Fact]) -> Option<Vec<String>> {
    for fact in facts {
        if let Fact::Same(same) = fact {
            let same = if same.is_empty() { version.to_owned() } else { shown(same) };
            return Some(vec![format!("push: {host}: gate {same} already installed")]);
        }
    }
    installed_lines(host, "gate", version, facts)
}

/// Text a `push: ` line shows: escaped as the remote client escapes a builder's text, then cut to its first
/// [`git::FAILURE_BYTES`] at a character's boundary.
fn shown(text: &str) -> String {
    let escaped = escaped(text);
    let mut end = escaped.len().min(git::FAILURE_BYTES);
    while !escaped.is_char_boundary(end) {
        end -= 1;
    }
    escaped.get(..end).unwrap_or_default().to_owned()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose files or programs cannot be made must fail loudly")]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::io::{self, Cursor, Read};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use flate2::read::GzDecoder;

    use super::{
        BOOTSTRAP, BUILD_BOUND, CARGO_BOUND, Call, End, Fact, Heard, LINE_CAP, MAC_SCRIPT, MARKED_CAP, MOST_SLOTS, PNPM_BOUND, PWSH, Payload, Place,
        Prepared, REGISTER, Said, Slots, Tools, Windows, builder_bound, called, encoded_line, fact, filled, filled_with, gzipped, installed_lines,
        kept, mac_build_line, mac_ended, mac_prepare_line, place, push_line, pushed_input, register_command, root_expression, said, sha256_hex,
        slot_line, succeeded, tools_line,
    };
    use gate_router::Config;

    use crate::environment::Variables;
    use crate::installed::version_of;
    use crate::run::find_program;
    use crate::user_tool::Print;

    const SHA: &str = "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
    const HELPER_SHA: &str = "FEDCBA9876543210FEDCBA9876543210FEDCBA9876543210FEDCBA9876543210";
    const BOUND: Duration = Duration::from_secs(300);
    /// The desktop helper every script case pushes.
    const HELPER: &[u8] = b"a desktop helper";
    /// The helper's install name on a builder.
    const HELPER_NAME: &str = "gate-desktop-helper.exe";
    /// What the script cases register the desktop task with: a stand-in for the gate's `box register-desktop` that says
    /// it registered the task and exits 0, so no case reaches the Task Scheduler.
    const REGISTERS: &str = r"@{c=0;r=@('gate-register: registered \gate\desktop-helper for S-1-5-21-0','')}";
    /// The `registered` fact the script says after [`REGISTERS`].
    const REGISTERED: &str = r"gate-push: registered \gate\desktop-helper for S-1-5-21-0";

    /// [`super::SCRIPT`] filled for an exe whose SHA-256 is `sha`, the helper [`HELPER`] and the stand-in [`REGISTERS`],
    /// installed where the ssh seam's push installs, the scratch `LOCALAPPDATA`'s `gate\bin`.
    fn script_for(sha: &str) -> String {
        filled(&Slots {
            sha,
            helper_sha: &sha256_hex(HELPER),
            register: REGISTERS,
            place: place(true),
            root: SEAM_ROOT,
            count: 1,
        })
    }

    /// The remote root the ssh seam's push writes the slot count to: the scratch `LOCALAPPDATA`'s `gate-remote`.
    const SEAM_ROOT: &str = r"(Join-Path $env:LOCALAPPDATA 'gate-remote')";

    /// What a builder is fed for `exe`, whose SHA-256 the script checks as `sha`, and `helper`, checked as [`HELPER`]'s,
    /// the task registered by [`REGISTERS`], installed where the ssh seam's push installs.
    fn input_for(sha: &str, exe: &[u8], helper: &[u8]) -> String {
        let helper_sha = sha256_hex(HELPER);
        let slots = Slots {
            sha,
            helper_sha: &helper_sha,
            register: REGISTERS,
            place: place(true),
            root: SEAM_ROOT,
            count: 1,
        };
        pushed_input(&slots, &Payload::of(exe, helper), &tools_line(&[]))
    }

    /// A routing file whose host `wa` routes `app` and `lib`, whose Windows entry `wb` routes `app` alone, and whose
    /// `userTools` is `tools`.
    fn tool_routing(tools: &str) -> Config {
        Config::parse(&format!(
            r#"{{"host": "wa", "repos": {{"app": ["x"], "lib": ["x"]}},
                "builders": [{{"host": "wb", "os": "windows", "repos": {{"app": ["x"]}}}}],
                "userTools": {tools}}}"#
        ))
        .expect("the routing file reads")
    }

    /// A `userTools` entry for `path`, used by every command.
    fn tool_entry(path: &str) -> String {
        format!(r#"{{"path": "{path}", "commands": ["x"]}}"#)
    }

    #[test]
    fn every_windows_builder_gets_every_user_tool() {
        let (one, two, three) = ("~/.claude/tools/one", "~/.claude/tools/two", "~/.claude/tools/three");
        let config = tool_routing(&format!(
            r#"{{"lib": [{}, {}], "other": [{}, {}]}}"#,
            tool_entry(one),
            tool_entry(two),
            tool_entry(one),
            tool_entry(three)
        ));
        let table = config.all_user_tools().expect("the table is usable");
        let print = |lock: &str| Print {
            fingerprint: "ab".repeat(32),
            lock: lock.to_owned(),
            files: vec![("a.txt".to_owned(), b"one".to_vec())],
        };
        let tools = Tools {
            table,
            prints: vec![(one.to_owned(), print("-")), (two.to_owned(), print("-")), (three.to_owned(), print("-"))],
            failed: false,
        };
        let windows = |alias: &str| Windows {
            alias: alias.to_owned(),
            root: r"D:\gate-remote".to_owned(),
            count: 2,
        };
        let prepared = Prepared {
            builders: vec![windows("wa"), windows("wb")],
            ssh: Err("no ssh in a unit test".to_owned()),
            sha: SHA.to_owned(),
            helper_sha: HELPER_SHA.to_owned(),
            register: REGISTER.to_owned(),
            place: place(false),
            payload: Payload::of(b"an exe", b"a helper"),
            version: "0.2.0".to_owned(),
            line: push_line(),
            raw_version: "0.2.0".to_owned(),
            macs: Vec::new(),
            source: None,
            config: tool_routing("{}"),
            bin: PathBuf::from(r"C:\no-such-folder\gate\bin"),
        };

        // wa routes lib; wb, a `builders` entry, routes app alone, which names no tool: each gets all three.
        let sent: Vec<serde_json::Value> = prepared
            .builders
            .iter()
            .map(|builder| tools_json(prepared.input_of(builder, &tools).split('\n').nth(3).expect("a fourth line")))
            .collect();
        let paths: Vec<&str> = sent[0]["tools"]
            .as_array()
            .expect("a tools list")
            .iter()
            .map(|tool| tool["path"].as_str().expect("a path"))
            .collect();
        assert_eq!(paths, [one, two, three], "every distinct path, in table order");
        assert_eq!(sent[1], sent[0], "the builder that routes no repo with tools gets the same tools");
        assert_eq!(tools.paths(), [one, two, three]);
    }

    #[test]
    fn a_builder_call_s_bound_grows_by_the_package_install_bound_for_each_tool_with_a_lock() {
        let print = |lock: &str| Print {
            fingerprint: "ab".repeat(32),
            lock: lock.to_owned(),
            files: Vec::new(),
        };
        let none: Vec<(String, Print)> = Vec::new();
        let locked = vec![
            ("~/a".to_owned(), print(&"cd".repeat(32))),
            ("~/b".to_owned(), print("-")),
            ("~/c".to_owned(), print(&"ef".repeat(32))),
        ];

        assert_eq!(builder_bound(None, &none), super::BOUND);
        assert_eq!(builder_bound(None, &locked), super::BOUND + 2 * PNPM_BOUND, "two tools with a lock");
        assert_eq!(
            builder_bound(Some(5), &locked),
            Duration::from_millis(5),
            "the seam replaces the whole bound"
        );
    }

    /// The JSON a pushed input's user tools line holds.
    fn tools_json(line: &str) -> serde_json::Value {
        let mut json = Vec::new();
        GzDecoder::new(STANDARD.decode(line).expect("the line is base64").as_slice())
            .read_to_end(&mut json)
            .expect("the line is gzip");
        serde_json::from_slice(&json).expect("the line is JSON")
    }

    #[test]
    fn the_pushed_input_carries_the_user_tools_as_its_fourth_line() {
        let slots = Slots {
            sha: SHA,
            helper_sha: HELPER_SHA,
            register: REGISTER,
            place: place(false),
            root: r"'D:\gate-remote'",
            count: 2,
        };
        let print = Print {
            fingerprint: "ab".repeat(32),
            lock: "-".to_owned(),
            files: vec![("a.txt".to_owned(), b"one".to_vec()), ("sub/b.bin".to_owned(), vec![0, 255])],
        };
        let input = pushed_input(
            &slots,
            &Payload::of(b"an exe", b"a helper"),
            &tools_line(&[("~/.claude/tools/t", &print)]),
        );

        let lines: Vec<&str> = input.split('\n').collect();
        assert_eq!(lines.len(), 4, "{input}");
        assert_eq!(
            tools_json(lines[3]),
            serde_json::json!({"tools": [{
                "path": "~/.claude/tools/t",
                "fingerprint": "ab".repeat(32),
                "lock": "-",
                "files": [
                    {"path": "a.txt", "bytes": STANDARD.encode(b"one")},
                    {"path": "sub/b.bin", "bytes": STANDARD.encode([0u8, 255])}
                ]
            }]})
        );
        assert_eq!(
            tools_json(&tools_line(&[])),
            serde_json::json!({"tools": []}),
            "no tools is an empty list"
        );
    }

    #[test]
    fn the_push_line_fits_the_cap() {
        let line = push_line();
        assert!(line.starts_with(PWSH), "{line}");
        assert!(
            line.len() <= 8127,
            "the push line is {} characters, longer than the 8127 cmd takes",
            line.len()
        );
    }

    #[test]
    fn the_push_line_decodes_to_the_bootstrap_and_the_input_to_the_script() {
        let line = push_line();
        let encoded = line.strip_prefix(PWSH).expect("the line starts with pwsh's words");
        assert!(!encoded.contains(' '), "the bootstrap is one word");
        let bytes = STANDARD.decode(encoded).expect("the bootstrap is base64");
        let (pairs, rest) = bytes.as_chunks::<2>();
        assert!(rest.is_empty(), "UTF-16 is whole pairs of bytes");
        let wide: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        assert_eq!(String::from_utf16(&wide).expect("the bootstrap is UTF-16"), BOOTSTRAP);

        let slots = Slots {
            sha: SHA,
            helper_sha: HELPER_SHA,
            register: REGISTER,
            place: place(false),
            root: r"'D:\gate-remote'",
            count: 2,
        };
        let input = pushed_input(&slots, &Payload::of(b"an exe", b"a helper"), &tools_line(&[]));
        let lines: Vec<&str> = input.split('\n').collect();
        assert_eq!(
            lines.len(),
            4,
            "the script, the exe, the helper and the user tools, each on a line: {input}"
        );
        assert_eq!(lines[1], gzipped(b"an exe"), "the exe follows the script's line");
        assert_eq!(lines[2], gzipped(b"a helper"), "the helper follows the exe's line");
        let script = String::from_utf8(STANDARD.decode(lines[0]).expect("the script's line is base64")).expect("the script is UTF-8");
        assert_eq!(script, filled(&slots));
        for slot in ["@SHA@", "@HSHA@", "@REGISTER@", "@DIR@", "@PF@"] {
            assert!(!script.contains(slot), "{slot} is filled");
        }
        assert_eq!(
            script.matches(SHA).count(),
            6,
            "the hash checks the copy, the installed exe, the copy put in place, the same copy while it is held, once \
             before its version read and once after, and the exe held for its registration"
        );
        assert_eq!(
            script.matches(HELPER_SHA).count(),
            3,
            "the helper's hash checks its copy, the installed helper and the copy put in place"
        );
        assert_eq!(script.matches(REGISTER).count(), 1, "the task is registered once");
    }

    #[test]
    fn the_register_seam_gives_the_box_its_own_seam_before_the_verb() {
        assert_eq!(register_command(None), "Reg $g 'box register-desktop' 60");
        assert_eq!(register_command(Some(true)), "Reg $g 'box --test-box-register ok register-desktop' 60");
        assert_eq!(register_command(Some(false)), "Reg $g 'box --test-box-register fail register-desktop' 60");
    }

    /// A commit a macOS builder's line names.
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_mac_prepare_line_carries_only_a_root_a_macos_builder_may_have() {
        assert_eq!(
            mac_prepare_line("/Users/b/gate-remote", 1),
            Ok("/bin/sh -s -- prepare /Users/b/gate-remote 1".to_owned())
        );
        assert_eq!(mac_prepare_line("/r_1/x.y-z", 1), Ok("/bin/sh -s -- prepare /r_1/x.y-z 1".to_owned()));
        for root in [
            "",
            "/",
            "relative/root",
            "/a/../b",
            "/a/./b",
            "/a//b",
            "/a/",
            "/a b",
            "/a;rm",
            "/a/$(x)",
            "/a'b",
            "/a:b",
            "/a\nb",
            "/a`b",
        ] {
            assert!(mac_prepare_line(root, 1).is_err(), "{root:?} is refused");
        }
    }

    #[test]
    fn a_mac_prepare_line_carries_the_slot_count_and_refuses_one_outside_1_to_64() {
        assert_eq!(MOST_SLOTS, 64, "the script's own check names 64");
        assert_eq!(mac_prepare_line("/r", 7), Ok("/bin/sh -s -- prepare /r 7".to_owned()));
        assert_eq!(mac_prepare_line("/r", 64), Ok("/bin/sh -s -- prepare /r 64".to_owned()));
        for count in [0, 65, u32::MAX] {
            assert_eq!(
                mac_prepare_line("/r", count),
                Err(format!("the slot count {count} is not a whole number from 1 to 64")),
                "{count} makes no line"
            );
        }
    }

    #[test]
    fn the_mac_script_writes_the_slot_count_in_prepare_mode_only() {
        for needed in [
            "prepare) [ \"$#\" = 3 ] || fail \"the push sent $# words, not 3\";;",
            "case $count in ''|0*|*[!0-9]*) fail \"the slot count $count is not a whole number from 1 to 64\";; esac\n",
            "[ \"$count\" -le 64 ] 2>/dev/null || fail \"the slot count $count is not a whole number from 1 to 64\"\n",
            "st=$root/slots.json.$$.tmp\n",
            "/bin/rm -f \"$root\"/slots.json.*.tmp\n",
            "if [ -d \"$sj\" ] || [ -L \"$sj\" ]; then say \"note no slot count written: $sj is not a plain file\"\n",
            "elif printf '{\"v\":1,\"slots\":%s}\\n' \"$count\" >\"$st\" && /bin/mv -f \"$st\" \"$sj\"; then say \"slots $count\"\n",
            "else /bin/rm -f \"$st\"; say \"note no slot count written: could not write $sj\"; fi\n",
        ] {
            assert!(MAC_SCRIPT.contains(needed), "the script holds {needed:?}");
        }
        let prepare = MAC_SCRIPT.find("if [ \"$mode\" = prepare ]; then\n").expect("the prepare step");
        let write = MAC_SCRIPT.find("elif printf '{\"v\":1").expect("the count's write");
        let refused = MAC_SCRIPT.find("if [ -d \"$sj\" ] || [ -L \"$sj\" ]").expect("the count file's check");
        let swept = MAC_SCRIPT.find("/bin/rm -f \"$root\"/slots.json.*.tmp").expect("the temps' sweep");
        assert!(
            prepare < swept && swept < refused && refused < write,
            "the sweep and the check come before the write"
        );
        let judged = MAC_SCRIPT.find("owned \"$root\" || fail").expect("the root is judged");
        assert!(
            judged < prepare && prepare < write,
            "the count is written in prepare, after the root is judged"
        );
        assert!(
            MAC_SCRIPT.find("umask 077").is_some_and(|at| at < write),
            "the count file is 0600 by the umask"
        );
    }

    #[test]
    fn a_slots_fact_is_said_as_the_builder_s_slot_count_after_its_desktop_lines() {
        assert_eq!(fact("gate-push: slots 3"), Some(Fact::Slots("3".to_owned())));
        let facts: Vec<Fact> = [
            "gate-push: installed 0.2.0",
            "gate-push: slots 3",
            "gate-push: helper-installed",
            REGISTERED,
        ]
        .iter()
        .filter_map(|line| fact(line))
        .collect();
        assert_eq!(slot_line("b1", &facts), Some("push: b1: slot count 3".to_owned()));
        assert_eq!(
            succeeded("b1", "0.2.0", &facts),
            Some(vec![
                "push: b1: installed gate 0.2.0".to_owned(),
                "push: b1: installed the desktop helper".to_owned(),
                "push: b1: registered the desktop task".to_owned(),
                "push: b1: slot count 3".to_owned(),
            ])
        );
        assert_eq!(slot_line("b1", &facts[..1]), None, "a push that wrote no count says no count");
        assert_eq!(root_expression(place(false), "D:\\gate-remote"), "'D:\\gate-remote'");
    }

    #[test]
    fn a_mac_build_line_carries_only_checked_words() {
        let id = &COMMIT[..12];
        let version = format!("{}+{id}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            mac_build_line("/r", COMMIT, id, &version),
            Ok(format!("/bin/sh -s -- build /r {COMMIT} {id} {version}"))
        );
        assert!(
            mac_build_line("/r", COMMIT, COMMIT, &format!("10.20.30+{COMMIT}")).is_ok(),
            "an id of all 40 digits and a version of many-digit numbers"
        );
        assert!(
            mac_build_line("/r/", COMMIT, id, &version).is_err(),
            "the root is checked as the prepare line's"
        );
        let upper = COMMIT.to_uppercase();
        let lettered = COMMIT.replacen('0', "g", 1);
        let longer = format!("{COMMIT}0");
        for sha in [&COMMIT[..39], longer.as_str(), upper.as_str(), lettered.as_str(), ""] {
            assert!(mac_build_line("/r", sha, id, &version).is_err(), "the sha {sha:?} is refused");
        }
        for bad in [&COMMIT[..11], "123456789abc", "0123456789AB", "0123456789ab-dirty.12345678", ""] {
            assert!(
                mac_build_line("/r", COMMIT, bad, &format!("{}+{bad}", env!("CARGO_PKG_VERSION"))).is_err(),
                "the id {bad:?} is refused"
            );
        }
        for version in [
            format!("0.1.0+{}", &COMMIT[..13]),
            format!("0.1+{id}"),
            format!("v0.1.0+{id}"),
            format!("0.1.0.1+{id}"),
            format!("0..1+{id}"),
            format!("0.1.0+{id} "),
            format!("0.1.0+{id}\n"),
            format!("0.1.0+{id};x"),
            format!("0.1.0-rc+{id}"),
            format!("0.1.0 +{id}"),
            format!(r"0.1.0+{id}\u{{7}}"),
            id.to_owned(),
        ] {
            assert!(mac_build_line("/r", COMMIT, id, &version).is_err(), "the version {version:?} is refused");
        }
    }

    #[test]
    fn a_mac_build_s_facts_map_to_the_box_lines() {
        let facts = |lines: &[&str]| -> Vec<Fact> { lines.iter().filter_map(|line| fact(line)).collect() };
        let box_lines = |lines: &[&str]| installed_lines("m1", "gate-box", "0.2.0", &facts(lines));
        assert_eq!(
            box_lines(&["gate-push: replaced 0.1.0", "gate-push: installed 0.2.0"]),
            Some(vec![
                "push: m1: replaced gate-box 0.1.0".to_owned(),
                "push: m1: installed gate-box 0.2.0".to_owned()
            ])
        );
        assert_eq!(
            box_lines(&["gate-push: installed 0.2.0"]),
            Some(vec!["push: m1: installed gate-box 0.2.0".to_owned()]),
            "a first install says no replaced line"
        );
        assert_eq!(box_lines(&["gate-push: ready"]), None);
        assert_eq!(fact("gate-push: version "), Some(Fact::Version(String::new())), "no installed box");
        assert_eq!(fact("gate-push: version 0.2.0"), Some(Fact::Version("0.2.0".to_owned())));
        let failed = heard(1, &["gate-push: failed another gate push is installing on this builder"], Some("noise"));
        assert_eq!(
            mac_ended(&failed, &facts(&failed.marked.iter().map(String::as_str).collect::<Vec<_>>()), BOUND),
            Err("another gate push is installing on this builder".to_owned())
        );
        assert_eq!(
            mac_ended(&heard(255, &[], Some("Connection refused")), &[], BOUND),
            Err("Connection refused".to_owned())
        );
        assert_eq!(mac_ended(&heard(0, &[], None), &[], BOUND), Ok(()));
    }

    #[test]
    fn the_mac_script_builds_without_seams_and_runs_only_when_whole() {
        for word in ["--features", "--all-features", "test-seams"] {
            assert!(!MAC_SCRIPT.contains(word), "the script never names {word}");
        }
        assert!(
            MAC_SCRIPT.contains(concat!(
                "out=$(cd / && bounded 1800 cargo build --release --locked --manifest-path \"$gp/src/Cargo.toml\" -p gate-box-unix \\\n",
                "--target-dir \"$gp/target\" --message-format=json 2>>\"$gp/build.log\")\n"
            )),
            "the script builds the box alone, locked, from /, so no cargo config above the checkout is read, into the push's own \
             target folder"
        );
        assert!(MAC_SCRIPT.trim_start().starts_with("main() {"), "the body is one function");
        assert!(
            MAC_SCRIPT.ends_with("\n}\nmain \"$@\"\n"),
            "the function is called on the last line alone"
        );
        for needed in [
            "exec </dev/null",
            "trap '' PIPE HUP",
            "umask 077",
            "/usr/bin/lockf -s -t 0 9",
            "GIT_CEILING_DIRECTORIES",
        ] {
            assert!(MAC_SCRIPT.contains(needed), "the script holds {needed}");
        }
        assert!(
            MAC_SCRIPT.is_ascii() && !MAC_SCRIPT.contains('\r'),
            "the script is plain ASCII with LF line ends"
        );
    }

    #[test]
    fn every_mac_script_git_call_closes_the_lock_and_reads_no_user_config() {
        let wrapper = r#"g() { git -c gc.auto=0 -c maintenance.auto=false -c core.fsmonitor=false -c core.hooksPath=/dev/null "$@" 9>&-; }"#;
        assert!(MAC_SCRIPT.lines().any(|line| line == wrapper), "git runs through one wrapper");
        for line in MAC_SCRIPT.lines().filter(|line| *line != wrapper && !line.starts_with("tool git ")) {
            let words = line.split(|c: char| c.is_whitespace() || c == '(');
            assert!(!words.into_iter().any(|word| word == "git"), "git is called only through g: {line}");
        }
        for needed in [
            "GIT_CONFIG_GLOBAL=/dev/null\n",
            "GIT_CONFIG_NOSYSTEM=1\n",
            "GIT_NO_REPLACE_OBJECTS=1\n",
            "export GIT_CEILING_DIRECTORIES GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM GIT_NO_REPLACE_OBJECTS\n",
            "RUSTFLAGS='' RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER=''\nexport RUSTFLAGS RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER\n",
            "\nLC_ALL=C\nexport LC_ALL\n",
        ] {
            assert!(MAC_SCRIPT.contains(needed), "the script holds {needed:?}");
        }
        let scrub = MAC_SCRIPT.find("GIT_[A-Za-z0-9_]*").expect("the GIT_ variables are removed");
        for set in ["GIT_CONFIG_GLOBAL=", "GIT_NO_REPLACE_OBJECTS="] {
            let at = MAC_SCRIPT.find(set).expect("the variable is set");
            assert!(scrub < at, "{set} is set after the scrub");
        }
        assert!(!MAC_SCRIPT.contains("unset RUSTFLAGS"), "the wrappers are set empty, not unset");
    }

    #[test]
    fn the_mac_script_bounds_cargo_and_refuses_what_would_break_the_install() {
        for needed in [
            "[ -x /usr/bin/perl ] || fail 'the builder has no /usr/bin/perl'",
            "xcode-select -p",
            "tool cargo 'run install-macos.sh --only \"Rust\"'",
            "if [ ! -e \"$root\" ]; then /bin/mkdir -p -m 700 \"$root\"",
            "--shared=0600 src.git",
            "/bin/mv -fh \"$tmp\" \"$box\"",
            "if [ -L \"$box\" ]; then fail \"$box is a symbolic link\"; fi",
            "if [ -d \"$box\" ]; then fail \"$box is a folder\"; fi",
            "[ \"$(/usr/bin/stat -f %l \"$1\" 2>/dev/null)\" = 1 ] || fail \"$1 is a link\"",
        ] {
            assert!(MAC_SCRIPT.contains(needed), "the script holds {needed:?}");
        }
        let prepare = MAC_SCRIPT.find("if [ \"$mode\" = prepare ]; then\n").expect("the prepare step");
        for tool in ["tool git", "tool cc", "tool cargo", "[ -x /usr/bin/perl ]"] {
            assert!(
                MAC_SCRIPT.find(tool).is_some_and(|at| at < prepare),
                "{tool} is checked before prepare returns"
            );
        }
        for file in ["plain \"$lock\"", "plain \"$gp/build.log\"", "plain \"$gp/building\""] {
            assert!(MAC_SCRIPT.contains(file), "{file} is checked before it is opened");
        }
    }

    #[test]
    fn the_pc_waits_for_a_mac_build_past_the_script_s_own_cargo_bound() {
        let cargo = CARGO_BOUND.as_secs();
        assert_eq!(cargo, 1800, "a cold build of the box takes minutes");
        assert_eq!(
            BUILD_BOUND,
            CARGO_BOUND + Duration::from_secs(600),
            "the PC waits 10 minutes past cargo's bound, so the script's line for it reaches the PC"
        );
        for needed in [
            format!("bounded {cargo} cargo build"),
            format!("fail \"cargo build did not finish in {cargo} s; see $gp/build.log\""),
        ] {
            assert!(MAC_SCRIPT.contains(&needed), "the script holds {needed:?}");
        }
    }

    #[test]
    fn the_mac_script_s_bound_kills_the_whole_process_group() {
        let helper = concat!(
            "if (!$p) { setpgrp(0, 0); exec { $ARGV[0] } @ARGV or exit 127 }\n",
            "setpgrp($p, $p);\n",
            "$SIG{ALRM} = sub { kill \"KILL\", -$p; waitpid $p, 0; exit 142 };\n",
            "alarm $t; waitpid $p, 0; alarm 0;\n",
            "exit($? & 127 ? 128 + ($? & 127) : $? >> 8)' \"$@\"\n",
        );
        assert!(
            MAC_SCRIPT.contains(helper),
            "the child leads a group of its own, which is killed whole at the bound"
        );
        assert!(!MAC_SCRIPT.contains("alarm shift; exec"), "no bound signals the program alone");
        let bounded: Vec<&str> = MAC_SCRIPT.lines().filter(|line| line.contains("bounded ")).collect();
        assert_eq!(bounded.len(), 3, "the login PATH, the --version reads and cargo are bounded: {bounded:?}");
    }

    #[test]
    fn the_mac_script_names_the_file_tools_by_their_macos_paths() {
        let bare = ["stat", "mv", "find", "cp", "rm", "mkdir", "chmod", "pgrep"];
        for line in MAC_SCRIPT.lines() {
            let words = line.split(|c: char| c.is_whitespace() || "(){};|&`\"'$".contains(c));
            for word in words {
                assert!(!bare.contains(&word), "{word} is called by its path: {line}");
            }
        }
        for needed in [
            "/usr/bin/stat -f %l",
            "/bin/mv -fh",
            "/usr/bin/find \"$1\" -prune",
            "/bin/cp \"$exe\"",
            "/bin/rm -rf src/.git",
            "/bin/mkdir -m 700",
            "/bin/chmod 700",
        ] {
            assert!(MAC_SCRIPT.contains(needed), "the script holds {needed:?}");
        }
    }

    #[test]
    fn the_mac_script_makes_the_checkout_s_git_folder_afresh_and_checks_the_tree() {
        let readied = MAC_SCRIPT
            .split_once("readied() {\n")
            .and_then(|(_, rest)| rest.split_once("\n}\n"))
            .map(|(body, _)| body)
            .expect("the checkout is readied by one function");
        let removed = readied.find("/bin/rm -rf src/.git || return 1").expect("the checkout's .git is removed");
        let made = readied.find("g init -q src ").expect("and made again");
        let alternates = readied
            .find(">src/.git/objects/info/alternates || return 1")
            .expect("its alternates written");
        assert!(removed < made && made < alternates, "removed, made, then pointed at src.git: {readied}");
        assert!(!MAC_SCRIPT.contains("locks src/.git"), "no lock is swept in a .git that is made afresh");
        assert!(!MAC_SCRIPT.contains("rev-parse --git-dir"), "no .git is judged before it is made again");
        assert!(
            MAC_SCRIPT.contains("g -C src diff-index --quiet HEAD -- 2>>build.log || fail"),
            "the checkout differs from its commit in no file"
        );
    }

    #[test]
    fn the_mac_script_keeps_src_git_whole() {
        let made = MAC_SCRIPT.find("g init -q --bare --shared=0600 src.git").expect("src.git is made");
        let judged = MAC_SCRIPT
            .find("folder \"$gp/src.git\"\n")
            .expect("src.git is judged as every push folder");
        let swept = MAC_SCRIPT
            .find("locks src.git -maxdepth 1 '(' -name packed-refs.lock -o -name HEAD.lock -o -name config.lock ')' -mmin +30\n")
            .expect("old locks in src.git are swept");
        let gc = MAC_SCRIPT
            .find("{ setting receive.autogc false && setting gc.auto 0; }")
            .expect("src.git runs no automatic gc");
        let prepare = MAC_SCRIPT.find("if [ \"$mode\" = prepare ]; then\n").expect("the prepare step");
        assert!(
            made < judged && judged < swept && swept < gc && gc < prepare,
            "both steps make, judge, sweep and set up src.git first"
        );
        assert!(
            MAC_SCRIPT.contains("locks src.git/refs -name '*.lock' -mmin +30\n"),
            "old ref locks are swept"
        );
    }

    #[test]
    fn every_script_line_fits_150_characters() {
        for script in [super::SCRIPT, MAC_SCRIPT] {
            for line in script.lines() {
                assert!(line.chars().count() <= 150, "{} characters: {line}", line.chars().count());
            }
        }
    }

    #[test]
    fn the_desktop_facts_parse() {
        assert_eq!(fact("gate-push: helper-installed"), Some(Fact::HelperInstalled));
        assert_eq!(fact(r"gate-push: registered \gate\desktop-helper for S-1-5-21-0"), Some(Fact::Registered));
        assert_eq!(
            fact("gate-push: unregistered the test seam refused "),
            Some(Fact::Unregistered("the test seam refused".to_owned()))
        );
        assert_eq!(fact("gate-push: unregistered"), Some(Fact::Unregistered(String::new())));
        assert_eq!(fact("gate-register: registered x"), None, "the verb's own line states no fact");
    }

    #[test]
    fn desktop_facts_map_to_their_lines_after_the_gate_s() {
        let said = |heard: &Heard| said("b1", "0.2.0", heard, BOUND);
        assert_eq!(
            said(&heard(
                0,
                &["gate-push: installed 0.2.0", "gate-push: helper-installed", REGISTERED],
                None
            )),
            out(&[
                "push: b1: installed gate 0.2.0",
                "push: b1: installed the desktop helper",
                "push: b1: registered the desktop task"
            ])
        );
        assert_eq!(
            said(&heard(0, &["gate-push: same 0.2.0", REGISTERED], None)),
            out(&["push: b1: gate 0.2.0 already installed", "push: b1: registered the desktop task"]),
            "an identical gate still registers, and a helper of the same bytes says nothing"
        );
        assert_eq!(
            said(&heard(0, &["gate-push: same 0.2.0", "gate-push: unregistered access denied\u{7}"], None)),
            out(&[
                "push: b1: gate 0.2.0 already installed",
                r"push: b1: desktop task not registered: access denied\u{7}"
            ]),
            "a failed registration is said on the builder's line and fails nothing"
        );
        assert_eq!(
            said(&heard(
                1,
                &[
                    "gate-push: installed 0.2.0",
                    r"gate-push: failed could not install D:\x\gate-desktop-helper.exe: denied"
                ],
                None
            )),
            failure(r"push: b1 failed: could not install D:\x\gate-desktop-helper.exe: denied"),
            "a failed helper install fails the push, gate.exe installed or not"
        );
    }

    fn heard(status: u32, marked: &[&str], last_error: Option<&str>) -> Heard {
        Heard {
            end: End::Exited(status),
            first: None,
            marked: marked.iter().map(|line| (*line).to_owned()).collect(),
            last_error: last_error.map(str::to_owned),
            problem: None,
        }
    }

    fn out(lines: &[&str]) -> Said {
        Said {
            notes: Vec::new(),
            out: lines.iter().map(|line| (*line).to_owned()).collect(),
            failure: None,
        }
    }

    fn failure(line: &str) -> Said {
        Said {
            notes: Vec::new(),
            out: Vec::new(),
            failure: Some(line.to_owned()),
        }
    }

    #[test]
    fn machine_lines_map_to_the_owners_lines() {
        let said = |heard: &Heard| said("b1", "0.2.0", heard, BOUND);
        assert_eq!(
            said(&heard(0, &["gate-push: same 0.2.0"], None)),
            out(&["push: b1: gate 0.2.0 already installed"])
        );
        assert_eq!(
            said(&heard(0, &["gate-push: replaced 0.1.0", "gate-push: installed 0.2.0"], None)),
            out(&["push: b1: replaced gate 0.1.0", "push: b1: installed gate 0.2.0"])
        );
        assert_eq!(
            said(&heard(0, &["gate-push: installed 0.2.0"], None)),
            out(&["push: b1: installed gate 0.2.0"])
        );
        assert_eq!(
            said(&heard(0, &["gate-push: installed "], None)),
            out(&["push: b1: installed gate 0.2.0"]),
            "a version the builder could not read is this PC's"
        );
        assert_eq!(
            said(&heard(
                0,
                &[
                    "gate-push: note could not delete D:\\x\\gate.exe.1.old: denied",
                    "gate-push: installed 0.2.0"
                ],
                None
            )),
            Said {
                notes: vec![r"push: b1: could not delete D:\x\gate.exe.1.old: denied".to_owned()],
                ..out(&["push: b1: installed gate 0.2.0"])
            },
            "a note never fails the push"
        );
        assert_eq!(
            said(&heard(1, &["gate-push: failed the copy arrived damaged"], Some("noise"))),
            failure("push: b1 failed: the copy arrived damaged")
        );
        assert_eq!(
            said(&heard(
                1,
                &["gate-push: installed 0.2.0", "gate-push: slots 3", "gate-push: failed the helper failed"],
                None
            )),
            Said {
                out: vec!["push: b1: slot count 3".to_owned()],
                ..failure("push: b1 failed: the helper failed")
            },
            "a push that failed after it wrote the count still says it"
        );
        assert_eq!(said(&heard(0, &[], None)), failure("push: b1 failed: no answer"));
        assert_eq!(
            said(&heard(255, &[], Some("ssh: connect to host b1 port 22: Connection refused"))),
            failure("push: b1 failed: ssh: connect to host b1 port 22: Connection refused")
        );
        assert_eq!(
            said(&heard(255, &["gate-push: installed 0.2.0"], Some("Connection reset"))),
            failure("push: b1 failed: Connection reset"),
            "an ssh that failed with no failed line failed"
        );
        let timed_out = Heard {
            end: End::TimedOut,
            ..heard(0, &[], None)
        };
        assert_eq!(said(&timed_out), failure("push: b1 failed: timed out after 300 s"));
        assert_eq!(
            super::said("b1", "0.2.0", &timed_out, Duration::from_millis(250)),
            failure("push: b1 failed: timed out after 1 s")
        );
        assert_eq!(
            said(&Heard::failed("cannot run ssh: not found".to_owned())),
            failure("push: b1 failed: cannot run ssh: not found")
        );
    }

    #[test]
    fn a_call_that_ends_before_reading_its_input_says_why() {
        let ended_early = Heard {
            problem: Some("cannot feed the call: The pipe is being closed. (os error 232)".to_owned()),
            ..heard(255, &[], None)
        };
        assert_eq!(
            said("b1", "0.2.0", &ended_early, BOUND),
            failure("push: b1 failed: cannot feed the call: The pipe is being closed. (os error 232)")
        );
        let said_why = Heard {
            last_error: Some("Permission denied (publickey).".to_owned()),
            ..ended_early
        };
        assert_eq!(
            said("b1", "0.2.0", &said_why, BOUND),
            failure("push: b1 failed: Permission denied (publickey)."),
            "ssh's own reason comes first"
        );
    }

    #[test]
    fn builder_text_is_escaped_in_push_lines() {
        let said = |heard: &Heard| said("b1", "0.2.0", heard, BOUND);
        assert_eq!(
            said(&heard(1, &["gate-push: failed bad\u{1b}[31m\u{202e}x"], None)),
            failure(r"push: b1 failed: bad\u{1b}[31m\u{202e}x")
        );
        assert_eq!(
            said(&heard(0, &["gate-push: same 1\u{7}"], None)),
            out(&[r"push: b1: gate 1\u{7} already installed"])
        );
        assert_eq!(said(&heard(255, &[], Some("lost\u{200f}"))), failure(r"push: b1 failed: lost\u{200f}"));
        let prefix = "push: b1 failed: ".len();
        let escaped_first = said(&heard(1, &[&format!("gate-push: failed {}", "\u{7}".repeat(3000))], None));
        let line = escaped_first.failure.expect("a failure");
        assert_eq!(line.len(), prefix + 4096, "escaped first, then cut to 4 KiB");
        assert!(line.contains(r"failed: \u{7}\u{7}"), "the bell is escaped: {line}");
        let wide = said(&heard(1, &[&format!("gate-push: failed x{}", "\u{e9}".repeat(3000))], None));
        let line = wide.failure.expect("a failure");
        assert_eq!(line.len(), prefix + 4095, "a character the cut would split is left out");
    }

    #[test]
    fn a_version_line_parses_as_install_does() {
        assert_eq!(version_of("gate 0.1.0\r\n").as_deref(), Some("0.1.0"));
        assert_eq!(version_of("gate \t 1.2 beta  \nsecond").as_deref(), Some("1.2 beta"));
        assert_eq!(version_of("GATE 3").as_deref(), Some("3"), "matched in any letter case, as -match is");
        for output in ["", "gate", "gate ", "\ngate 1", "not gate 1", "gate1"] {
            assert_eq!(version_of(output), None, "{output:?}");
        }
    }

    #[test]
    fn endless_builder_output_keeps_bounded_lines() {
        let cap = usize::try_from(LINE_CAP).expect("the cap fits");
        let unbroken = kept(io::repeat(b'x').take(8 << 20));
        assert_eq!(
            unbroken.first.as_deref().map(str::len),
            Some(cap),
            "one line of 8 MiB is kept as its first 64 KiB"
        );
        assert_eq!(unbroken.last.as_deref().map(str::len), Some(cap));
        assert_eq!(unbroken.marked, Vec::<String>::new());

        let mut many = "gate-push: note x\n".repeat(200_000);
        many.push_str("gate-push: installed 1\n");
        let flooded = kept(Cursor::new(many));
        assert_eq!(flooded.marked.len(), MARKED_CAP);
        assert_eq!(
            flooded.marked.last().map(String::as_str),
            Some("gate-push: installed 1"),
            "the last line is kept"
        );

        let long = format!("gate-push: same {}\n", "y".repeat(100_000)).repeat(50);
        let wide = kept(Cursor::new(format!("{long}gate-push: installed 2\r\n")));
        assert_eq!(wide.marked.len(), MARKED_CAP);
        assert!(wide.marked.iter().all(|line| line.len() <= cap), "every line is cut to 64 KiB");
        assert_eq!(
            wide.marked.last().map(String::as_str),
            Some("gate-push: installed 2"),
            "a cut line's rest is skipped"
        );
        assert_eq!(wide.last.as_deref(), Some("gate-push: installed 2"));
        assert_eq!(wide.problem, None);
    }

    /// A folder of its own for `test`, empty.
    fn scratch(test: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-push-{}-{test}", std::process::id()));
        // A folder left by an earlier run of the same pid is cleared first.
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the scratch folder is made");
        folder
    }

    /// A small exe to push: a copy of the system's `whoami.exe`, which answers no `gate <version>`.
    fn stand_in() -> Vec<u8> {
        let system = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set")).join("System32");
        fs::read(system.join("whoami.exe")).expect("whoami.exe is read")
    }

    /// The script run here through local pwsh with `exe` fed, `LOCALAPPDATA` set to `local_app_data`: the
    /// `gate-push: ` lines it said and its end.
    fn run_script(exe: &[u8], local_app_data: &Path) -> Heard {
        run_script_fed(&input_for(&sha256_hex(exe), exe, HELPER), local_app_data)
    }

    /// The push line run here through local pwsh, fed `input`, `LOCALAPPDATA` set to `local_app_data`: the
    /// `gate-push: ` lines it said and its end.
    fn run_script_fed(input: &str, local_app_data: &Path) -> Heard {
        run_fed_home(input, local_app_data, None)
    }

    /// [`run_script_fed`] with `USERPROFILE` set to `home` too, when there is one.
    fn run_fed_home(input: &str, local_app_data: &Path, home: Option<&Path>) -> Heard {
        let folder = std::env::current_dir().expect("the working folder is read");
        let pwsh = find_program("pwsh", &Variables::from_process(), &folder).expect("pwsh is on PATH");
        let line = push_line();
        let args: Vec<OsString> = line.split(' ').skip(1).map(OsString::from).collect();
        let replaced = |name: &OsString| name.eq_ignore_ascii_case("LOCALAPPDATA") || (home.is_some() && name.eq_ignore_ascii_case("USERPROFILE"));
        let mut variables: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(name, _)| !replaced(name)).collect();
        variables.push(("LOCALAPPDATA".into(), local_app_data.into()));
        if let Some(home) = home {
            variables.push(("USERPROFILE".into(), home.into()));
        }
        called(&Call {
            program: &pwsh,
            args,
            input: input.as_bytes(),
            variables: &variables,
            bound: BOUND,
        })
    }

    #[test]
    fn the_pushed_input_is_the_gzip_of_the_exe_in_base64() {
        let exe = stand_in();
        let input = input_for(&sha256_hex(&exe), &exe, HELPER);
        let input = input.split('\n').nth(1).expect("the exe follows the script's line");
        let gzip = STANDARD.decode(input).expect("the input is base64");
        let mut unpacked = Vec::new();
        GzDecoder::new(gzip.as_slice()).read_to_end(&mut unpacked).expect("the input is gzip");
        assert!(unpacked == exe, "the input decompresses to the exe's own bytes");
        assert!(
            input.len() < STANDARD.encode(&exe).len(),
            "the input, {} bytes, is smaller than the exe's base64",
            input.len()
        );
    }

    #[test]
    fn an_uncaught_script_error_reaches_stderr_as_text() {
        let folder = std::env::current_dir().expect("the working folder is read");
        let pwsh = find_program("pwsh", &Variables::from_process(), &folder).expect("pwsh is on PATH");
        let line = encoded_line("throw 'boom'");
        let variables: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let heard = called(&Call {
            program: &pwsh,
            args: line.split(' ').skip(1).map(OsString::from).collect(),
            input: b"",
            variables: &variables,
            bound: BOUND,
        });
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        let last = heard.last_error.expect("the error reaches stderr");
        // CLIXML puts its `#< CLIXML` mark on a line of its own and the error inside one `<Objs>` element after it.
        assert!(last.contains("boom") && !last.contains("CLIXML") && !last.contains("<Objs"), "{last}");
    }

    #[test]
    fn the_script_installs_from_stdin() {
        let local_app_data = scratch("installs");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                format!("gate-push: installed {ANSWERED}"),
                no_root(&local_app_data),
                "gate-push: helper-installed ".to_owned(),
                REGISTERED.to_owned()
            ],
            "{heard:?}"
        );
        let installed = fs::read(local_app_data.join(r"gate\bin\gate.exe")).expect("the exe is installed");
        assert_eq!(sha256_hex(&installed), sha256_hex(&exe));
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_fresh_builder_gets_the_desktop_helper_beside_gate() {
        let local_app_data = scratch("helper-fresh");
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert!(heard.marked.iter().any(|line| line == "gate-push: helper-installed "), "{heard:?}");
        assert_eq!(fs::read(bin.join(HELPER_NAME)).expect("the helper is installed"), HELPER);
        assert_eq!(listed(&bin), [HELPER_NAME, "gate.exe", "push.lock"], "no temp or aside copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_desktop_helper_of_the_same_bytes_is_left_as_it_is() {
        let local_app_data = builder_with("helper-same", &[(HELPER_NAME, HELPER)]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                format!("gate-push: installed {ANSWERED}"),
                no_root(&local_app_data),
                REGISTERED.to_owned()
            ],
            "no helper-installed for the same bytes: {heard:?}"
        );
        assert_eq!(listed(&bin), [HELPER_NAME, "gate.exe", "push.lock"], "the helper was not set aside");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_damaged_desktop_helper_copy_fails_before_anything_is_touched() {
        let local_app_data = scratch("helper-damaged");
        let exe = stand_in();
        let heard = run_script_fed(&input_for(&sha256_hex(&exe), &exe, b"other helper bytes"), &local_app_data);
        assert_eq!(
            failed_line(&heard, &local_app_data),
            "gate-push: failed the desktop helper's copy arrived damaged"
        );
        assert!(!local_app_data.join(r"gate\bin").exists(), "nothing was made: {heard:?}");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_same_exe_path_still_installs_the_helper_and_registers() {
        let exe = stand_in();
        let local_app_data = builder_with("same-registers", &[("gate.exe", exe.as_slice())]);
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                format!("gate-push: same {ANSWERED}"),
                no_root(&local_app_data),
                "gate-push: helper-installed ".to_owned(),
                REGISTERED.to_owned()
            ],
            "{heard:?}"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// The facts a fresh install with `register` as its registration's expression says after `gate.exe` and the helper,
    /// and that it exited 0.
    fn registration_facts(test: &str, register: &str) -> Vec<String> {
        let local_app_data = scratch(test);
        let exe = stand_in();
        let heard = run_lines("", &answering_with(&sha256_hex(&exe), &exe, register), &exe, &local_app_data);
        let installed = [
            format!("gate-push: installed {ANSWERED}"),
            no_root(&local_app_data),
            "gate-push: helper-installed ".to_owned(),
        ];
        let _ = fs::remove_dir_all(&local_app_data);
        assert_eq!(heard.end, End::Exited(0), "a registration never fails the push: {heard:?}");
        assert_eq!(heard.marked.get(..3), Some(installed.as_slice()), "{heard:?}");
        heard.marked[3..].to_vec()
    }

    /// The note a script run in `local_app_data` says once gate.exe is in place, as no case makes the seam's remote root.
    fn no_root(local_app_data: &Path) -> String {
        format!(
            "gate-push: note no slot count written: {} does not exist yet; a routed run makes it, and the next push writes the count",
            local_app_data.join("gate-remote").display()
        )
    }

    #[test]
    fn a_registration_with_no_verb_line_says_its_last_line() {
        assert_eq!(
            registration_facts("register-last-line", "@{c=1;r=@('noise','the last words','  ','')}"),
            ["gate-push: unregistered the last words"]
        );
    }

    #[test]
    fn a_silent_registration_says_its_exit_status() {
        assert_eq!(
            registration_facts("register-silent", "@{c=3;r=@('','')}"),
            ["gate-push: unregistered exit 3"]
        );
    }

    #[test]
    fn a_registration_that_cannot_run_says_why() {
        let facts = registration_facts("register-cannot-run", r"Reg 'X:\no\such\gate.exe' 'box register-desktop' 5");
        assert_eq!(facts.len(), 1, "{facts:?}");
        assert!(
            facts[0].starts_with(r"gate-push: unregistered could not run X:\no\such\gate.exe: "),
            "{facts:?}"
        );
    }

    #[test]
    fn a_registration_message_of_many_lines_says_one_fact() {
        assert_eq!(
            registration_facts(
                "register-many-lines",
                "@{c=1;r=@(\"gate-register: failed: one`r`ngate-push: registered forged`ntwo\")}"
            ),
            ["gate-push: unregistered one gate-push: registered forged two"]
        );
    }

    #[test]
    fn a_registration_past_its_limit_is_killed_and_said() {
        let facts = registration_facts(
            "register-timeout",
            "Reg 'pwsh' '-NoProfile -NonInteractive -Command Start-Sleep -Seconds 60' 1",
        );
        assert_eq!(facts, ["gate-push: unregistered it did not finish in 1 s"]);
    }

    /// The helper an earlier push installed, older than [`HELPER`].
    const OLDER_HELPER: &[u8] = b"an older desktop helper";
    /// A helper aside copy an earlier push left, named as the script names one.
    const HELPER_ASIDE: &str = "gate-desktop-helper.exe.20200101000000.4.old";

    /// The helper aside copies in `bin`, in name order.
    fn helper_asides(bin: &Path) -> Vec<String> {
        listed(bin)
            .into_iter()
            .filter(|name| {
                name.starts_with("gate-desktop-helper.exe.")
                    && Path::new(name).extension().is_some_and(|extension| extension.eq_ignore_ascii_case("old"))
            })
            .collect()
    }

    #[test]
    fn an_older_desktop_helper_is_set_aside_and_replaced() {
        let local_app_data = builder_with("helper-older", &[(HELPER_NAME, OLDER_HELPER)]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert!(heard.marked.iter().any(|line| line == "gate-push: helper-installed "), "{heard:?}");
        assert_eq!(fs::read(bin.join(HELPER_NAME)).expect("the helper is installed"), HELPER);
        let asides = helper_asides(&bin);
        assert_eq!(asides.len(), 1, "the push keeps its own aside copy: {heard:?}");
        assert_eq!(fs::read(bin.join(&asides[0])).expect("the aside copy is read"), OLDER_HELPER);
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_verified_push_deletes_older_helper_aside_copies() {
        let local_app_data = builder_with("helper-asides", &[(HELPER_ASIDE, OLDER_HELPER), (HELPER_NAME, OLDER_HELPER)]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        let asides = helper_asides(&bin);
        assert_eq!(asides.len(), 1, "only this push's own aside copy is left: {heard:?}");
        assert_ne!(asides[0], HELPER_ASIDE, "the earlier push's aside copy was deleted");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_stale_helper_temp_copy_is_swept() {
        let local_app_data = builder_with("helper-stale-temp", &[("gate-desktop-helper.exe.4.tmp", b"half a helper")]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering("", &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(listed(&bin), [HELPER_NAME, "gate.exe", "push.lock"], "the stale temp copy was deleted");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_failed_helper_move_in_puts_the_old_helper_back_and_names_the_replaced_gate() {
        let local_app_data = builder_with("helper-move-in", &[("gate.exe", OLDER), (HELPER_NAME, OLDER_HELPER)]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        let heard = run_script_answering(&move_denied_when("$LiteralPath -eq $ht"), &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        let gate_asides = asides(&bin).into_iter().filter(|name| name.starts_with("gate.exe.")).collect::<Vec<_>>();
        assert_eq!(gate_asides.len(), 1, "{heard:?}");
        assert_eq!(
            heard.marked.last().cloned(),
            Some(format!(
                "gate-push: failed could not install {}: denied; the previous desktop helper is back in place; gate {ANSWERED} is \
                 installed and its previous copy is at {}",
                bin.join(HELPER_NAME).display(),
                bin.join(&gate_asides[0]).display()
            )),
            "{heard:?}"
        );
        assert!(
            !heard.marked.iter().any(|line| line.contains("registered")),
            "no registration was tried: {heard:?}"
        );
        assert_eq!(
            fs::read(bin.join(HELPER_NAME)).expect("a helper is there"),
            OLDER_HELPER,
            "the old helper is back"
        );
        assert!(helper_asides(&bin).is_empty(), "{heard:?}");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_failed_helper_install_on_the_same_gate_says_it_was_already_installed() {
        let exe = stand_in();
        let local_app_data = builder_with("helper-same-gate", &[("gate.exe", exe.as_slice())]);
        let bin = local_app_data.join(r"gate\bin");
        let heard = run_script_answering(&move_denied_when("$LiteralPath -eq $ht"), &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last().cloned(),
            Some(format!(
                "gate-push: failed could not install {}: denied; no earlier desktop helper existed; gate {ANSWERED} was already \
                 installed",
                bin.join(HELPER_NAME).display()
            )),
            "{heard:?}"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "no helper or temp copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// The user tool path every sync case pushes.
    const TOOL: &str = "~/.claude/tools/t";
    /// The fingerprint every sync case's print holds.
    const PRINT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    /// A lock hash a sync case's print holds, and another.
    const LOCK: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
    const OTHER_LOCK: &str = "efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef";

    /// A sync case's folders: the builder's `LOCALAPPDATA`, its home, and the folder its pnpm stand-in lives in.
    struct ToolCase {
        folder: PathBuf,
        local_app_data: PathBuf,
        home: PathBuf,
    }

    impl ToolCase {
        fn new(test: &str) -> ToolCase {
            let folder = scratch(test);
            let local_app_data = folder.join("appdata");
            let home = folder.join("home");
            fs::create_dir_all(&local_app_data).expect("the LOCALAPPDATA folder is made");
            fs::create_dir_all(&home).expect("the home folder is made");
            ToolCase {
                folder,
                local_app_data,
                home,
            }
        }

        /// The builder's copy of [`TOOL`].
        fn target(&self) -> PathBuf {
            self.home.join(r".claude\tools\t")
        }

        /// Writes `bytes` at `path` under the builder's copy, making its folders.
        fn seed(&self, path: &str, bytes: &[u8]) {
            let file = self.target().join(path);
            fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the folder is made");
            fs::write(file, bytes).expect("the file is written");
        }

        /// The pushed script run with the user tools `tools` fed, its pnpm a stand-in that logs each call to a marker
        /// file, says `stub said no` and exits `pnpm_exit`.
        fn run(&self, tools: &[(&str, &Print)], pnpm_exit: u32) -> Heard {
            let stub = self.folder.join("pnpm-stub.cmd");
            let marker = self.folder.join("pnpm-calls.txt");
            fs::write(
                &stub,
                format!(
                    "@echo off\r\necho %*>>\"{}\"\r\necho stub said no\r\nexit /b {pnpm_exit}\r\n",
                    marker.display()
                ),
            )
            .expect("the stand-in is written");
            let exe = stand_in();
            let slots = Slots {
                sha: &sha256_hex(&exe),
                helper_sha: &sha256_hex(HELPER),
                register: REGISTERS,
                place: place(true),
                root: SEAM_ROOT,
                count: 1,
            };
            let script = answered(&filled_with(&slots, &stub.display().to_string()), &exe);
            let input = format!(
                "{}\n{}\n{}\n{}",
                STANDARD.encode(script),
                gzipped(&exe),
                gzipped(HELPER),
                tools_line(tools)
            );
            run_fed_home(&input, &self.local_app_data, Some(&self.home))
        }

        /// How many times the pnpm stand-in ran.
        fn pnpm_calls(&self) -> usize {
            fs::read_to_string(self.folder.join("pnpm-calls.txt")).map_or(0, |text| text.lines().count())
        }

        /// The builder copy's record, `None` when there is none.
        fn record(&self) -> Option<String> {
            fs::read_to_string(self.target().join(".installed-from")).ok()
        }
    }

    impl Drop for ToolCase {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    /// A print of `files` whose fingerprint is [`PRINT`] and whose lock hash is `lock`.
    fn print_of(files: &[(&str, &[u8])], lock: &str) -> Print {
        Print {
            fingerprint: PRINT.to_owned(),
            lock: lock.to_owned(),
            files: files.iter().map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec())).collect(),
        }
    }

    /// The `user-tool` fact the script says of [`TOOL`], `packages installed` after it when `installed`.
    fn synced_line(installed: bool) -> String {
        format!(
            "gate-push: user-tool {TOOL} {}{}",
            &PRINT[..12],
            if installed { " packages installed" } else { "" }
        )
    }

    #[test]
    fn the_script_syncs_a_user_tool_and_writes_its_record() {
        let case = ToolCase::new("user-tool-sync");
        let print = print_of(&[("a.txt", b"one"), ("sub/b.bin", &[0, 1, 255])], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(heard.marked.last(), Some(&synced_line(false)), "{heard:?}");
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt was written"), b"one");
        assert_eq!(fs::read(case.target().join(r"sub\b.bin")).expect("b.bin was written"), [0, 1, 255]);
        assert_eq!(case.record(), Some(format!("{PRINT} -")), "the record is the fingerprint and the lock");
        assert_eq!(
            listed(&case.target()),
            [".installed-files", ".installed-from", "a.txt", "sub"],
            "no temporary record or manifest is left"
        );
    }

    #[test]
    fn the_script_rewrites_no_user_tool_file_whose_bytes_already_match() {
        use std::os::windows::fs::OpenOptionsExt;
        let case = ToolCase::new("user-tool-same-bytes");
        let print = print_of(&[("a.txt", b"one"), (r"sub/b.bin", &[0, 1, 255])], "-");
        let first = case.run(&[(TOOL, &print)], 0);
        assert_eq!(first.end, End::Exited(0), "{first:?}");
        // Held open with no write and no delete sharing, as a running exe holds its image: a rewrite would fail.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(case.target().join("a.txt"))
            .expect("a.txt opens");

        let second = case.run(&[(TOOL, &print)], 0);

        drop(held);
        assert_eq!(second.end, End::Exited(0), "{second:?}");
        assert_eq!(second.marked.last(), Some(&synced_line(false)), "{second:?}");
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt stays"), b"one");
        assert_eq!(case.record(), Some(format!("{PRINT} -")));
    }

    #[test]
    fn the_script_rewrites_a_user_tool_file_whose_bytes_changed() {
        let case = ToolCase::new("user-tool-changed-bytes");
        let first = case.run(&[(TOOL, &print_of(&[("a.txt", b"one"), ("b.txt", b"same")], "-"))], 0);
        assert_eq!(first.end, End::Exited(0), "{first:?}");

        let second = case.run(&[(TOOL, &print_of(&[("a.txt", b"two"), ("b.txt", b"same")], "-"))], 0);

        assert_eq!(second.end, End::Exited(0), "{second:?}");
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt was rewritten"), b"two");
        assert_eq!(fs::read(case.target().join("b.txt")).expect("b.txt stays"), b"same");
    }

    #[test]
    fn the_script_s_manifest_keeps_an_installed_user_tool_s_listed_order_and_its_old_version_folder_goes() {
        let case = ToolCase::new("user-tool-installed-order");
        case.seed(r"versions\1-a\godot-mcp.exe", b"old server");
        case.seed(r"versions\1-a\VERSION", b"1+a\n");
        case.seed("current", b"1-a\n");
        case.seed(
            ".installed-files",
            b"versions/1-a/VERSION\nversions/1-a/godot-mcp.exe\ngodot-mcp.exe\nVERSION\ncurrent\n",
        );
        let listed_order = [
            "versions/2-b/VERSION",
            "versions/2-b/godot-mcp.exe",
            "godot-mcp.exe",
            "VERSION",
            "current",
        ];
        let bytes: [&[u8]; 5] = [b"2+b\n", b"server", b"launcher", b"2+b\n", b"2-b\n"];
        let files: Vec<(&str, &[u8])> = listed_order.into_iter().zip(bytes).collect();

        let heard = case.run(&[(TOOL, &print_of(&files, "-"))], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        let manifest = fs::read_to_string(case.target().join(".installed-files")).expect("the manifest was written");
        assert_eq!(
            manifest.lines().collect::<Vec<&str>>(),
            listed_order,
            "the files in their listed order, current last"
        );
        assert_eq!(
            listed(&case.target().join("versions")),
            ["2-b"],
            "the old version folder went through the manifest"
        );
        assert_eq!(fs::read(case.target().join("current")).expect("current was written"), b"2-b\n");
    }

    #[test]
    fn the_script_deletes_only_files_its_last_push_wrote() {
        let case = ToolCase::new("user-tool-manifest-deletes");
        case.seed("a.txt", b"old");
        case.seed(r"gone\deep\x.txt", b"dropped");
        case.seed("mine.txt", b"planted");
        case.seed(".installed-files", b"a.txt\ngone/deep/x.txt\n");
        let print = print_of(&[("a.txt", b"one")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            listed(&case.target()),
            [".installed-files", ".installed-from", "a.txt", "mine.txt"],
            "the dropped file and its emptied folders went; the planted file stays: {heard:?}"
        );
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt was written"), b"one");
    }

    #[test]
    fn the_script_deletes_nothing_when_there_is_no_manifest() {
        let case = ToolCase::new("user-tool-no-manifest");
        case.seed("old.txt", b"kept");
        case.seed(r"gone\x.txt", b"kept");
        let print = print_of(&[("a.txt", b"one")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            listed(&case.target()),
            [".installed-files", ".installed-from", "a.txt", "gone", "old.txt"],
            "{heard:?}"
        );
        assert_eq!(listed(&case.target().join("gone")), ["x.txt"]);
    }

    #[test]
    fn the_script_never_deletes_inside_a_nested_node_modules() {
        let case = ToolCase::new("user-tool-nested-node-modules");
        case.seed(r"packages\x\index.ts", b"old");
        case.seed(r"packages\x\node_modules\dep\index.js", b"kept");
        case.seed(".installed-files", b"packages/x/index.ts\n");
        let print = print_of(&[("cli.ts", b"x")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(listed(&case.target().join(r"packages\x")), ["node_modules"], "{heard:?}");
        assert_eq!(
            fs::read(case.target().join(r"packages\x\node_modules\dep\index.js")).expect("the dependency stays"),
            b"kept"
        );
    }

    #[test]
    fn the_script_turns_a_file_into_a_folder_and_back() {
        let case = ToolCase::new("user-tool-kind-change");
        let first = print_of(&[("lib.ts", b"1"), ("util/a.ts", b"2")], "-");
        let second = print_of(&[("lib/index.ts", b"3"), ("util", b"4")], "-");

        for (print, names) in [
            (&first, [".installed-files", ".installed-from", "lib.ts", "util"]),
            (&second, [".installed-files", ".installed-from", "lib", "util"]),
            (&first, [".installed-files", ".installed-from", "lib.ts", "util"]),
        ] {
            let heard = case.run(&[(TOOL, print)], 0);
            assert_eq!(heard.end, End::Exited(0), "{heard:?}");
            assert_eq!(listed(&case.target()), names, "{heard:?}");
            for (path, bytes) in &print.files {
                assert_eq!(&fs::read(case.target().join(path)).expect("the file was written"), bytes, "{path}");
            }
        }
    }

    #[test]
    fn the_script_refuses_a_manifest_line_outside_the_tool() {
        let case = ToolCase::new("user-tool-manifest-outside");
        case.seed("a.txt", b"kept");
        case.seed(".installed-files", b"a.txt\n../x\n");
        case.seed(".installed-from", format!("{PRINT} -").as_bytes());
        let outside = case.home.join(r".claude\tools\x");
        fs::write(&outside, b"kept").expect("the outside file is written");
        let print = print_of(&[("b.txt", b"two")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: .installed-files names ../x, which is not a relative path; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert_eq!(fs::read(&outside).expect("the outside file stays"), b"kept");
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt stays"), b"kept");
        assert!(!case.target().join("b.txt").exists(), "nothing was written");
    }

    #[test]
    fn the_script_writes_the_manifest_of_the_files_it_wrote() {
        let case = ToolCase::new("user-tool-manifest-written");
        let print = print_of(&[("a.txt", b"one"), ("sub/b.bin", &[0, 255])], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            fs::read_to_string(case.target().join(".installed-files")).expect("the manifest was written"),
            "a.txt\nsub/b.bin\n"
        );
    }

    #[test]
    fn the_script_installs_packages_when_the_lock_changed() {
        let case = ToolCase::new("user-tool-lock-changed");
        case.seed(".installed-from", format!("{PRINT} {OTHER_LOCK}").as_bytes());
        case.seed(r"node_modules\x", b"");
        let print = print_of(&[("pnpm-lock.yaml", b"lock")], LOCK);

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(case.pnpm_calls(), 1, "{heard:?}");
        assert_eq!(heard.marked.last(), Some(&synced_line(true)), "{heard:?}");
        assert_eq!(case.record(), Some(format!("{PRINT} {LOCK}")));
    }

    #[test]
    fn the_script_installs_packages_when_node_modules_is_missing() {
        let case = ToolCase::new("user-tool-no-node-modules");
        case.seed(".installed-from", format!("{PRINT} {LOCK}").as_bytes());
        let print = print_of(&[("pnpm-lock.yaml", b"lock")], LOCK);

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(case.pnpm_calls(), 1, "{heard:?}");
        assert_eq!(heard.marked.last(), Some(&synced_line(true)), "{heard:?}");
    }

    #[test]
    fn the_script_skips_the_package_install_when_the_lock_is_the_same() {
        let case = ToolCase::new("user-tool-same-lock");
        case.seed(".installed-from", format!("{PRINT} {LOCK}").as_bytes());
        case.seed(r"node_modules\x", b"");
        let print = print_of(&[("pnpm-lock.yaml", b"lock")], LOCK);

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(case.pnpm_calls(), 0, "{heard:?}");
        assert_eq!(heard.marked.last(), Some(&synced_line(false)), "{heard:?}");
        assert_eq!(case.record(), Some(format!("{PRINT} {LOCK}")));
    }

    #[test]
    fn a_tool_with_no_lock_runs_no_package_install() {
        let case = ToolCase::new("user-tool-no-lock");
        let print = print_of(&[("cli.ts", b"x")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(case.pnpm_calls(), 0, "{heard:?}");
        assert!(!case.target().join("node_modules").exists());
    }

    #[test]
    fn a_failed_package_install_fails_the_push_and_leaves_no_record() {
        let case = ToolCase::new("user-tool-pnpm-fails");
        case.seed(".installed-from", format!("{PRINT} {OTHER_LOCK}").as_bytes());
        let print = print_of(&[("pnpm-lock.yaml", b"lock")], LOCK);

        let heard = case.run(&[(TOOL, &print)], 3);

        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(case.pnpm_calls(), 1, "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: pnpm install --frozen-lockfile exited 3: stub said no; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert_eq!(case.record(), None, "the old record was deleted and no new one written");
        assert_eq!(
            fs::read(case.local_app_data.join(r"gate\bin\gate.exe")).expect("gate.exe stays installed"),
            stand_in()
        );
    }

    #[test]
    fn the_script_refuses_a_user_tool_path_outside_home_and_writes_nothing() {
        let case = ToolCase::new("user-tool-outside-home");
        let print = print_of(&[("a.txt", b"one")], "-");
        let heard = case.run(&[("~/../x", &print)], 0);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed ~/../x is not a home-relative folder; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert!(!case.home.join(".claude").exists(), "nothing was written under home");
        assert!(!case.folder.join("x").exists(), "nothing was written beside home");

        let escaping = print_of(&[("a.txt", b"one"), ("../y", b"two")], "-");
        let heard = case.run(&[(TOOL, &escaping)], 0);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: ../y is not a relative path; gate {ANSWERED} was already installed"
            )),
            "{heard:?}"
        );
        assert!(!case.home.join(".claude").exists(), "nothing was written under home");
        assert!(!case.folder.join("y").exists());
    }

    /// Makes `link` a junction to the folder `target`, through pwsh, which needs no privilege for one.
    fn junction(link: &Path, target: &Path) {
        let folder = std::env::current_dir().expect("the working folder is read");
        let pwsh = find_program("pwsh", &Variables::from_process(), &folder).expect("pwsh is on PATH");
        let command = format!(
            "New-Item -ItemType Junction -Path '{}' -Target '{}' | Out-Null",
            link.display(),
            target.display()
        );
        let variables: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let heard = called(&Call {
            program: &pwsh,
            args: vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), command.into()],
            input: b"",
            variables: &variables,
            bound: BOUND,
        });
        assert_eq!(heard.end, End::Exited(0), "the junction is made: {heard:?}");
        assert!(link.is_dir(), "the junction leads to a folder");
    }

    /// A folder outside the case's home holding `x.js`, and the builder copy's `lib` made a junction to it.
    fn linked_lib(case: &ToolCase) -> PathBuf {
        let outside = case.folder.join("outside");
        fs::create_dir_all(&outside).expect("the outside folder is made");
        fs::write(outside.join("x.js"), b"outside").expect("the outside file is written");
        fs::create_dir_all(case.target()).expect("the copy is made");
        junction(&case.target().join("lib"), &outside);
        outside
    }

    #[test]
    fn the_script_never_deletes_through_a_linked_folder() {
        let case = ToolCase::new("user-tool-linked-delete");
        let outside = linked_lib(&case);
        case.seed(".installed-files", b"lib/x.js\n");
        let print = print_of(&[("a.txt", b"one")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(fs::read(outside.join("x.js")).expect("the file behind the link stays"), b"outside");
        assert!(case.target().join("lib").is_dir(), "the link stays");
    }

    #[test]
    fn the_script_refuses_to_write_through_a_linked_folder() {
        let case = ToolCase::new("user-tool-linked-write");
        let outside = linked_lib(&case);
        let print = print_of(&[("lib/y.js", b"one")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: lib is a link on the builder; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert!(!outside.join("y.js").exists(), "nothing was written behind the link");
    }

    #[test]
    fn a_sync_that_fails_after_a_write_lists_what_it_wrote() {
        let case = ToolCase::new("user-tool-fails-after-a-write");
        case.seed("old.txt", b"old");
        case.seed(r"dir\keep.txt", b"kept");
        case.seed(".installed-files", b"old.txt\n");
        let print = print_of(&[("a.txt", b"one"), ("dir", b"a file where a folder is")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: dir is a folder on the builder; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert_eq!(fs::read(case.target().join("a.txt")).expect("a.txt was written"), b"one");
        assert_eq!(
            fs::read_to_string(case.target().join(".installed-files")).expect("the manifest is there"),
            "a.txt\ndir\nold.txt\n",
            "the old and the new names"
        );
    }

    #[test]
    fn the_script_mirrors_a_rename_that_changes_only_case() {
        let case = ToolCase::new("user-tool-case-rename");
        case.seed("Readme.md", b"old");
        case.seed(".installed-files", b"Readme.md\n");
        let print = print_of(&[("README.md", b"new")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        // The names as the folder holds them, in their own case.
        assert_eq!(listed(&case.target()), [".installed-files", ".installed-from", "README.md"], "{heard:?}");
        assert_eq!(fs::read(case.target().join("README.md")).expect("the file was written"), b"new");
    }

    #[test]
    fn the_script_mirrors_a_rename_that_changes_only_case_when_the_bytes_match() {
        let case = ToolCase::new("user-tool-case-rename-same-bytes");
        case.seed("Readme.md", b"same");
        case.seed(".installed-files", b"Readme.md\n");
        let print = print_of(&[("README.md", b"same")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        // The names as the folder holds them, in their own case: identical bytes do not keep the old case.
        assert_eq!(listed(&case.target()), [".installed-files", ".installed-from", "README.md"], "{heard:?}");
        assert_eq!(fs::read(case.target().join("README.md")).expect("the file was written"), b"same");
    }

    #[test]
    fn the_script_refuses_a_file_path_with_a_control_character() {
        let case = ToolCase::new("user-tool-control-character");
        let print = print_of(&[("a.txt", b"one"), ("b\nc.txt", b"two")], "-");

        let heard = case.run(&[(TOOL, &print)], 0);

        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last(),
            Some(&format!(
                "gate-push: failed {TOOL}: b c.txt is not a relative path; gate {ANSWERED} is installed"
            )),
            "{heard:?}"
        );
        assert!(!case.home.join(".claude").exists(), "nothing was written under home");
    }

    #[test]
    fn a_push_with_no_user_tools_touches_no_home_folder() {
        let case = ToolCase::new("user-tool-none");

        let heard = case.run(&[], 0);

        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        // pwsh keeps its own files under the home it is given; the script makes no tool folder there.
        assert!(!case.home.join(".claude").exists(), "{heard:?}");
        assert!(!heard.marked.iter().any(|line| line.starts_with("gate-push: user-tool ")), "{heard:?}");
    }

    #[test]
    fn a_user_tool_line_maps_to_the_owners_line() {
        let text = format!("{TOOL} {} packages installed", &PRINT[..12]);
        assert_eq!(fact(&format!("gate-push: user-tool {text}")), Some(Fact::UserTool(text.clone())));
        assert_eq!(
            said(
                "b1",
                "0.2.0",
                &heard(0, &["gate-push: installed 0.2.0", &format!("gate-push: user-tool {text}")], None),
                BOUND
            ),
            out(&["push: b1: installed gate 0.2.0", &format!("push: b1: user tool {text}")])
        );
    }

    #[test]
    fn a_helper_that_does_not_match_after_its_move_puts_the_old_one_back() {
        let local_app_data = builder_with("helper-post-move", &[(HELPER_NAME, OLDER_HELPER)]);
        let bin = local_app_data.join(r"gate\bin");
        let exe = stand_in();
        // The helper's bytes in place are overwritten just after its move in, the file id kept, as a damaged write would.
        let prelude = "function Move-Item($LiteralPath,$Destination,[switch]$Force){\n\
                       Microsoft.PowerShell.Management\\Move-Item -LiteralPath $LiteralPath -Destination $Destination -Force:$Force\n\
                       if($LiteralPath -eq $ht){[IO.File]::WriteAllBytes($Destination,[byte[]](9,9,9))}}";
        let heard = run_script_answering(prelude, &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked.last().cloned(),
            Some(format!(
                "gate-push: failed could not install {}: the installed copy does not match; the previous desktop helper is back in \
                 place; gate {ANSWERED} is installed",
                bin.join(HELPER_NAME).display()
            )),
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join(HELPER_NAME)).expect("a helper is there"),
            OLDER_HELPER,
            "the old helper is back"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// The names in `folder`, in name order.
    fn listed(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .expect("the folder is listed")
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The push line run here as [`run_script`] runs it, with `prelude` put before the script on its line, so a case can
    /// stand in for one of the commands it calls: a function takes precedence over a cmdlet of the same name.
    fn run_script_after(prelude: &str, exe: &[u8], local_app_data: &Path) -> Heard {
        run_lines(prelude, &script_for(&sha256_hex(exe)), exe, local_app_data)
    }

    /// [`run_script_after`] with [`answering`]'s script, so a gate.exe holding `answers`'s bytes answers its version.
    fn run_script_answering(prelude: &str, answers: &[u8], exe: &[u8], local_app_data: &Path) -> Heard {
        run_lines(prelude, &answering(&sha256_hex(exe), answers), exe, local_app_data)
    }

    /// `script` after `prelude` on the script's line, run as the push line runs it, fed `exe`, [`HELPER`] and no user
    /// tool.
    fn run_lines(prelude: &str, script: &str, exe: &[u8], local_app_data: &Path) -> Heard {
        let script = format!("{prelude}\n{script}");
        run_script_fed(
            &format!("{}\n{}\n{}\n{}", STANDARD.encode(script), gzipped(exe), gzipped(HELPER), tools_line(&[])),
            local_app_data,
        )
    }

    /// What the script's version read starts with.
    const VER: &str = "function Ver($p){";
    /// The version [`answering`]'s stand-in says.
    const ANSWERED: &str = "0.0.0-stand-in";

    /// [`script_for`] `sha` with its version read standing in for a gate's: a file holding `answers`'s bytes says
    /// `gate` [`ANSWERED`], as a gate would, since no exe the system has answers `--version` so; any other file is run.
    fn answering(sha: &str, answers: &[u8]) -> String {
        answering_with(sha, answers, REGISTERS)
    }

    /// [`answering`] with `register` as the registration's expression.
    fn answering_with(sha: &str, answers: &[u8], register: &str) -> String {
        answering_in(sha, answers, register, place(true))
    }

    /// [`answering_with`] installing into `place`.
    fn answering_in(sha: &str, answers: &[u8], register: &str, place: Place<'_>) -> String {
        let helper_sha = sha256_hex(HELPER);
        let script = filled(&Slots {
            sha,
            helper_sha: &helper_sha,
            register,
            place,
            root: SEAM_ROOT,
            count: 1,
        });
        answered(&script, answers)
    }

    /// `script` with its version read standing in for a gate's, as [`answering`]'s does for `answers`.
    fn answered(script: &str, answers: &[u8]) -> String {
        assert!(script.contains(VER), "the script reads versions with Ver");
        let stand_in = format!(
            "{VER}$h=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([IO.File]::ReadAllBytes($p)))\n\
             if($h -eq '{}'){{return '{ANSWERED}'}}\n",
            sha256_hex(answers)
        );
        script.replacen(VER, &stand_in, 1)
    }

    /// An older gate a case's builder holds.
    const OLDER: &[u8] = b"an older gate";
    /// An aside copy an earlier push left, named as the script names one, and its bytes.
    const ASIDE: &str = "gate.exe.20200101000000.4.old";
    const ASIDE_BYTES: &[u8] = b"an older aside copy";
    /// A second aside copy an earlier push left.
    const OTHER_ASIDE: &str = "gate.exe.20200102000000.5.old";
    /// What another process writes over gate.exe.
    const FOREIGN: &[u8] = &[1, 2, 3];
    /// What another process does to gate.exe, `$Destination` in [`around_the_move_in`]: it puts a new file of its own,
    /// [`FOREIGN`], in the copy's place.
    const REPLACES: &str = "[IO.File]::Delete($Destination);[IO.File]::WriteAllBytes($Destination,[byte[]](1,2,3))";

    /// A scratch LOCALAPPDATA for `test` whose install folder holds `files`, each a name and its bytes.
    fn builder_with(test: &str, files: &[(&str, &[u8])]) -> PathBuf {
        let local_app_data = scratch(test);
        let bin = local_app_data.join(r"gate\bin");
        fs::create_dir_all(&bin).expect("the bin folder is made");
        for (name, bytes) in files {
            fs::write(bin.join(name), bytes).expect("a builder file is written");
        }
        local_app_data
    }

    /// The aside copies in `bin`, in name order.
    fn asides(bin: &Path) -> Vec<String> {
        listed(bin)
            .into_iter()
            .filter(|name| Path::new(name).extension().is_some_and(|extension| extension.eq_ignore_ascii_case("old")))
            .collect()
    }

    /// `exe` pushed through the script filled for `place`, its version answered as [`answering`]'s, run as the push line
    /// runs it with `LOCALAPPDATA` set to `local_app_data`.
    fn run_script_in(place: Place<'_>, exe: &[u8], local_app_data: &Path) -> Heard {
        run_lines("", &answering_in(&sha256_hex(exe), exe, REGISTERS, place), exe, local_app_data)
    }

    /// `folder` as a PowerShell expression: the path in single quotes.
    fn quoted(folder: &Path) -> String {
        format!("'{}'", folder.display())
    }

    #[test]
    fn the_script_refuses_a_builder_whose_program_files_folder_is_elsewhere() {
        let local_app_data = scratch("program-files-elsewhere");
        let gate = local_app_data.join("gate");
        let dir = quoted(&gate.join("bin"));
        let place = Place {
            dir: &dir,
            program_files: r"Q:\Program Files",
            root: None,
        };
        let heard = run_script_in(place, &stand_in(), &local_app_data);
        let program_files = std::env::var("ProgramFiles").expect("ProgramFiles is set");
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!(
                "gate-push: failed the builder's Program Files folder is {program_files}, not Q:\\Program Files"
            )],
            "{heard:?}"
        );
        assert!(!gate.exists(), "the install folder is not made");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_script_refuses_an_install_folder_this_user_owns() {
        let local_app_data = scratch("user-owned-folder");
        let gate = local_app_data.join("gate");
        let dir = quoted(&gate.join("bin"));
        let place = Place {
            dir: &dir,
            program_files: r"C:\Program Files",
            root: None,
        };
        let heard = run_script_in(place, &stand_in(), &local_app_data);
        let line = failed_line(&heard, &local_app_data);
        assert_refused(&line, &format!("gate-push: failed {}", gate.display()), "change what is in it");
        assert!(!gate.join("bin").exists(), "bin is not made before gate is judged");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    #[expect(clippy::disallowed_methods, reason = "a test's one mklink takes no spawn lock")]
    fn the_script_refuses_a_gate_folder_that_is_a_link() {
        let local_app_data = scratch("gate-link");
        let gate = local_app_data.join("gate");
        let target = local_app_data.join("target");
        fs::create_dir_all(&target).expect("the target folder is made");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&gate)
            .arg(&target)
            .output()
            .expect("mklink runs");
        assert!(made.status.success(), "the junction is made: {made:?}");
        let dir = quoted(&gate.join("bin"));
        let place = Place {
            dir: &dir,
            program_files: r"C:\Program Files",
            root: None,
        };
        let heard = run_script_in(place, &stand_in(), &local_app_data);
        let line = failed_line(&heard, &local_app_data);
        assert_eq!(line, format!("gate-push: failed {} is a link", gate.display()), "{heard:?}");
        assert!(!target.join("bin").exists(), "no bin is made through the link");
        let _ = fs::remove_dir(&gate);
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// That `line`, which starts with `prefix` naming the object judged, refuses it for its owner, or, where an elevated
    /// runner owns what it makes as Administrators, for letting someone else `change`.
    fn assert_refused(line: &str, prefix: &str, change: &str) {
        let owned = line.starts_with(&format!("{prefix} is owned by ")) && line.ends_with(", not SYSTEM, Administrators or TrustedInstaller");
        let lets = line.starts_with(&format!("{prefix} lets ")) && line.ends_with(&format!(" {change}"));
        assert!(owned || lets, "refused for its owner or for who may change it: {line}");
    }

    /// The script's trust definitions, from its trusted SIDs to just before `Trust`, which fails the push.
    fn trust_definitions() -> &'static str {
        let start = super::SCRIPT.find("$ts=@(").expect("the script lists its trusted SIDs");
        let end = super::SCRIPT.find("function Trust(").expect("the script defines Trust");
        &super::SCRIPT[start..end]
    }

    /// What the script's `Judge` says of `object` with the mask `$mask` and the words `change`, run as the push line runs
    /// it with `LOCALAPPDATA` set to `local_app_data`: `gate-push: judged [<refusal>]`, empty between the brackets when
    /// it passes.
    fn judged(object: &Path, mask: &str, change: &str, local_app_data: &Path) -> String {
        let script = format!(
            "{}[Console]::Out.WriteLine(\"gate-push: judged [$(Judge {} {mask} '{change}')]\")",
            trust_definitions(),
            quoted(object)
        );
        let heard = run_script_fed(&format!("{}\n", STANDARD.encode(script)), local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(heard.marked.len(), 1, "{heard:?}");
        heard.marked[0].clone()
    }

    /// The system folder, `%SystemRoot%\System32`, which an administrator's install made.
    fn system32() -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set")).join("System32")
    }

    #[test]
    fn the_file_check_refuses_a_file_this_user_owns() {
        let local_app_data = scratch("user-owned-file");
        let file = local_app_data.join("gate.exe");
        fs::write(&file, b"a file this user made").expect("the file is written");
        let line = judged(&file, "$xm", "change it", &local_app_data);
        let refusal = line.strip_suffix(']').expect("the refusal is in brackets");
        assert_refused(refusal, &format!("gate-push: judged [{}", file.display()), "change it");
        let cmd = judged(&system32().join("cmd.exe"), "$xm", "change it", &local_app_data);
        assert_eq!(cmd, "gate-push: judged []", "the same check passes a file an administrator installed");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    #[expect(clippy::print_stderr, reason = "a case that cannot run here says why without failing")]
    fn the_file_check_passes_an_admin_installed_file() {
        let local_app_data = scratch("admin-file");
        let program_files = PathBuf::from(std::env::var_os("ProgramFiles").expect("ProgramFiles is set"));
        let file = program_files.join(r"PowerShell\7\pwsh.exe");
        if !file.exists() {
            eprintln!("skipped: no admin-installed file at {}", file.display());
            let _ = fs::remove_dir_all(&local_app_data);
            return;
        }
        let line = judged(&file, "$xm", "change it", &local_app_data);
        assert_eq!(line, "gate-push: judged []");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_folder_check_passes_an_admin_installed_folder() {
        let local_app_data = scratch("admin-folder");
        let line = judged(&system32(), "$fm", "change what is in it", &local_app_data);
        assert_eq!(line, "gate-push: judged []");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_folder_check_refuses_a_folder_users_may_write() {
        let local_app_data = scratch("users-writable-folder");
        let line = judged(Path::new(r"C:\ProgramData"), "$fm", "change what is in it", &local_app_data);
        assert!(line.ends_with(r"lets BUILTIN\Users change what is in it]"), "{line}");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_push_without_the_ssh_seam_installs_into_program_files() {
        let script = |ssh_seam| {
            let place = place(ssh_seam);
            filled(&Slots {
                sha: SHA,
                helper_sha: HELPER_SHA,
                register: REGISTER,
                place,
                root: &root_expression(place, r"E:\it's\gate-remote"),
                count: 7,
            })
        };
        let production = script(false);
        assert!(production.contains(r"$dir='C:\Program Files\gate\bin';"), "{production}");
        assert!(production.contains(r"$pin='C:\Program Files'"), "{production}");
        assert!(
            production.contains(r"$sr='E:\it''s\gate-remote';"),
            "the builder's own root, quoted: {production}"
        );
        let seamed = script(true);
        assert!(seamed.contains(r"$dir=(Join-Path $env:LOCALAPPDATA 'gate\bin');"), "{seamed}");
        assert!(seamed.contains("$pin=''"), "{seamed}");
        assert!(
            seamed.contains(r"$sr=(Join-Path $env:LOCALAPPDATA 'gate-remote');"),
            "the fake builder's own remote root: {seamed}"
        );
        assert!(
            seamed.contains(r"[IO.File]::Move($sn,$sj,$true);Say slots 7}}"),
            "the count's temp replaces a slots.json file in place, never moves into a folder: {seamed}"
        );
    }

    #[test]
    fn the_slot_count_step_runs_in_one_try_and_writes_its_temp_as_the_exe_s() {
        let script = filled(&Slots {
            sha: SHA,
            helper_sha: HELPER_SHA,
            register: REGISTER,
            place: place(false),
            root: "'Q:\\gate-remote'",
            count: 7,
        });
        let at = |needle: &str| {
            let found = script.find(needle);
            assert!(found.is_some(), "the script holds {needle:?}: {script}");
            found.unwrap_or_default()
        };
        // A missing drive makes Join-Path throw, so the root string is tested first, and inside the step's one try.
        let tried = at(r"try{$sr='Q:\gate-remote';if(!(Test-Path -LiteralPath $sr)){");
        let joined = at(r"$sj=Join-Path $sr 'slots.json'");
        let swept = at(r"foreach($f in Get-ChildItem -LiteralPath $sr -File -Force -Filter 'slots.json.*.tmp'){Drop $f.FullName}");
        let fresh = at(r"$s=[IO.File]::Open($sn,'CreateNew','Write','None')");
        let moved = at(r"[IO.File]::Move($sn,$sj,$true);Say slots 7}}");
        let caught = at(r#"catch{if($sn){Drop $sn};Say note "$sw $($_.Exception.Message)"}"#);
        assert!(
            tried < joined && joined < swept && swept < fresh && fresh < moved && moved < caught,
            "{script}"
        );
        at(r#"$sr does not exist yet; a routed run makes it, and the next push writes the count""#);
        at(r#"throw "$sj is not a plain file""#);
        assert!(
            !script.contains("Move-Item -LiteralPath $sn"),
            "no move that could land in a folder: {script}"
        );
    }

    #[test]
    fn a_first_install_whose_copy_fails_its_check_leaves_no_gate() {
        let local_app_data = scratch("first-mismatch");
        let heard = run_script_after("function Get-FileHash{@{Hash='MISMATCH'}}", &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            ["gate-push: failed the installed copy does not match; the copy was removed and no earlier gate.exe existed"],
            "{heard:?}"
        );
        assert_eq!(
            listed(&local_app_data.join(r"gate\bin")),
            ["push.lock"],
            "the copy that failed its check was removed"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_first_install_whose_failed_copy_cannot_be_removed_says_where_it_is() {
        let local_app_data = scratch("first-unremovable");
        let gate = local_app_data.join(r"gate\bin\gate.exe");
        // Only the removal of the installed copy fails; every other Remove-Item runs as itself.
        let prelude = "function Get-FileHash{@{Hash='MISMATCH'}}\n\
                       function Remove-Item{if($args -contains $g){throw [IO.IOException]::new('the copy is held')}\n\
                       Microsoft.PowerShell.Management\\Remove-Item @args}";
        let heard = run_script_after(prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!(
                "gate-push: failed the installed copy does not match; the copy at {} could not be removed: the copy is held",
                gate.display()
            )],
            "{heard:?}"
        );
        assert!(gate.exists(), "the copy that could not be removed is where the line says");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_lock_is_held_until_the_install_is_checked() {
        let local_app_data = scratch("lock-held");
        // The check after the move is the install's last step; a collection first ends a lock stream no variable keeps.
        let prelude = "function Get-FileHash($LiteralPath){[GC]::Collect();[GC]::WaitForPendingFinalizers()\n\
                       Say note \"lock held: $(Held (Join-Path $dir 'push.lock'))\"\n\
                       Microsoft.PowerShell.Utility\\Get-FileHash -LiteralPath $LiteralPath}";
        let heard = run_script_answering(prelude, &stand_in(), &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked.first().map(String::as_str),
            Some("gate-push: note lock held: True"),
            "{heard:?}"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_check_that_cannot_read_the_installed_copy_puts_the_old_gate_back() {
        let local_app_data = scratch("check-throws");
        let bin = local_app_data.join(r"gate\bin");
        fs::create_dir_all(&bin).expect("the bin folder is made");
        let gate = bin.join("gate.exe");
        fs::write(&gate, b"an older gate").expect("an older gate is installed");
        // The first hash is the same-exe check on the older gate; the second, after the move, fails as a held file does.
        let prelude = "$global:hashes=0;function Get-FileHash($LiteralPath){$global:hashes++\n\
                       if($global:hashes -eq 2){throw [IO.IOException]::new('the file is held')}\n\
                       Microsoft.PowerShell.Utility\\Get-FileHash -LiteralPath $LiteralPath}";
        let heard = run_script_after(prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!(
                "gate-push: failed could not install {}: the file is held; the previous gate.exe is back in place",
                gate.display()
            )],
            "{heard:?}"
        );
        assert_eq!(fs::read(&gate).expect("a gate is installed"), b"an older gate", "the older gate is back");
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "no aside or temp copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// The `failed` line the script said, and that it exited 1 with nothing installed.
    fn failed_line(heard: &Heard, local_app_data: &Path) -> String {
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert!(!local_app_data.join(r"gate\bin\gate.exe").exists(), "nothing was installed: {heard:?}");
        let line = heard.marked.iter().find(|line| line.starts_with("gate-push: failed ")).cloned();
        assert!(line.is_some(), "a failed line: {heard:?}");
        line.unwrap_or_default()
    }

    #[test]
    fn a_copy_that_is_not_gzip_fails_as_could_not_be_read() {
        let local_app_data = scratch("not-gzip");
        let exe = stand_in();
        let input = format!("{}\n{}", STANDARD.encode(script_for(&sha256_hex(&exe))), STANDARD.encode(&exe));
        let heard = run_script_fed(&input, &local_app_data);
        let line = failed_line(&heard, &local_app_data);
        assert!(line.starts_with("gate-push: failed the copy could not be read: "), "{line}");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_gzip_of_other_bytes_fails_as_damaged() {
        let local_app_data = scratch("other-gzip");
        let exe = stand_in();
        let heard = run_script_fed(&input_for(&sha256_hex(&exe), b"other bytes", HELPER), &local_app_data);
        assert_eq!(failed_line(&heard, &local_app_data), "gate-push: failed the copy arrived damaged");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn the_script_says_same_for_an_identical_exe() {
        let local_app_data = scratch("same");
        let exe = stand_in();
        let bin = local_app_data.join(r"gate\bin");
        fs::create_dir_all(&bin).expect("the bin folder is made");
        fs::write(bin.join("gate.exe"), &exe).expect("the same exe is installed");
        let heard = run_script(&exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert!(heard.marked.iter().any(|line| line.starts_with("gate-push: same")), "{heard:?}");
        assert_eq!(listed(&bin), [HELPER_NAME, "gate.exe", "push.lock"], "gate.exe was not replaced");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// A prelude whose `Move-Item` throws `denied` when `condition` holds, and else moves as itself.
    fn move_denied_when(condition: &str) -> String {
        format!(
            "function Move-Item($LiteralPath,$Destination,[switch]$Force){{if({condition}){{throw [IO.IOException]::new('denied')}}\n\
             Microsoft.PowerShell.Management\\Move-Item -LiteralPath $LiteralPath -Destination $Destination -Force:$Force}}"
        )
    }

    /// A prelude whose `Get-FileHash` runs `body` on its `nth` call, and else hashes as itself.
    fn nth_hash(nth: u32, body: &str) -> String {
        format!(
            "$global:hashes=0;function Get-FileHash($LiteralPath){{$global:hashes++\n\
             if($global:hashes -eq {nth}){{{body}}}\n\
             Microsoft.PowerShell.Utility\\Get-FileHash -LiteralPath $LiteralPath}}"
        )
    }

    #[test]
    fn a_push_that_installs_nothing_keeps_the_aside_copies() {
        let local_app_data = builder_with("installs-nothing", &[("gate.exe", OLDER), (ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        // Only the temp copy's move into place fails; the old gate's moves aside and back run as themselves.
        let heard = run_script_after(&move_denied_when("$LiteralPath -eq $tmp"), &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!(
                "gate-push: failed could not install {}: denied; the previous gate.exe is back in place",
                bin.join("gate.exe").display()
            )],
            "the older gate is back, so the aside copy is kept silently: {heard:?}"
        );
        assert_eq!(listed(&bin), ["gate.exe", ASIDE, "push.lock"], "the older aside copy is kept");
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is back"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn an_install_whose_version_cannot_be_read_fails_and_puts_the_old_gate_back() {
        let local_app_data = builder_with("unrunnable-over-old", &[("gate.exe", OLDER), (ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        // The older gate answers its version; the stand-in pushed over it does not.
        let heard = run_script_answering("", OLDER, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            ["gate-push: failed the installed gate.exe does not run; the previous gate.exe is back in place"],
            "the older gate is back, so the aside copy is kept silently: {heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is back"
        );
        assert_eq!(listed(&bin), ["gate.exe", ASIDE, "push.lock"], "the aside copies are kept");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn an_install_whose_version_cannot_be_read_keeps_every_aside_copy() {
        let local_app_data = builder_with("unrunnable-asides", &[(ASIDE, ASIDE_BYTES), (OTHER_ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        let heard = run_script(&stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                "gate-push: kept 2",
                "gate-push: failed the installed gate.exe does not run; the copy was removed and no earlier gate.exe existed"
            ],
            "{heard:?}"
        );
        assert_eq!(listed(&bin), [ASIDE, OTHER_ASIDE, "push.lock"], "every aside copy is kept");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_same_exe_that_does_not_run_keeps_the_aside_copies() {
        let exe = stand_in();
        let local_app_data = builder_with("same-unrunnable", &[("gate.exe", exe.as_slice()), (ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        let heard = run_script(&exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                "gate-push: kept 1".to_owned(),
                "gate-push: same ".to_owned(),
                no_root(&local_app_data),
                "gate-push: helper-installed ".to_owned(),
                REGISTERED.to_owned()
            ],
            "{heard:?}"
        );
        assert_eq!(listed(&bin), [HELPER_NAME, "gate.exe", ASIDE, "push.lock"], "the aside copy is kept");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_missing_gate_exe_keeps_the_aside_copy() {
        let local_app_data = builder_with("missing-gate", &[(ASIDE, OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        let heard = run_script_after(&move_denied_when("$true"), &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                "gate-push: kept 1".to_owned(),
                format!(
                    "gate-push: failed could not install {}: denied; nothing was installed and no earlier gate.exe existed",
                    bin.join("gate.exe").display()
                )
            ],
            "{heard:?}"
        );
        assert_eq!(listed(&bin), [ASIDE, "push.lock"], "the aside copy, the only gate left, is kept");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_failed_move_back_leaves_the_aside_copy_for_the_next_push() {
        let local_app_data = builder_with("failed-move-back", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // The check after the move fails, and so does the move of the aside copy back.
        let prelude = format!(
            "{}\n{}",
            nth_hash(2, "return @{Hash='MISMATCH'}"),
            move_denied_when("$LiteralPath -like '*.old'")
        );
        let first = run_script_after(&prelude, &stand_in(), &local_app_data);
        let kept = asides(&bin);
        assert_eq!(kept.len(), 1, "{first:?}");
        assert_eq!(
            first.marked,
            [
                "gate-push: kept 1".to_owned(),
                format!(
                    "gate-push: failed the installed copy does not match; the previous gate.exe is at {}",
                    bin.join(&kept[0]).display()
                )
            ],
            "{first:?}"
        );

        let mut other = stand_in();
        other.push(0);
        let second = run_script(&other, &local_app_data);

        assert_eq!(second.end, End::Exited(1), "the second push cannot verify its install: {second:?}");
        assert_eq!(asides(&bin), kept, "the first push's aside copy is kept: {second:?}");
        assert_eq!(fs::read(bin.join(&kept[0])).expect("the aside copy is read"), OLDER);
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn back_does_not_remove_a_gate_another_process_placed() {
        let local_app_data = scratch("back-first-foreign");
        let bin = local_app_data.join(r"gate\bin");
        // Another process puts its own gate.exe in place just after the move in, so the check reads its bytes.
        let heard = run_script_after(&around_the_move_in("", REPLACES), &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            ["gate-push: failed the installed copy does not match; another gate.exe was placed meanwhile and was left as it is"],
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is there"),
            FOREIGN,
            "the other gate is left"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"]);
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn back_does_not_overwrite_a_gate_another_process_placed_over_the_old_one() {
        let local_app_data = builder_with("back-old-foreign", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // Another process puts its own gate.exe in place just after the move in, so the check reads its bytes.
        let heard = run_script_after(&around_the_move_in("", REPLACES), &stand_in(), &local_app_data);
        let kept = asides(&bin);
        assert_eq!(kept.len(), 1, "{heard:?}");
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                "gate-push: kept 1".to_owned(),
                format!(
                    "gate-push: failed the installed copy does not match; another gate.exe was placed meanwhile and was left as it is, \
                     the previous gate.exe is at {}",
                    bin.join(&kept[0]).display()
                )
            ],
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is there"),
            FOREIGN,
            "the other gate is left"
        );
        assert_eq!(
            fs::read(bin.join(&kept[0])).expect("the aside copy is read"),
            OLDER,
            "the older gate is kept aside"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_first_install_whose_move_fails_leaves_a_gate_placed_meanwhile() {
        let local_app_data = scratch("first-move-foreign");
        let bin = local_app_data.join(r"gate\bin");
        // Another process takes the name gate.exe, so the move of the temp copy into place fails.
        let prelude = "function Move-Item($LiteralPath,$Destination,[switch]$Force){[IO.File]::WriteAllBytes($Destination,[byte[]](1,2,3))\n\
                       throw [IO.IOException]::new('the name is taken')}";
        let heard = run_script_after(prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!(
                "gate-push: failed could not install {}: the name is taken; nothing was installed and no earlier gate.exe existed",
                bin.join("gate.exe").display()
            )],
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is there"),
            FOREIGN,
            "the other gate is left"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_move_back_does_not_overwrite_a_gate_placed_while_gate_exe_was_missing() {
        let local_app_data = builder_with("move-back-foreign", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // The temp copy's move into place fails, so gate.exe is missing; another process writes one as the aside copy
        // is moved back.
        let prelude = "function Move-Item($LiteralPath,$Destination,[switch]$Force){\n\
                       if($LiteralPath -eq $tmp){throw [IO.IOException]::new('denied')}\n\
                       if($LiteralPath -like '*.old'){[IO.File]::WriteAllBytes($Destination,[byte[]](1,2,3))}\n\
                       Microsoft.PowerShell.Management\\Move-Item -LiteralPath $LiteralPath -Destination $Destination -Force:$Force}";
        let heard = run_script_after(prelude, &stand_in(), &local_app_data);
        let kept = asides(&bin);
        assert_eq!(kept.len(), 1, "{heard:?}");
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                "gate-push: kept 1".to_owned(),
                format!(
                    "gate-push: failed could not install {}: denied; another gate.exe was placed meanwhile and was left as it is, \
                     the previous gate.exe is at {}",
                    bin.join("gate.exe").display(),
                    bin.join(&kept[0]).display()
                )
            ],
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is there"),
            FOREIGN,
            "the other gate is left"
        );
        assert_eq!(
            fs::read(bin.join(&kept[0])).expect("the aside copy is read"),
            OLDER,
            "the older gate is kept aside"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    /// A prelude whose `Move-Item` runs `before` and `after` around the temp copy's move into place, and else moves as
    /// itself; `$Destination` is gate.exe in both.
    fn around_the_move_in(before: &str, after: &str) -> String {
        format!(
            "function Move-Item($LiteralPath,$Destination,[switch]$Force){{\n\
             if($LiteralPath -eq $tmp){{{before}}}\n\
             Microsoft.PowerShell.Management\\Move-Item -LiteralPath $LiteralPath -Destination $Destination -Force:$Force\n\
             if($LiteralPath -eq $tmp){{{after}}}}}"
        )
    }

    #[test]
    fn an_installed_copy_that_does_not_match_puts_the_old_gate_back() {
        let local_app_data = builder_with("real-mismatch", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // The bytes in place really differ from the pushed copy's, as a copy damaged on the disk would.
        let prelude = around_the_move_in("", "[IO.File]::WriteAllBytes($Destination,[byte[]](9,9,9))");
        let heard = run_script_after(&prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            ["gate-push: failed the installed copy does not match; the previous gate.exe is back in place"],
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is back"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "no aside or temp copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_gate_placed_before_the_move_in_is_left_as_it_is() {
        let local_app_data = builder_with("placed-before-move-in", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // Another process writes gate.exe after the old gate was moved aside and before the temp copy's move.
        let prelude = around_the_move_in("[IO.File]::WriteAllBytes($Destination,[byte[]](1,2,3))", "");
        let heard = run_script_after(&prelude, &stand_in(), &local_app_data);
        let kept = asides(&bin);
        assert_eq!(kept.len(), 1, "{heard:?}");
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(heard.marked.len(), 2, "{heard:?}");
        assert_eq!(heard.marked[0], "gate-push: kept 1", "{heard:?}");
        let failed = &heard.marked[1];
        let start = format!("gate-push: failed could not install {}: ", bin.join("gate.exe").display());
        let end = format!(
            "; another gate.exe was placed meanwhile and was left as it is, the previous gate.exe is at {}",
            bin.join(&kept[0]).display()
        );
        assert!(failed.starts_with(&start) && failed.ends_with(&end), "{heard:?}");
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is there"),
            FOREIGN,
            "the other gate is left"
        );
        assert_eq!(
            fs::read(bin.join(&kept[0])).expect("the aside copy is read"),
            OLDER,
            "the older gate is kept aside"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_gate_exe_that_goes_while_it_is_checked_counts_as_missing() {
        let local_app_data = builder_with("goes-while-checked", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // The installed copy is held unshared just after the move in, so neither its hash nor its identity can be read;
        // between two reads of its identity the holder lets it go and deletes it.
        let prelude = format!(
            "{}\nfunction Start-Sleep{{if($global:held){{$global:held.Dispose();$global:held=$null;[IO.File]::Delete($g)}}}}",
            around_the_move_in("", "$global:held=[IO.File]::Open($Destination,'Open','Read','None')")
        );
        let heard = run_script_after(&prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(heard.marked.len(), 1, "{heard:?}");
        let failed = &heard.marked[0];
        let start = format!("gate-push: failed could not install {}: ", bin.join("gate.exe").display());
        assert!(
            failed.starts_with(&start) && failed.ends_with("; the previous gate.exe is back in place"),
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is back"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "no aside or temp copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_gate_exe_that_goes_after_its_last_identity_read_counts_as_missing() {
        let local_app_data = builder_with("goes-after-last-read", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        // The installed copy is held unshared just after the move in, so no read of its identity succeeds; the holder
        // lets it go and deletes it only in the wait after the last read.
        let prelude = format!(
            "{}\n$global:waits=0;function Start-Sleep{{$global:waits++\n\
             if($global:waits -eq 3){{$global:held.Dispose();[IO.File]::Delete($g)}}}}",
            around_the_move_in("", "$global:held=[IO.File]::Open($Destination,'Open','Read','None')")
        );
        let heard = run_script_after(&prelude, &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(heard.marked.len(), 1, "{heard:?}");
        let failed = &heard.marked[0];
        let start = format!("gate-push: failed could not install {}: ", bin.join("gate.exe").display());
        assert!(
            failed.starts_with(&start) && failed.ends_with("; the previous gate.exe is back in place"),
            "{heard:?}"
        );
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is back"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "no aside or temp copy is left");
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_type_that_cannot_be_added_fails_the_push_before_gate_exe_is_touched() {
        let local_app_data = builder_with("no-compiler", &[("gate.exe", OLDER), (ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        // As where pwsh runs in constrained language or finds no compiler.
        let heard = run_script_after("function Add-Type{throw 'no compiler'}", &stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            ["gate-push: failed could not prepare the install: no compiler"],
            "{heard:?}"
        );
        assert_eq!(listed(&bin), ["gate.exe", ASIDE], "nothing was locked, cleaned up or replaced");
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is left"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_builder_push_lock_that_is_a_hard_link_is_refused() {
        let local_app_data = builder_with("lock-hard-link", &[("gate.exe", OLDER)]);
        let bin = local_app_data.join(r"gate\bin");
        let other = local_app_data.join("other.txt");
        fs::write(&other, b"another file").expect("the other file is written");
        fs::hard_link(&other, bin.join("push.lock")).expect("push.lock is made a second name of the other file");
        let heard = run_script(&stand_in(), &local_app_data);
        assert_eq!(heard.end, End::Exited(1), "{heard:?}");
        assert_eq!(
            heard.marked,
            [format!("gate-push: failed {} is a link", bin.join("push.lock").display())],
            "{heard:?}"
        );
        assert_eq!(listed(&bin), ["gate.exe", "push.lock"], "nothing was installed");
        assert_eq!(
            fs::read(bin.join("gate.exe")).expect("a gate is installed"),
            OLDER,
            "the older gate is left"
        );
        assert_eq!(
            fs::read(&other).expect("the other file is read"),
            b"another file",
            "the other file is untouched"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn a_cleanup_that_cannot_list_the_folder_says_so_and_still_installs() {
        let exe = stand_in();
        let local_app_data = builder_with("clean-unlisted", &[(ASIDE, ASIDE_BYTES)]);
        let bin = local_app_data.join(r"gate\bin");
        // The first listing is the stale temp copies'; the second, the cleanup's after the verified install, fails.
        let prelude = "$global:lists=0;function Get-ChildItem{$global:lists++\n\
                       if($global:lists -eq 2){throw [IO.IOException]::new('the folder is busy')}\n\
                       Microsoft.PowerShell.Management\\Get-ChildItem @args}";
        let heard = run_script_answering(prelude, &exe, &exe, &local_app_data);
        assert_eq!(heard.end, End::Exited(0), "{heard:?}");
        assert_eq!(
            heard.marked,
            [
                format!(
                    "gate-push: note could not delete the aside copies in {}: the folder is busy",
                    bin.display()
                ),
                format!("gate-push: installed {ANSWERED}"),
                no_root(&local_app_data),
                "gate-push: helper-installed ".to_owned(),
                REGISTERED.to_owned()
            ],
            "{heard:?}"
        );
        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn more_notes_than_the_cap_never_push_out_the_kept_and_failed_facts() {
        let mut lines = "gate-push: note could not delete x\n".repeat(MARKED_CAP + 4);
        lines.push_str("gate-push: kept 2\ngate-push: failed the installed gate.exe does not run\n");
        let marked = kept(Cursor::new(lines)).marked;
        assert_eq!(marked.len(), MARKED_CAP, "{marked:?}");
        assert_eq!(
            marked.get(MARKED_CAP - 2..),
            Some(
                [
                    "gate-push: kept 2".to_owned(),
                    "gate-push: failed the installed gate.exe does not run".to_owned()
                ]
                .as_slice()
            ),
            "{marked:?}"
        );
        let heard = Heard {
            marked,
            ..heard(1, &[], None)
        };
        let said = said("b1", "0.2.0", &heard, BOUND);
        assert_eq!(said.out, ["push: b1: kept 2 aside copies: gate.exe is not verified"], "{said:?}");
        assert_eq!(said.failure.as_deref(), Some("push: b1 failed: the installed gate.exe does not run"));
    }

    #[test]
    fn the_kept_fact_is_said_on_stdout_and_never_fails_a_push() {
        let kept = "push: b1: kept 2 aside copies: gate.exe is not verified";
        assert_eq!(
            said("b1", "0.2.0", &heard(0, &["gate-push: kept 2", "gate-push: same "], None), BOUND),
            out(&["push: b1: gate 0.2.0 already installed", kept])
        );
        assert_eq!(
            said(
                "b1",
                "0.2.0",
                &heard(1, &["gate-push: kept 2", "gate-push: failed the installed gate.exe does not run"], None),
                BOUND
            ),
            Said {
                out: vec![kept.to_owned()],
                ..failure("push: b1 failed: the installed gate.exe does not run")
            }
        );
    }
}
