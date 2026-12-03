#[allow(dead_code)]
#[path = "src/runtime_target.rs"]
mod runtime_target;

use std::{env, fs, path::Path};

// Verify both entry points when using freshly built or previously staged assets.
fn validate_assets(directory: &str, browser: bool) {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../command-center")
        .join(directory);
    let index = dist.join("index.html");
    println!("cargo:rerun-if-changed={}", index.display());
    let html = fs::read_to_string(&index)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", index.display()));
    for tag in html.split('<') {
        let attribute = if tag.starts_with("script ") {
            "src"
        } else if tag.starts_with("link ") {
            "href"
        } else {
            continue;
        };
        let tag = tag.split('>').next().unwrap_or(tag);
        let value = ['\"', '\''].into_iter().find_map(|quote| {
            let prefix = format!("{attribute}={quote}");
            tag.split_once(&prefix)
                .and_then(|(_, rest)| rest.split(quote).next())
        });
        let Some(value) = value else { continue };
        if value.starts_with("https://") || value.starts_with("http://") || value.starts_with("//")
        {
            continue;
        }
        let path = value.split(['?', '#']).next().unwrap_or(value);
        let relative = if browser {
            Path::new(path.strip_prefix("/ui/").unwrap_or_else(|| {
                panic!("browser asset {value} resolves outside /ui/; rebuild the desktop assets")
            }))
        } else {
            assert!(
                !path.starts_with("/ui/"),
                "native asset {value} uses the browser base"
            );
            Path::new(path.trim_start_matches('/'))
        };
        assert!(
            relative.components().all(|component| matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )),
            "invalid native asset path {value}"
        );
        let asset = dist.join(relative);
        assert!(
            asset.is_file(),
            "native frontend asset {value} is missing at {}",
            asset.display()
        );
        println!("cargo:rerun-if-changed={}", asset.display());
    }
}

fn main() {
    for name in [
        "PERMAGENT_REVIEW_ROOT",
        "PERMAGENT_REVIEW_PORT",
        "VITE_DAEMON_URL",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let root = env::var("PERMAGENT_REVIEW_ROOT").ok();
    let port = env::var("PERMAGENT_REVIEW_PORT").ok();
    let home = env::var("HOME").expect("HOME is required for build target validation");
    let target = runtime_target::RuntimeTarget::parse(
        root.as_deref(),
        port.as_deref(),
        env::var("PROFILE").as_deref() == Ok("debug"),
        Path::new(&home),
    )
    .expect("invalid native review build target");
    if target.review {
        target
            .validate_review_root()
            .expect("invalid isolated review root");
        assert_eq!(
            env::var("VITE_DAEMON_URL").ok().as_deref(),
            Some(target.base_url().as_str()),
            "review frontend API target must match native target during the build"
        );
    }
    if env::var_os("CARGO_FEATURE_CUSTOM_PROTOCOL").is_some() {
        validate_assets("dist", false);
        validate_assets("dist-browser", true);
    }
    tauri_build::build()
}
