#!/usr/bin/env bash
# Makes the macOS (Apple-silicon) builder's home mode 0700, and installs its toolchains at pinned versions from official
# release URLs, its login PATH, its git config, its cargo config (build.incremental = false, so routed cargo runs build
# without incremental compilation) and the gate's work root, and mutes its default sound output, all as the builder
# user without sudo. A separate System step, run only under sudo with --system, keeps the machine awake, raises the open-file
# limits, turns on Remote Login and installs the launchd job dev.gate.prune-work, which runs the box's prune of the work root every
# two hours as the builder user.
# Two more steps, Homebrew and FFmpeg, need an admin account and change the machine only under --admin.
#
# Run it as the builder user, over ssh or copied to the machine:
#   ssh <builder> 'bash -s' -- [flags] < tools/builder/install-macos.sh
#   bash install-macos.sh [flags]
# the System step once, separately:
#   sudo bash install-macos.sh --system --user <builder user> --only System
# and the Homebrew and FFmpeg steps once, as an admin account, in an interactive terminal (an ssh -t session works):
# creating /opt/homebrew needs sudo, so the Homebrew step runs sudo -v and asks for that account's password up front.
#   bash install-macos.sh --admin --only Homebrew,FFmpeg
#
# Flags:
#   --prefix <dir>   where every tool lands (default $HOME/gate-tools): dotnet, pwsh, node, godot, blender, bin, downloads and
#                    install.log. A leading ~/ is expanded, so a quoted ~/dir passes through ssh.
#   --root <dir>     the gate's work root (default $HOME/gate-remote), with work/ and bin/ under it, all mode 0700.
#                    With --system the default is <builder home>/gate-remote, the home read with dscl; a ~/ given
#                    there expands to root's home under sudo, so give an absolute --root with --system.
#   --only <p>[,<p>...]  runs just the steps whose names start with one of the prefixes (case-insensitive, like the
#                    Windows script's -Only), then the summary. A prefix that matches no step exits 2 before anything is
#                    written; --only Summary matches no step on purpose and runs only the summary.
#   --list           prints the step names and exits 0.
#   --system         lets the System step change the machine; needs root and --user. Without it the System step
#                    prints the commands it would run and logs SKIP.
#   --user <name>    the builder user, named in the System step's log, who runs the prune job and owns its log
#                    /Library/Logs/gate/prune-work.log; only taken with --system.
#   --admin          lets the Homebrew and FFmpeg steps change the machine; needs an account in the admin group, not
#                    root, not --system, and --only Homebrew,FFmpeg. Without it both print the commands they would run
#                    and log SKIP. An --admin run logs to stdout only, never into that account's prefix.
# An unknown argument exits 2. Every step but System, Homebrew and FFmpeg refuses to run as root (exit 2): the
# toolchains must land in the builder user's home, and --admin refuses root itself. Rust and cargo-nextest go to
# $CARGO_HOME (default ~/.cargo) and rustup's $RUSTUP_HOME, as rustup itself places them; just goes to $CARGO_HOME/bin.
# The Cargo config step writes build.incremental = false into $CARGO_HOME/config.toml, keeping every other line.
#
# Each step logs BEGIN, then OK, SKIP or FAIL with the reason, to stdout and timestamped to <prefix>/install.log; a
# failed step does not stop the later ones, and the script exits 1 when any step failed. Rerunnable: finished downloads
# in <prefix>/downloads are reused, and each step replaces what it installed before.
#
# Test hooks: INSTALL_MACOS_TEST_UID, when set, stands in for `id -u`, so test-install-macos.sh can check the root
# refusal without root; INSTALL_MACOS_TEST_GROUPS, when set, stands in for `id -Gn`'s output for the --admin check.
set -euo pipefail

prog='install-macos'
prefix="$HOME/gate-tools"
root="$HOME/gate-remote"
root_given=0
only=''
list=0
system=0
admin=0
builder_user=''

die2() {
    printf '%s: %s\n' "$prog" "$1" >&2
    exit 2
}

expand_home() {
    case "$1" in
        \~) printf '%s' "$HOME" ;;
        \~/*) printf '%s/%s' "$HOME" "${1#\~/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

# Prints the home in the output of `dscl . -read /Users/<user> NFSHomeDirectory`, the value after "NFSHomeDirectory: ";
# fails when no line gives an absolute one.
home_from_dscl() {
    local line
    while IFS= read -r line; do
        case "$line" in
            'NFSHomeDirectory: /'*)
                printf '%s' "${line#NFSHomeDirectory: }"
                return 0
                ;;
        esac
    done <<<"$1"
    return 1
}

# The prefix and CARGO_HOME reach a double-quoted line in ~/.zprofile, so only a plain absolute path is taken.
check_path_arg() {
    case "$2" in
        /*) ;;
        *) die2 "$1 '$2' is not an absolute path" ;;
    esac
    case "$2" in
        *'"'* | *'$'* | *'`'* | *\\*) die2 "$1 '$2' holds a quote, \$, backtick or backslash; give a plain path" ;;
    esac
}

usage_flags='--prefix <dir>, --root <dir>, --only <prefix>[,<prefix>...], --list, --system, --user <name>, --admin'
while [ "$#" -gt 0 ]; do
    case "$1" in
        --prefix | --root | --only | --user)
            [ "$#" -ge 2 ] && [ -n "$2" ] || die2 "$1 needs a value"
            case "$1" in
                --prefix) prefix="$2" ;;
                --root) root="$2" && root_given=1 ;;
                --only) only="${only:+$only,}$2" ;;
                --user) builder_user="$2" ;;
            esac
            shift 2
            ;;
        --list) list=1 && shift ;;
        --system) system=1 && shift ;;
        --admin) admin=1 && shift ;;
        *) die2 "unknown argument '$1'. Flags: $usage_flags" ;;
    esac
done
prefix=$(expand_home "$prefix")
root=$(expand_home "$root")
cargo_home=$(expand_home "${CARGO_HOME:-$HOME/.cargo}")
check_path_arg --prefix "$prefix"
check_path_arg --root "$root"
check_path_arg CARGO_HOME "$cargo_home"

step_names=()
step_fns=()
step() {
    step_names+=("$1")
    step_fns+=("$2")
}

lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

# True when the step name starts with the prefix, compared case-insensitively.
prefix_match() {
    local name prefix_lc
    name=$(lower "$1")
    prefix_lc=$(lower "$2")
    case "$name" in
        "$prefix_lc"*) return 0 ;;
        *) return 1 ;;
    esac
}

only_items() { printf '%s\n' "$only" | tr ',' '\n'; }

selected() {
    local p
    [ -n "$only" ] || return 0
    while IFS= read -r p; do
        if [ -n "$p" ] && prefix_match "$1" "$p"; then return 0; fi
    done < <(only_items)
    return 1
}

log_file=''
log() {
    local line
    line="$(date '+%Y-%m-%dT%H:%M:%S') $1"
    printf '%s\n' "$line"
    if [ -n "$log_file" ]; then printf '%s\n' "$line" >>"$log_file"; fi
}

reason_file=''
# A step calls fail or skip to end itself with a reason; any other failing command ends it through the ERR trap, which
# appends the command, so the first line of the reason file is the first failure.
fail() {
    printf '%s\n' "$1" >"$reason_file"
    exit 1
}
skip() {
    printf 'SKIP %s\n' "$1" >"$reason_file"
    exit 0
}

failed=''
run_step() {
    local name="$1" fn="$2" rc reason
    : >"$reason_file"
    log "BEGIN $name"
    set +e
    (
        set -eE
        trap 'printf "%s exited %s\n" "$BASH_COMMAND" "$?" >>"$reason_file"' ERR
        "$fn"
    )
    rc=$?
    set -e
    reason=$(head -n 1 "$reason_file")
    if [ "$rc" = 0 ]; then
        case "$reason" in
            'SKIP '*) log "SKIP $name: ${reason#SKIP }" ;;
            *) log "OK $name" ;;
        esac
    else
        log "FAIL $name: ${reason:-exited $rc}"
        failed="${failed:+$failed, }$name"
    fi
}

fetched=''
# Downloads a URL into <prefix>/downloads once, named from the URL's last segment unless a name is given, and leaves
# the path in $fetched. A partial download never takes the final name, so a rerun fetches it again.
fetch() {
    local url="$1" name="${2:-${1##*/}}"
    fetched="$prefix/downloads/$name"
    if [ ! -f "$fetched" ]; then
        mkdir -p "$prefix/downloads"
        curl -fsSL --retry 3 -o "$fetched.part" "$url"
        mv "$fetched.part" "$fetched"
    fi
}

