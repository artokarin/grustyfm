use std::path::PathBuf;
use std::process::Command;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let schema_src = "data/com.github.grustyfm.gschema.xml";

    // Копируем schema в OUT_DIR
    std::fs::copy(schema_src, out_dir.join("com.github.grustyfm.gschema.xml"))
        .expect("Failed to copy schema file");

    // Компилируем schemas
    let status = Command::new("glib-compile-schemas")
        .arg(&out_dir)
        .status()
        .expect("Failed to run glib-compile-schemas. Install libglib2.0-dev.");

    assert!(status.success(), "glib-compile-schemas failed");

    println!("cargo:rerun-if-changed={}", schema_src);
}
