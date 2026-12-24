//! Copies standard input to standard output unchanged, byte for byte: the stand-in the shell's
//! tests reach through the cmd route.

use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    match io::copy(&mut input, &mut output) {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "copy-stdin: {error}");
            ExitCode::FAILURE
        }
    }
}
