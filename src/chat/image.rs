//! Image attachments for multimodal chat input: validation, base64 data URLs for
//! OpenAI-compatible requests, and base64 image blocks for Anthropic Messages.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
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
        _ => Err(format!(
            "unsupported image type `{ext}` (use png, jpg, jpeg, gif or webp)"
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
