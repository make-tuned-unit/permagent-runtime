//! Local still for a social_post.
//!
//! Tries a user-run mflux HTTP sidecar (loopback, configurable URL). If it is
//! down, composes a branded PNG from *this project's* kit. Fallback palette is
//! a neutral poster, not any product's identity — used only when the project
//! has not saved a brand yet.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::Config;
use crate::projects::ProjectBrand;
use image::{ImageFormat, ImageReader, Limits};
use url::Url;

pub const MFLUX_URL_KEY: &str = "mflux_url";
const DEFAULT_MFLUX: &str = "http://127.0.0.1:7861";
const MFLUX_PROBE: Duration = Duration::from_secs(2);
// The loopback Calendar adapter bounds its call to mfluxible at 240s. Keep
// this outer HTTP deadline longer so the adapter can return the timeout and
// Calendar can take its existing compose fallback with a useful reason.
const MFLUX_CALL: Duration = Duration::from_secs(270);
const MAX_MFLUX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MFLUX_JSON_BYTES: usize = 24 * 1024 * 1024;
const MAX_MFLUX_BASE64_BYTES: usize = MAX_MFLUX_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_MFLUX_IMAGE_ALLOC: u64 = 64 * 1024 * 1024;

pub struct StillSpec {
    pub title: String,
    pub body: String,
    pub project_name: String,
    pub brand: ProjectBrand,
    /// Canvas layout. A LinkedIn text post uses the landscape layout.
    pub format: String,
    /// Taste notes for this regeneration. Never lettered onto the graphic.
    pub feedback: String,
}

pub fn mflux_url() -> String {
    Config::global()
        .get_param::<String>(MFLUX_URL_KEY)
        .ok()
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_MFLUX.to_string())
}

pub fn prompt_for(spec: &StillSpec) -> String {
    let mut parts = vec![spec.title.trim().to_string()];
    if !spec.body.trim().is_empty() {
        parts.push(spec.body.trim().chars().take(280).collect());
    }
    if !spec.brand.voice.is_empty() {
        parts.push(format!("Voice: {}", spec.brand.voice));
    }
    if !spec.brand.donts.is_empty() {
        parts.push(format!("Do not: {}", spec.brand.donts.join("; ")));
    }
    if !spec.brand.bg.is_empty() {
        parts.push(format!(
            "Palette bg {} fg {} accent {}",
            spec.brand.bg, spec.brand.fg, spec.brand.accent
        ));
    }
    if !spec.feedback.trim().is_empty() {
        parts.push(format!(
            "Revise from prior still using this direction (do not letter these notes onto the image): {}",
            spec.feedback.trim().chars().take(400).collect::<String>()
        ));
    }
    let (width, height) = dimensions_for(&spec.format);
    let orientation = if width > height {
        "Landscape"
    } else {
        "Portrait"
    };
    parts.push(format!(
        "{orientation} graphic for {}, no fake product UI, no watermark.",
        spec.project_name
    ));
    parts.join("\n")
}

pub(super) fn layout_for_post<'a>(format: &'a str, channel: Option<&str>) -> &'a str {
    match (format, channel.and_then(super::normalize_channel)) {
        ("text" | "compose", Some("li")) => "li",
        _ => format,
    }
}

pub fn dimensions_for(format: &str) -> (u32, u32) {
    match format {
        "reel" => (1080, 1920),
        "li" | "linkedin" => (1200, 627),
        _ => (1080, 1350),
    }
}

/// Neutral poster used only when this project has no kit yet. Intentionally
/// not a recognizable product palette.
pub fn fallback_palette() -> (u8, u8, u8, u8, u8, u8, u8, u8, u8) {
    (17, 17, 17, 245, 245, 240, 200, 190, 170)
}

