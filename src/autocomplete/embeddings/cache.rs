use std::fs;
use std::path::Path;

use super::EmbeddingIndex;

pub fn load_index(path: &Path) -> Option<EmbeddingIndex> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_index(path: &Path, index: &EmbeddingIndex) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create embedding cache directory {}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    let json = serde_json::to_vec(index)
        .map_err(|e| format!("failed to serialize embedding index: {e}"))?;
    fs::write(path, json)
        .map_err(|e| format!("failed to write embedding cache {}: {e}", path.display()))
}
