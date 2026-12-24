use rpodlib::artworkdb::recover_artwork_backups;
use std::path::Path;
use std::process::ExitCode;

const USAGE: &str = "Usage: rpodlib-recover-artwork <mountpoint> <backup-directory>";

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [option] if option == "--help" || option == "-h" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        [mountpoint, backup] => {
            match recover_artwork_backups(Path::new(mountpoint), Path::new(backup)) {
                Ok(count) => {
                    println!("Recovered {count} backup file(s).");
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
