use serde_json::json;

use super::common::server_request_reply;

#[test]
fn server_request_reply_handles_ping_roots_and_unknown() {
    assert_eq!(server_request_reply("ping", &json!(7))["result"], json!({}));
    assert_eq!(
        server_request_reply("roots/list", &json!(8))["result"]["roots"],
        json!([])
    );
    let unknown = server_request_reply("sampling/createMessage", &json!("a"));
    assert_eq!(unknown["error"]["code"], -32601);
    assert_eq!(unknown["id"], "a");
}

