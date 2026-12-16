// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    compile_schema(&out_dir);
    compile_catalogues(&out_dir);
}

fn compile_schema(out_dir: &Path) {
    const SCHEMA: &str = "io.github.artokarin.GrustyFM.gschema.xml";
    let schema_src = format!("data/{SCHEMA}");

    // A schema copied here under an earlier id would be compiled alongside: gone first.
    for entry in std::fs::read_dir(out_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".gschema.xml") && name != SCHEMA {
            let _ = std::fs::remove_file(entry.path());
        }
    }

    // Copy the schema into OUT_DIR
    std::fs::copy(&schema_src, out_dir.join(SCHEMA)).expect("Failed to copy schema file");

    // Compile the schemas
    let status = Command::new("glib-compile-schemas")
        .arg(out_dir)
        .status()
        .expect("Failed to run glib-compile-schemas. Install libglib2.0-dev.");

    assert!(status.success(), "glib-compile-schemas failed");

    println!("cargo:rerun-if-changed={schema_src}");
}

/// Compiles `po/<lang>.po` into `$OUT_DIR/locale/<lang>/LC_MESSAGES/grustyfm.mo`.
///
/// This mirrors what `make install` does under `$PREFIX/share/locale`, and exists for
/// the same reason as the schema copy above: so that `cargo run` shows a translated
/// interface without a system-wide install. `src/i18n.rs` prefers this directory in
/// debug builds; a release binary never looks at it.
///
/// The languages built are the ones listed in `po/LINGUAS`, so that adding a `.po`
/// file is a deliberate act rather than a side effect of leaving one in the directory.
fn compile_catalogues(out_dir: &Path) {
    let po_dir = Path::new("po");
    let linguas_path = po_dir.join("LINGUAS");

    println!("cargo:rerun-if-changed={}", linguas_path.display());

    let Ok(linguas) = std::fs::read_to_string(&linguas_path) else {
        // No catalogues yet — the application simply stays untranslated.
        return;
    };

    for lang in linguas
        .lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
    {
        let po = po_dir.join(format!("{lang}.po"));
        println!("cargo:rerun-if-changed={}", po.display());

        assert!(po.is_file(), "{} is listed in po/LINGUAS but {} is missing", lang, po.display());

        let mo_dir = out_dir.join("locale").join(lang).join("LC_MESSAGES");
        std::fs::create_dir_all(&mo_dir).expect("Failed to create the locale directory");

        let status = Command::new("msgfmt")
            .arg("--check")
            .arg("--output-file")
            .arg(mo_dir.join("grustyfm.mo"))
            .arg(&po)
            .status()
            .expect("Failed to run msgfmt. Install gettext.");

        assert!(status.success(), "msgfmt failed on {}", po.display());
    }
}