# Compares a download's SHA-<bits> with the pinned value, deleting a download that does not match.
check_sum() {
    local bits="$1" file="$2" want="$3" got
    got=$(shasum -a "$bits" "$file" | cut -d ' ' -f 1)
    if [ "$got" != "$want" ]; then
        rm -f "$file"
        fail "${file##*/} SHA-$bits is $got, expected $want; the download was deleted, rerun to fetch it again"
    fi
}

# Unpacks a zip into a fresh folder under downloads and leaves its path in $unpacked.
unpacked=''
unpack_zip() {
    unpacked="$prefix/downloads/$2-extract"
    rm -rf "$unpacked"
    mkdir -p "$unpacked"
    ditto -x -k "$1" "$unpacked"
}

# A folder's mode, as stat spells it on the box this runs on.
mode_of() {
    if [ "$(uname -s)" = Darwin ]; then stat -f '%Lp' "$1"; else stat -c '%a' "$1"; fi
}

# Package caches the box's restores make land in the builder's home, so other accounts must not read it.
step_private_home() {
    local home=${HOME%/} mode
    [ ! -L "$home" ] || fail "$home is a symlink; point HOME at the builder's own folder"
    [ -O "$home" ] || fail "$home is owned by another account; the builder's home must be its own"
    mode=$(mode_of "$home")
    if [ "${mode: -3}" != 700 ]; then
        chmod 700 "$home"
        log "$home had mode $mode; set to 700"
    fi
}

# Microsoft publishes no checksum for dotnet-install.sh; the script fetches the SDK itself.
install_dotnet_sdk() {
    fetch 'https://builds.dotnet.microsoft.com/dotnet/scripts/v1/dotnet-install.sh'
    bash "$fetched" --version "$1" --install-dir "$prefix/dotnet" --no-path
}
step_dotnet_10() { install_dotnet_sdk 10.0.405; }
step_dotnet_8() { install_dotnet_sdk 8.0.428; }
step_dotnet_11() { install_dotnet_sdk 11.0.101; }
# dotnet picks the newest SDK where no global.json says otherwise, now 11; the workload targets SDK 10.0.405's band.
step_wasm_tools() {
    local dir rc=0
    dir=$(mktemp -d)
    printf '%s\n' '{"sdk":{"version":"10.0.405","rollForward":"disable"}}' >"$dir/global.json"
    (cd "$dir" && "$prefix/dotnet/dotnet" workload install wasm-tools) || rc=$?
    rm -rf "$dir"
    [ "$rc" -eq 0 ] || fail "dotnet workload install wasm-tools exited $rc"
}

step_pwsh() {
    local dir="$prefix/pwsh/7.6.6"
    # From https://github.com/PowerShell/PowerShell/releases/download/v7.6.6/hashes.sha256
    fetch 'https://github.com/PowerShell/PowerShell/releases/download/v7.6.6/powershell-7.6.6-osx-arm64.tar.gz'
    check_sum 256 "$fetched" '6df833d094ebac1c1a74340d7b3437f4aaf5e03ce640484a1c4359f3ce8b3db1'
    rm -rf "$dir"
    mkdir -p "$dir" "$prefix/bin"
    tar -xzf "$fetched" -C "$dir"
    chmod +x "$dir/pwsh"
    ln -sfn "$dir/pwsh" "$prefix/bin/pwsh"
}

# Every pwsh reads and rewrites one startup profile under the cache folder. Processes that start together write it over
# each other, and a damaged one crashes later starts before they run their script (dotnet/runtime#121977,
# PowerShell/PowerShell#26528). A read-only profile is still read and never rewritten, so the step has one pwsh write
# it into a scratch cache and renames a read-only copy over the real one, which a pwsh starting meanwhile reads whole.
step_pwsh_profile() {
    local scratch="$prefix/downloads/pwsh-profile" name=StartupProfileData-NonInteractive
    local dir="${XDG_CACHE_HOME:-$HOME/.cache}/powershell"
    [ -x "$prefix/bin/pwsh" ] || fail "$prefix/bin/pwsh is missing: run the PowerShell step first"
    rm -rf "$scratch"
    mkdir -p "$scratch"
    XDG_CACHE_HOME="$scratch" "$prefix/bin/pwsh" -NoProfile -NonInteractive -Command "'ok'" </dev/null >/dev/null 2>&1
    if [ ! -s "$scratch/powershell/$name" ]; then
        rm -rf "$scratch"
        fail 'pwsh wrote no startup profile'
    fi
    mkdir -p "$dir"
    rm -f "$dir/.$name.new"
    cp "$scratch/powershell/$name" "$dir/.$name.new"
    chmod 444 "$dir/.$name.new"
    mv -f "$dir/.$name.new" "$dir/$name"
    rm -rf "$scratch"
}

