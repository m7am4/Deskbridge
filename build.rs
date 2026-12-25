fn main() {
    for file in ["app.rc", "app.manifest", "app.ico", "tray_on.ico", "tray_off.ico", "tray_paused.ico"] {
        println!("cargo:rerun-if-changed=res/{file}");
    }
    embed_resource::compile_for("res/app.rc", ["Deskbridge"], embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
