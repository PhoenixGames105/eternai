//! `generate_image` backed by a Stable Diffusion web UI (A1111-style API).
//!
//! Same blocking-client pattern as [`crate::fetch::HttpFetcher`]: the tool
//! runtime runs inside `spawn_blocking`, so a synchronous `reqwest` client is
//! the right fit and no async plumbing leaks into `etern-core`.
//!
//! Failure handling is deliberately split the way the tool contract is:
//! * cannot connect at all (user is away, server not running) → `Unavailable`
//! * server answers but refuses (out of VRAM, model loading, bad request) →
//!   `Unavailable` with the server's own reason, because in every one of those
//!   cases the correct model behaviour is "tell the user", not "try again"
//! * a 2xx that we cannot decode → `Error`

use std::time::Duration;

use etern_core::{ImageGenOutcome, ImageGenerator, ImageRequest};
use serde_json::json;

/// A generation run can take a couple of minutes on a loaded GPU; a short HTTP
/// timeout would report a successful-but-slow render as an outage.
const GENERATE_TIMEOUT: Duration = Duration::from_secs(600);

/// `generate_image` backend for AUTOMATIC1111-compatible servers.
pub struct SdImageGenerator {
    base: String,
    client: std::sync::OnceLock<reqwest::blocking::Client>,
}

impl SdImageGenerator {
    /// `base` is the server root, e.g. `http://127.0.0.1:7860`.
    pub fn new(base: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            client: std::sync::OnceLock::new(),
        }
    }

    fn client(&self) -> &reqwest::blocking::Client {
        self.client.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(GENERATE_TIMEOUT)
                .user_agent("eternai/0.1 (+companion; image generation)")
                .build()
                .expect("blocking reqwest client")
        })
    }
}

impl ImageGenerator for SdImageGenerator {
    fn generate(&self, req: &ImageRequest) -> ImageGenOutcome {
        let url = format!("{}/sdapi/v1/txt2img", self.base);
        let seed = if req.seed < 0 { -1 } else { req.seed };
        let mut payload = json!({
            "prompt": req.prompt,
            "negative_prompt": req.negative_prompt,
            "width": req.width,
            "height": req.height,
            "steps": req.steps,
            "cfg_scale": req.cfg_scale,
            "seed": seed,
            // A1111 defaults to 1; sending it explicitly keeps the tool's
            // behaviour independent of whatever the UI was last set to.
            "batch_size": 1,
            "n_iter": 1,
        });
        // Sampler and scheduler decide most of the output's look; without
        // them the server falls back to whatever its UI was last set to.
        if !req.sampler.is_empty() {
            payload["sampler_name"] = json!(req.sampler);
        }
        if !req.scheduler.is_empty() {
            payload["scheduler"] = json!(req.scheduler);
        }

        let resp = match self.client().post(&url).json(&payload).send() {
            Ok(r) => r,
            // Nothing listening: the user is away from the desktop or the
            // image server is stopped.
            Err(_) => {
                return ImageGenOutcome::Unavailable(format!(
                    "image server at {} is not reachable",
                    self.base
                ))
            }
        };

        let status = resp.status();
        let body = match resp.text() {
            Ok(b) => b,
            Err(e) => return ImageGenOutcome::Error(format!("read response: {e}")),
        };

        if !status.is_success() {
            // A1111/Forge mount the whole `/sdapi` tree only under `--api`;
            // a bare 404 with no JSON body is that flag missing, not a bad
            // prompt — say so instead of passing the raw status through.
            if status.as_u16() == 404 && body.trim().is_empty() {
                return ImageGenOutcome::Unavailable(format!(
                    "image server at {} has no API — relaunch it with --api in webui-user.bat",
                    self.base
                ));
            }
            return ImageGenOutcome::Unavailable(server_reason(status, &body));
        }

        let value: serde_json::Value = match serde_json::from_str(&body) {
            Ok(v) => v,
            Err(_) => {
                return ImageGenOutcome::Error("image server returned a non-JSON response".into())
            }
        };

        let images = value
            .get("images")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(first) = images.first().and_then(serde_json::Value::as_str) else {
            return ImageGenOutcome::Error("image server returned no images".into());
        };

        let image = match base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            first.trim(),
        ) {
            Ok(bytes) => bytes,
            Err(e) => return ImageGenOutcome::Error(format!("bad base64 image: {e}")),
        };

