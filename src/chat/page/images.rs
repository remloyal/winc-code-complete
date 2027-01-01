use super::*;

use crate::chat::image::ImageAttachment;

pub(super) fn image_preview_node(image: &ImageAttachment, height: Option<u32>, locale: UiLocale) -> Value {
    if !image.can_preview() {
        let note = match locale {
            UiLocale::En => format!("[Image preview unavailable: {}]", image.name),
            UiLocale::Zh => format!("[图片预览不可用：{}]", image.name),
        };
        return muted_text(&note);
    }
    match image.winc_key() {
        Ok(key) => {
            let mut node = json!({
                "type": if image.is_svg() { "svg" } else { "image" },
                "key": key,
                "alt": clip_chars(&image.name, 120)
            });
            if let Some(height) = height {
                node["height"] = json!(height);
            }
            node
        }
        Err(_) => {
            let note = match locale {
                UiLocale::En => format!("[Image unavailable: {}]", image.name),
                UiLocale::Zh => format!("[图片不可用：{}]", image.name),
            };
            muted_text(&note)
        }
    }
}

pub(super) fn message_images_node(
    images: &[ImageAttachment],
    height: Option<u32>,
    locale: UiLocale,
) -> Option<Value> {
    if images.is_empty() || !image_previews() {
        return None;
    }
    Some(json!({
        "type": "box",
        "gap": 4,
        "children": images.iter().map(|image| image_preview_node(image, height, locale)).collect::<Vec<_>>()
    }))
}
