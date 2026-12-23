//! Shared verified, resumable HTTP download primitives.

use std::{
    fs,
    io::{self, Read},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use reqwest::{header, Client, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};

pub(crate) const PROGRESS_EVENT_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub(crate) struct DownloadFailure {
    pub(crate) message: String,
    pub(crate) retryable: bool,
}

impl DownloadFailure {
    pub(crate) fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    pub(crate) fn retry(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn is_sha256_hex(value: &str) -> bool {
    let normalized = value.trim();
    normalized.len() == 64
        && normalized.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !normalized.bytes().all(|byte| byte == b'0')
}

pub(crate) fn normalize_sha256(value: &str) -> AppResult<String> {
    let normalized = value.trim().to_ascii_lowercase();
    if !is_sha256_hex(&normalized) {
        return Err(AppError::Validation(
            "SHA-256 must be a pinned 64-character hex string".to_string(),
        ));
    }
    Ok(normalized)
}

pub(crate) fn hash_file_sync(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

pub(crate) async fn hash_file_state_async(path: &Path) -> io::Result<(Sha256, u64)> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut total = 0_u64;
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok((hasher, total));
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
}

pub(crate) async fn hash_file_hex_async(path: &Path) -> io::Result<(String, u64)> {
    let (hasher, total) = hash_file_state_async(path).await?;
    Ok((hex(&hasher.finalize()), total))
}

/// Atomically replaces `destination` with `source` (same volume).
pub(crate) fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(_) if destination.exists() => {
            // Windows refuses to rename over an existing file; move the old
            // file aside first so a rename failure restores the prior state.
            let backup = destination.with_file_name(format!(
                ".{}.bak-{}",
                destination
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file"),
                Uuid::new_v4()
            ));
            fs::rename(destination, &backup)?;
            if let Err(error) = fs::rename(source, destination) {
                let _ = fs::rename(&backup, destination);
                return Err(error);
            }
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn classify_request_error(error: reqwest::Error) -> DownloadFailure {
    // A connection that drops mid-transfer surfaces as a body or decode error;
    // both are resumable unless a redirect policy rejected it.
    let retryable = !error.is_redirect()
        && (error.is_timeout()
            || error.is_connect()
            || error.is_body()
            || error.is_decode()
            || error.is_request());
    let message = if error.is_connect() {
        "could not connect".to_string()
    } else if error.is_timeout() {
        "the connection timed out".to_string()
    } else {
        error.to_string()
    };
    DownloadFailure { message, retryable }
}

pub(crate) fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

pub(crate) fn valid_content_range(
    headers: &header::HeaderMap,
    offset: u64,
    expected_size: u64,
) -> bool {
    let Some(value) = headers
        .get(header::CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(rest) = value.strip_prefix("bytes ") else {
        return false;
    };
    let Some((range, total)) = rest.split_once('/') else {
        return false;
    };
    let Some((start, _end)) = range.split_once('-') else {
        return false;
    };
    start.trim().parse::<u64>().ok() == Some(offset)
        && (total.trim() == "*" || total.trim().parse::<u64>().ok() == Some(expected_size))
}

pub(crate) async fn cancellable_sleep(
    cancel: &AtomicBool,
    delay: Duration,
) -> Result<(), DownloadFailure> {
    let deadline = Instant::now() + delay;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Acquire) {
            return Err(DownloadFailure::fatal("cancelled"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

pub(crate) struct ResumableDownloadSpec<'a> {
    pub(crate) client: &'a Client,
    pub(crate) url: &'a Url,
    pub(crate) part: &'a Path,
    pub(crate) expected_size: u64,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) early_eof_message: Option<String>,
}

/// Executes a single resumable HTTP Range download attempt into `part` and
/// returns the lowercase SHA-256 hex digest once all `expected_size` bytes
/// have been flushed and synced to disk.
pub(crate) async fn download_part_attempt<F>(
    spec: ResumableDownloadSpec<'_>,
    mut on_progress: F,
) -> Result<String, DownloadFailure>
where
    F: FnMut(u64, bool),
{
    let expected_size = spec.expected_size;
    let mut offset = tokio::fs::metadata(spec.part)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if offset > expected_size {
        let _ = tokio::fs::remove_file(spec.part).await;
        offset = 0;
    }
    if offset == expected_size {
        let (hasher, _) = hash_file_state_async(spec.part)
            .await
            .map_err(|error| DownloadFailure::retry(error.to_string()))?;
        return Ok(hex(&hasher.finalize()));
    }

    let mut request = spec.client.get(spec.url.clone());
    if offset > 0 {
        request = request.header(header::RANGE, format!("bytes={offset}-"));
    }
    let mut response = request.send().await.map_err(classify_request_error)?;
    let status = response.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let _ = tokio::fs::remove_file(spec.part).await;
        return Err(DownloadFailure::retry("server rejected the resume range"));
    }
    if !status.is_success() {
        let message = format!("server returned HTTP {}", status.as_u16());
        return Err(if is_retryable_status(status) {
            DownloadFailure::retry(message)
        } else {
            DownloadFailure::fatal(message)
        });
    }
    let resumed = offset > 0 && status == StatusCode::PARTIAL_CONTENT;
    if resumed && !valid_content_range(response.headers(), offset, expected_size) {
        let _ = tokio::fs::remove_file(spec.part).await;
        return Err(DownloadFailure::retry(
            "server returned an invalid Content-Range",
        ));
    }
    if !resumed {
        offset = 0;
    }
    if let Some(length) = response.content_length() {
        if length != expected_size - offset {
            return Err(DownloadFailure::fatal(format!(
                "server reported {length} bytes but {} were expected",
                expected_size - offset
            )));
        }
    }

    let mut hasher = Sha256::new();
    if resumed {
        hasher = hash_file_state_async(spec.part)
            .await
            .map_err(|error| DownloadFailure::retry(error.to_string()))?
            .0;
    }

    let mut options = tokio::fs::OpenOptions::new();
    options.create(true).write(true);
    if resumed {
        options.append(true);
    } else {
        options.truncate(true);
    }
    let mut file = options
        .open(spec.part)
        .await
        .map_err(|error| DownloadFailure::fatal(error.to_string()))?;

    let mut received = offset;
    if resumed {
        on_progress(offset, true);
    }
    let mut last_emit = Instant::now() - PROGRESS_EVENT_INTERVAL;
    while let Some(chunk) = response.chunk().await.map_err(classify_request_error)? {
        if spec.cancel.load(Ordering::Acquire) {
            let _ = file.flush().await;
            return Err(DownloadFailure::fatal("cancelled"));
        }
        received = received.saturating_add(chunk.len() as u64);
        if received > expected_size {
            drop(file);
            let _ = tokio::fs::remove_file(spec.part).await;
            return Err(DownloadFailure::fatal("download was larger than expected"));
        }
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|error| DownloadFailure::fatal(error.to_string()))?;
        if last_emit.elapsed() >= PROGRESS_EVENT_INTERVAL || received == expected_size {
            last_emit = Instant::now();
            on_progress(received, false);
        }
    }
    file.flush()
        .await
        .map_err(|error| DownloadFailure::retry(error.to_string()))?;
    file.sync_all()
        .await
        .map_err(|error| DownloadFailure::retry(error.to_string()))?;
    if received != expected_size {
        return Err(DownloadFailure::retry(
            spec.early_eof_message
                .unwrap_or_else(|| "the connection closed early".to_string()),
        ));
    }
    Ok(hex(&hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_sha256_hex() {
        let upper = "A".repeat(64);
        assert!(is_sha256_hex(&upper));
        assert_eq!(normalize_sha256(&upper).unwrap(), "a".repeat(64));
        assert!(!is_sha256_hex(&"0".repeat(64)));
        assert!(normalize_sha256(&"0".repeat(64)).is_err());
        assert!(normalize_sha256("short").is_err());
        assert_eq!(hex(&[0x0a, 0xff, 0x00]), "0aff00");
    }

    #[test]
    fn validates_content_range_headers() {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_static("bytes 100-199/200"),
        );
        assert!(valid_content_range(&headers, 100, 200));
        assert!(!valid_content_range(&headers, 50, 200));
        assert!(!valid_content_range(&headers, 100, 300));

        headers.insert(
            header::CONTENT_RANGE,
            header::HeaderValue::from_static("bytes 100-199/*"),
        );
        assert!(valid_content_range(&headers, 100, 200));
    }

    #[test]
    fn classifies_retryable_http_statuses() {
        assert!(is_retryable_status(StatusCode::REQUEST_TIMEOUT));
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::BAD_GATEWAY));
        assert!(!is_retryable_status(StatusCode::NOT_FOUND));
        assert!(!is_retryable_status(StatusCode::FORBIDDEN));
    }

    #[test]
    fn atomic_replace_file_swaps_existing_destination() {
        let dir =
            std::env::temp_dir().join(format!("glee-download-replace-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("new.part");
        let dest = dir.join("target.bin");
        fs::write(&dest, b"old-bytes").unwrap();
        fs::write(&source, b"new-bytes").unwrap();

        replace_file(&source, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new-bytes");
        assert!(!source.exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellable_sleep_exits_early_when_cancelled() {
        let flag = AtomicBool::new(true);
        let result = tauri::async_runtime::block_on(cancellable_sleep(
            &flag,
            Duration::from_secs(10),
        ));
        assert!(result.is_err());
    }
}
