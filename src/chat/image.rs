//! Image attachments for multimodal chat input: validation, base64 data URLs for
//! OpenAI-compatible requests, and base64 image blocks for Anthropic Messages.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Model-input size cap for files picked from disk.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// Winc's `winc/putImage` decoded byte limits (bitmap and SVG).
pub const MAX_WINC_IMAGE_BYTES: usize = 3_000_000;
pub const MAX_WINC_SVG_BYTES: usize = 2 << 20;
pub const MAX_IMAGES_PER_MESSAGE: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageAttachment {
    /// Filesystem path (forward slashes) or display path passed by the user.
    pub path: String,
    /// Original file name for display chips.
    #[serde(default)]
    pub name: String,
}

impl ImageAttachment {
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err("not a file".to_owned());
        }
        if meta.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "image is too large ({} KB, max {} KB)",
                meta.len() / 1024,
                MAX_IMAGE_BYTES / 1024
            ));
        }
        detect_mime(path)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image")
            .to_owned();
        Ok(Self {
            path: path.to_string_lossy().replace('\\', "/"),
            name,
        })
    }

    pub fn mime(&self) -> Result<&'static str, String> {
        detect_mime(Path::new(&self.path))
    }

    pub fn base64(&self) -> Result<String, String> {
        let path = Path::new(&self.path);
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return Err("image is too large".to_owned());
        }
        detect_mime_from_bytes(&bytes, path)?;
        Ok(base64_encode(&bytes))
    }

    pub fn data_url(&self) -> Result<String, String> {
        let mime = self.mime()?;
        Ok(format!("data:{mime};base64,{}", self.base64()?))
    }

    pub fn openai_part(&self) -> Result<Value, String> {
        Ok(json!({
            "type": "image_url",
            "image_url": { "url": self.data_url()? }
        }))
    }

    pub fn anthropic_block(&self) -> Result<Value, String> {
        Ok(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": self.mime()?,
                "data": self.base64()?
            }
        }))
    }

    pub fn acp_block(&self) -> Result<Value, String> {
        Ok(json!({
            "type": "image",
            "mimeType": self.mime()?,
            "data": self.base64()?
        }))
    }

    /// True for SVG images (shown via Winc `svg` nodes and omitted from model bitmap parts).
    pub fn is_svg(&self) -> bool {
        self.mime() == Ok("image/svg+xml")
    }

    /// Deterministic per-process key used with `winc/putImage` and page `image`/`svg` nodes.
    pub fn winc_key(&self) -> Result<String, String> {
        let path = Path::new(&self.path);
        let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis())
            .unwrap_or(0);
        let mut hasher = DefaultHasher::new();
        (self.path.as_str(), meta.len(), modified, self.mime()?).hash(&mut hasher);
        Ok(format!("p{:016x}", hasher.finish()))
    }

    /// Validates display limits and returns `(mime, base64 data)` for `winc/putImage`.
    pub fn winc_upload_data(&self) -> Result<(String, String), String> {
        let mime = self.mime()?;
        let limit = if mime == "image/svg+xml" {
            MAX_WINC_SVG_BYTES
        } else {
            MAX_WINC_IMAGE_BYTES
        };
        let bytes = fs::read(&self.path).map_err(|e| format!("{}: {e}", self.path))?;
        if bytes.is_empty() || bytes.len() > limit {
            return Err("image exceeds Winc preview size limit".to_owned());
        }
        let checked_mime = detect_mime_from_bytes(&bytes, Path::new(&self.path))?;
        Ok((checked_mime.to_owned(), base64_encode(&bytes)))
    }

    /// True when Winc can draw this image from `winc/putImage` at its current size.
    pub fn can_preview(&self) -> bool {
        let Ok(mime) = self.mime() else {
            return false;
        };
        let limit = if mime == "image/svg+xml" {
            MAX_WINC_SVG_BYTES as u64
        } else {
            MAX_WINC_IMAGE_BYTES as u64
        };
        fs::metadata(&self.path)
            .map(|meta| meta.is_file() && meta.len() > 0 && meta.len() <= limit)
            .unwrap_or(false)
    }

    /// Decodes a base64 image and stores it in the plugin image cache so it has a stable file path.
    pub fn from_base64(
        mime: &str,
        data: &str,
        name_hint: Option<&str>,
    ) -> Result<Self, String> {
        cache_base64_in(&default_image_cache_dir(), mime, data, name_hint)
    }
}

