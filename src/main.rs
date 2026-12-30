#![forbid(unsafe_code)]

use std::process;

fn main() {
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let code = satuksession::run(&arguments);
    process::exit(code);
}