step_node() {
    # From https://nodejs.org/dist/v24.20.0/SHASUMS256.txt
    fetch 'https://nodejs.org/dist/v24.20.0/node-v24.20.0-darwin-arm64.tar.gz'
    check_sum 256 "$fetched" '40e5607e5ecb3db9192723776da2d75d966260fc74a7a9e731c1bd67dda96bc8'
    mkdir -p "$prefix/node"
    tar -xzf "$fetched" -C "$prefix/node" --strip-components 1
}

# npm checks the package against the registry's integrity hash; the global prefix is the user-owned node folder.
step_pnpm() { "$prefix/node/bin/npm" install -g --prefix "$prefix/node" pnpm@12.5.1; }
# dnd's pytest browser tests pin Python playwright 1.65.1, a release npm does not have, so its own CLI installs the
# Chromium it pins, into Playwright's default ~/Library/Caches/ms-playwright, where a routed run of the builder user finds
# it. uv is the one the uv step put in <prefix>/bin.
step_playwright_1651() { "$prefix/bin/uv" tool run --from playwright==1.65.1 playwright install chromium; }
# zoa-reference-cli's pytest browser tests skip, never fail, without the Chromium of the Python playwright they pin, and
# look for it in the app's own folder, never in Playwright's default one. Its branches pin 1.60.0 or 1.66.1.
zoa_playwright() {
    PLAYWRIGHT_BROWSERS_PATH="$HOME/.zoa-ref/browsers" "$prefix/bin/uv" tool run --from "playwright==$1" playwright install chromium
}
step_playwright_1600() { zoa_playwright 1.60.0; }
step_playwright_1661() { zoa_playwright 1.66.1; }

step_uv_prek() {
    mkdir -p "$prefix/bin"
    # From https://github.com/astral-sh/uv/releases/download/0.12.18/uv-aarch64-apple-darwin.tar.gz.sha256
    fetch 'https://github.com/astral-sh/uv/releases/download/0.12.18/uv-aarch64-apple-darwin.tar.gz'
    check_sum 256 "$fetched" 'cf40e0c6a202190ccd9e0406dcfdd5b2d6668a9a5c779b17948963df32aafe5b'
    tar -xzf "$fetched" -C "$prefix/bin" --strip-components 1
    # From https://github.com/j178/prek/releases/download/v0.5.0/prek-aarch64-apple-darwin.tar.gz.sha256
    fetch 'https://github.com/j178/prek/releases/download/v0.5.0/prek-aarch64-apple-darwin.tar.gz'
    check_sum 256 "$fetched" '73947efd142420dc1ad2856d155385b3fd54b88ba8bb769187dc8b359cc94681'
    tar -xzf "$fetched" -C "$prefix/bin" --strip-components 1
}

# rustup publishes no checksum for sh.rustup.rs; the script fetches rustup-init itself.
step_rust() {
    local tc
    if [ ! -x "$cargo_home/bin/rustup" ]; then
        fetch 'https://sh.rustup.rs' rustup-init.sh
        sh "$fetched" -y --no-modify-path --default-toolchain stable --profile minimal -c clippy -c rustfmt
    fi
    for tc in stable 1.98.1 1.96.1 1.89.0; do
        "$cargo_home/bin/rustup" toolchain install "$tc" --no-self-update --profile minimal -c clippy -c rustfmt
    done
}

step_nextest() {
    # From https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.148/cargo-nextest-0.9.148-universal-apple-darwin.sha256
    fetch 'https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.148/cargo-nextest-0.9.148-universal-apple-darwin.tar.gz'
    check_sum 256 "$fetched" '6c23b7fb4ca82c571fc8dfedbab45bfa773d45918f933170c85d21cd7f4b852b'
    mkdir -p "$cargo_home/bin"
    tar -xzf "$fetched" -C "$cargo_home/bin"
}

step_just() {
    # From https://github.com/casey/just/releases/download/1.58.0/SHA256SUMS
    fetch 'https://github.com/casey/just/releases/download/1.58.0/just-1.58.0-aarch64-apple-darwin.tar.gz'
    check_sum 256 "$fetched" '50ae3e996c974a0bf32ea7d10f495070df33f1b43e0616b2769e3d4821ed8f48'
    mkdir -p "$cargo_home/bin"
    tar -xzf "$fetched" -C "$cargo_home/bin" just
}

step_git_lfs() {
    # From https://github.com/git-lfs/git-lfs/releases/download/v3.8.0/sha256sums.asc
    fetch 'https://github.com/git-lfs/git-lfs/releases/download/v3.8.0/git-lfs-darwin-arm64-v3.8.0.zip'
    check_sum 256 "$fetched" 'caff76a7d070d8160c89bc39b6e85d98f24135b6fed038a3b4de2590d25102d8'
    unpack_zip "$fetched" git-lfs
    mkdir -p "$prefix/bin"
    cp "$unpacked/git-lfs-3.8.0/git-lfs" "$prefix/bin/git-lfs"
    chmod +x "$prefix/bin/git-lfs"
    rm -rf "$unpacked"
    git lfs install --skip-repo
}

# The gate's macOS Godot support reads GATE_GODOT_ROOT/<x.y.z>/Godot.app; this step only installs it.
install_godot() {
    local dest="$prefix/godot/$1" app
    fetch "$2"
    check_sum 512 "$fetched" "$3"
    unpack_zip "$fetched" godot
    for app in "$unpacked"/*.app; do
        [ -d "$app" ] || fail "no .app bundle at the top of ${fetched##*/}"
        rm -rf "$dest/Godot.app"
        mkdir -p "$dest"
        mv "$app" "$dest/Godot.app"
        break
    done
    rm -rf "$unpacked"
}
step_godot_472() {
    # From https://github.com/godotengine/godot-builds/releases/download/4.7.2-stable/SHA512-SUMS.txt
    install_godot 4.7.2 \
        'https://github.com/godotengine/godot-builds/releases/download/4.7.2-stable/Godot_v4.7.2-stable_mono_macos.universal.zip' \
        '0862c53d7158c7a67f745e2e46f90b68cf5343cbe8b95d6d4333c469e42ca104af9c121d1746a50e5d221a99d09d82ef7016495f8e0d09255842884ed0502795'
}
step_godot_480() {
    # 4.8 ships no universal zip; the installer's other tools are arm64 builds already.
    # From https://github.com/godotengine/godot-builds/releases/download/4.8-stable/SHA512-SUMS.txt
    install_godot 4.8.0 \
        'https://github.com/godotengine/godot-builds/releases/download/4.8-stable/Godot_v4.8-stable_mono_macos.arm64.zip' \
        'bc0f45b37ae5ba971d2d679f6094801ed7dce044e8fe83d09079fc2d4ab5b0263a22b642e5a55c57ba5922b18028d0e52f60c13b9355bbcd8de11cf65961ef11'
}

