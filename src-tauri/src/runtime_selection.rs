//! Chooses which installed llama.cpp runtime to launch and how much of the
//! model to offload to a GPU.
//!
//! - Apple Silicon: the Metal build, fully offloaded.
//! - Windows: the Vulkan build on a dedicated GPU with enough memory, found by
//!   asking that build to list its devices; otherwise the CPU build.
//! - Everything else: the CPU build.
//!
//! A GPU launch that fails is retried on the CPU runtime by the caller.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use crate::{
    errors::{AppError, AppResult},
    resources::{InstalledRuntime, Resources},
    types::{RuntimePerformanceMode, RuntimeSelectionInfo},
};

/// Context window for the chat model. The frontend packs prompts to the same budget.
pub const CHAT_CONTEXT_SIZE: u32 = 8192;
/// Prompt-cache budget that lets llama-server keep recent conversations warm.
const PROMPT_CACHE_RAM_MIB: u32 = 512;
const DEVICE_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const MIN_AUTO_GPU_MEMORY_MIB: u64 = 3 * 1024;
const MIN_EXPLICIT_GPU_MEMORY_MIB: u64 = 1536;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBackend {
    Cpu,
    Cuda,
    Vulkan,
    Metal,
}

impl RuntimeBackend {
    pub fn is_gpu(self) -> bool {
        !matches!(self, RuntimeBackend::Cpu)
    }

