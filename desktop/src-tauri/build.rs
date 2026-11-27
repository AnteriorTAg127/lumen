#[cfg(feature = "desktop")]
fn main() {
    use std::{env, path::Path};
    use tauri_build::{AppManifest, Attributes};

    let target = env::var("TARGET").expect("TARGET");
    let suffix = if target.contains("windows") {
        ".exe"
    } else {
        ""
    };
    let staged = format!("binaries/lumen-{target}{suffix}");
    println!("cargo:rerun-if-changed={staged}");
    // Debug builds can use the repository's release binary at runtime. Do not fake a
    // target-specific binary for cargo check, nor silently omit it in a release build.
    if env::var("PROFILE").as_deref() == Ok("debug") && !Path::new(&staged).exists() {
        let mut config: serde_json::Value = env::var("TAURI_CONFIG")
            .map(|s| serde_json::from_str(&s).expect("valid TAURI_CONFIG JSON"))
            .unwrap_or_else(|_| serde_json::json!({}));
        config["bundle"]["externalBin"] = serde_json::Value::Null;
        env::set_var("TAURI_CONFIG", config.to_string());
    }
    tauri_build::try_build(
        Attributes::new().app_manifest(AppManifest::new().commands(&[
            "service_status",
            "restart_service",
            "open_home",
            "desktop_settings",
            "save_desktop_settings",
        ])),
    )
    .expect("Tauri desktop build configuration");
}

#[cfg(not(feature = "desktop"))]
fn main() {}