# The gate's macOS Blender support reads GATE_BLENDER_ROOT/<x.y.z>/Blender.app; this step only installs it.
step_blender() {
    local dest="$prefix/blender/5.3.1" mnt
    # download.blender.org answers scripted requests 403; from a mirror the Blender project lists, with the SHA-256 its
    # blender-5.3.1.sha256 publishes.
    fetch 'https://mirrors.ocf.berkeley.edu/blender/release/Blender5.3/blender-5.3.1-macos-arm64.dmg'
    check_sum 256 "$fetched" '06033f8b57a87dc29cd93ad0046cb9b8aabfdcc7f03414bf31d652670da7288f'
    mnt=$(mktemp -d "${TMPDIR:-/tmp}/blender-dmg.XXXXXX")
    hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$fetched" >/dev/null
    # run_step runs a step in a subshell that exits right after it, so the subshell's EXIT trap detaches on success and
    # on every failure alike; the mount point is expanded now, as the local is gone once the step returns, and neither
    # command may fail the trap under set -e.
    # shellcheck disable=SC2064
    trap "hdiutil detach $(printf '%q' "$mnt") >/dev/null 2>&1 || :; rmdir $(printf '%q' "$mnt") 2>/dev/null || :" EXIT
    [ -d "$mnt/Blender.app" ] || fail "no Blender.app at the top of ${fetched##*/}"
    mkdir -p "$dest"
    # Copied beside the old install and swapped in, so a failed copy leaves the old install whole.
    rm -rf "$dest/Blender.app.new"
    cp -R "$mnt/Blender.app" "$dest/Blender.app.new"
    rm -rf "$dest/Blender.app"
    mv "$dest/Blender.app.new" "$dest/Blender.app"
}

step_bun() {
    # From https://github.com/oven-sh/bun/releases/download/bun-v1.4.2/SHASUMS256.txt
    fetch 'https://github.com/oven-sh/bun/releases/download/bun-v1.4.2/bun-darwin-aarch64.zip'
    check_sum 256 "$fetched" '90987a3a16d7db556d886ac3d551e7b6d3edf0a1cf43acaed622e8676be1d12f'
    unpack_zip "$fetched" bun
    mkdir -p "$prefix/bin"
    cp "$unpacked/bun-darwin-aarch64/bun" "$prefix/bin/bun"
    chmod +x "$prefix/bin/bun"
    ln -sfn bun "$prefix/bin/bunx"
    rm -rf "$unpacked"
}

brew_bin='/opt/homebrew/bin/brew'
ffmpeg_bin='/opt/homebrew/bin/ffmpeg'
zstd_bin='/opt/homebrew/bin/zstd'
# Homebrew's documented install method. Unlike this script's other downloads it is unpinned by nature: the installer
# always fetches Homebrew's current HEAD.
homebrew_url='https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh'

step_homebrew() {
    local out tmp
    if [ "$admin" != 1 ]; then
        log 'would run: sudo -v (asks for the admin password)'
        log "would download $homebrew_url and run it with NONINTERACTIVE=1 /bin/bash"
        log "would run: $brew_bin analytics off"
        skip 'run with --admin as an admin account'
    fi
    if [ ! -x "$brew_bin" ]; then
        # NONINTERACTIVE makes the installer call sudo -n, which never asks for a password, so the timestamp has to be
        # live before it runs: sudo -v asks for the password on the terminal and keeps it live for the install.
        sudo -v || fail "the admin's password is needed to create /opt/homebrew: run it interactively, over ssh -t"
        tmp=$(mktemp "${TMPDIR:-/tmp}/homebrew-install.XXXXXX") ||
            fail 'a temporary file for the Homebrew installer could not be made'
        if ! curl -fsSL -o "$tmp" "$homebrew_url"; then
            rm -f "$tmp"
            fail "downloading the Homebrew installer from $homebrew_url failed"
        fi
        if ! NONINTERACTIVE=1 /bin/bash "$tmp" </dev/null; then
            rm -f "$tmp"
            fail 'the Homebrew install failed'
        fi
        rm -f "$tmp"
        [ -x "$brew_bin" ] || fail "the Homebrew install finished without $brew_bin"
    fi
    if ! out=$("$brew_bin" --version 2>&1 </dev/null); then
        fail "$brew_bin --version failed: ${out%%$'\n'*}"
    fi
    log "$brew_bin --version: ${out%%$'\n'*}"
    "$brew_bin" analytics off </dev/null || fail "$brew_bin analytics off failed"
}

# The FFmpeg step also installs zstd, for ad-hoc copies that stream tar | zstd | ssh | zstd -d | tar; FFmpeg pulls it
# in as a dependency today, and naming it keeps it when that changes.
step_ffmpeg() {
    local out
    if [ "$admin" != 1 ]; then
        log "would run: HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ANALYTICS=1 $brew_bin install ffmpeg zstd"
        log "would run: $ffmpeg_bin -version"
        log "would run: $zstd_bin --version"
        skip 'run with --admin as an admin account'
    fi
    [ -x "$brew_bin" ] || fail "$brew_bin is missing: run the Homebrew step first"
    HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ANALYTICS=1 "$brew_bin" install ffmpeg zstd </dev/null ||
        fail "$brew_bin install ffmpeg zstd failed"
    if ! out=$("$ffmpeg_bin" -version 2>&1 </dev/null); then
        fail "$ffmpeg_bin -version failed: ${out%%$'\n'*}"
    fi
    log "${out%%$'\n'*}"
    if ! out=$("$zstd_bin" --version 2>&1 </dev/null); then
        fail "$zstd_bin --version failed: ${out%%$'\n'*}"
    fi
    log "${out%%$'\n'*}"
}

zprofile_begin='# >>> gate builder >>>'
zprofile_end='# <<< gate builder <<<'
# /opt/homebrew/bin comes after the gate-tools folders, so the pinned tools win over brew's. The block is written whether
# or not Homebrew is installed: a missing folder on PATH is harmless.
zprofile_block() {
    printf '%s\n' "$zprofile_begin" \
        "export PATH=\"$prefix/bin:$prefix/dotnet:$prefix/node/bin:$cargo_home/bin:/opt/homebrew/bin:\$PATH\"" \
        "export DOTNET_ROOT=\"$prefix/dotnet\"" \
        'export DOTNET_CLI_TELEMETRY_OPTOUT=1' \
        "export GATE_GODOT_ROOT=\"$prefix/godot\"" \
        "export GATE_BLENDER_ROOT=\"$prefix/blender\"" \
        "export GATE_UNREAL_ROOT=\"$prefix/unreal\"" \
        'export HOMEBREW_NO_AUTO_UPDATE=1' \
        'export HOMEBREW_NO_ANALYTICS=1' \
        "$zprofile_end"
}

