//! Bounded host-side image generation through the configured provider.
//!
//! This module is intentionally host-only: provider credentials are resolved
//! inside Core, image bytes are written to a caller-selected workspace file,
//! and neither secrets nor pixel bytes cross the runtime JSON frame.

use base64::Engine as _;
use serde_json::{Value, json};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use zeroize::Zeroizing;

const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_PURPOSE_CHARS: usize = 500;
const MAX_OUTPUT_PATH_CHARS: usize = 512;
const MAX_MODEL_CHARS: usize = 200;
const MAX_ERROR_CHARS: usize = 400;
const MAX_API_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

fn bounded_text(value: &Value, key: &str, required: bool, limit: usize) -> Result<String, String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or_default();
    if required && text.trim().is_empty() {
        return Err(format!("{key} is required"));
    }
    if text.chars().count() > limit {
        return Err(format!("{key} exceeds {limit} characters"));
    }
    if text.bytes().any(|byte| byte == 0) {
        return Err(format!("{key} must not contain NUL"));
    }
    Ok(text.to_string())
}

fn valid_size(size: &str) -> bool {
    if size == "auto" {
        return true;
    }
    let Some((width, height)) = size.split_once('x') else {
        return false;
    };
    let Ok(width) = width.parse::<u32>() else {
        return false;
    };
    let Ok(height) = height.parse::<u32>() else {
        return false;
    };
    (256..=2048).contains(&width)
        && (256..=2048).contains(&height)
        && u64::from(width) * u64::from(height) <= 4_194_304
}

fn safe_output_path(workspace: &Path, raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.len() > MAX_OUTPUT_PATH_CHARS || raw.bytes().any(|byte| byte == 0) {
        return Err("outputPath is invalid".into());
    }
    let relative = Path::new(raw);
    if relative.is_absolute() {
        return Err("outputPath must be relative to the workspace".into());
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_owned()),
            Component::CurDir => {}
            _ => return Err("outputPath must stay inside the workspace".into()),
        }
    }
    if parts.len() != 2 || parts[0] != ".marble-media" {
        return Err("outputPath must name one new file inside .marble-media".into());
    }
    let root = workspace
        .canonicalize()
        .map_err(|_| "workspace is unavailable".to_string())?;
    let mut current = root.clone();
    for directory in &parts[..parts.len().saturating_sub(1)] {
        current.push(directory);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err("outputPath must stay inside the workspace".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    builder.mode(0o700);
                }
                builder
                    .create(&current)
                    .map_err(|_| "generated image directory could not be created".to_string())?;
            }
            Err(_) => return Err("outputPath is unavailable".into()),
        }
    }
    let parent = current
        .canonicalize()
        .map_err(|_| "generated image directory is unavailable".to_string())?;
    if !parent.starts_with(&root) {
        return Err("outputPath must stay inside the workspace".into());
    }
    let target = parent.join(&parts[parts.len() - 1]);
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err("outputPath already exists".into());
    }
    Ok(target)
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err("generated image exceeds the 8 MiB image limit".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "generated image file could not be written".to_string())?;
    let result = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| "generated image file could not be written".to_string());
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout.max(Duration::from_secs(1))))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into()
}

fn read_bounded(
    mut response: ureq::http::Response<ureq::Body>,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "provider response could not be read".to_string())?;
    if bytes.len() > limit {
        return Err("provider response exceeds its byte limit".into());
    }
    Ok(bytes)
}

fn error_detail(body: &[u8], secrets: &[&str]) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed = serde_json::from_str::<Value>(&text).ok();
    let mut detail = parsed
        .as_ref()
        .and_then(|value| {
            value["error"]["message"]
                .as_str()
                .or_else(|| value["message"].as_str())
        })
        .map(str::to_owned)
        .unwrap_or_else(|| text.chars().take(MAX_ERROR_CHARS).collect());
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        detail = detail.replace(secret, "[redacted]");
    }
    detail.chars().take(MAX_ERROR_CHARS).collect()
}

fn real_openai_endpoint(base_url: &str) -> bool {
    base_url.trim_end_matches('/') == "https://api.openai.com/v1"
}

fn image_model(cfg: &crate::config::Config) -> Result<String, String> {
    if let Some(model) = cfg.image_model.as_deref().map(str::trim)
        && !model.is_empty()
    {
        if model.chars().count() > MAX_MODEL_CHARS
            || model.chars().any(|character| character.is_control())
        {
            return Err("configured image_model is invalid".into());
        }
        return Ok(model.to_string());
    }
    if real_openai_endpoint(&cfg.base_url) {
        return Ok("gpt-image-1".into());
    }
    Err("image generation needs image_model configured for this OpenAI-compatible endpoint".into())
}

