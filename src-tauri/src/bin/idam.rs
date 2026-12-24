//! The command line tool; a separate program because the app has no console on Windows

fn main() {
    let args = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned());
    std::process::exit(intelligent_dam_lib::run_cli(args.collect()))
}
