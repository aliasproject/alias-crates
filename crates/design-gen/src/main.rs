//! `design-gen [--check]`: runs the generator on the repo in the current
//! folder (the one that holds `design/tokens.json`), as that repo's
//! `design/build` would.

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::current_dir() {
        Ok(root) => design_gen::main(&root),
        Err(e) => {
            eprintln!("design-gen: can't read the current folder: {e}");
            ExitCode::FAILURE
        }
    }
}
