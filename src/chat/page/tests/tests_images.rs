use super::*;

use crate::chat::image::ImageAttachment;

#[test]
fn renders_winc_image_previews_and_drop_targets() {
    fn count_type(value: &Value, kind: &str) -> usize {
        match value {
            Value::Array(items) => items.iter().map(|item| count_type(item, kind)).sum(),
            Value::Object(map) => {
                let own = usize::from(map.get("type").and_then(Value::as_str) == Some(kind));
                own + map
                    .get("children")
                    .map(|children| count_type(children, kind))
                    .unwrap_or(0)
            }
            _ => 0,
        }
    }

    let dir = std::env::temp_dir().join(format!("winc_page_img_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("shot.png");
    std::fs::write(&path, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
    let att = ImageAttachment::from_path(&path).unwrap();

    let mut session = sample_session();
    session.current_mut().messages[0].images.push(att.clone());
    session.attached_images.push(att.clone());
    set_image_previews(true);
    let opts = base_opts("model", UiLocale::En);
    let nodes = build_nodes(&session, &opts);
    let root = &nodes[0];
    let image_nodes: Vec<&Value> = {
        fn collect<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
            match v {
                Value::Array(items) => items.iter().for_each(|i| collect(i, out)),
                Value::Object(map) => {
                    if map.get("type").and_then(Value::as_str) == Some("image") {
                        out.push(v);
                    }
                    if let Some(children) = map.get("children") {
                        collect(children, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        collect(root, &mut out);
        out
    };
    assert_eq!(image_nodes.len(), 2, "{root}");
    assert_eq!(image_nodes[0]["key"], att.winc_key().unwrap());
    assert_eq!(image_nodes[0]["height"], 96);
    assert_eq!(count_type(root, "input"), 1);
    assert!(find_by_id(root, "input").unwrap()["images"] == true);
    assert_eq!(find_by_id(root, CHAT_ROOT_ID).unwrap()["drop"], true);
    assert_eq!(find_by_id(root, "composer_box").unwrap()["drop"], true);

    set_image_previews(false);
    let disabled = build_nodes(&session, &opts);
    assert_eq!(count_type(&disabled[0], "image"), 0);
    assert!(find_by_id(&disabled[0], "input").unwrap().get("images").is_none());
    let _ = std::fs::remove_dir_all(&dir);

    fn find_by_id<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
        match v {
            Value::Array(items) => items.iter().find_map(|item| find_by_id(item, id)),
            Value::Object(map) => {
                if map.get("id").and_then(Value::as_str) == Some(id) {
                    return Some(v);
                }
                map.get("children").and_then(|c| find_by_id(c, id))
            }
            _ => None,
        }
    }
}

