#![forbid(unsafe_code)]

pub mod autostart;
pub mod cli;
pub mod control;
pub mod desktopfile;
pub mod environment;
pub mod ipc;
pub mod launch;
pub mod locale;
pub mod lock;
pub mod plan;
pub mod ready;
pub mod supervision;
pub mod suspend;
pub mod timeline;

pub fn run(arguments: &[std::ffi::OsString]) -> i32 {
    cli::run(arguments)
}
