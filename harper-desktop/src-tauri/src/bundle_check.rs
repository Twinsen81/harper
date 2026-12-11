//! Validate the compiled artifact before installation. `cargo build --release` alone can
//! still leave Tauri in development mode, pointing its windows at a local dev server.

use std::collections::BTreeSet;

/// Both the application and its install check use this exact embedded asset provider.
pub fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

pub fn check() -> Result<serde_json::Value, String> {
    let context = context();
    let assets = context.assets();
    let index = assets.get(&"index.html".into());
    let bootstrap = validate(tauri::is_dev(), index.as_deref(), |path| {
        assets.get(&path.into()).is_some()
    })?;
    Ok(serde_json::json!({
        "development": false,
        "version": env!("CARGO_PKG_VERSION"),
        "embedded_assets": assets.iter().count(),
        "bootstrap_assets": bootstrap,
    }))
}

fn validate(
    development: bool,
    index: Option<&[u8]>,
    mut has_asset: impl FnMut(&str) -> bool,
) -> Result<BTreeSet<String>, String> {
    if development {
        return Err(
            "development-mode executable; use `pnpm tauri build` for installation".to_owned(),
        );
    }
    let index = index.ok_or("the executable has no embedded index.html")?;
    let html = std::str::from_utf8(index).map_err(|error| error.to_string())?;
    let bootstrap: BTreeSet<_> = html
        .split('"')
        .filter(|part| part.starts_with("/_app/"))
        .map(str::to_owned)
        .collect();
    for entry in ["/_app/immutable/entry/start.", "/_app/immutable/entry/app."] {
        if !bootstrap
            .iter()
            .any(|path| path.starts_with(entry) && path.ends_with(".js"))
        {
            return Err(format!("index.html has no {entry} bootstrap module"));
        }
    }
    for path in &bootstrap {
        if !has_asset(path) {
            return Err(format!(
                "index.html references a missing embedded asset: {path}"
            ));
        }
    }
    Ok(bootstrap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &[u8] = br#"<link href="/_app/immutable/entry/start.abc.js"><script>import("/_app/immutable/entry/app.def.js")</script>"#;

    #[test]
    fn refuses_development_mode_even_when_files_exist_on_disk() {
        assert!(
            validate(true, Some(INDEX), |_| true)
                .unwrap_err()
                .contains("development-mode")
        );
    }

    #[test]
    fn refuses_missing_html_and_missing_bootstrap_assets() {
        assert!(
            validate(false, None, |_| true)
                .unwrap_err()
                .contains("index.html")
        );
        assert!(
            validate(false, Some(INDEX), |path| !path.contains("app.def"))
                .unwrap_err()
                .contains("missing embedded asset")
        );
        assert!(
            validate(false, Some(b"<html></html>"), |_| true)
                .unwrap_err()
                .contains("bootstrap")
        );
    }

    #[test]
    fn accepts_the_embedded_production_bootstrap() {
        assert_eq!(validate(false, Some(INDEX), |_| true).unwrap().len(), 2);
    }
}
