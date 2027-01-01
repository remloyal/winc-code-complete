//! Uploads and releases images kept in Winc's per-process `winc/putImage` store.

use std::collections::{HashSet, VecDeque};

use serde_json::json;

use crate::chat::image::ImageAttachment;
use crate::rpc::RpcSender;

/// Shared budget below Winc's 64 MiB per-process image store cap.
pub const PICTURE_BUDGET: usize = 60 << 20;

#[derive(Debug, Default)]
pub struct PictureManager {
    /// Keys currently stored in Winc in upload order, with their decoded byte sizes.
    uploaded: VecDeque<(String, usize)>,
    total_bytes: usize,
    /// Keys that became unused (or were evicted for budget) and should be dropped after render.
    to_drop: Vec<String>,
}

impl PictureManager {
    pub fn upload_images<'a, I>(&mut self, rpc: &RpcSender, images: I)
    where
        I: IntoIterator<Item = &'a ImageAttachment>,
    {
        for image in images {
            let Ok(key) = image.winc_key() else {
                continue;
            };
            if self.uploaded.iter().any(|(known, _)| *known == key) {
                continue;
            }
            let Ok((mime, data)) = image.winc_upload_data() else {
                continue;
            };
            let size = data.trim_end_matches('=').len() * 3 / 4;
            if size > PICTURE_BUDGET {
                continue;
            }
            while self.total_bytes + size > PICTURE_BUDGET && !self.uploaded.is_empty() {
                if let Some((old_key, bytes)) = self.uploaded.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(bytes);
                    if !self.to_drop.contains(&old_key) {
                        self.to_drop.push(old_key);
                    }
                }
            }
            self.to_drop.retain(|drop_key| *drop_key != key);
            rpc.notify(
                "winc/putImage",
                json!({ "key": key, "mime": mime, "data": data }),
            );
            self.total_bytes += size;
            self.uploaded.push_back((key, size));
        }
    }

    /// Sends pending releases after `winc/render` / `winc/update` so Winc never briefly
    /// references an image key that was deleted first.
    pub fn release_unused(&mut self, rpc: &RpcSender, used: &HashSet<String>) {
        let mut kept = VecDeque::new();
        for (key, size) in self.uploaded.drain(..) {
            if used.contains(&key) {
                kept.push_back((key, size));
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(size);
                if !self.to_drop.contains(&key) {
                    self.to_drop.push(key);
                }
            }
        }
        self.uploaded = kept;
        let mut seen = HashSet::new();
        for key in self.to_drop.drain(..) {
            if seen.insert(key.clone()) {
                rpc.notify("winc/putImage", json!({ "key": key, "data": null }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn uploads_once_and_releases_keys_after_they_leave_the_page() {
        let dir = std::env::temp_dir().join(format!("winc_pics_mgr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        fs::write(&path, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let att = ImageAttachment::from_path(&path).unwrap();
        assert!(att.can_preview());
        assert!(att.winc_upload_data().is_ok());
        let key = att.winc_key().unwrap();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let rpc = RpcSender::new(tx);
        let mut mgr = PictureManager::default();
        mgr.upload_images(&rpc, [&att]);
        mgr.upload_images(&rpc, [&att]);
        let first = rx.try_recv().expect("first putImage");
        assert_eq!(first["method"], "winc/putImage");
        assert_eq!(first["params"]["key"], key);
        assert!(first["params"]["data"].is_string());
        assert!(rx.try_recv().is_err(), "second upload must be skipped");

        let used: HashSet<String> = [key.clone()].into_iter().collect();
        mgr.release_unused(&rpc, &used);
        assert!(rx.try_recv().is_err(), "used key is not released");

        mgr.release_unused(&rpc, &HashSet::new());
        let drop_msg = rx.try_recv().expect("putImage drop");
        assert_eq!(drop_msg["params"]["key"], key);
        assert!(drop_msg["params"]["data"].is_null());
        let _ = fs::remove_dir_all(&dir);
    }
}
