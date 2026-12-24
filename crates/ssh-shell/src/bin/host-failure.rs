//! Stands in for a damaged `pwsh.exe` in the shell's tests: it ends at once with a .NET host
//! failure status.

fn main() {
    std::process::exit(0x8000_8083_u32.cast_signed());
}
