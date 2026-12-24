fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    embed_resource::compile_for("res/app.rc", ["Deskbridge"], embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
