// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "--mcp") {
        let served = match args.next() {
            Some(data_dir) => intelligent_dam_lib::run_mcp(data_dir.into()),
            None => Err(std::io::Error::other("--mcp needs the app data folder")),
        };
        if let Err(e) = served {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return;
    }
    intelligent_dam_lib::run()
}
