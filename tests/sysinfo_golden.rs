use std::{fs, path::Path};

use rpodlib::SysInfoProperties;

fn golden_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sysinfo")
        .join(name)
}

fn check_or_update(fixture_xml: &str, golden_txt: &str) {
    let xml_path = golden_path(fixture_xml);
    let txt_path = golden_path(golden_txt);

    let xml = fs::read_to_string(&xml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", xml_path.display()));
    let props = SysInfoProperties::from_xml(&xml)
        .unwrap_or_else(|e| panic!("parse {}: {e}", xml_path.display()));
    let got = props.dump();

    if std::env::var("UPDATE_SNAPSHOTS").is_ok() {
        fs::write(&txt_path, &got).unwrap_or_else(|e| panic!("write {}: {e}", txt_path.display()));
        return;
    }

    let want = fs::read_to_string(&txt_path).unwrap_or_else(|e| {
        panic!(
            "read {}: {e}\nHint: run with UPDATE_SNAPSHOTS=1 to generate",
            txt_path.display()
        )
    });

    if got != want {
        eprintln!("--- expected ({}) ---", txt_path.display());
        eprintln!("{want}");
        eprintln!("--- got ---");
        eprintln!("{got}");
        panic!("golden mismatch for {fixture_xml}");
    }
}

#[test]
fn ipod_nano_3g_golden() {
    check_or_update("ipod_nano_3g.xml", "ipod_nano_3g.txt");
}

#[test]
fn ipod_classic_6g_golden() {
    check_or_update("ipod_classic_6g.xml", "ipod_classic_6g.txt");
}
