//! OpenAI Images API (`POST /v1/images/generations`): the one provider behind
//! `generate_image` today.
//!
//! Everything here is pure: the request body, the response parser, the error
//! text and the vendor's own output-token estimate. No I/O, so all of it is
//! unit-tested without a network.
//!
//! Verified 2026-11-17 against the vendor's documentation:
//! - <https://developers.openai.com/api/reference/resources/images/methods/generate>
//!   (request fields, `data[].b64_json`, `usage.{input,output,total}_tokens`);
//! - <https://developers.openai.com/api/docs/guides/image-generation> (sizes,
//!   `low|medium|high|xhigh|max` quality for Sunburst and Flare, transparent
//!   background needs `png` or `webp`);
//! - <https://developers.openai.com/api/docs/deprecations> (`gpt-image-2`,
//!   `gpt-image-1.5` and `gpt-image-1-mini` are deprecated; the named
//!   replacement is `gpt-image-2.6-sunburst` or `gpt-image-2.6-flare`).

use super::{ImageQuality, ImageRequest};
use serde_json::{json, Value};

pub const PROVIDER_ID: &str = "openai";
pub const API_HOST: &str = "api.openai.com";
pub const GENERATIONS_URL: &str = "https://api.openai.com/v1/images/generations";
/// The same secret the OpenAI chat provider reads (`providers::openai`).
pub const API_KEY_SECRET: &str = "OPENAI_API_KEY";
/// "Fast, high-quality everyday image generation" per the vendor's model page.
pub const DEFAULT_MODEL: &str = "gpt-image-2.6-flare";
/// Models this provider may be pointed at. Each has a price row in
/// `providers::canonical::published_prices`, so no call is ever unpriced.
pub const SUPPORTED_MODELS: &[&str] = &["gpt-image-2.6-flare", "gpt-image-2.6-sunburst"];

/// One generated image as the API returned it.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedImage {
    /// Base64 bytes, exactly as returned (never re-encoded, so any provenance
    /// metadata the vendor embeds survives).
    pub b64: String,
    pub mime_type: &'static str,
    pub usage: Option<ImageUsage>,
}

/// Token usage the response reports; billing is computed from this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageUsage {
    pub input_tokens: i64,
    /// Billed output: `output_tokens`, or the `output_tokens_details` sum
    /// (image + text) when that is larger — never the smaller of the two.
    pub output_tokens: i64,
    pub total_tokens: i64,
    /// `usage.output_tokens_details.image_tokens`, when the response has it.
    pub image_tokens: Option<i64>,
}

/// The request body. Always explicit `size` and `quality`: the API default for
/// both is `auto`, which the vendor says cannot be estimated, and the per-call
/// ceiling is only meaningful against a known size and quality. One image, no
/// streaming, PNG, default moderation, and nothing but the prompt from the
/// user: no image input, no `user`/`safety_identifier`.
pub fn build_request(model: &str, req: &ImageRequest) -> Value {
    let background = if req.transparent_background {
        "transparent"
    } else {
        "opaque"
    };
    json!({
        "model": model,
        "prompt": req.prompt,
        "n": 1,
        "size": req.size.as_str(),
        "quality": req.quality.as_str(),
        "background": background,
        "output_format": "png",
    })
}

/// Parse a 2xx body: the first image's base64 and the usage block.
pub fn parse_success(body: &str) -> Result<GeneratedImage, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|e| format!("unreadable image response: {e}"))?;
    let b64 = value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("b64_json"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "the image response carried no image data".to_string())?;
    let mime_type = match value.get("output_format").and_then(Value::as_str) {
        Some("webp") => "image/webp",
        Some("jpeg") => "image/jpeg",
        _ => "image/png",
    };
    let usage = value.get("usage").and_then(parse_usage);
    Ok(GeneratedImage {
        b64: b64.to_string(),
        mime_type,
        usage,
    })
}

