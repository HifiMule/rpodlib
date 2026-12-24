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