fn cache_base64_in(
    dir: &Path,
    mime: &str,
    data: &str,
    name_hint: Option<&str>,
) -> Result<ImageAttachment, String> {
    let clean = clean_base64_data(data);
    let declared = normalize_image_mime(mime);
    let estimated = clean.trim_end_matches('=').len() / 4 * 3 + 3;
    if estimated > MAX_WINC_IMAGE_BYTES.max(MAX_WINC_SVG_BYTES) + 64 {
        return Err("image is too large".to_owned());
    }
    let bytes = base64_decode(&clean)?;
    if bytes.is_empty() {
        return Err("image data is empty".to_owned());
    }
    let detected = sniff_mime(&bytes).ok_or_else(|| "unsupported or invalid image bytes".to_owned())?;
    if let Some(declared) = declared {
        if declared != detected {
            return Err(format!("image mime {declared} does not match data ({detected})"));
        }
    }
    let limit = if detected == "image/svg+xml" {
        MAX_WINC_SVG_BYTES
    } else {
        MAX_WINC_IMAGE_BYTES
    };
    if bytes.len() > limit {
        return Err(format!("image is too large (max {} KB)", limit / 1024));
    }
    let ext = match detected {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        _ => return Err("unsupported image mime".to_owned()),
    };
    // FNV-1a over mime + bytes gives a stable content address across restarts.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in detected.as_bytes().iter().chain(bytes.iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    fs::create_dir_all(dir).map_err(|e| format!("image cache {}: {e}", dir.display()))?;
    let file = dir.join(format!("{hash:016x}.{ext}"));
    if !file.exists() {
        fs::write(&file, &bytes).map_err(|e| format!("write cached image {}: {e}", file.display()))?;
    }
    let default_name = format!("image.{ext}");
    let name = name_hint
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| name.replace(['/', '\\'], "_"))
        .unwrap_or(default_name);
    Ok(ImageAttachment {
        path: file.to_string_lossy().replace('\\', "/"),
        name,
    })
}

fn default_image_cache_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_IMAGE_CACHE").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    if let Some(settings) = std::env::var_os("WINC_COMPLETE_PANEL_SETTINGS").filter(|v| !v.is_empty())
    {
        if let Some(parent) = Path::new(&settings).parent() {
            return parent.join("images");
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(appdata).join("winc-complete").join("images");
    }
    std::env::temp_dir().join("winc-complete-images")
}

fn normalize_image_mime(mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        "image/svg+xml" => Some("image/svg+xml"),
        _ => None,
    }
}

fn clean_base64_data(data: &str) -> String {
    let data = data.trim();
    let data = if data.starts_with("data:") {
        data.split_once(",")
            .filter(|(header, _)| header.contains("base64"))
            .map(|(_, body)| body)
            .unwrap_or(data)
    } else {
        data
    };
    data.chars().filter(|ch| !ch.is_whitespace()).collect()
}

fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(&[0xFF, 0xD8]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
        (head.contains("<svg") || head.contains("<?xml") && head.contains("<svg"))
            .then_some("image/svg+xml")
    }
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn val(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    let mut index = 0;
    while index < bytes.len() {
        let remaining = bytes.len() - index;
        if remaining < 2 {
            return Err("invalid base64 length".to_owned());
        }
        let b0 = val(bytes[index]).ok_or_else(|| "invalid base64 character".to_owned())?;
        let b1 = val(bytes[index + 1]).ok_or_else(|| "invalid base64 character".to_owned())?;
        if remaining == 2 {
            out.push((b0 << 2) | (b1 >> 4));
            break;
        }
        if bytes[index + 2] == b'=' {
            if b1 & 0x0F != 0 || bytes.get(index + 3).is_some_and(|b| *b != b'=') {
                return Err("invalid base64 padding".to_owned());
            }
            out.push((b0 << 2) | (b1 >> 4));
            break;
        }
        let b2 = val(bytes[index + 2]).ok_or_else(|| "invalid base64 character".to_owned())?;
        if remaining == 3 || bytes[index + 3] == b'=' {
            if b2 & 0x03 != 0 {
                return Err("invalid base64 padding".to_owned());
            }
            out.push((b0 << 2) | (b1 >> 4));
            out.push((b1 << 4) | (b2 >> 2));
            break;
        }
        let b3 = val(bytes[index + 3]).ok_or_else(|| "invalid base64 character".to_owned())?;
        out.push((b0 << 2) | (b1 >> 4));
        out.push((b1 << 4) | (b2 >> 2));
        out.push((b2 << 6) | b3);
        index += 4;
    }
    Ok(out)
}

