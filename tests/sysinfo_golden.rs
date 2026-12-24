// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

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

    // Normalize line endings: Windows checkouts may deliver CRLF fixtures.
    let xml = fs::read_to_string(&xml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", xml_path.display()))
        .replace("\r\n", "\n");
    let props = SysInfoProperties::from_xml(&xml)
        .unwrap_or_else(|e| panic!("parse {}: {e}", xml_path.display()));
    let got = props.dump().replace("\r\n", "\n");

    if std::env::var("UPDATE_SNAPSHOTS").is_ok() {
        fs::write(&txt_path, &got).unwrap_or_else(|e| panic!("write {}: {e}", txt_path.display()));
        return;
    }

    let want = fs::read_to_string(&txt_path)
        .unwrap_or_else(|e| {
            panic!(
                "read {}: {e}\nHint: run with UPDATE_SNAPSHOTS=1 to generate",
                txt_path.display()
            )
        })
        .replace("\r\n", "\n");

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
