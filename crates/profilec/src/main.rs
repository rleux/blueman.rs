use blueman_rs_profilec::{update, Update};
use std::{ffi::OsString, path::Path};

const USAGE: &str = "Usage: blueman-rs-profilec SOURCE_DIRECTORY CACHE_DIRECTORY";

fn main() {
    if let Err(error) = run() {
        eprintln!("blueman-rs-profilec: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    if args.len() != 2 {
        return Err(USAGE.into());
    }
    match update(Path::new(&args[0]), Path::new(&args[1]))? {
        Update::Fresh(path) => println!("Unchanged: {}", path.display()),
        Update::Compiled {
            generation,
            profiles,
        } => println!("Compiled {profiles} profiles into {}", generation.display()),
    }
    Ok(())
}
