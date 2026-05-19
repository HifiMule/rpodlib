use std::env;

use rpodlib::SysInfoProperties;

fn main() -> rpodlib::Result<()> {
    let Some(path) = env::args().nth(1) else {
        eprintln!("usage: dump_sysinfo <path>");
        std::process::exit(2);
    };
    let props = SysInfoProperties::from_file(path)?;
    println!("{props:#?}");
    Ok(())
}