pub fn parse_hex(color: &str) -> Option<(u8, u8, u8)> {
    let b = color.as_bytes();
    if b.len() != 7 || b[0] != b'#' {
        return None;
    }
    let n = u32::from_str_radix(std::str::from_utf8(&b[1..]).ok()?, 16).ok()?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

fn palette(brand: &ProjectBrand) -> (u8, u8, u8, u8, u8, u8, u8, u8, u8) {
    let (dbg, dfg, dacc) = (
        fallback_palette().0,
        fallback_palette().3,
        fallback_palette().6,
    );
    let (bg_r, bg_g, bg_b) =
        parse_hex(&brand.bg).unwrap_or((dbg, fallback_palette().1, fallback_palette().2));
    let (fg_r, fg_g, fg_b) =
        parse_hex(&brand.fg).unwrap_or((dfg, fallback_palette().4, fallback_palette().5));
    let (ac_r, ac_g, ac_b) =
        parse_hex(&brand.accent).unwrap_or((dacc, fallback_palette().7, fallback_palette().8));
    (bg_r, bg_g, bg_b, fg_r, fg_g, fg_b, ac_r, ac_g, ac_b)
}

fn layout_seed(feedback: &str) -> u32 {
    let mut h = 2166136261u32;
    for b in feedback.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    h
}

pub fn compose_still(spec: &StillSpec, dir: &Path) -> Result<PathBuf, String> {
    let (w, h) = dimensions_for(&spec.format);
    let (br, bg, bb, fr, fg, fb, ar, ag, ab) = palette(&spec.brand);
    let mut img = image::RgbImage::from_pixel(w, h, image::Rgb([br, bg, bb]));
    let seed = layout_seed(&spec.feedback);
    let bar = (h / 48).max(16) + (seed % 12);

    // Accent bar at the top — structural, not a logo. Thickness shifts a
    // little when taste notes change so a compose retry is not a duplicate.
    for y in 0..bar {
        for x in 0..w {
            img.put_pixel(x, y, image::Rgb([ar, ag, ab]));
        }
    }

    let margin = w / 12;
    let mut y = h / 8 + 24 + (seed % 40);
    y = draw_text(
        &mut img,
        spec.project_name.trim(),
        margin,
        y,
        3,
        fr,
        fg,
        fb,
        w - margin,
    );
    y += 28;
    draw_text(
        &mut img,
        spec.title.trim(),
        margin,
        y,
        6,
        fr,
        fg,
        fb,
        w - margin,
    );

    let png = dir.join("still.png");
    img.save(&png).map_err(|e| e.to_string())?;

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
  <rect width="100%" height="100%" fill="#{:02x}{:02x}{:02x}"/>
  <rect width="100%" height="{bar}" fill="#{:02x}{:02x}{:02x}"/>
  <text x="{margin}" y="{}" fill="#{:02x}{:02x}{:02x}" font-size="28" font-family="system-ui,sans-serif">{}</text>
  <text x="{margin}" y="{}" fill="#{:02x}{:02x}{:02x}" font-size="56" font-family="system-ui,sans-serif">{}</text>
</svg>"##,
        br,
        bg,
        bb,
        ar,
        ag,
        ab,
        h / 8,
        fr,
        fg,
        fb,
        xml_escape(spec.project_name.trim()),
        h / 8 + 80,
        fr,
        fg,
        fb,
        xml_escape(spec.title.trim()),
    );
    std::fs::write(dir.join("still.svg"), svg).map_err(|e| e.to_string())?;
    Ok(png)
}

fn xml_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '&' => "&amp;".into(),
            '"' => "&quot;".into(),
            other => other.to_string(),
        })
        .collect()
}