# The box reads the builder user's login-shell PATH, so the block goes to ~/.zprofile, replacing the one there.
step_login_path() {
    local zp="$HOME/.zprofile" kept='' out tool path want
    if [ -f "$zp" ]; then
        if ! kept=$(awk -v b="$zprofile_begin" -v e="$zprofile_end" \
            '$0 == b { s = 1; next } $0 == e { s = 0; next } !s { print } END { if (s) exit 3 }' "$zp"); then
            fail "$zp has '$zprofile_begin' without '$zprofile_end'; fix it by hand"
        fi
    fi
    {
        if [ -n "$kept" ]; then printf '%s\n' "$kept"; fi
        zprofile_block
    } >"$zp"
    log "wrote the gate builder block to $zp"
    # shellcheck disable=SC2016 # the zsh script expands its own variables
    if ! out=$(env -i HOME="$HOME" USER="${USER:-}" LOGNAME="${LOGNAME:-}" TERM=dumb /bin/zsh -l -c \
        'for t in dotnet pwsh node cargo pnpm npm bun; do
             p=$(command -v "$t") || { echo "$t: not found"; exit 1; }
             v=$("$t" --version 2>&1) || { echo "$t: --version failed: $v"; exit 1; }
             echo "$t $p $v"
         done' 2>&1); then
        fail "a fresh zsh -l does not run the tools: $out"
    fi
    while read -r tool path _; do
        case "$tool" in
            dotnet) want="$prefix/dotnet/" ;;
            pwsh) want="$prefix/bin/" ;;
            node) want="$prefix/node/bin/" ;;
            cargo) want="$cargo_home/bin/" ;;
            pnpm|npm) want="$prefix/node/bin/" ;;
            bun) want="$prefix/bin/" ;;
            *) continue ;;
        esac
        case "$path" in
            "$want"*) ;;
            *) fail "$tool resolves to $path in a fresh zsh -l, not under $want" ;;
        esac
    done <<<"$out"
    log "a fresh zsh -l resolves: $(printf '%s' "$out" | tr '\n' ';')"
}

step_git_config() {
    local old rc
    if old=$(git config --global --get core.autocrlf); then
        :
    else
        rc=$?
        [ "$rc" = 1 ] || fail "git config --global --get core.autocrlf exited $rc"
        old=''
    fi
    if [ "$old" != false ]; then
        git config --global core.autocrlf false
        log "core.autocrlf was ${old:-unset}; set to false"
    fi
    git config --global gc.pruneExpire never
}