fn parse_usage(value: &Value) -> Value {
    let usage = &value["usage"];
    let number = |snake: &str, camel: &str| -> u64 {
        usage[snake]
            .as_u64()
            .or_else(|| usage[camel].as_u64())
            .unwrap_or(0)
    };
    let input = number("input_tokens", "inputTokens");
    let output = number("output_tokens", "outputTokens");
    let cached = number("cached_input_tokens", "cachedInputTokens");
    let reasoning = number("reasoning_tokens", "reasoningTokens");
    let total = number("total_tokens", "totalTokens").max(input.saturating_add(output));
    let explicit_cost = usage["cost_micros"]
        .as_u64()
        .or_else(|| usage["costMicros"].as_u64());
    json!({
        "inputTokens": input,
        "outputTokens": output,
        "cachedInputTokens": cached,
        "reasoningTokens": reasoning,
        "totalTokens": total,
        "costMicros": explicit_cost.unwrap_or(0),
        "costUnknown": explicit_cost.is_none(),
    })
}

fn generated_bytes(first: &Value) -> Result<Vec<u8>, String> {
    if let Some(encoded) = first["b64_json"].as_str() {
        if encoded.len() > MAX_API_RESPONSE_BYTES {
            return Err("generated image exceeds its byte limit".into());
        }
        return base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| "generated image encoding is invalid".to_string());
    }
    Err("image provider returned an image URL instead of supported base64 image bytes".into())
}

