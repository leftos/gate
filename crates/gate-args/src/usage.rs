//! The usage text, printed on stdout for `--help` and on stderr after a usage error.

/// The usage, without a final line feed.
pub const USAGE: &str = "\
usage: gate run --slot heavy|light|critical|none [--alone] [--reason \"<why>\"] --timeout <seconds>|auto:<seconds> --log <path> [options] -- <command> [args...]
       gate stop-tree <pid>
       gate cutover
       gate push
       gate drain [--lift | --status] [--builder <host>]
       gate desktop hold --builder <host> --holder \"<text>\" --ceiling <seconds> [--wait <seconds>]
       gate prune --builders
       gate remote add <section> <repo> <pattern>... [--builder <host>] [--tag <word>] [--dry-run]
       gate remote remove <section> <repo> <pattern>... [--builder <host>] [--dry-run]
       gate remote match <repo> <text>
       gate remote move <repo> [--finish] [--dry-run]
       gate check [--builder <host>]
       gate warm [--cd <folder>] [--background] [--state-dir <path>]
       gate burn [--cores <n>] --seconds <s>
       gate expect [--state-dir <path>] [--slot heavy|light|critical] -- <command> [args...]
       gate csharp format [<file>...]
       gate help agents
       gate --version | --help

run options:
  --stall <seconds>    stall window, default 120
  --tail <lines>       log lines printed at the end, default 20
  --no-markers         the command's status is the verdict
  --local              never route this run to a builder
  --builder <host>     route this run to the builder <host> alone, never another and never here; heavy and light runs, and critical with --alone
  --os windows|macos   route this run to a builder of that OS, never another OS and never here
  --desktop hidden     run the command on a desktop no one sees: on a builder when a heavy or light run routes by an allowed desktop pattern, else here
  --godot <x.y.z>      run on a builder with its Godot <x.y.z> in place of the repo's pins; a --godot run never runs here
  --lock <name>        hold the builder-wide lock <name> while the command runs on its builder; a --lock run never runs here
  --reason \"<why>\"     why this run is local, critical or alone; required with --local, --slot critical and --alone
  --alone              with --slot critical: hold the machine alone, every light slot included; with --builder or --os, that builder, at most 600 s
  --state-dir <path>   use another state root (also GATE_STATE_DIR)
  --cd <folder>        run the command in <folder> and route from it
  --bring-tracked <glob>
                       install a routed run's outputs git tracks that match <glob>; repeatable
  --env NAME[=value]   set NAME for the command, local or routed; without =value, forward NAME's value from here, the form for secrets; repeatable

--slot, --timeout, --log and the command are all required; so is --reason \"<why>\" with --local, --slot critical or --alone.
The PowerShell form (gate -Log <path> -TimeoutSeconds <n> -Slot <kind> [...] -- <command>) is also accepted.";