# Prints the cargo config.toml on stdin with build.incremental set to false, every other line kept: an existing
# incremental line in the build table, a [build] table or top-level build.<key> dotted keys, with the keys bare,
# basic-quoted or literal-quoted, is replaced, else the key goes after the build table's last key, else a [build] table
# is appended. On an inline build table, an incremental key set twice or both build forms it prints only the reason and
# exits 1.
cargo_incremental_merged() {
    awk '
    function bare(s) { gsub(/["\047]/, "", s); return s }
    { line[NR] = $0 }
    /^[ \t]*\[/ {
        name = $0
        sub(/^[ \t]*\[[ \t]*/, "", name)
        sub(/[ \t]*\].*$/, "", name)
        section = bare(name)
        if (section == "build") { table = 1; end = NR }
        next
    }
    section == "" && /^[ \t]*("build"|\047build\047|build)[ \t]*=/ { if (!inline) inline = NR; next }
    section == "" && /^[ \t]*("build"|\047build\047|build)[ \t]*\./ {
        dotted = 1
        end = NR
        if ($0 ~ /^[ \t]*("build"|\047build\047|build)[ \t]*\.[ \t]*("incremental"|\047incremental\047|incremental)[ \t]*=/) {
            if (key) { if (!twice) twice = NR } else key = NR
        }
        next
    }
    section == "build" && /^[ \t]*[^# \t]/ {
        end = NR
        if ($0 ~ /^[ \t]*("incremental"|\047incremental\047|incremental)[ \t]*=/) {
            if (key) { if (!twice) twice = NR } else key = NR
        }
    }
    END {
        err = ""
        if (inline) err = "line " inline " sets build as an inline table, which this step does not rewrite: " line[inline]
        else if (table && dotted) err = "has both a [build] table and top-level build.<key> keys"
        else if (twice) err = "sets build.incremental twice; line " twice ": " line[twice]
        if (err != "") { print "cargo config.toml " err; exit 1 }
        entry = dotted ? "build.incremental = false" : "incremental = false"
        for (i = 1; i <= NR; i++) {
            if (i == key) print entry
            else print line[i]
            if (!key && i == end) print entry
        }
        if (!key && !end) {
            if (NR) print ""
            print "[build]"
            print entry
        }
    }'
}

# Routed cargo runs build without incremental compilation: build.incremental in the builder's cargo config overrides
# every profile's incremental setting, and a run's CARGO_INCREMENTAL still overrides it. The merge goes to a scratch
# file first and is copied over the config, so a refusal leaves the config as it was and a link or mode on it is kept.
step_cargo_config() {
    local config="$cargo_home/config.toml" merged="$cargo_home/config.toml.gate-tmp" why
    mkdir -p "$cargo_home"
    if [ -e "$config" ]; then
        if ! cargo_incremental_merged <"$config" >"$merged"; then
            why=$(cat "$merged")
            rm -f "$merged"
            fail "$config: ${why#cargo config.toml }"
        fi
    else
        cargo_incremental_merged </dev/null >"$merged"
    fi
    cat "$merged" >"$config"
    rm -f "$merged"
    log "$config [build] incremental = false"
}

# The box refuses a work root that is a link, not its user's, or writable by group or others.
step_gate_root() {
    local d mode
    mkdir -p "$(dirname "$root")"
    for d in "$root" "$root/work" "$root/bin"; do
        [ ! -L "$d" ] || fail "$d is a symlink; the box refuses one, so point --root at a real folder"
        [ ! -e "$d" ] || [ -d "$d" ] || fail "$d exists and is not a folder"
        if [ ! -d "$d" ]; then mkdir -m 700 "$d"; fi
        [ -O "$d" ] || fail "$d is owned by another account; the box refuses a work root its user does not own"
        mode=$(mode_of "$d")
        if [ "$mode" != 700 ]; then
            chmod 700 "$d"
            log "$d had mode $mode; set to 700"
        fi
    done
}

# Routed runs of games play sound, and the builder may stand in a room with someone in it. A mute holds until a person
# or a program changes it, so the step reads it back rather than trusting the set. An output without a mute control
# (some HDMI displays) reads "missing value".
step_mute_sound() {
    local muted
    osascript -e 'set volume output muted true' || fail 'osascript could not mute the default sound output'
    muted=$(osascript -e 'output muted of (get volume settings)') || fail 'osascript could not read the volume settings'
    case "$muted" in
        true) log 'the default sound output is muted' ;;
        'missing value') skip 'the default sound output has no mute control: turn its volume down at the device' ;;
        *) fail "the default sound output is not muted: its muted setting reads '$muted'" ;;
    esac
}

maxfiles_plist_path='/Library/LaunchDaemons/limit.maxfiles.plist'
maxfiles_plist() {
    printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
        '<plist version="1.0">' '<dict>' \
        '  <key>Label</key><string>limit.maxfiles</string>' \
        '  <key>ProgramArguments</key>' \
        '  <array><string>launchctl</string><string>limit</string><string>maxfiles</string><string>524288</string><string>524288</string></array>' \
        '  <key>RunAtLoad</key><true/>' '  <key>ServiceIPC</key><false/>' \
        '</dict>' '</plist>'
}

sys() {
    if [ "$system" = 1 ]; then
        log "run: $*"
        "$@"
    else
        log "would run: $*"
    fi
}

xml_escape() { printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g'; }

prune_label='dev.gate.prune-work'
prune_plist_path="/Library/LaunchDaemons/$prune_label.plist"
# The prune job's log lives outside the builder's root, in a folder of root's, so root never makes, owns or changes a
# file at a name the builder controls.
prune_log_dir='/Library/Logs/gate'
prune_log_path="$prune_log_dir/prune-work.log"
# How many half-second looks the System step gives an old prune job to go after its bootout: 10 s.
prune_bootout_looks=20
# The job that runs the box's prune every two hours as the builder user: its work root in $1, the user in $2 and the
# user's home in $3.
prune_plist() {
    local r u h
    r=$(xml_escape "$1")
    u=$(xml_escape "$2")
    h=$(xml_escape "$3")
    printf '%s\n' '<?xml version="1.0" encoding="UTF-8"?>' \
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">' \
        '<plist version="1.0">' '<dict>' \
        "  <key>Label</key><string>$prune_label</string>" \
        '  <key>ProgramArguments</key>' \
        "  <array><string>$r/bin/gate-box</string><string>box</string><string>prune</string><string>--root</string><string>$r</string></array>" \
        "  <key>UserName</key><string>$u</string>" \
        '  <key>StartInterval</key><integer>7200</integer>' \
        '  <key>RunAtLoad</key><true/>' \
        '  <key>LowPriorityIO</key><true/>' \
        '  <key>ProcessType</key><string>Background</string>' \
        "  <key>WorkingDirectory</key><string>$r</string>" \
        '  <key>EnvironmentVariables</key>' \
        "  <dict><key>HOME</key><string>$h</string></dict>" \
        "  <key>StandardOutPath</key><string>$prune_log_path</string>" \
        "  <key>StandardErrorPath</key><string>$prune_log_path</string>" \
        '</dict>' '</plist>'
}

# Whether stat's '%HT|%Su|%Lp' line in $3 for the folder $1 says a folder, not a link, of the user $2's with mode 700;
# else prints what is wrong and fails. Root's launchd job runs the builder's $root/bin/gate-box, so the root and its
# bin must be the builder's alone.
private_folder_of() {
    local path="$1" user="$2" kind owner mode
    IFS='|' read -r kind owner mode <<<"$3"
    if [ "$kind" != Directory ]; then
        printf '%s is a %s, not a folder: point --root at a real folder\n' "$path" "$kind"
        return 1
    fi
    if [ "$owner" != "$user" ]; then
        printf '%s is owned by %s, not %s: the prune job runs only in a root of its own user\n' "$path" "$owner" "$user"
        return 1
    fi
    if [ "$mode" != 700 ]; then
        printf '%s has mode %s, not 700: run the Gate work root step as %s first\n' "$path" "$mode" "$user"
        return 1
    fi
}

# Whether stat's '%HT|%Su|%Lp' line in $2 for the prune job's log folder $1 says a folder, not a link, of root's that
# no one else can write; else prints what is wrong and fails. Root makes the log in it, so no other account may put a
# name there first.
root_log_folder_of() {
    local path="$1" kind owner mode
    IFS='|' read -r kind owner mode <<<"$2"
    if [ "$kind" != Directory ]; then
        printf '%s is a %s, not a folder: remove it and rerun\n' "$path" "$kind"
        return 1
    fi
    if [ "$owner" != root ]; then
        printf '%s is owned by %s, not root: remove it and rerun\n' "$path" "$owner"
        return 1
    fi
    case "$mode" in
        '' | *[!0-7]*)
            printf '%s has the mode %s, which is not an octal mode\n' "$path" "$mode"
            return 1
            ;;
    esac
    if [ $((8#$mode & 8#022)) != 0 ]; then
        printf '%s has mode %s, writable by group or others: remove it and rerun\n' "$path" "$mode"
        return 1
    fi
}

# Whether stat's '%HT|%Su|%l' line in $3 for the prune job's log $1 says a plain file of one link owned by the user
# $2; else prints what is wrong and fails.
builder_log_of() {
    [ "$3" != "Regular File|$2|1" ] || return 0
    printf '%s is not a plain file of one link owned by %s (stat says %s): remove it and rerun\n' "$1" "$2" "$3"
    return 1
}

# Makes the prune job's log folder, root:wheel 0755, and its log, owned by the builder at mode 0600, each when missing;
# the log is created with noclobber and handed over without following a link, so a name put there meanwhile fails the
# step rather than being taken over. The folder and its parent must be root's and writable by no one else, and the log,
# made or found, a plain file of one link owned by the builder; an existing log is left as it is.
make_prune_log() {
    local st why parent="${prune_log_dir%/*}"
    st=$(stat -f '%HT|%Su|%Lp' "$parent" 2>&1) || fail "cannot read $parent: $st"
    why=$(root_log_folder_of "$parent" "$st") || fail "$why"
    if [ ! -e "$prune_log_dir" ] && [ ! -L "$prune_log_dir" ]; then
        mkdir -m 755 "$prune_log_dir"
        chown root:wheel "$prune_log_dir"
        log "made $prune_log_dir (root:wheel, 0755)"
    fi
    st=$(stat -f '%HT|%Su|%Lp' "$prune_log_dir" 2>&1) || fail "cannot read $prune_log_dir: $st"
    why=$(root_log_folder_of "$prune_log_dir" "$st") || fail "$why"
    if [ ! -e "$prune_log_path" ] && [ ! -L "$prune_log_path" ]; then
        (
            set -C
            : >"$prune_log_path"
        ) || fail "could not create $prune_log_path: something else was put at its name; rerun"
        chown -h "$builder_user" "$prune_log_path"
        chmod -h 600 "$prune_log_path"
        log "created $prune_log_path (owned by $builder_user, 0600)"
    fi
    st=$(stat -f '%HT|%Su|%l' "$prune_log_path" 2>&1) || fail "cannot read $prune_log_path: $st"
    why=$(builder_log_of "$prune_log_path" "$builder_user" "$st") || fail "$why"
}

# Says when the root's bin has no gate-box yet: a new builder gets the prune job before its first gate push.
note_missing_gate_box() {
    [ -e "$root/bin/gate-box" ] || log "gate-box is not in $root/bin yet: the prune job fails until gate push installs it"
}

# Boots the old prune job out when it is loaded, waits, up to 10 s, until launchd no longer has it, so the bootstrap
# never finds it still going, and bootstraps the job. The bootout's own status never fails the step: it exits 36 while
# the job's process is still ending, and the wait decides.
prune_job_reloaded() {
    local looks=0 status=0
    if launchctl print "system/$prune_label" >/dev/null 2>&1; then
        sys launchctl bootout "system/$prune_label" || status=$?
        [ "$status" = 0 ] || log "bootout of $prune_label said $status; waiting for it to go"
        while launchctl print "system/$prune_label" >/dev/null 2>&1; do
            [ "$looks" -lt "$prune_bootout_looks" ] || fail "system/$prune_label was still loaded 10 s after launchctl bootout"
            sleep 0.5
            looks=$((looks + 1))
        done
    fi
    sys launchctl bootstrap system "$prune_plist_path"
}

# Under --system: reads the builder's home, takes the work root from it when --root was not given, makes and checks
# the prune job's log, checks the root and its bin, and only then writes the job's plist and reloads the job, so a
# failed check leaves the old plist and job as they were. The Gate work root step, run as the builder, makes the root.
install_prune_job() {
    local out home d st why
    out=$(dscl . -read "/Users/$builder_user" NFSHomeDirectory 2>&1) ||
        fail "dscl could not read the home of $builder_user: ${out%%$'\n'*}"
    home=$(home_from_dscl "$out") || fail "dscl gave no absolute NFSHomeDirectory for $builder_user: ${out%%$'\n'*}"
    if [ "$root_given" = 0 ]; then root="$home/gate-remote"; fi
    make_prune_log
    [ -d "$root" ] || fail "the work root $root is missing: run the Gate work root step as $builder_user first"
    for d in "$root" "$root/bin"; do
        st=$(stat -f '%HT|%Su|%Lp' "$d" 2>&1) || fail "cannot read $d: $st"
        why=$(private_folder_of "$d" "$builder_user" "$st") || fail "$why"
    done
    note_missing_gate_box
    log "writing $prune_plist_path (root:wheel, 0644) for $root, run as $builder_user with HOME $home"
    prune_plist "$root" "$builder_user" "$home" >"$prune_plist_path"
    chown root:wheel "$prune_plist_path"
    chmod 644 "$prune_plist_path"
    prune_job_reloaded
}

write_maxfiles_plist() {
    maxfiles_plist >"$maxfiles_plist_path"
    chown root:wheel "$maxfiles_plist_path"
    chmod 644 "$maxfiles_plist_path"
}

# Keeps every /etc/sysctl.conf line but the two limits, which it writes at the end.
write_sysctl_conf() {
    local f='/etc/sysctl.conf' kept=''
    if [ -f "$f" ]; then kept=$(awk '!/^kern\.maxfiles(perproc)?=/' "$f"); fi
    {
        if [ -n "$kept" ]; then printf '%s\n' "$kept"; fi
        printf '%s\n' 'kern.maxfiles=524288' 'kern.maxfilesperproc=524288'
    } >"$f"
}

step_system() {
    if [ "$system" = 1 ]; then log "System settings for builder user $builder_user"; fi
    sys pmset -a sleep 0 disksleep 0 autorestart 1 womp 1
    if [ "$system" = 1 ]; then
        log "writing $maxfiles_plist_path (root:wheel, 0644)"
        write_maxfiles_plist
        if launchctl print system/limit.maxfiles >/dev/null 2>&1; then sys launchctl bootout system/limit.maxfiles; fi
    else
        log "would write $maxfiles_plist_path (root:wheel, 0644): $(maxfiles_plist | tr -d '\n')"
        log 'would run: launchctl bootout system/limit.maxfiles (only when it is loaded)'
    fi
    sys launchctl bootstrap system "$maxfiles_plist_path"
    sys sysctl -w kern.maxfiles=524288
    sys sysctl -w kern.maxfilesperproc=524288
    if [ "$system" = 1 ]; then
        log 'setting kern.maxfiles=524288 and kern.maxfilesperproc=524288 in /etc/sysctl.conf'
        write_sysctl_conf
    else
        log 'would set kern.maxfiles=524288 and kern.maxfilesperproc=524288 in /etc/sysctl.conf, replacing their lines'
    fi
    sys systemsetup -setremotelogin on
    # Spotlight indexing of build trees costs CPU and disk on every build; nobody searches this machine.
    sys mdutil -a -i off
    # Some .NET packages ship x86_64-only macOS tools (Grpc.Tools' protoc), which run only under Rosetta.
    sys softwareupdate --install-rosetta --agree-to-license
    # Last, so a missing home or work root fails the step only after every other setting is made.
    if [ "$system" = 1 ]; then
        install_prune_job
    else
        log "would check that ${prune_log_dir%/*} is a folder of root's no one else can write"
        log "would make $prune_log_dir (root:wheel, 0755) when it is missing, and check that it is one too"
        log "would create $prune_log_path (owned by {builder user}, 0600) when it is missing"
        log "would check that $root and $root/bin are folders of {builder user}'s, mode 700, not links"
        note_missing_gate_box
        log "would write $prune_plist_path (root:wheel, 0644): $(prune_plist "$root" '{builder user}' '{builder home}' | tr -d '\n')"
        log "would run: launchctl bootout system/$prune_label (only when it is loaded), then wait up to 10 s for it to go"
        sys launchctl bootstrap system "$prune_plist_path"
        skip 'run with sudo and --system'
    fi
}

version_of() {
    local label="$1" exe="$2" out
    shift 2
    if [ ! -x "$exe" ]; then
        log "  $label: missing"
    elif out=$("$exe" "$@" 2>&1); then
        log "  $label: ${out%%$'\n'*}"
    else
        log "  $label: $exe $* failed: ${out%%$'\n'*}"
    fi
}

# The builder reaches ffmpeg through its login shell, so the summary asks a fresh zsh -l as the Login PATH step does.
# A missing ffmpeg only reports: it never fails the run.
ffmpeg_summary() {
    local out path ver
    # shellcheck disable=SC2016 # the zsh script expands its own variables
    if out=$(env -i HOME="$HOME" USER="${USER:-}" LOGNAME="${LOGNAME:-}" TERM=dumb /bin/zsh -l -c \
        'p=$(command -v ffmpeg) || exit 3; printf "%s\n" "$p"; ffmpeg -version 2>&1 | head -n 1' 2>&1); then
        path=${out%%$'\n'*}
        ver=${out#*$'\n'}
        log "  ffmpeg $ver at $path"
    else
        log '  ffmpeg: not installed (run the Homebrew and FFmpeg steps with --admin as an admin account)'
    fi
}

summary() {
    log 'Summary:'
    version_of dotnet "$prefix/dotnet/dotnet" --version
    version_of pwsh "$prefix/bin/pwsh" --version
    version_of node "$prefix/node/bin/node" --version
    version_of pnpm "$prefix/node/bin/pnpm" --version
    version_of uv "$prefix/bin/uv" --version
    version_of prek "$prefix/bin/prek" --version
    version_of rustc "$cargo_home/bin/rustc" --version
    version_of cargo "$cargo_home/bin/cargo" --version
    version_of cargo-nextest "$cargo_home/bin/cargo-nextest" nextest --version
    version_of just "$cargo_home/bin/just" --version
    version_of git-lfs "$prefix/bin/git-lfs" --version
    version_of godot-4.7.2 "$prefix/godot/4.7.2/Godot.app/Contents/MacOS/Godot" --headless --version
    version_of godot-4.8.0 "$prefix/godot/4.8.0/Godot.app/Contents/MacOS/Godot" --headless --version
    version_of blender "$prefix/blender/5.3.1/Blender.app/Contents/MacOS/Blender" --version
    version_of bun "$prefix/bin/bun" --version
    ffmpeg_summary
}

step 'Private home' step_private_home
step '.NET SDK 10.0.405' step_dotnet_10
step '.NET SDK 8.0.428' step_dotnet_8
step '.NET SDK 11.0.101' step_dotnet_11
step '.NET workload wasm-tools' step_wasm_tools
step 'PowerShell 7.6.6' step_pwsh
step 'PowerShell startup profile' step_pwsh_profile
step 'Node.js 24.20.0' step_node
step 'pnpm 12.5.1' step_pnpm
step 'uv 0.12.18 and prek 0.5.0' step_uv_prek
step 'Rust (stable, 1.98.1, 1.96.1, 1.89.0)' step_rust
step 'cargo-nextest 0.9.148' step_nextest
step 'just 1.58.0' step_just
step 'Git LFS 3.8.0' step_git_lfs
step 'Godot 4.7.2 mono' step_godot_472
step 'Godot 4.8.0 mono' step_godot_480
step 'Blender 5.3.1' step_blender
step 'Bun 1.4.2' step_bun
step 'Homebrew' step_homebrew
step 'FFmpeg' step_ffmpeg
step 'Login PATH' step_login_path
step 'Git config' step_git_config
step 'Cargo config' step_cargo_config
step 'Gate work root' step_gate_root
step 'Mute sound' step_mute_sound
step 'Playwright 1.65.1 Chromium' step_playwright_1651
step 'Playwright 1.60.0 Chromium' step_playwright_1600
step 'Playwright 1.66.1 Chromium' step_playwright_1661
step 'System' step_system

if [ "$list" = 1 ]; then
    printf '%s\n' "${step_names[@]}"
    exit 0
fi

if [ -n "$only" ]; then
    while IFS= read -r p; do
        if [ -z "$p" ] || [ "$(lower "$p")" = summary ]; then continue; fi
        matched=0
        for n in "${step_names[@]}"; do
            if prefix_match "$n" "$p"; then matched=1 && break; fi
        done
        if [ "$matched" = 0 ]; then
            joined=$(printf '%s, ' "${step_names[@]}")
            die2 "--only '$p' matches no step. Steps: ${joined%, }"
        fi
    done < <(only_items)
fi

uid="${INSTALL_MACOS_TEST_UID:-$(id -u)}"

in_admin_group() {
    local groups
    if [ -n "${INSTALL_MACOS_TEST_GROUPS+x}" ]; then
        groups="$INSTALL_MACOS_TEST_GROUPS"
    else
        groups=$(id -Gn 2>/dev/null) || return 1
    fi
    case " $groups " in
        *' admin '*) return 0 ;;
        *) return 1 ;;
    esac
}

if [ "$admin" = 1 ]; then
    [ "$system" = 0 ] || die2 '--admin and --system are separate runs'
    [ "$uid" != 0 ] || die2 '--admin runs as an admin account, not root: run it without sudo'
    in_admin_group || die2 '--admin needs an account in the admin group'
    for n in "${step_names[@]}"; do
        case "$n" in
            Homebrew | FFmpeg) ;;
            *)
                if selected "$n"; then
                    die2 '--admin runs only the Homebrew and FFmpeg steps: pass --only Homebrew,FFmpeg'
                fi
                ;;
        esac
    done
fi

if [ "$uid" = 0 ]; then
    [ "$system" = 1 ] || die2 "running as root: the toolchain steps must land in the builder user's home; run without sudo, and use sudo only for --system --only System"
    for n in "${step_names[@]}"; do
        if selected "$n" && [ "$n" != System ] && [ "$n" != Homebrew ] && [ "$n" != FFmpeg ]; then
            die2 "step '$n' refuses to run as root: it must land in the builder user's home; under sudo pass --only System"
        fi
    done
else
    [ "$system" = 0 ] || die2 '--system needs root: run it under sudo with --user <builder user> --only System'
fi
if [ "$system" = 1 ]; then
    [ -n "$builder_user" ] || die2 '--system needs --user <name>, the builder user'
    id -u "$builder_user" >/dev/null 2>&1 || die2 "--user '$builder_user' is not an account on this machine"
    [ "$(id -u "$builder_user")" != 0 ] || die2 "--user '$builder_user' is root; name the builder user"
elif [ -n "$builder_user" ]; then
    die2 '--user only goes with --system'
fi

# A root-owned log in the builder user's prefix would stop the user's next run appending to it, so a root run logs to
# stdout only and skips the summary, which reads the user's tools. An --admin run belongs to the admin's home, so it
# writes no log there either and prints only the ffmpeg summary line.
if [ "$uid" != 0 ] && [ "$admin" = 0 ]; then
    mkdir -p "$prefix"
    log_file="$prefix/install.log"
fi
reason_file=$(mktemp "${TMPDIR:-/tmp}/install-macos.XXXXXX")
trap 'rm -f "$reason_file"' EXIT

export CARGO_HOME="$cargo_home"
export DOTNET_ROOT="$prefix/dotnet"
export DOTNET_CLI_TELEMETRY_OPTOUT=1
export PATH="$prefix/bin:$prefix/dotnet:$prefix/node/bin:$cargo_home/bin:$PATH"

i=0
while [ "$i" -lt "${#step_names[@]}" ]; do
    if selected "${step_names[$i]}"; then run_step "${step_names[$i]}" "${step_fns[$i]}"; fi
    i=$((i + 1))
done
if [ "$uid" != 0 ]; then
    if [ "$admin" = 1 ]; then ffmpeg_summary; else summary; fi
fi
if [ -n "$failed" ]; then
    log "failed steps: $failed"
    exit 1
fi