        // `info` is a JSON *string* in the A1111 response, holding the seed and
        // model that actually produced the picture.
        let info: serde_json::Value = value
            .get("info")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(serde_json::Value::Null);

        ImageGenOutcome::Generated {
            image,
            width: req.width,
            height: req.height,
            seed: info
                .get("seed")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(seed),
            model: info
                .get("sd_model_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        }
    }
}

/// Turns an HTTP error body into the shortest useful explanation.
///
/// A1111 puts the real cause in `{"success":false,"error":"..."}` or
/// `{"detail":"..."}`; an unhandled CUDA OOM arrives as a 500 whose body
/// contains the exception text. The raw HTML stack trace is useless to the
/// model, so the well-known causes are named and everything else is truncated.
fn server_reason(status: reqwest::StatusCode, body: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let field = ["error", "detail", "message"]
        .iter()
        .find_map(|k| parsed.get(*k).and_then(serde_json::Value::as_str))
        .unwrap_or(body);

    // The cause arrives in several shapes depending on where it was raised:
    // "CUDA out of memory", `torch.cuda.OutOfMemoryError`, "allocating 20 MiB".
    // Comparing a space-stripped lowercase form catches all of them.
    let flat: String = field
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if flat.contains("outofmemory")
        || flat.contains("cudaoom")
        || flat.contains("cannotallocatememory")
        || flat.contains("failedtoallocatememory")
    {
        return format!(
            "the image server ran out of GPU memory (the chat model is likely holding most of \
             it). Ask the user to free VRAM or generate at a smaller size. Server said: {}",
            truncate(field, 200)
        );
    }
    format!("image server returned HTTP {}: {}", status, truncate(field, 200))
}

fn truncate(text: &str, max_chars: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oom_body_becomes_an_explained_unavailable() {
        let body = r#"{"success":false,"error":"CUDA out of memory. Tried to allocate 20.00 MiB"}"#;
        let reason = server_reason(reqwest::StatusCode::INTERNAL_SERVER_ERROR, body);
        assert!(reason.contains("out of GPU memory"), "{reason}");
        assert!(reason.contains("CUDA out of memory"), "{reason}");
    }

    #[test]
    fn an_exception_class_name_alone_is_recognised_as_oom() {
        // What A1111 actually returns when the LLM has the GPU full: the body
        // carries the exception type, not a sentence.
        let reason = server_reason(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"success":false,"error":"OutOfMemoryError"}"#,
        );
        assert!(reason.contains("out of GPU memory"), "{reason}");
    }

    #[test]
    fn a_detail_error_is_reported_with_its_status() {
        let body = r#"{"detail":"model not loaded"}"#;
        let reason = server_reason(reqwest::StatusCode::BAD_REQUEST, body);
        assert!(reason.contains("HTTP 400"), "{reason}");
        assert!(reason.contains("model not loaded"), "{reason}");
    }

    #[test]
    fn a_long_html_body_is_truncated_not_dumped() {
        let body = "<html><body>".to_string() + &"x".repeat(5_000);
        let reason = server_reason(reqwest::StatusCode::INTERNAL_SERVER_ERROR, &body);
        assert!(reason.chars().count() < 320, "{} chars", reason.chars().count());
        assert!(reason.ends_with('…'), "{reason}");
    }

    #[test]
    fn a_server_that_is_not_there_is_unavailable_not_an_error() {
        // Port 1 is never listening, so this exercises the connect-failure arm.
        let gen = SdImageGenerator::new("http://127.0.0.1:1/");
        let req = ImageRequest {
            prompt: "a red square".into(),
            negative_prompt: String::new(),
            width: 64,
            height: 64,
            steps: 1,
            cfg_scale: 7.0,
            seed: -1,
            sampler: String::new(),
            scheduler: String::new(),
        };
        match gen.generate(&req) {
            ImageGenOutcome::Unavailable(reason) => assert!(reason.contains("not reachable")),
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn trailing_slash_is_stripped_from_the_base() {
        assert_eq!(SdImageGenerator::new("http://h:7860/").base, "http://h:7860");
    }
}
