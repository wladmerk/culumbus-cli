fn main() {
    // Debug info lets tests find elements by id (ElementHandle); harmless otherwise.
    let cfg = slint_build::CompilerConfiguration::new().with_debug_info(true);
    slint_build::compile_with_config("ui/main.slint", cfg).expect("slint compile");
}