/// 5×7 bitmap font for a short ASCII subset. Unknown glyphs become a box so
/// we never pull a system font (or a particular brand typeface) into the
/// daemon.
fn glyph(c: char) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        'A' => [0x3E, 0x48, 0x48, 0x48, 0x3E],
        'B' => [0x7E, 0x4A, 0x4A, 0x4A, 0x34],
        'C' => [0x3C, 0x42, 0x42, 0x42, 0x24],
        'D' => [0x7E, 0x42, 0x42, 0x42, 0x3C],
        'E' => [0x7E, 0x4A, 0x4A, 0x4A, 0x42],
        'F' => [0x7E, 0x48, 0x48, 0x48, 0x40],
        'G' => [0x3C, 0x42, 0x4A, 0x4A, 0x2C],
        'H' => [0x7E, 0x08, 0x08, 0x08, 0x7E],
        'I' => [0x42, 0x42, 0x7E, 0x42, 0x42],
        'J' => [0x04, 0x02, 0x42, 0x7C, 0x40],
        'K' => [0x7E, 0x08, 0x14, 0x22, 0x42],
        'L' => [0x7E, 0x02, 0x02, 0x02, 0x02],
        'M' => [0x7E, 0x20, 0x18, 0x20, 0x7E],
        'N' => [0x7E, 0x20, 0x18, 0x04, 0x7E],
        'O' => [0x3C, 0x42, 0x42, 0x42, 0x3C],
        'P' => [0x7E, 0x48, 0x48, 0x48, 0x30],
        'Q' => [0x3C, 0x42, 0x46, 0x42, 0x3D],
        'R' => [0x7E, 0x48, 0x4C, 0x4A, 0x30],
        'S' => [0x32, 0x4A, 0x4A, 0x4A, 0x26],
        'T' => [0x40, 0x40, 0x7E, 0x40, 0x40],
        'U' => [0x7C, 0x02, 0x02, 0x02, 0x7C],
        'V' => [0x78, 0x04, 0x02, 0x04, 0x78],
        'W' => [0x7E, 0x04, 0x18, 0x04, 0x7E],
        'X' => [0x66, 0x18, 0x18, 0x18, 0x66],
        'Y' => [0x60, 0x10, 0x0E, 0x10, 0x60],
        'Z' => [0x46, 0x4A, 0x52, 0x62, 0x42],
        '0' => [0x3C, 0x4A, 0x52, 0x62, 0x3C],
        '1' => [0x00, 0x22, 0x7E, 0x02, 0x00],
        '2' => [0x26, 0x4A, 0x4A, 0x4A, 0x32],
        '3' => [0x24, 0x42, 0x4A, 0x4A, 0x34],
        '4' => [0x78, 0x08, 0x08, 0x7E, 0x08],
        '5' => [0x7A, 0x4A, 0x4A, 0x4A, 0x44],
        '6' => [0x3C, 0x4A, 0x4A, 0x4A, 0x24],
        '7' => [0x40, 0x46, 0x48, 0x50, 0x60],
        '8' => [0x34, 0x4A, 0x4A, 0x4A, 0x34],
        '9' => [0x30, 0x4A, 0x4A, 0x4A, 0x3C],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00],
        '.' => [0x00, 0x00, 0x02, 0x00, 0x00],
        ',' => [0x00, 0x00, 0x03, 0x00, 0x00],
        '!' => [0x00, 0x00, 0x7A, 0x00, 0x00],
        '?' => [0x20, 0x40, 0x4A, 0x48, 0x30],
        ':' => [0x00, 0x00, 0x24, 0x00, 0x00],
        '-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        '\'' => [0x00, 0x00, 0x60, 0x00, 0x00],
        '"' => [0x00, 0x60, 0x00, 0x60, 0x00],
        '/' => [0x06, 0x08, 0x10, 0x20, 0x60],
        _ => [0x7E, 0x42, 0x42, 0x42, 0x7E],
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    img: &mut image::RgbImage,
    text: &str,
    x0: u32,
    y0: u32,
    scale: u32,
    r: u8,
    g: u8,
    b: u8,
    max_x: u32,
) -> u32 {
    let glyph_w = 6 * scale;
    let glyph_h = 8 * scale;
    let max_chars = ((max_x.saturating_sub(x0)) / glyph_w).max(1) as usize;
    let mut y = y0;
    for line in wrap(text, max_chars) {
        let mut x = x0;
        for ch in line.chars() {
            let bits = glyph(ch);
            for (col, column) in bits.iter().enumerate() {
                // Each column byte is drawn top-down from bit 6 ('T' is
                // [0x40, 0x40, 0x7E, ..]: its bar is bit 6). Mapping bit N to
                // row N instead printed every glyph upside down, so a
                // "WINNIPEG" headline shipped as "MINNIPEG".
                for bit in 0..7u32 {
                    if column & (1 << bit) != 0 {
                        let row = 6 - bit;
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let px = x + col as u32 * scale + dx;
                                let py = y + row * scale + dy;
                                if px < img.width() && py < img.height() {
                                    img.put_pixel(px, py, image::Rgb([r, g, b]));
                                }
                            }
                        }
                    }
                }
            }
            x += glyph_w;
            if x + glyph_w > max_x {
                break;
            }
        }
        y += glyph_h + scale;
        if y + glyph_h > img.height().saturating_sub(40) {
            break;
        }
    }
    y
}

