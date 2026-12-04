fn main() {
    println!("cargo:rerun-if-changed=resources/joypair.rc");
    println!("cargo:rerun-if-changed=resources/joypair.ico");
    // Windows resource ID 1 is the icon GPUI loads for the window class, and
    // the same icon is used by Explorer for the executable and shortcut.
    embed_resource::compile("resources/joypair.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
