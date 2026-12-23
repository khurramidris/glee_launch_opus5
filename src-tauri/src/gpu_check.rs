//! A GPU launch can report healthy and still compute garbage, for example on a
//! virtualized GPU or with a driver bug. Before Glee trusts a GPU it asks the
//! model one question with an obvious answer, and remembers the verdict for
//! that engine, model, and set of GPUs so later launches skip the check.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::types::{RuntimeSelectionInfo, RuntimeStatusResponse};

/// Generous enough for first-run shader compilation on slow GPUs.
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const CHECK_QUESTION: &str = "What is 2 + 2? Reply with only the number.";
const MIN_GPU_TOKENS_PER_SECOND: f64 = 2.0;

#[derive(Debug, Default, Serialize, Deserialize)]
struct CheckRecords {
    #[serde(default)]
    results: BTreeMap<String, bool>,
}

static GPU_CHECK_STORE_LOCK: Mutex<()> = Mutex::new(());

/// Remembered GPU check results, stored as a small JSON file.
pub struct GpuCheckStore {
    path: PathBuf,
}

impl GpuCheckStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn get(&self, key: &str) -> Option<bool> {
        let _guard = GPU_CHECK_STORE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        read_records(&self.path).results.get(key).copied()
    }

    pub fn put(&self, key: &str, passed: bool) {
        let _guard = GPU_CHECK_STORE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut records = read_records(&self.path);
        records.results.insert(key.to_string(), passed);
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&records) {
            let temp = self
                .path
                .with_extension(format!("json.{}.tmp", Uuid::new_v4()));
            if let Err(error) = fs::write(&temp, text)
                .and_then(|()| crate::resources::replace_file(&temp, &self.path))
            {
                let _ = fs::remove_file(&temp);
                eprintln!("could not save GPU check result: {error}");
            }
        }
    }
}

fn read_records(path: &Path) -> CheckRecords {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Identifies the engine build, model, and GPUs a check result applies to.
pub fn check_key(model_id: &str, selection: &RuntimeSelectionInfo) -> String {
    let mut gpus = selection
        .detected_gpus
        .iter()
        .map(|gpu| gpu.name.trim().to_string())
        .collect::<Vec<_>>();
    gpus.sort();
    format!(
        "{}|{}|{}|{}",
        selection.variant_id.as_deref().unwrap_or("unknown"),
        selection.runtime_version.as_deref().unwrap_or("unknown"),
        model_id,
        gpus.join(",")
    )
}

/// Asks the running server a trivial question and checks the answer and speed.
pub async fn verify(status: &RuntimeStatusResponse) -> Result<(), String> {
    if let Some(selection) = status.selection.as_ref() {
        if selection.backend.is_gpu() && selection.actual_gpu_layers == Some(0) {
            return Err("GPU backend offloaded 0 layers".to_string());
        }
    }
    let endpoint = status
        .endpoint
        .as_deref()
        .ok_or_else(|| "the AI engine has no address".to_string())?;
    let client = reqwest::Client::builder()
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let mut request = client
        .post(format!("{endpoint}/v1/chat/completions"))
        .json(&json!({
            "messages": [{ "role": "user", "content": CHECK_QUESTION }],
            "temperature": 0,
            "max_tokens": 8,
            "cache_prompt": false,
        }));
    if let Some(key) = status.api_key.as_deref() {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "the AI engine answered with HTTP {}",
            response.status()
        ));
    }
    let body = response
        .json::<serde_json::Value>()
        .await
        .map_err(|error| error.to_string())?;
    verify_response_payload(&body)
}

/// Validates both reply correctness and decode throughput from `/v1/chat/completions`.
pub fn verify_response_payload(body: &serde_json::Value) -> Result<(), String> {
    let answer = body
        .pointer("/choices/0/message/content")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if !answer_looks_right(answer) {
        return Err(format!("unexpected answer {:?}", truncate(answer, 60)));
    }
    if let Some(tps) = body
        .pointer("/timings/predicted_per_second")
        .and_then(|value| value.as_f64())
    {
        if tps.is_finite() && tps < MIN_GPU_TOKENS_PER_SECOND {
            return Err(format!(
                "GPU output was too slow ({tps:.1} tok/s), likely falling back to CPU"
            ));
        }
    }
    Ok(())
}

