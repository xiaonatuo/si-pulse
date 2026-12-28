/// 把多尺寸图标编进程序，放在任意目录均可单独运行。
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.rc");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    embed_resource::compile("assets/icon.rc", embed_resource::NONE)
        .manifest_required()
        .expect("无法编译 Windows 图标资源");
}
