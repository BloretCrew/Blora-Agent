fn main() {
    #[cfg(feature = "host")]
    {
        let attributes = tauri_build::Attributes::new().app_manifest(
            tauri_build::AppManifest::new().commands(&[
                "open_session",
                "show_status",
                "start_service",
                "select_directory",
                "open_artifact",
                "open_logs",
                "quit_host",
            ]),
        );
        tauri_build::try_build(attributes).expect("failed to run tauri-build");
    }
}
