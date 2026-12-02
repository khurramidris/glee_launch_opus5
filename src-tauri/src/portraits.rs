//! Keeps a private copy of every portrait so a character or profile keeps its
//! picture after the original image is moved, renamed, or deleted.

use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

const PORTRAIT_DIR: &str = "portraits";
const MAX_PORTRAIT_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DATA_URL_CHARS: usize = (MAX_PORTRAIT_BYTES as usize * 4 / 3) + 64;
const PORTRAIT_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

pub fn portrait_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(PORTRAIT_DIR)
}

pub(crate) fn is_safe_raster_data_url(source: &str) -> bool {
    if source.len() > MAX_DATA_URL_CHARS {
        return false;
    }
    let lower = source.get(..64).unwrap_or(source).to_ascii_lowercase();
    [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/webp;base64,",
        "data:image/gif;base64,",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

pub(crate) fn has_valid_raster_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xFF\xD8\xFF")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

pub(crate) fn has_valid_local_image_magic(bytes: &[u8]) -> bool {
    has_valid_raster_magic(bytes) || bytes.starts_with(b"BM")
}

/// Returns the path that should be stored for `source`.
///
/// Image files outside the portrait folder are copied into it, named after
/// their content, so the same picture is stored once. Anything else (an empty
/// value, a data URL, a missing or oversized file) is returned unchanged:
/// saving a character must never fail because of its picture.
pub fn persist_portrait(app_data_dir: &Path, source: &str) -> String {
    let source = source.trim();
    if source.is_empty() {
        return String::new();
    }
    if source
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return if is_safe_raster_data_url(source) {
            source.to_string()
        } else {
            String::new()
        };
    }
    let source_path = Path::new(source);
    let dir = portrait_dir(app_data_dir);
    if let (Ok(canonical_dir), Ok(canonical_source)) =
        (dir.canonicalize(), source_path.canonicalize())
    {
        if canonical_source.starts_with(&canonical_dir) {
            return canonical_source.to_string_lossy().to_string();
        }
    }
    match copy_into(&dir, source_path) {
        Ok(Some(stored)) => stored.to_string_lossy().to_string(),
        Ok(None) => source.to_string(),
        Err(error) => {
            eprintln!("could not keep a copy of portrait {source}: {error}");
            source.to_string()
        }
    }
}

fn copy_into(dir: &Path, source: &Path) -> std::io::Result<Option<PathBuf>> {
    let extension = source
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !PORTRAIT_EXTENSIONS.contains(&extension.as_str()) {
        return Ok(None);
    }
    let metadata = match fs::metadata(source) {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_PORTRAIT_BYTES => metadata,
        _ => return Ok(None),
    };
    let file = File::open(source)?;
    let mut bytes = Vec::with_capacity(metadata.len().min(MAX_PORTRAIT_BYTES) as usize);
    file.take(MAX_PORTRAIT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PORTRAIT_BYTES || !has_valid_raster_magic(&bytes) {
        return Ok(None);
    }
    let digest = Sha256::digest(&bytes);
    let name = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let target = dir.join(format!("{name}.{extension}"));
    if !target.exists() {
        fs::create_dir_all(dir)?;
        fs::write(&target, &bytes)?;
    }
    Ok(Some(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glee-portraits-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn copies_images_into_the_app_folder_once() {
        let root = scratch_dir();
        let app_data = root.join("app");
        let original = root.join("me.PNG");
        let png_bytes = b"\x89PNG\r\n\x1a\nportrait-fixture-bytes";
        fs::write(&original, png_bytes).unwrap();

        let stored = persist_portrait(&app_data, original.to_str().unwrap());
        assert!(Path::new(&stored).starts_with(portrait_dir(&app_data)));
        assert_eq!(fs::read(&stored).unwrap(), png_bytes);

        fs::remove_file(&original).unwrap();
        assert!(Path::new(&stored).is_file(), "copy survives the original");
        assert_eq!(persist_portrait(&app_data, &stored), stored);

        let twin = root.join("copy-of-me.png");
        fs::write(&twin, png_bytes).unwrap();
        assert_eq!(persist_portrait(&app_data, twin.to_str().unwrap()), stored);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn leaves_unusable_values_alone() {
        let root = scratch_dir();
        let app_data = root.join("app");
        assert_eq!(persist_portrait(&app_data, "  "), "");
        assert_eq!(
            persist_portrait(&app_data, "data:image/png;base64,AAAA"),
            "data:image/png;base64,AAAA"
        );
        assert_eq!(
            persist_portrait(&app_data, "data:image/svg+xml;base64,PHN2Zz4="),
            ""
        );
        assert_eq!(
            persist_portrait(&app_data, "/no/such/file.png"),
            "/no/such/file.png"
        );
        let fake_png = root.join("fake.png");
        fs::write(&fake_png, b"not really a png").unwrap();
        let fake_png_str = fake_png.to_str().unwrap().to_string();
        assert_eq!(persist_portrait(&app_data, &fake_png_str), fake_png_str);
        assert!(!portrait_dir(&app_data).exists());
        let text = root.join("notes.txt");
        fs::write(&text, b"hello").unwrap();
        let text = text.to_str().unwrap().to_string();
        assert_eq!(persist_portrait(&app_data, &text), text);
        let _ = fs::remove_dir_all(root);
    }
}
