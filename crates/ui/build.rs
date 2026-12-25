fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .embed_resources(slint_build::EmbedResourcesKind::EmbedForSoftwareRenderer)
        .with_style("fluent-dark".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the UI");
}