pub fn detect_mime(path: &Path) -> Result<&'static str, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Ok("image/png"),
        "jpg" | "jpeg" => Ok("image/jpeg"),
        "gif" => Ok("image/gif"),
        "webp" => Ok("image/webp"),
        "svg" => Ok("image/svg+xml"),
        _ => Err(format!(
            "unsupported image type `{ext}` (use png, jpg, jpeg, gif, webp or svg)"
        )),
    }
}

fn detect_mime_from_bytes(bytes: &[u8], path: &Path) -> Result<&'static str, String> {
    let mime = detect_mime(path)?;
    let looks_right = match mime {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8]),
        "image/gif" => bytes.starts_with(b"GIF8"),
        "image/webp" => bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "image/svg+xml" => sniff_mime(bytes) == Some("image/svg+xml"),
        _ => false,
    };
    if !looks_right {
        return Err(format!(
            "file does not look like a valid {} image",
            mime.strip_prefix("image/").unwrap_or(mime)
        ));
    }
    Ok(mime)
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encoding_matches_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        for text in [b"".as_slice(), b"f", b"fo", b"foo", b"foobar"] {
            assert_eq!(base64_decode(&base64_encode(text)).unwrap(), text);
        }
        assert!(base64_decode("not base64!").is_err());
    }

    #[test]
    fn caches_pasted_and_svg_images_for_winc_preview() {
        let dir = std::env::temp_dir().join(format!("winc_complete_pic_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        let att = cache_base64_in(&dir, "image/png", &base64_encode(&png), Some("pasted.png")).unwrap();
        assert!(att.can_preview());
        assert_eq!(att.mime().unwrap(), "image/png");
        assert_eq!(att.name, "pasted.png");
        assert_eq!(
            att.winc_upload_data().unwrap(),
            ("image/png".to_owned(), base64_encode(&png))
        );
        let key = att.winc_key().unwrap();
        assert!(key.starts_with('p') && key.len() == 17, "{key}");

        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"></svg>"#;
        let s = cache_base64_in(
            &dir,
            "image/svg+xml",
            &base64_encode(svg),
            None,
        )
        .unwrap();
        assert!(s.is_svg() && s.can_preview());
        assert!(s.acp_block().unwrap()["mimeType"] == "image/svg+xml");

        assert!(cache_base64_in(&dir, "image/png", "AAAA", None).is_err());
        assert!(cache_base64_in(&dir, "image/png", &base64_encode(b"<svg></svg>"), None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn loads_png_and_builds_wire_parts() {
        let dir = std::env::temp_dir().join(format!("winc_complete_img_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        // Minimal PNG signature + payload.
        fs::write(
            &path,
            [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3],
        )
        .unwrap();
        let att = ImageAttachment::from_path(&path).unwrap();
        assert_eq!(att.name, "a.png");
        assert_eq!(att.mime().unwrap(), "image/png");
        assert!(att
            .data_url()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        let openai = att.openai_part().unwrap();
        assert_eq!(openai["type"], "image_url");
        assert!(openai["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        let anthropic = att.anthropic_block().unwrap();
        assert_eq!(anthropic["type"], "image");
        assert_eq!(anthropic["source"]["media_type"], "image/png");

        let bad = dir.join("fake.png");
        fs::write(&bad, b"not a png").unwrap();
        let att = ImageAttachment::from_path(&bad).unwrap();
        assert!(att.base64().is_err());
        let txt = dir.join("a.txt");
        fs::write(&txt, b"hi").unwrap();
        assert!(ImageAttachment::from_path(&txt).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