/// The `usage` block. Every output token is billed at the image-output rate
/// (an over-count for any text output, the safe direction).
fn parse_usage(u: &Value) -> Option<ImageUsage> {
    let input = u.get("input_tokens").and_then(Value::as_i64)?;
    let details = u.get("output_tokens_details");
    let detail = |key: &str| details.and_then(|d| d.get(key)).and_then(Value::as_i64);
    let image_tokens = detail("image_tokens");
    let detail_sum = match (image_tokens, detail("text_tokens")) {
        (None, None) => None,
        (image, text) => Some(image.unwrap_or(0) + text.unwrap_or(0)),
    };
    let output = match (u.get("output_tokens").and_then(Value::as_i64), detail_sum) {
        (Some(reported), Some(sum)) => reported.max(sum),
        (Some(reported), None) => reported,
        (None, Some(sum)) => sum,
        (None, None) => return None,
    };
    let total = u
        .get("total_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(input + output);
    Some(ImageUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: total,
        image_tokens,
    })
}

/// The vendor's own words for a refused or failed request, verbatim, with
/// the status and error code. A content-policy refusal reads exactly as the
/// provider wrote it; nothing here rewrites or softens it.
pub fn error_message(status: u16, body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let error = parsed.as_ref().and_then(|v| v.get("error"));
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let code = error
        .and_then(|e| e.get("code").or_else(|| e.get("type")))
        .and_then(Value::as_str);
    let detail = message.unwrap_or_else(|| {
        let trimmed: String = body.trim().chars().take(500).collect();
        if trimmed.is_empty() {
            "no error message".to_string()
        } else {
            trimmed
        }
    });
    match code {
        Some(code) => format!("OpenAI refused the image request (HTTP {status}, {code}): {detail}"),
        None => format!("OpenAI refused the image request (HTTP {status}): {detail}"),
    }
}

/// Grid units per quality for GPT Image 2.5 and 2.6 (vendor calculator).
fn grid_units(quality: ImageQuality) -> f64 {
    match quality {
        ImageQuality::Low => 16.0,
        ImageQuality::Medium => 24.0,
        ImageQuality::High => 48.0,
        ImageQuality::Xhigh => 64.0,
        ImageQuality::Max => 96.0,
    }
}

/// GPT Image 2.6's per-quality multiplier on the 2.5 token count.
fn gpt_image_26_multiplier(quality: ImageQuality) -> f64 {
    match quality {
        ImageQuality::Low => 4.2,
        ImageQuality::Medium => 3.3,
        ImageQuality::High | ImageQuality::Xhigh | ImageQuality::Max => 1.0,
    }
}

/// Image OUTPUT tokens for one GPT Image 2.6 image, ported line for line from
/// the vendor's cost calculator (`GptImageTokenCalculator`, the script behind
/// the "Calculating costs" widget on the image-generation guide, read
/// 2026-11-17). The same formula reproduces the guide's published
/// `gpt-image-2` examples ($0.006 / $0.053 / $0.211 at 1024x1024).
pub fn estimate_output_tokens(width: u32, height: u32, quality: ImageQuality) -> u64 {
    let long = f64::from(width.max(height));
    let short = f64::from(width.min(height).max(1));
    let units = grid_units(quality);
    let scaled = units / (long / short);
    let floor = scaled.floor();
    // JS: `s - c === .5 ? c + c % 2 : Math.round(s)` (half to even on a tie).
    let other = if scaled - floor == 0.5 {
        floor + floor % 2.0
    } else {
        scaled.round()
    };
    let cells = units * other;
    let pixels = f64::from(width) * f64::from(height);
    let base = (cells * (2.0e6 + pixels) / 4.0e6).ceil();
    (base * gpt_image_26_multiplier(quality)).round() as u64
}

#[cfg(test)]
mod tests {
    use super::super::{ImageQuality, ImageRequest, ImageSize};
    use super::*;

    fn request(transparent: bool) -> ImageRequest {
        ImageRequest {
            prompt: "a lighthouse at dusk".to_string(),
            size: ImageSize::Landscape,
            quality: ImageQuality::High,
            transparent_background: transparent,
        }
    }

    #[test]
    fn the_request_is_text_only_with_explicit_size_and_quality() {
        let body = build_request(DEFAULT_MODEL, &request(false));
        assert_eq!(
            body,
            json!({
                "model": "gpt-image-2.6-flare",
                "prompt": "a lighthouse at dusk",
                "n": 1,
                "size": "1536x1024",
                "quality": "high",
                "background": "opaque",
                "output_format": "png",
            })
        );
        let keys: Vec<&String> = body.as_object().unwrap().keys().collect();
        for forbidden in ["image", "mask", "user", "safety_identifier", "stream"] {
            assert!(
                !keys.iter().any(|k| k.as_str() == forbidden),
                "{forbidden} must never be sent"
            );
        }
    }