/// Generate one image with Core's configured provider and write it to
/// `outputPath` inside the configured workspace. The JSON result carries only
/// metadata; bytes stay on disk so the bounded runtime frame never inflates.
pub fn generate_image(cfg: &crate::config::Config, params: &Value) -> Result<Value, String> {
    let prompt = bounded_text(params, "prompt", true, MAX_PROMPT_CHARS)?;
    let purpose = bounded_text(params, "purpose", false, MAX_PURPOSE_CHARS)?;
    let size = bounded_text(params, "size", false, 32)?;
    let size = if size.is_empty() { "1024x1024" } else { &size };
    if !valid_size(size) {
        return Err("size must be auto or WIDTHxHEIGHT within bounded image dimensions".into());
    }
    let output = bounded_text(params, "outputPath", true, MAX_OUTPUT_PATH_CHARS)?;
    let workspace = params["workspace"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.workspace.clone());
    if !workspace.is_absolute() || !workspace.is_dir() {
        return Err("workspace must be an existing absolute directory".into());
    }
    let output_path = safe_output_path(&workspace, &output)?;

    if cfg.provider == "anthropic" {
        return Err("image generation is unsupported by the configured Anthropic provider".into());
    }
    if !matches!(cfg.provider.as_str(), "openai" | "openai-responses") {
        return Err("image generation is unsupported by the configured provider".into());
    }
    if crate::auth::is_codex_endpoint(&cfg.base_url) || crate::auth::is_chatgpt(cfg) {
        return Err("image generation is unsupported for ChatGPT plan connections".into());
    }
    crate::provider::validate_endpoint(&cfg.base_url).map_err(|error| error.to_string())?;
    let model = image_model(cfg)?;
    let api_key = crate::auth::resolve(cfg)?.map(Zeroizing::new);
    let key_ref = api_key.as_ref().map(|key| key.as_str());

    let endpoint = format!("{}/images/generations", cfg.base_url.trim_end_matches('/'));
    let mut body = json!({
        "model": model,
        "prompt": prompt,
        "size": size,
    });
    if model.to_ascii_lowercase().starts_with("dall-e") {
        body["response_format"] = json!("b64_json");
    }
    let mut request = agent(TOTAL_TIMEOUT).post(&endpoint);
    if let Some(key) = key_ref {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = request
        .send_json(&body)
        .map_err(|_| "image provider could not be reached".to_string())?;
    let status = response.status().as_u16();
    let response_bytes = read_bounded(response, MAX_API_RESPONSE_BYTES)?;
    if !(200..300).contains(&status) {
        let secrets = [key_ref.unwrap_or(""), prompt.as_str()];
        let detail = error_detail(&response_bytes, &secrets);
        return Err(format!(
            "image provider rejected the request (http {status}): {detail}"
        ));
    }
    let value: Value = serde_json::from_slice(&response_bytes)
        .map_err(|_| "image provider returned invalid JSON".to_string())?;
    let first = value["data"]
        .as_array()
        .and_then(|items| items.first())
        .ok_or("image provider returned no image")?;
    let bytes = generated_bytes(first)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("generated image exceeds the 8 MiB image limit".into());
    }
    let metadata = crate::images::share(&bytes, &output)?;
    let media_type = metadata["media_type"].as_str().unwrap_or_default();
    if !matches!(media_type, "image/png" | "image/jpeg" | "image/webp") {
        return Err("generated image must be PNG, JPEG, or WebP".into());
    }
    write_new_file(&output_path, &bytes)?;
    let _ = purpose;
    Ok(json!({
        "ok": true,
        "path": output,
        "width": metadata["width"].as_u64().unwrap_or(0),
        "height": metadata["height"].as_u64().unwrap_or(0),
        "mediaType": media_type,
        "bytes": bytes.len(),
        "model": model,
        "usage": parse_usage(&value),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "glass-core-media-{label}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn serve_once(body: String) -> (String, mpsc::Receiver<Value>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            let text = String::from_utf8_lossy(&head);
            let length = text
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            let mut request = vec![0u8; length];
            stream.read_exact(&mut request).unwrap();
            tx.send(serde_json::from_slice(&request).unwrap()).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        (address, rx)
    }

    fn test_config(root: &Path, base_url: String) -> crate::config::Config {
        crate::config::Config {
            provider: "openai".into(),
            base_url,
            api_key_env: None,
            connection: None,
            image_model: Some("test-image-model".into()),
            workspace: root.to_path_buf(),
            ..Default::default()
        }
    }

    #[test]
    fn generates_an_openai_compatible_image_into_the_workspace() {
        let root = temp_root("success");
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let response = json!({
            "data":[{"b64_json":png}],
            "usage":{"input_tokens":12,"output_tokens":7,"total_tokens":19}
        })
        .to_string();
        let (base, rx) = serve_once(response);
        let cfg = test_config(&root, base);
        let result = generate_image(
            &cfg,
            &json!({"prompt":"draw a diagram","size":"1024x1024","outputPath":".marble-media/image.png"}),
        )
        .unwrap();
        assert_eq!(result["width"], 1);
        assert_eq!(result["height"], 1);
        assert_eq!(result["mediaType"], "image/png");
        assert_eq!(result["usage"]["inputTokens"], 12);
        assert_eq!(result["usage"]["costUnknown"], true);
        let bytes = std::fs::read(root.join(".marble-media/image.png")).unwrap();
        assert_eq!(bytes.len() as u64, result["bytes"].as_u64().unwrap());
        let request = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(request["model"], "test-image-model");
        assert_eq!(request["prompt"], "draw a diagram");
        assert_eq!(request["size"], "1024x1024");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn provider_image_urls_are_not_fetched() {
        let root = temp_root("url-rejected");
        let response = json!({
            "data":[{"url":"https://images.example/generated.png"}]
        })
        .to_string();
        let (base, _rx) = serve_once(response);
        let cfg = test_config(&root, base);
        let error = generate_image(
            &cfg,
            &json!({"prompt":"draw","outputPath":".marble-media/image.png"}),
        )
        .unwrap_err();
        assert!(error.contains("base64"), "{error}");
        assert!(!error.contains("https://images.example"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn image_model_defaults_only_for_the_real_openai_endpoint() {
        let root = temp_root("image-model");
        let mut cfg = test_config(&root, "https://api.openai.com/v1/".into());
        cfg.image_model = None;
        assert_eq!(image_model(&cfg).unwrap(), "gpt-image-1");
        cfg.base_url = "https://router.example/v1".into();
        assert!(image_model(&cfg).unwrap_err().contains("image_model"));
        cfg.image_model = Some("router-image".into());
        assert_eq!(image_model(&cfg).unwrap(), "router-image");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn anthropic_is_truthfully_unsupported() {
        let root = temp_root("anthropic");
        let cfg = crate::config::Config {
            workspace: root.clone(),
            ..Default::default()
        };
        let error = generate_image(
            &cfg,
            &json!({"prompt":"draw","outputPath":".marble-media/image.png"}),
        )
        .unwrap_err();
        assert!(error.contains("unsupported"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn output_paths_cannot_escape_the_workspace() {
        let root = temp_root("path");
        let cfg = test_config(&root, "http://127.0.0.1:9".into());
        let error = generate_image(&cfg, &json!({"prompt":"draw","outputPath":"../image.png"}))
            .unwrap_err();
        assert!(error.contains("inside the workspace"), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }
}