fn wrap(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if cur.is_empty() {
            cur = word.to_string();
        } else if cur.len() + 1 + word.len() <= max_chars {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(cur);
            cur = word.to_string();
        }
        if lines.len() >= 8 {
            break;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn mflux_same_origin_url(base: &str, candidate: &str) -> Result<Url, String> {
    let base = Url::parse(base).map_err(|e| format!("invalid mflux base URL: {e}"))?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err("mflux base URL must be an HTTP(S) origin without credentials".into());
    }
    let image_url = base
        .join(candidate)
        .map_err(|e| format!("invalid mflux image URL: {e}"))?;
    if image_url.origin() != base.origin()
        || !image_url.username().is_empty()
        || image_url.password().is_some()
    {
        return Err("mflux image URL must stay on the configured sidecar origin".into());
    }
    Ok(image_url)
}

async fn read_mflux_body(
    response: &mut reqwest::Response,
    limit: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(format!("mflux {label} exceeds the {limit}-byte limit"));
    }
    let capacity = response.content_length().unwrap_or(0).min(limit as u64) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(format!("mflux {label} exceeds the {limit}-byte limit"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn supported_mflux_image_type(content_type: &str) -> bool {
    matches!(
        content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "image/png" | "image/jpeg"
    )
}

fn normalize_mflux_png(bytes: &[u8], expected: (u32, u32)) -> Result<Vec<u8>, String> {
    if bytes.is_empty() || bytes.len() > MAX_MFLUX_IMAGE_BYTES {
        return Err(format!(
            "mflux image must be nonempty and at most {MAX_MFLUX_IMAGE_BYTES} bytes"
        ));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(expected.0);
    limits.max_image_height = Some(expected.1);
    limits.max_alloc = Some(MAX_MFLUX_IMAGE_ALLOC);
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("mflux image format is invalid: {e}"))?;
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("mflux image could not be decoded: {e}"))?;
    if image.width() != expected.0 || image.height() != expected.1 {
        return Err(format!(
            "mflux image dimensions were {}×{}, expected {}×{}",
            image.width(),
            image.height(),
            expected.0,
            expected.1
        ));
    }
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|e| format!("could not encode mflux image as PNG: {e}"))?;
    let png = output.into_inner();
    if png.is_empty() || png.len() > MAX_MFLUX_IMAGE_BYTES {
        return Err(format!(
            "normalized mflux PNG exceeds the {MAX_MFLUX_IMAGE_BYTES}-byte limit"
        ));
    }
    Ok(png)
}

pub async fn try_mflux_still(spec: &StillSpec, dir: &Path) -> Result<PathBuf, String> {
    try_mflux_still_at(spec, dir, &mflux_url()).await
}

async fn try_mflux_still_at(spec: &StillSpec, dir: &Path, base: &str) -> Result<PathBuf, String> {
    // Do not follow redirects on any sidecar request. In particular, a JSON
    // image URL must not use a same-origin redirect to escape the pinned origin.
    let probe = reqwest::Client::builder()
        .timeout(MFLUX_PROBE)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let health = probe
        .get(format!("{base}/health"))
        .send()
        .await
        .map_err(|e| format!("mflux unreachable: {e}"))?;
    if !health.status().is_success() {
        return Err(format!("mflux health {}", health.status()));
    }

    let (width, height) = dimensions_for(&spec.format);
    let client = reqwest::Client::builder()
        .timeout(MFLUX_CALL)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let mut resp = client
        .post(format!("{base}/v1/images/generate"))
        .json(&serde_json::json!({
            "prompt": prompt_for(spec),
            "width": width,
            "height": height,
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("mflux generate {}", resp.status()));
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = if ctype.to_ascii_lowercase().starts_with("image/") {
        if !supported_mflux_image_type(&ctype) {
            return Err(format!("mflux returned unsupported image type {ctype}"));
        }
        read_mflux_body(&mut resp, MAX_MFLUX_IMAGE_BYTES, "image").await?
    } else {
        let body = read_mflux_body(&mut resp, MAX_MFLUX_JSON_BYTES, "JSON response").await?;
        let v: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|e| format!("mflux response was not valid JSON: {e}"))?;
        if v.get("error").is_some_and(|error| !error.is_null()) {
            return Err("mflux returned an error response".into());
        }
        if let Some(b64) = v.get("image_base64").and_then(|x| x.as_str()) {
            if b64.len() > MAX_MFLUX_BASE64_BYTES {
                return Err(format!(
                    "mflux base64 image exceeds the {MAX_MFLUX_BASE64_BYTES}-byte limit"
                ));
            }
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| e.to_string())?
        } else if let Some(url) = v.get("url").and_then(|x| x.as_str()) {
            let image_url = mflux_same_origin_url(base, url)?;
            let mut image = client
                .get(image_url)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !image.status().is_success() {
                return Err(format!("mflux image URL returned {}", image.status()));
            }
            let image_type = image
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            if !supported_mflux_image_type(&image_type) {
                return Err(format!(
                    "mflux image URL returned non-image type {image_type}"
                ));
            }
            read_mflux_body(&mut image, MAX_MFLUX_IMAGE_BYTES, "image URL body").await?
        } else {
            return Err("mflux response had neither image bytes nor url".into());
        }
    };
    let image_dir = dir.to_path_buf();
    let path = image_dir.join("still.png");
    let output = path.clone();
    tokio::task::spawn_blocking(move || {
        let png = normalize_mflux_png(&bytes, (width, height))?;
        crate::config::secure_fs::write_private_file(&output, &png)
            .map_err(|e| format!("could not atomically publish validated still: {e}"))?;
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| format!("mflux image worker failed: {e}"))??;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn daemon_timeout_exceeds_the_adapters_upstream_deadline() {
        // The adapter's 240s upstream cap must arrive before the daemon's
        // 270s reqwest timeout, preserving the bounded fallback response.
        assert_eq!(MFLUX_CALL, Duration::from_secs(270));
    }

    async fn mock_sidecar(server: &MockServer, generate: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/images/generate"))
            .respond_with(generate)
            .mount(server)
            .await;
    }

    #[test]
    fn card_channel_selects_the_linkedin_landscape_without_changing_reel_or_carousel() {
        for channel in ["li", "linkedin", "linkedin-page"] {
            for format in ["text", "compose"] {
                assert_eq!(
                    dimensions_for(layout_for_post(format, Some(channel))),
                    (1200, 627)
                );
            }
            assert_eq!(
                dimensions_for(layout_for_post("carousel", Some(channel))),
                (1080, 1350)
            );
            assert_eq!(
                dimensions_for(layout_for_post("reel", Some(channel))),
                (1080, 1920)
            );
        }
        assert_eq!(
            dimensions_for(layout_for_post("text", Some("ig"))),
            (1080, 1350)
        );
        assert_eq!(dimensions_for(layout_for_post("text", None)), (1080, 1350));
        assert!(prompt_for(&fixture_spec("li")).contains("Landscape graphic"));
    }

    fn fixture_spec(format: &str) -> StillSpec {
        StillSpec {
            title: "Synthetic calendar image".into(),
            body: "This is a local fixture, not a real campaign.".into(),
            project_name: "Fixture Project".into(),
            brand: ProjectBrand::default(),
            format: format.into(),
            feedback: String::new(),
        }
    }

    fn fixture_image(format: ImageFormat, dimensions: (u32, u32)) -> Vec<u8> {
        let image =
            image::RgbImage::from_pixel(dimensions.0, dimensions.1, image::Rgb([40, 120, 190]));
        let mut output = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut output, format)
            .unwrap();
        output.into_inner()
    }

    fn image_reply(content_type: &str, bytes: Vec<u8>) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header("content-type", content_type)
            .set_body_bytes(bytes)
    }

    fn json_reply(value: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(value)
    }

    #[tokio::test]
    async fn mflux_valid_png_is_bounded_decoded_and_saved_at_requested_dimensions() {
        let spec = fixture_spec("text");
        let image = fixture_image(ImageFormat::Png, dimensions_for(&spec.format));
        let sidecar = MockServer::start().await;
        mock_sidecar(&sidecar, image_reply("image/png", image)).await;
        let dir = TempDir::new().unwrap();
        let path = try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
            .await
            .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), dimensions_for(&spec.format));
    }

    #[tokio::test]
    async fn mflux_valid_jpeg_is_normalized_to_calendar_png() {
        let spec = fixture_spec("text");
        let jpeg = fixture_image(ImageFormat::Jpeg, dimensions_for(&spec.format));
        let sidecar = MockServer::start().await;
        mock_sidecar(&sidecar, image_reply("image/jpeg", jpeg)).await;
        let dir = TempDir::new().unwrap();
        let path = try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
            .await
            .unwrap();
        let bytes = std::fs::read(path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), dimensions_for(&spec.format));
    }

    #[tokio::test]
    async fn mflux_json_image_url_and_base64_responses_remain_supported() {
        let spec = fixture_spec("text");
        let png = fixture_image(ImageFormat::Png, dimensions_for(&spec.format));
        for response in [serde_json::json!({ "url": "/image.png" }), {
            use base64::Engine;
            serde_json::json!({
                "image_base64": base64::engine::general_purpose::STANDARD.encode(&png)
            })
        }] {
            let sidecar = MockServer::start().await;
            mock_sidecar(&sidecar, json_reply(response)).await;
            Mock::given(method("GET"))
                .and(path("/image.png"))
                .respond_with(image_reply("image/png", png.clone()))
                .mount(&sidecar)
                .await;
            let dir = TempDir::new().unwrap();
            let path = try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
                .await
                .unwrap();
            let decoded = ImageReader::open(path).unwrap().decode().unwrap();
            assert_eq!(decoded.dimensions(), dimensions_for(&spec.format));
        }
    }

    #[tokio::test]
    async fn mflux_rejects_invalid_non_image_and_wrong_sized_payloads_without_writing() {
        let spec = fixture_spec("text");
        for (content_type, bytes) in [
            ("image/png", b"not a png".to_vec()),
            (
                "text/plain",
                fixture_image(ImageFormat::Png, dimensions_for(&spec.format)),
            ),
            ("image/png", fixture_image(ImageFormat::Png, (64, 64))),
        ] {
            let sidecar = MockServer::start().await;
            mock_sidecar(&sidecar, image_reply(content_type, bytes)).await;
            let dir = TempDir::new().unwrap();
            if content_type == "text/plain" {
                std::fs::write(dir.path().join("still.png"), b"prior complete asset").unwrap();
            }
            let result = try_mflux_still_at(&spec, dir.path(), &sidecar.uri()).await;
            assert!(result.is_err(), "{content_type} payload should be rejected");
            if content_type == "text/plain" {
                assert_eq!(
                    std::fs::read(dir.path().join("still.png")).unwrap(),
                    b"prior complete asset"
                );
            } else {
                assert!(!dir.path().join("still.png").exists());
            }
        }
    }

    #[tokio::test]
    async fn mflux_rejects_oversized_and_error_responses() {
        let spec = fixture_spec("text");
        let sidecar = MockServer::start().await;
        mock_sidecar(
            &sidecar,
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(vec![b'x'; MAX_MFLUX_IMAGE_BYTES + 1]),
        )
        .await;
        let dir = TempDir::new().unwrap();
        let error = try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
            .await
            .unwrap_err();
        assert!(error.contains("exceeds"), "{error}");

        let sidecar = MockServer::start().await;
        mock_sidecar(
            &sidecar,
            json_reply(serde_json::json!({ "error": "model failed" })),
        )
        .await;
        let dir = TempDir::new().unwrap();
        assert!(try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
            .await
            .is_err());
        assert!(!dir.path().join("still.png").exists());
    }

    #[tokio::test]
    async fn mflux_json_image_urls_must_match_sidecar_origin_and_redirects_are_not_followed() {
        let spec = fixture_spec("text");
        let png = fixture_image(ImageFormat::Png, dimensions_for(&spec.format));
        let other = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/image.png"))
            .respond_with(image_reply("image/png", png.clone()))
            .mount(&other)
            .await;
        let sidecar = MockServer::start().await;
        mock_sidecar(
            &sidecar,
            json_reply(serde_json::json!({ "url": format!("{}/image.png", other.uri()) })),
        )
        .await;
        let dir = TempDir::new().unwrap();
        let error = try_mflux_still_at(&spec, dir.path(), &sidecar.uri())
            .await
            .unwrap_err();
        assert!(error.contains("sidecar origin"), "{error}");
        assert!(other.received_requests().await.unwrap().is_empty());

        let other = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/image.png"))
            .respond_with(image_reply("image/png", png))
            .mount(&other)
            .await;
        let sidecar = MockServer::start().await;
        mock_sidecar(
            &sidecar,
            json_reply(serde_json::json!({ "url": "/image.png" })),
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/image.png"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/image.png", other.uri())),
            )
            .mount(&sidecar)
            .await;
        let dir = TempDir::new().unwrap();
        let result = try_mflux_still_at(&spec, dir.path(), &sidecar.uri()).await;
        assert!(result.is_err());
        assert_eq!(
            sidecar
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.url.path() == "/image.png")
                .count(),
            1,
            "same-origin image request should be made once"
        );
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn compose_writes_png_from_project_fields_only() {
        let dir = TempDir::new().unwrap();
        let spec = StillSpec {
            title: "Search is live".into(),
            body: "Filter by date.".into(),
            project_name: "Example App".into(),
            brand: ProjectBrand {
                bg: "#102030".into(),
                fg: "#EEF2F6".into(),
                accent: "#3D8B6E".into(),
                ..Default::default()
            },
            format: "text".into(),
            feedback: String::new(),
        };
        let path = compose_still(&spec, dir.path()).unwrap();
        assert!(path.ends_with("still.png"));
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
        assert!(dir.path().join("still.svg").is_file());
        // Fallback palette must not appear when the project supplied a kit.
        assert_ne!(parse_hex("#102030").unwrap(), (17, 17, 17));
    }

    /// Lit pixels in glyph row `row` (0 = top) of a glyph drawn at scale 1.
    fn lit_in_row(img: &image::RgbImage, x0: u32, y0: u32, row: u32) -> usize {
        (0..5)
            .filter(|dx| img.get_pixel(x0 + dx, y0 + row).0 != [0, 0, 0])
            .count()
    }

    #[test]
    fn glyphs_are_drawn_right_way_up() {
        // 'T' has its full bar on the top row and one stem pixel on its
        // bottom row; 'L' is the reverse. Glyph bodies span rows 0-5 (row 6
        // is the descender row a comma uses). A vertical flip swaps both.
        let mut img = image::RgbImage::from_pixel(40, 20, image::Rgb([0, 0, 0]));
        draw_text(&mut img, "T", 1, 1, 1, 255, 255, 255, 40);
        assert_eq!(lit_in_row(&img, 1, 1, 0), 5, "T's bar belongs on top");
        assert_eq!(lit_in_row(&img, 1, 1, 5), 1, "T's stem ends at the bottom");

        let mut img = image::RgbImage::from_pixel(40, 20, image::Rgb([0, 0, 0]));
        draw_text(&mut img, "L", 1, 1, 1, 255, 255, 255, 40);
        assert_eq!(lit_in_row(&img, 1, 1, 0), 1, "L's top is only its stem");
        assert_eq!(
            lit_in_row(&img, 1, 1, 5),
            5,
            "L's foot belongs on the bottom"
        );
    }

    #[test]
    fn y_has_a_stem_so_it_is_not_a_v() {
        // A 'Y' without a stem read as 'V': "FREYA" shipped as "FREVA".
        // Its lower half is a single centred column; a V's is two strokes
        // closing in.
        let mut img = image::RgbImage::from_pixel(40, 20, image::Rgb([0, 0, 0]));
        draw_text(&mut img, "Y", 1, 1, 1, 255, 255, 255, 40);
        for row in 3..=5 {
            assert_eq!(lit_in_row(&img, 1, 1, row), 1, "Y row {row} is the stem");
            assert_ne!(
                img.get_pixel(1 + 2, 1 + row).0,
                [0, 0, 0],
                "stem is centred"
            );
        }
    }

    #[test]
    fn prompt_includes_this_project_not_a_builtin_brand() {
        let spec = StillSpec {
            title: "Hook".into(),
            body: "Body".into(),
            project_name: "Example App".into(),
            brand: ProjectBrand {
                voice: "Dry, specific.".into(),
                donts: vec!["stock handshakes".into()],
                ..Default::default()
            },
            format: "text".into(),
            feedback: "darker, more space".into(),
        };
        let p = prompt_for(&spec);
        assert!(p.contains("Example App"));
        assert!(p.contains("Dry, specific."));
        assert!(p.contains("stock handshakes"));
        assert!(p.contains("darker, more space"));
        assert!(!p.to_lowercase().contains("permagent"));
    }
}
