use serde_json::{json, Value};

use super::super::types::INVALID_PARAMS;
use super::Mock;

pub(super) fn handle(mock: &mut Mock<'_>, method: &str, id: &Value, params: &Value) {
    match method {
        "auth/status" => auth_status(mock, id, params),
        "logout" | "auth/logout" => logout(mock, id, params),
        "authenticate" => authenticate(mock, id, params),
        "quota/status" => quota_status(mock, id, params),
        "providers/list" => providers_list(mock, id, params),
        "providers/disable" => providers_disable(mock, id, params),
        "providers/set" => providers_set(mock, id, params),
        _ => {}
    }
}

fn auth_status(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("auth/status: {params}"));
    let signed_in = mock.authenticated && !mock.logged_out;
    let result = if signed_in {
        json!({
            "state": "authenticated",
            "accounts": [{
                "label": "Mock Account",
                "description": "Test account",
                "active": true,
                "name": "Mock User",
                "email": "mock@example.test",
                "organization": "Mock Org"
            }]
        })
    } else {
        json!({ "state": "unauthenticated", "accounts": [] })
    };
    mock.reply(id, result);
}

fn logout(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("logout: {params}"));
    mock.logged_out = true;
    mock.reply(id, json!({}));
}

fn authenticate(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("authenticate: {params}"));
    mock.authenticated = true;
    mock.logged_out = false;
    mock.reply(id, json!({}));
}

fn quota_status(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("quota/status: {params}"));
    let result = json!({
        "pools": [{
            "poolId": "mock-pool",
            "label": "Mock Plan",
            "description": "Test quota",
            "state": "ok",
            "meters": [
                {
                    "meterId": "requests",
                    "label": "Requests",
                    "unit": "requests",
                    "used": 120,
                    "limit": 1000,
                    "remaining": 880,
                    "percent": 12,
                    "status": "ok",
                    "resetAt": "2027-01-03T00:00:00Z"
                },
                {
                    "meterId": "tokens",
                    "label": "Tokens",
                    "unit": "tokens",
                    "used": 4500,
                    "limit": 10000,
                    "remaining": 5500,
                    "percent": 45,
                    "status": "warning"
                }
            ]
        }]
    });
    mock.reply(id, result);
}

fn providers_list(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("providers/list: {params}"));
    let result = json!({ "providers": mock.providers_state.clone() });
    mock.reply(id, result);
}

fn providers_disable(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("providers/disable: {params}"));
    let provider_id = params
        .get("providerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let item = mock
        .providers_state
        .iter_mut()
        .find(|provider| provider["providerId"].as_str() == Some(provider_id));
    if let Some(item) = item {
        item["current"] = Value::Null;
        mock.reply(id, json!({}));
    } else {
        mock.error_reply(id, INVALID_PARAMS, "Unknown provider");
    }
}

fn providers_set(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("providers/set: {params}"));
    let provider_id = params
        .get("providerId")
        .and_then(Value::as_str)
        .unwrap_or("");
    if provider_id.trim().is_empty() {
        mock.error_reply(id, INVALID_PARAMS, "providerId is required");
        return;
    }
    let mut current = json!({});
    if let Some(api_type) = params.get("apiType").and_then(Value::as_str) {
        current["apiType"] = json!(api_type);
    }
    if let Some(base_url) = params.get("baseUrl").and_then(Value::as_str) {
        current["baseUrl"] = json!(base_url);
    }
    if let Some(headers) = params.get("headers").filter(|value| value.is_object()) {
        current["headers"] = headers.clone();
    }
    if let Some(item) = mock
        .providers_state
        .iter_mut()
        .find(|provider| provider["providerId"].as_str() == Some(provider_id))
    {
        item["current"] = current;
    } else {
        let api_type = params
            .get("apiType")
            .and_then(Value::as_str)
            .unwrap_or("api-key");
        mock.providers_state.push(json!({
            "providerId": provider_id,
            "supported": [api_type],
            "required": false,
            "current": current
        }));
    }
    mock.reply(id, json!({}));
}