/// True when the reply to [`CHECK_QUESTION`] says four.
pub fn answer_looks_right(answer: &str) -> bool {
    let answer = answer.to_lowercase();
    let starts_with_four = answer
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .is_some_and(|word| word == "4" || word == "four");
    starts_with_four
        || contains_standalone_four(&answer, "= 4")
        || contains_standalone_four(&answer, "is 4")
}

fn contains_standalone_four(answer: &str, pattern: &str) -> bool {
    let mut rest = answer;
    while let Some(pos) = rest.find(pattern) {
        let after = &rest[pos + pattern.len()..];
        if !after.starts_with(|c: char| c.is_ascii_digit()) {
            return true;
        }
        rest = after;
    }
    false
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out = text.chars().take(max_chars).collect::<String>();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_selection::{DetectedGpuDevice, RuntimeBackend};
    use crate::types::RuntimePerformanceMode;

    #[test]
    fn recognizes_correct_and_garbled_answers() {
        for good in ["4", " 4.", "**4**", "Four", "2 + 2 = 4", "The answer is 4."] {
            assert!(answer_looks_right(good), "{good:?} should pass");
        }
        for bad in [
            "",
            "/some text/",
            "/symbolic/",
            "44",
            "5",
            "<think>",
            "<|thought|>",
        ] {
            assert!(!answer_looks_right(bad), "{bad:?} should fail");
        }
    }

    #[test]
    fn verifies_answer_and_gpu_throughput_from_payload() {
        assert!(verify_response_payload(&json!({
            "choices": [{ "message": { "content": "4" } }],
            "timings": { "predicted_per_second": 25.0 }
        }))
        .is_ok());

        assert!(verify_response_payload(&json!({
            "choices": [{ "message": { "content": "4" } }]
        }))
        .is_ok());

        let slow = verify_response_payload(&json!({
            "choices": [{ "message": { "content": "4" } }],
            "timings": { "predicted_per_second": 1.2 }
        }))
        .unwrap_err();
        assert!(slow.contains("too slow"), "{slow}");
        assert!(slow.contains("1.2 tok/s"), "{slow}");

        assert!(verify_response_payload(&json!({
            "choices": [{ "message": { "content": "<|thought|>" } }],
            "timings": { "predicted_per_second": 40.0 }
        }))
        .is_err());

        assert!(verify_response_payload(&json!({
            "choices": [{ "message": { "content": "5" } }],
            "timings": { "predicted_per_second": 40.0 }
        }))
        .is_err());
    }

    #[test]
    fn remembers_results_per_engine_model_and_gpu() {
        let dir = std::env::temp_dir().join(format!("glee-gpu-check-{}", uuid::Uuid::new_v4()));
        let store = GpuCheckStore::new(dir.join("gpu-checks.json"));
        let mut selection = RuntimeSelectionInfo {
            performance_mode: RuntimePerformanceMode::Auto,
            backend: RuntimeBackend::Metal,
            attempted_backend: None,
            binary_path: String::new(),
            variant_id: Some("macos-arm64-metal".to_string()),
            runtime_version: Some("b1".to_string()),
            requested_gpu_layers: -1,
            actual_gpu_layers: None,
            fallback_reason: None,
            detected_gpus: vec![DetectedGpuDevice {
                id: Some("MTL0".to_string()),
                name: "Apple GPU".to_string(),
                vendor: None,
                driver_version: None,
                total_vram_mb: None,
                free_vram_mb: None,
                supported_backends: vec![RuntimeBackend::Metal],
            }],
            backend_log_summary: None,
            kv_cache_type: None,
            cpu_threads: None,
        };
        let key = check_key("model-a", &selection);
        assert_eq!(store.get(&key), None);
        store.put(&key, false);
        assert_eq!(store.get(&key), Some(false));

        selection.runtime_version = Some("b2".to_string());
        assert_eq!(store.get(&check_key("model-a", &selection)), None);
        assert_eq!(store.get(&check_key("model-b", &selection)), None);
        let _ = fs::remove_dir_all(dir);
    }
}
