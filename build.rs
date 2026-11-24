// Embeds the application icon and version/publisher metadata into the Windows .exe
// (shown in Explorer → Properties → Details, the taskbar and Task Manager).

include!("src/icon.rs");

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/icon.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out_dir.join("swftp.ico");
    std::fs::write(&ico_path, encode_ico(&[16, 20, 24, 32, 40, 48, 64, 256])).expect("write icon");

    let version = env!("CARGO_PKG_VERSION");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("utf-8 OUT_DIR"))
        .set("CompanyName", "Southwest Tech Solutions")
        .set("ProductName", "SWftp")
        .set("FileDescription", "SWftp - FTP / FTPS / SFTP / S3 client")
        .set("InternalName", "swftp")
        .set("OriginalFilename", "swftp.exe")
        .set("LegalCopyright", "\u{a9} 2026 Southwest Tech Solutions. Licensed under the GNU GPL v3 or later.")
        .set("FileVersion", version)
        .set("ProductVersion", version);

    // A missing resource compiler shouldn't block the build; the exe just lacks metadata.
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not embed Windows resources (icon/version info): {e}");
    }
}