    fn priority(self) -> i32 {
        match self {
            RuntimeBackend::Cuda => 40,
            RuntimeBackend::Metal => 35,
            RuntimeBackend::Vulkan => 30,
            RuntimeBackend::Cpu => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedGpuDevice {
    pub id: Option<String>,
    pub name: String,
    pub vendor: Option<String>,
    pub driver_version: Option<String>,
    pub total_vram_mb: Option<u64>,
    pub free_vram_mb: Option<u64>,
    #[serde(default)]
    pub supported_backends: Vec<RuntimeBackend>,
}

#[derive(Debug, Clone)]
pub struct RuntimeLaunchPlan {
    pub binary_path: PathBuf,
    pub backend: RuntimeBackend,
    /// `--device` / `-ngl` arguments for this plan.
    pub offload_args: Vec<String>,
    pub selection: RuntimeSelectionInfo,
}

/// Host CPU and memory profile used to tune `llama-server` threads and KV precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostHardwareProfile {
    pub physical_cores: usize,
    pub logical_cores: usize,
    pub total_memory_mib: u64,
    pub available_memory_mib: u64,
}

/// Inspects host CPU core counts and physical/available memory.
pub fn detect_host_hardware() -> HostHardwareProfile {
    let mut system = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
    );
    system.refresh_memory();
    let logical_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let physical_cores = system.physical_core_count().unwrap_or_else(|| {
        if logical_cores >= 2 {
            logical_cores / 2
        } else {
            1
        }
    });
    HostHardwareProfile {
        physical_cores,
        logical_cores,
        total_memory_mib: system.total_memory() / (1024 * 1024),
        available_memory_mib: system.available_memory() / (1024 * 1024),
    }
}

/// Picks `(decode_threads, batch_threads)`: physical cores avoid SMT contention
/// on bandwidth-bound token decode, while logical threads speed up prefill.
pub fn optimal_cpu_threads(hw: HostHardwareProfile) -> (usize, usize) {
    let fallback_physical = if hw.logical_cores >= 2 {
        hw.logical_cores / 2
    } else {
        1
    };
    let decode_threads = hw.physical_cores.max(fallback_physical).clamp(1, 16);
    let batch_threads = hw
        .logical_cores
        .max(decode_threads)
        .clamp(decode_threads, 16);
    (decode_threads, batch_threads)
}

/// Picks `(cache_type_k, cache_type_v)`. On CPU hosts with <= 12 GiB total RAM
/// or <= 4 GiB available RAM, uses K8V4 (`q8_0` K + `q4_0` V) to keep working
/// set out of OS swap while preserving attention fidelity.
pub fn select_kv_cache_types(
    hw: HostHardwareProfile,
    backend: RuntimeBackend,
) -> (&'static str, &'static str) {
    if !backend.is_gpu()
        && (hw.total_memory_mib <= 12 * 1024 || hw.available_memory_mib <= 4 * 1024)
    {
        ("q8_0", "q4_0")
    } else {
        ("q8_0", "q8_0")
    }
}

pub fn runtime_kv_label(cache_type_k: &str, cache_type_v: &str) -> String {
    if cache_type_k == "q8_0" && cache_type_v == "q4_0" {
        "k8v4".to_string()
    } else if cache_type_k == cache_type_v {
        cache_type_k.to_string()
    } else {
        format!("{cache_type_k}/{cache_type_v}")
    }
}

/// Zero-overhead n-gram copy speculation flags supported by `llama-server`.
#[allow(dead_code)]
pub fn ngram_spec_args() -> Vec<String> {
    [
        "--spec-type",
        "ngram-simple",
        "--spec-ngram-simple-size-n",
        "4",
        "--spec-ngram-simple-size-m",
        "6",
        "--spec-ngram-simple-min-hits",
        "1",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn has_explicit_flag(explicit_args: &[String], flags: &[&str]) -> bool {
    explicit_args.iter().any(|arg| {
        let trimmed = arg.trim();
        let name = trimmed
            .split_once('=')
            .map_or(trimmed, |(flag, _)| flag)
            .to_ascii_lowercase();
        flags.contains(&name.as_str())
    })
}

/// Builds host-tuned `llama-server` arguments from `chat_server_args`,
/// preserving any explicit user overrides for KV types or thread counts.
pub fn chat_server_args_for_host(
    warmup_enabled: bool,
    backend: RuntimeBackend,
    hw: HostHardwareProfile,
    explicit_args: &[String],
) -> Vec<String> {
    let mut args = chat_server_args(warmup_enabled);
    let (kv_k, kv_v) = select_kv_cache_types(hw, backend);
    let override_k = has_explicit_flag(explicit_args, &["-ctk", "--cache-type-k"]);
    let override_v = has_explicit_flag(explicit_args, &["-ctv", "--cache-type-v"]);
    let override_t = has_explicit_flag(explicit_args, &["-t", "--threads"]);
    let override_tb = has_explicit_flag(explicit_args, &["-tb", "--threads-batch"]);

    let mut idx = 0;
    while idx + 1 < args.len() {
        if args[idx] == "--cache-type-k" && !override_k {
            args[idx + 1] = kv_k.to_string();
        } else if args[idx] == "--cache-type-v" && !override_v {
            args[idx + 1] = kv_v.to_string();
        }
        idx += 1;
    }

    if !backend.is_gpu() {
        let (decode_threads, batch_threads) = optimal_cpu_threads(hw);
        if !override_t {
            args.push("-t".to_string());
            args.push(decode_threads.to_string());
        }
        if !override_tb {
            args.push("-tb".to_string());
            args.push(batch_threads.to_string());
        }
    }
    args
}

/// Arguments every chat launch uses. Sampling defaults follow Google's
/// recommended non-thinking profile for Gemma 4 E2B, paired with Flash
/// Attention and an 8-bit KV cache; requests may override temperature, top-p,
/// max tokens, and repeat penalty per preset.
pub fn chat_server_args(warmup_enabled: bool) -> Vec<String> {
    let mut args = [
        "--ctx-size",
        &CHAT_CONTEXT_SIZE.to_string(),
        "--parallel",
        "1",
        "--jinja",
        // Gemma 4 supports thinking mode; character replies should start immediately.
        "--reasoning",
        "off",
        "--flash-attn",
        "on",
        "--cache-type-k",
        "q8_0",
        "--cache-type-v",
        "q8_0",
        "--temp",
        "1.0",
        "--top-p",
        "0.95",
        "--top-k",
        "64",
        "--min-p",
        "0",
        "--repeat-penalty",
        "1.0",
        "--cache-ram",
        &PROMPT_CACHE_RAM_MIB.to_string(),
    ]
    .iter()
    .map(|value| value.to_string())
    .collect::<Vec<_>>();
    if !warmup_enabled {
        args.push("--no-warmup".to_string());
    }
    args
}

/// Picks the runtime and offload settings for a chat launch.
pub async fn plan_chat_launch(
    resources: &Resources,
    mode: RuntimePerformanceMode,
    manual_gpu_layers: i64,
) -> AppResult<RuntimeLaunchPlan> {
    let installed = resources.installed_runtimes();
    let base = base_runtime(&installed)?;
    if mode == RuntimePerformanceMode::Cpu {
        return Ok(cpu_plan(base, mode, None, None));
    }

    let mut detected = Vec::new();
    let mut not_used_reason = None;
    let mut candidates = installed
        .iter()
        .filter(|runtime| runtime.asset.backend.is_gpu())
        .collect::<Vec<_>>();
    candidates.sort_by_key(|runtime| -runtime.asset.backend.priority());
    for runtime in candidates {
        match runtime.asset.backend {
            RuntimeBackend::Metal => {
                let device = DetectedGpuDevice {
                    id: Some("MTL0".to_string()),
                    name: "Apple GPU".to_string(),
                    vendor: Some("Apple".to_string()),
                    driver_version: None,
                    total_vram_mb: None,
                    free_vram_mb: None,
                    supported_backends: vec![RuntimeBackend::Metal],
                };
                return Ok(gpu_plan(
                    runtime,
                    mode,
                    None,
                    vec![device],
                    manual_gpu_layers,
                ));
            }
            RuntimeBackend::Vulkan | RuntimeBackend::Cuda => {
                let devices = probe_devices(&runtime.entrypoint).await;
                detected.extend(devices.iter().cloned());
                match choose_device(&devices, mode) {
                    Ok(device) => {
                        return Ok(gpu_plan(
                            runtime,
                            mode,
                            Some(device.clone()),
                            devices,
                            manual_gpu_layers,
                        ))
                    }
                    Err(reason) => not_used_reason = Some(reason),
                }
            }
            RuntimeBackend::Cpu => {}
        }
    }

    let reason = match (mode, not_used_reason) {
        (RuntimePerformanceMode::Gpu, Some(reason)) => Some(format!(
            "GPU acceleration was requested but is not available: {reason}"
        )),
        (RuntimePerformanceMode::Gpu, None) => Some(
            "GPU acceleration was requested but this computer has no supported GPU runtime."
                .to_string(),
        ),
        (_, reason) => reason,
    };
    let mut plan = cpu_plan(base, mode, None, reason);
    plan.selection.detected_gpus = detected;
    Ok(plan)
}

/// CPU plan used after a GPU launch fails.
pub fn cpu_fallback_plan(
    resources: &Resources,
    attempted: &RuntimeSelectionInfo,
    reason: String,
) -> AppResult<RuntimeLaunchPlan> {
    let installed = resources.installed_runtimes();
    let base = base_runtime(&installed)?;
    let mut plan = cpu_plan(
        base,
        attempted.performance_mode,
        Some(attempted.backend),
        Some(reason),
    );
    plan.selection.detected_gpus = attempted.detected_gpus.clone();
    Ok(plan)
}

/// The always-available runtime for this platform (CPU, or Metal on Apple Silicon).
pub fn base_runtime(installed: &[InstalledRuntime]) -> AppResult<&InstalledRuntime> {
    installed
        .iter()
        .filter(|runtime| !runtime.asset.optional)
        .min_by_key(|runtime| runtime.asset.backend.priority())
        .ok_or_else(|| {
            AppError::Runtime(
                "Glee's AI engine isn't installed yet. Restart Glee to finish setting it up."
                    .to_string(),
            )
        })
}

/// Offload arguments that keep a launch entirely on the CPU.
pub fn cpu_offload_args(backend: RuntimeBackend) -> Vec<String> {
    let mut args = vec!["-ngl".to_string(), "0".to_string()];
    if backend.is_gpu() {
        args.extend(["--device".to_string(), "none".to_string()]);
    }
    args
}

fn cpu_plan(
    runtime: &InstalledRuntime,
    mode: RuntimePerformanceMode,
    attempted_backend: Option<RuntimeBackend>,
    fallback_reason: Option<String>,
) -> RuntimeLaunchPlan {
    RuntimeLaunchPlan {
        binary_path: runtime.entrypoint.clone(),
        backend: RuntimeBackend::Cpu,
        offload_args: cpu_offload_args(runtime.asset.backend),
        selection: RuntimeSelectionInfo {
            performance_mode: mode,
            backend: RuntimeBackend::Cpu,
            attempted_backend,
            binary_path: runtime.entrypoint.to_string_lossy().to_string(),
            variant_id: Some(runtime.asset.id.clone()),
            runtime_version: Some(runtime.asset.version.clone()),
            requested_gpu_layers: 0,
            actual_gpu_layers: None,
            fallback_reason,
            detected_gpus: Vec::new(),
            backend_log_summary: None,
            kv_cache_type: None,
            cpu_threads: None,
        },
    }
}

fn gpu_plan(
    runtime: &InstalledRuntime,
    mode: RuntimePerformanceMode,
    device: Option<DetectedGpuDevice>,
    detected_gpus: Vec<DetectedGpuDevice>,
    manual_gpu_layers: i64,
) -> RuntimeLaunchPlan {
    let mut offload_args = Vec::new();
    if let Some(id) = device.as_ref().and_then(|device| device.id.clone()) {
        if runtime.asset.backend != RuntimeBackend::Metal {
            offload_args.extend(["--device".to_string(), id]);
        }
    }
    // Without an explicit layer count llama.cpp offloads as many layers as fit.
    let requested_gpu_layers = if manual_gpu_layers > 0 {
        offload_args.extend(["-ngl".to_string(), manual_gpu_layers.to_string()]);
        manual_gpu_layers
    } else {
        -1
    };
    RuntimeLaunchPlan {
        binary_path: runtime.entrypoint.clone(),
        backend: runtime.asset.backend,
        offload_args,
        selection: RuntimeSelectionInfo {
            performance_mode: mode,
            backend: runtime.asset.backend,
            attempted_backend: None,
            binary_path: runtime.entrypoint.to_string_lossy().to_string(),
            variant_id: Some(runtime.asset.id.clone()),
            runtime_version: Some(runtime.asset.version.clone()),
            requested_gpu_layers,
            actual_gpu_layers: None,
            fallback_reason: None,
            detected_gpus,
            backend_log_summary: None,
            kv_cache_type: None,
            cpu_threads: None,
        },
    }
}

/// Chooses the GPU to use, or explains why none qualifies.
pub fn choose_device(
    devices: &[DetectedGpuDevice],
    mode: RuntimePerformanceMode,
) -> Result<&DetectedGpuDevice, String> {
    if devices.is_empty() {
        return Err("no compatible GPU was found".to_string());
    }
    let minimum = if mode == RuntimePerformanceMode::Gpu {
        MIN_EXPLICIT_GPU_MEMORY_MIB
    } else {
        MIN_AUTO_GPU_MEMORY_MIB
    };
    let eligible = devices
        .iter()
        .filter(|device| {
            let class = classify_gpu(&device.name);
            let class_ok = match mode {
                RuntimePerformanceMode::Gpu => class != GpuClass::Software,
                _ => {
                    class == GpuClass::Dedicated
                        || is_auto_capable_integrated_gpu(&device.name)
                }
            };
            class_ok && device.total_vram_mb.unwrap_or(0) >= minimum
        })
        .max_by_key(|device| {
            (
                classify_gpu(&device.name) == GpuClass::Dedicated,
                device.free_vram_mb.unwrap_or(0),
                device.total_vram_mb.unwrap_or(0),
            )
        });
    eligible.ok_or_else(|| {
        let names = devices
            .iter()
            .map(|device| device.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if mode == RuntimePerformanceMode::Gpu {
            format!("{names} does not have at least {minimum} MiB of memory")
        } else {
            format!(
                "{names} is an unsupported integrated GPU or has less than {} GB of memory, so Glee uses the CPU (choose GPU in Settings to override)",
                minimum / 1024
            )
        }
    })
}

/// Returns `true` for modern high-bandwidth integrated GPUs (AMD RDNA3/3.5+ and
/// Intel Core Ultra Arc iGPUs) that benefit from Vulkan offload in Auto mode.
pub fn is_auto_capable_integrated_gpu(description: &str) -> bool {
    if classify_gpu(description) != GpuClass::Integrated {
        return false;
    }
    let lower = description.to_ascii_lowercase();
    if [
        "radeon 780m",
        "radeon 880m",
        "radeon 890m",
        "radeon 8040s",
        "radeon 8050s",
        "radeon 8060s",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    lower.contains("intel") && lower.contains("arc")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuClass {
    Dedicated,
    Integrated,
    Software,
}

/// Classifies a GPU from its driver description. Integrated GPUs report
/// shared system memory, so the name is the most reliable signal available
/// before a model is loaded.
pub fn classify_gpu(description: &str) -> GpuClass {
    let lower = description.to_ascii_lowercase();
    if [
        "llvmpipe",
        "swiftshader",
        "microsoft basic",
        "software",
        "lavapipe",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return GpuClass::Software;
    }
    if ["nvidia", "geforce", "quadro", "tesla", "rtx "]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return GpuClass::Dedicated;
    }
    if lower.contains("radeon") || lower.contains("amd") {
        let dedicated = lower.contains(" rx ")
            || lower.contains("rx ")
            || lower.contains("radeon pro")
            || lower.contains("firepro")
            || lower.contains("instinct");
        return if dedicated {
            GpuClass::Dedicated
        } else {
            GpuClass::Integrated
        };
    }
    if lower.contains("intel") {
        // Intel Arc A/B-series cards are dedicated; "Arc(TM) Graphics" alone is
        // the integrated GPU in Core Ultra processors.
        let compact = lower.replace("(tm)", "").replace("(r)", "");
        let dedicated = compact
            .split("arc")
            .nth(1)
            .map(|rest| {
                let mut chars = rest.trim_start().chars();
                matches!(chars.next(), Some('a' | 'b'))
                    && chars.next().is_some_and(|c| c.is_ascii_digit())
            })
            .unwrap_or(false);
        return if dedicated {
            GpuClass::Dedicated
        } else {
            GpuClass::Integrated
        };
    }
    if lower.contains("apple") {
        return GpuClass::Integrated;
    }
    GpuClass::Dedicated
}

static PROBE_CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<DetectedGpuDevice>>>> = OnceLock::new();

/// Runs `llama-server --list-devices` once per binary per session. A driver
/// that hangs or crashes during enumeration simply yields no devices, which
/// keeps Glee on the CPU.
pub async fn probe_devices(binary: &Path) -> Vec<DetectedGpuDevice> {
    let cache = PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(devices) = cache
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(binary)
    {
        return devices.clone();
    }
    let mut command = tokio::process::Command::new(binary);
    command
        .arg("--list-devices")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(dir) = binary.parent() {
        command.current_dir(dir);
    }
    #[cfg(target_os = "windows")]
    command.creation_flags(CREATE_NO_WINDOW);
    let (devices, should_cache) =
        match tokio::time::timeout(DEVICE_PROBE_TIMEOUT, command.output()).await {
            Ok(Ok(output)) if output.status.success() => (
                parse_device_list(&String::from_utf8_lossy(&output.stdout)),
                true,
            ),
            Ok(Ok(output)) => {
                eprintln!(
                    "GPU probe {} exited with status {}",
                    binary.display(),
                    output.status
                );
                (Vec::new(), false)
            }
            Ok(Err(error)) => {
                eprintln!("GPU probe could not start {}: {error}", binary.display());
                (Vec::new(), false)
            }
            Err(_) => {
                eprintln!("GPU probe timed out for {}", binary.display());
                (Vec::new(), false)
            }
        };
    if should_cache {
        cache
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(binary.to_path_buf(), devices.clone());
    }
    devices
}

/// Parses `llama-server --list-devices`, whose lines look like
/// `  Vulkan0: NVIDIA GeForce RTX 3060 (12288 MiB, 11872 MiB free)`.
pub fn parse_device_list(text: &str) -> Vec<DetectedGpuDevice> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (id, rest) = line.split_once(": ")?;
            if id.is_empty() || id.contains(' ') {
                return None;
            }
            let open = rest.rfind(" (")?;
            let name = rest[..open].trim().to_string();
            let memory = rest[open + 2..].strip_suffix(')')?;
            let (total, free) = memory.split_once(", ")?;
            let total = total.strip_suffix(" MiB")?.trim().parse::<u64>().ok()?;
            let free = free.strip_suffix(" MiB free")?.trim().parse::<u64>().ok()?;
            let backend = if id.starts_with("Vulkan") {
                RuntimeBackend::Vulkan
            } else if id.starts_with("CUDA") {
                RuntimeBackend::Cuda
            } else if id.starts_with("MTL") || id.starts_with("Metal") {
                RuntimeBackend::Metal
            } else {
                return None;
            };
            Some(DetectedGpuDevice {
                id: Some(id.to_string()),
                vendor: gpu_vendor(&name),
                name,
                driver_version: None,
                total_vram_mb: Some(total),
                free_vram_mb: Some(free),
                supported_backends: vec![backend],
            })
        })
        .collect()
}

fn gpu_vendor(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if ["nvidia", "geforce", "quadro", "tesla"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        Some("NVIDIA".to_string())
    } else if lower.contains("radeon") || lower.contains("amd") {
        Some("AMD".to_string())
    } else if lower.contains("intel") {
        Some("Intel".to_string())
    } else if lower.contains("apple") {
        Some("Apple".to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLayerOffload {
    pub offloaded: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogSummary {
    pub loaded_backends: Vec<RuntimeBackend>,
    pub primary_backend: Option<RuntimeBackend>,
    pub layer_offload: Option<RuntimeLayerOffload>,
    pub gpu_error: Option<String>,
}

pub fn annotate_selection_from_log(selection: &mut RuntimeSelectionInfo, log_path: &Path) {
    let Ok(log_text) = fs::read_to_string(log_path) else {
        return;
    };
    let summary = parse_runtime_log_summary(&log_text);
    selection.actual_gpu_layers = summary
        .layer_offload
        .as_ref()
        .map(|offload| i64::from(offload.offloaded));
    let mut parts = Vec::new();
    if !summary.loaded_backends.is_empty() {
        parts.push(format!(
            "loaded backends: {}",
            summary
                .loaded_backends
                .iter()
                .map(|backend| format!("{backend:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if let Some(offload) = &summary.layer_offload {
        parts.push(format!(
            "offloaded {}/{} layers",
            offload.offloaded, offload.total
        ));
    }
    if let Some(error) = &summary.gpu_error {
        parts.push(format!("gpu warning: {error}"));
    }
    selection.backend_log_summary = (!parts.is_empty()).then(|| parts.join("; "));
    if selection.backend.is_gpu() && selection.actual_gpu_layers == Some(0) {
        selection.fallback_reason.get_or_insert_with(|| {
            "GPU runtime started, but llama.cpp reported zero GPU-offloaded layers.".to_string()
        });
    }
}

pub fn parse_runtime_log_summary(log_text: &str) -> RuntimeLogSummary {
    let mut loaded_backends = Vec::new();
    let mut seen_backends = HashSet::new();
    let mut layer_offload = None;
    let mut gpu_error = None;

    for line in log_text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        for backend in backends_in_log_line(&lower) {
            if seen_backends.insert(backend) {
                loaded_backends.push(backend);
            }
        }
        if lower.contains("offloaded") && lower.contains("layers") {
            if let Some((offloaded, total)) = first_ascii_fraction(&lower) {
                layer_offload = Some(RuntimeLayerOffload { offloaded, total });
            }
        }
        if gpu_error.is_none() && looks_like_gpu_error(&lower) {
            gpu_error = Some(trimmed.to_string());
        }
    }

    let primary_backend = if layer_offload
        .as_ref()
        .is_some_and(|offload| offload.offloaded > 0)
    {
        loaded_backends
            .iter()
            .copied()
            .filter(|backend| backend.is_gpu())
            .max_by_key(|backend| backend.priority())
    } else if loaded_backends.contains(&RuntimeBackend::Cpu) {
        Some(RuntimeBackend::Cpu)
    } else {
        loaded_backends
            .iter()
            .copied()
            .max_by_key(|backend| backend.priority())
    };
    RuntimeLogSummary {
        loaded_backends,
        primary_backend,
        layer_offload,
        gpu_error,
    }
}

fn backends_in_log_line(lower: &str) -> Vec<RuntimeBackend> {
    let mut backends = Vec::new();
    let mentions = |name: &str| {
        lower.contains(&format!("ggml_{name}"))
            || lower.contains(&format!("ggml-{name}"))
            || lower.contains(&format!("{name} backend"))
            || (lower.contains("load_backend") && lower.contains(name))
    };
    if mentions("cuda") {
        backends.push(RuntimeBackend::Cuda);
    }
    if mentions("vulkan") {
        backends.push(RuntimeBackend::Vulkan);
    }
    if mentions("metal") {
        backends.push(RuntimeBackend::Metal);
    }
    if mentions("cpu") {
        backends.push(RuntimeBackend::Cpu);
    }
    backends
}

fn looks_like_gpu_error(lower: &str) -> bool {
    let mentions_gpu_backend = lower.contains("cuda")
        || lower.contains("vulkan")
        || lower.contains("metal")
        || lower.contains("gpu");
    mentions_gpu_backend
        && (lower.contains("out of memory")
            || lower.contains("no device")
            || lower.contains("failed")
            || lower.contains("could not load")
            || lower.contains("dll")
            || lower.contains("driver"))
}

fn first_ascii_fraction(value: &str) -> Option<(u32, u32)> {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let numerator_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'/' {
            continue;
        }
        let denominator_start = index + 1;
        index = denominator_start;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if denominator_start == index {
            continue;
        }
        let numerator = value[numerator_start..denominator_start - 1]
            .parse::<u32>()
            .ok()?;
        let denominator = value[denominator_start..index].parse::<u32>().ok()?;
        return Some((numerator, denominator));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, total: u64, free: u64) -> DetectedGpuDevice {
        DetectedGpuDevice {
            id: Some("Vulkan0".to_string()),
            name: name.to_string(),
            vendor: gpu_vendor(name),
            driver_version: None,
            total_vram_mb: Some(total),
            free_vram_mb: Some(free),
            supported_backends: vec![RuntimeBackend::Vulkan],
        }
    }

    #[test]
    fn parses_llama_server_device_list() {
        let text = "Available devices:\n  Vulkan0: NVIDIA GeForce RTX 3060 (12288 MiB, 11872 MiB free)\n  Vulkan1: Intel(R) UHD Graphics 770 (16049 MiB, 16049 MiB free)\n";
        let devices = parse_device_list(text);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id.as_deref(), Some("Vulkan0"));
        assert_eq!(devices[0].name, "NVIDIA GeForce RTX 3060");
        assert_eq!(devices[0].total_vram_mb, Some(12288));
        assert_eq!(devices[0].free_vram_mb, Some(11872));
        assert_eq!(devices[1].vendor.as_deref(), Some("Intel"));
        assert!(parse_device_list("Available devices:\n  (none)\n").is_empty());
    }

    #[test]
    fn classifies_dedicated_integrated_and_software_gpus() {
        for name in [
            "NVIDIA GeForce RTX 4070",
            "AMD Radeon RX 7800 XT",
            "Intel(R) Arc(TM) A770 Graphics",
            "Intel(R) Arc(TM) B580 Graphics",
            "Quadro P2000",
        ] {
            assert_eq!(classify_gpu(name), GpuClass::Dedicated, "{name}");
        }
        for name in [
            "Intel(R) UHD Graphics 620",
            "Intel(R) Iris(R) Xe Graphics",
            "Intel(R) Arc(TM) Graphics",
            "AMD Radeon(TM) Graphics",
            "AMD Radeon 780M Graphics",
        ] {
            assert_eq!(classify_gpu(name), GpuClass::Integrated, "{name}");
        }
        assert_eq!(
            classify_gpu("llvmpipe (LLVM 17.0.6, 256 bits)"),
            GpuClass::Software
        );
    }

    #[test]
    fn auto_mode_uses_dedicated_or_capable_integrated_gpus_with_enough_memory() {
        let legacy_integrated = device("Intel(R) Iris(R) Xe Graphics", 8192, 8192);
        let generic_radeon = device("AMD Radeon(TM) Graphics", 8192, 8192);
        let capable_amd_igpu = device("AMD Radeon 780M Graphics", 8192, 8192);
        let capable_intel_igpu = device("Intel(R) Arc(TM) 140V GPU", 8192, 8192);
        let tiny_igpu = device("AMD Radeon 890M Graphics", 2048, 1900);
        let small = device("NVIDIA GeForce GT 1030", 2048, 1900);
        let good = device("NVIDIA GeForce RTX 3060", 12288, 11000);
        let smaller_dedicated = device("NVIDIA GeForce RTX 3050", 4096, 3800);

        assert!(!is_auto_capable_integrated_gpu(&legacy_integrated.name));
        assert!(!is_auto_capable_integrated_gpu(&generic_radeon.name));
        assert!(is_auto_capable_integrated_gpu(&capable_amd_igpu.name));
        assert!(is_auto_capable_integrated_gpu("AMD Radeon 890M Graphics"));
        assert!(is_auto_capable_integrated_gpu("Intel(R) Arc(TM) Graphics"));
        assert!(is_auto_capable_integrated_gpu(&capable_intel_igpu.name));
        assert!(!is_auto_capable_integrated_gpu("llvmpipe (LLVM 17.0.6, 256 bits)"));

        assert!(choose_device(
            std::slice::from_ref(&legacy_integrated),
            RuntimePerformanceMode::Auto
        )
        .is_err());
        assert!(choose_device(
            std::slice::from_ref(&generic_radeon),
            RuntimePerformanceMode::Auto
        )
        .is_err());
        assert!(choose_device(std::slice::from_ref(&tiny_igpu), RuntimePerformanceMode::Auto).is_err());
        assert!(choose_device(std::slice::from_ref(&small), RuntimePerformanceMode::Auto).is_err());

        assert_eq!(
            choose_device(
                std::slice::from_ref(&capable_amd_igpu),
                RuntimePerformanceMode::Auto
            )
            .unwrap()
            .name,
            capable_amd_igpu.name
        );
        assert_eq!(
            choose_device(
                std::slice::from_ref(&capable_intel_igpu),
                RuntimePerformanceMode::Auto
            )
            .unwrap()
            .name,
            capable_intel_igpu.name
        );
        assert_eq!(
            choose_device(
                &[capable_amd_igpu.clone(), smaller_dedicated.clone()],
                RuntimePerformanceMode::Auto
            )
            .unwrap()
            .name,
            smaller_dedicated.name
        );
        assert_eq!(
            choose_device(
                &[legacy_integrated.clone(), good.clone()],
                RuntimePerformanceMode::Auto
            )
            .unwrap()
            .name,
            good.name
        );
        // An explicit GPU preference accepts legacy integrated GPUs and smaller cards.
        assert!(choose_device(&[legacy_integrated], RuntimePerformanceMode::Gpu).is_ok());
        assert!(choose_device(&[small], RuntimePerformanceMode::Gpu).is_ok());
        assert!(choose_device(&[], RuntimePerformanceMode::Gpu).is_err());
    }

    #[test]
    fn chat_args_pin_context_thinking_and_sampling() {
        let args = chat_server_args(false);
        let joined = args.join(" ");
        assert!(joined.contains("--ctx-size 8192"));
        assert!(joined.contains("--parallel 1"));
        assert!(joined.contains("--reasoning off"));
        assert!(joined.contains("--flash-attn on"));
        assert!(joined.contains("--cache-type-k q8_0"));
        assert!(joined.contains("--cache-type-v q8_0"));
        assert!(joined.contains("--temp 1.0"));
        assert!(joined.contains("--top-p 0.95"));
        assert!(joined.contains("--top-k 64"));
        assert!(!joined.contains("--presence-penalty"));
        assert!(args.contains(&"--no-warmup".to_string()));
        assert!(!chat_server_args(true).contains(&"--no-warmup".to_string()));
    }

    #[test]
    fn cpu_offload_disables_gpu_devices_on_gpu_builds() {
        assert_eq!(cpu_offload_args(RuntimeBackend::Cpu), vec!["-ngl", "0"]);
        assert_eq!(
            cpu_offload_args(RuntimeBackend::Metal),
            vec!["-ngl", "0", "--device", "none"]
        );
    }

    #[test]
    fn log_offload_parser_extracts_backend_and_layer_count() {
        let summary = parse_runtime_log_summary(
            "load_backend: loaded Vulkan backend from ggml-vulkan.dll\nload_tensors: offloaded 33/33 layers to GPU\n",
        );
        assert_eq!(summary.loaded_backends, vec![RuntimeBackend::Vulkan]);
        assert_eq!(
            summary.layer_offload,
            Some(RuntimeLayerOffload {
                offloaded: 33,
                total: 33
            })
        );
        assert_eq!(summary.primary_backend, Some(RuntimeBackend::Vulkan));
    }

    #[test]
    fn host_tuning_picks_physical_decode_threads_and_k8v4_on_low_ram_cpu() {
        let low_ram_laptop = HostHardwareProfile {
            physical_cores: 2,
            logical_cores: 4,
            total_memory_mib: 8 * 1024,
            available_memory_mib: 3 * 1024,
        };
        assert_eq!(optimal_cpu_threads(low_ram_laptop), (2, 4));
        assert_eq!(
            select_kv_cache_types(low_ram_laptop, RuntimeBackend::Cpu),
            ("q8_0", "q4_0")
        );
        assert_eq!(runtime_kv_label("q8_0", "q4_0"), "k8v4");

        let args = chat_server_args_for_host(false, RuntimeBackend::Cpu, low_ram_laptop, &[]);
        let joined = args.join(" ");
        assert!(joined.contains("--cache-type-k q8_0"));
        assert!(joined.contains("--cache-type-v q4_0"));
        assert!(joined.contains("-t 2 -tb 4"));
    }

    #[test]
    fn host_tuning_respects_explicit_overrides_and_keeps_q8_on_high_ram_or_gpu() {
        let high_ram_workstation = HostHardwareProfile {
            physical_cores: 8,
            logical_cores: 16,
            total_memory_mib: 32 * 1024,
            available_memory_mib: 20 * 1024,
        };
        assert_eq!(
            select_kv_cache_types(high_ram_workstation, RuntimeBackend::Cpu),
            ("q8_0", "q8_0")
        );
        assert_eq!(
            select_kv_cache_types(
                HostHardwareProfile {
                    total_memory_mib: 8 * 1024,
                    available_memory_mib: 2 * 1024,
                    ..high_ram_workstation
                },
                RuntimeBackend::Vulkan
            ),
            ("q8_0", "q8_0")
        );

        let low_ram = HostHardwareProfile {
            physical_cores: 4,
            logical_cores: 8,
            total_memory_mib: 8 * 1024,
            available_memory_mib: 3 * 1024,
        };
        let args = chat_server_args_for_host(
            true,
            RuntimeBackend::Cpu,
            low_ram,
            &[
                "--cache-type-v".to_string(),
                "f16".to_string(),
                "--threads=6".to_string(),
            ],
        );
        let joined = args.join(" ");
        assert!(joined.contains("--cache-type-v q8_0"));
        assert!(!joined.contains("-t 4"));
        assert!(joined.contains("-tb 8"));
        assert!(ngram_spec_args().contains(&"ngram-simple".to_string()));
    }
}
