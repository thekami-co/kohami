fn main() {
    println!("cargo::rerun-if-changed=kohami.rc");
    println!("cargo::rerun-if-changed=assets/brand/kohami.ico");
    embed_resource::compile("kohami.rc", embed_resource::NONE)
        .manifest_required()
        .expect("embed Kohami's Windows icon");
}
