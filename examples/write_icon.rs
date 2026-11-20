//! Writes the SWftp icon as a multi-size .ico file (used by the installers).
//!
//!   cargo run --example write_icon -- installer/swftp.ico

include!("../src/icon.rs");

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "swftp.ico".into());
    if let Some(dir) = std::path::Path::new(&out).parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).expect("create output directory");
    }
    std::fs::write(&out, encode_ico(&[16, 20, 24, 32, 40, 48, 64, 256])).expect("write icon");
    println!("wrote {out}");
}
