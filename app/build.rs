fn main() {
    let cfg = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", cfg).expect("the interface does not compile");
    // Icon and manifest for each Windows program; does nothing elsewhere.
    for (rc, bin) in [("assets/host.rc", "HomewireHost"), ("assets/client.rc", "HomewireClient")] {
        println!("cargo:rerun-if-changed={rc}");
        embed_resource::compile_for(rc, [bin], embed_resource::NONE)
            .manifest_optional()
            .expect("cannot compile the Windows resources");
    }
}