    #[test]
    fn a_transparent_background_asks_for_a_png_with_alpha() {
        let body = build_request(DEFAULT_MODEL, &request(true));
        assert_eq!(body["background"], "transparent");
        assert_eq!(body["output_format"], "png");
    }

    #[test]
    fn the_token_estimate_matches_the_vendor_calculator() {
        // (width, height, quality, tokens) from the vendor's calculator for
        // GPT Image 2.6; 1024x1024 low = 823 is the widget's default reading.
        let cases = [
            (1024, 1024, ImageQuality::Low, 823),
            (1024, 1024, ImageQuality::Medium, 1449),
            (1024, 1024, ImageQuality::High, 1756),
            (1024, 1024, ImageQuality::Xhigh, 3122),
            (1024, 1024, ImageQuality::Max, 7024),
            (1536, 1024, ImageQuality::Low, 664),
            (1536, 1024, ImageQuality::Medium, 1132),
            (1536, 1024, ImageQuality::High, 1372),
            (1536, 1024, ImageQuality::Xhigh, 2459),
            (1536, 1024, ImageQuality::Max, 5488),
            (1024, 1536, ImageQuality::High, 1372),
        ];
        for (w, h, q, tokens) in cases {
            assert_eq!(estimate_output_tokens(w, h, q), tokens, "{w}x{h} {q:?}");
        }
    }

    #[test]
    fn a_success_body_yields_the_image_and_its_usage() {
        let body = r#"{"created":1,"data":[{"b64_json":"iVBORw0KGgo="}],
            "output_format":"png","size":"1536x1024","quality":"high",
            "usage":{"input_tokens":12,"input_tokens_details":{"text_tokens":12,"image_tokens":0},
                     "output_tokens":1372,"total_tokens":1384}}"#;
        let image = parse_success(body).unwrap();
        assert_eq!(image.b64, "iVBORw0KGgo=");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(
            image.usage,
            Some(ImageUsage {
                input_tokens: 12,
                output_tokens: 1372,
                total_tokens: 1384,
                image_tokens: None,
            })
        );
    }

    #[test]
    fn output_token_details_are_read_and_never_lower_the_bill() {
        let body = r#"{"data":[{"b64_json":"AAAA"}],
            "usage":{"input_tokens":10,"output_tokens":1500,"total_tokens":1510,
                     "output_tokens_details":{"image_tokens":1449,"text_tokens":51}}}"#;
        let usage = parse_success(body).unwrap().usage.unwrap();
        assert_eq!(usage.image_tokens, Some(1449));
        assert_eq!(usage.output_tokens, 1500);

        // Details larger than the reported total: bill the larger number.
        let body = r#"{"data":[{"b64_json":"AAAA"}],
            "usage":{"input_tokens":10,"output_tokens":1449,
                     "output_tokens_details":{"image_tokens":1449,"text_tokens":120}}}"#;
        let usage = parse_success(body).unwrap().usage.unwrap();
        assert_eq!((usage.output_tokens, usage.total_tokens), (1569, 1579));
    }

    #[test]
    fn a_body_without_image_data_is_an_error_and_missing_usage_is_none() {
        assert!(parse_success(r#"{"data":[]}"#).is_err());
        assert!(parse_success("not json").is_err());
        let image = parse_success(r#"{"data":[{"b64_json":"AAAA"}]}"#).unwrap();
        assert!(image.usage.is_none());
    }

    #[test]
    fn a_provider_refusal_is_surfaced_verbatim() {
        let body = r#"{"error":{"message":"Your request was rejected by the safety system.",
            "type":"image_generation_user_error","code":"moderation_blocked"}}"#;
        let msg = error_message(400, body);
        assert!(msg.contains("HTTP 400"), "{msg}");
        assert!(msg.contains("moderation_blocked"), "{msg}");
        assert!(
            msg.contains("Your request was rejected by the safety system."),
            "{msg}"
        );
        assert!(error_message(502, "").contains("no error message"));
    }
}
