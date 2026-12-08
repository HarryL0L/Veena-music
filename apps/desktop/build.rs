fn main() {
    // The commit a release is built from, so the app can tell whether a
    // newer one is out. Local builds have none.
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-env-changed=VEENA_COMMIT");
    let commit = std::env::var("VEENA_COMMIT")
        .or_else(|_| std::env::var("GITHUB_SHA"))
        .unwrap_or_default();
    println!("cargo:rustc-env=VEENA_COMMIT={}", commit.trim());
    // Material 3 for the few standard widgets used (switches, lists).
    let config = slint_build::CompilerConfiguration::new().with_style("material".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the interface");
}
