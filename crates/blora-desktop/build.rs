fn main() {
    #[cfg(feature = "host")]
    {
        let attributes = tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&[
                "select_directory",
                "open_artifact",
                "open_logs",
            ]),
        );
        tauri_build::try_build(attributes).expect("failed to run tauri-build");
    }
}
