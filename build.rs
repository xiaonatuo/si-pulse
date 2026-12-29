/// 将多尺寸图标和 Cargo 中的版本号一起编入可单独运行的 Windows 程序。
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let versions = [
        concat!(
            "SIPULSE_VERSION=",
            env!("CARGO_PKG_VERSION_MAJOR"),
            ",",
            env!("CARGO_PKG_VERSION_MINOR"),
            ",",
            env!("CARGO_PKG_VERSION_PATCH"),
            ",0"
        ),
        concat!("SIPULSE_VERSION_TEXT=\"", env!("CARGO_PKG_VERSION"), "\""),
    ];
    embed_resource::compile("assets/icon.rc", &versions)
        .manifest_required()
        .expect("无法编译 Windows 图标和版本资源");
}
