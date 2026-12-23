fn main() {
    println!("cargo:rerun-if-changed=../../po");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("../../po");
    slint_build::compile_with_config("ui/greeter.slint", config)
        .expect("Failed to compile Penumbra Greeter Slint UI");
}
