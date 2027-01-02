use serde_json::Value;

use super::super::types::{
    AuthAccountInfo, AuthStatus, ProviderCurrentConfig, ProviderInfo, QuotaMeter, QuotaPool,
    QuotaStatus,
};

fn opt_text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn opt_text_any(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(text)) => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

/// Reads an `auth/status` result.
pub fn auth_status(value: &Value) -> AuthStatus {
    let accounts = value["accounts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|item| AuthAccountInfo {
            label: opt_text(item, "label").unwrap_or_default(),
            description: opt_text(item, "description"),
            active: item["active"].as_bool().unwrap_or(false),
            name: opt_text(item, "name"),
            email: opt_text(item, "email"),
            organization: opt_text(item, "organization"),
        })
        .collect();
    AuthStatus {
        state: opt_text(value, "state").unwrap_or_default(),
        accounts,
    }
}

fn capitalize_text(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().collect::<String>();
    out.push_str(chars.as_str());
    out
}

/// Formats `auth/status` for the status notice. Account labels are only shown in UI text,
/// never logged (per ACP auth privacy requirements).
pub fn auth_status_text(value: &Value) -> String {
    let status = auth_status(value);
    let state = if status.state.is_empty() {
        "Unknown".to_owned()
    } else {
        capitalize_text(&status.state)
    };
    let accounts: Vec<String> = status
        .accounts
        .iter()
        .filter_map(|account| {
            let label = [
                account.label.as_str(),
                account.name.as_deref().unwrap_or(""),
                account.description.as_deref().unwrap_or(""),
                account.organization.as_deref().unwrap_or(""),
                account.email.as_deref().unwrap_or(""),
            ]
            .into_iter()
            .map(str::trim)
            .find(|text| !text.is_empty())?;
            let mut label = if label.chars().count() <= 80 {
                label.to_owned()
            } else {
                let mut clipped: String = label.chars().take(79).collect();
                clipped.push('…');
                clipped
            };
            if account.active {
                label.push_str(" (active)");
            }
            Some(label)
        })
        .collect();
    if accounts.is_empty() {
        state
    } else {
        format!("{state} · {}", accounts.join(", "))
    }
}

fn opt_f64(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(|item| {
        item.as_f64()
            .or_else(|| item.as_str().and_then(|text| text.trim().parse::<f64>().ok()))
    })
}

fn headers_pairs(value: &Value) -> Vec<(String, String)> {
    let entry = |key: &str, value: &Value| {
        let key = key.trim();
        let value = value.as_str()?.trim();
        (!key.is_empty()).then(|| (key.to_owned(), value.to_owned()))
    };
    match value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(key, value)| entry(key, value))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let key = item.get("name").or_else(|| item.get("key"))?.as_str()?;
                let value = item.get("value")?;
                entry(key, value)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads a `quota/status` (or `quota/status_update`) result.
pub fn quota_status(value: &Value) -> QuotaStatus {
    let source = value
        .get("status")
        .filter(|item| item.is_object())
        .or_else(|| value.get("quota").filter(|item| item.is_object()))
        .or_else(|| value.get("update").filter(|item| item.is_object()))
        .unwrap_or(value);
    let pools = source["pools"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|pool| {
            let pool_id = opt_text(pool, "poolId").unwrap_or_default();
            let label = opt_text(pool, "label");
            let meters: Vec<QuotaMeter> = pool["meters"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .map(|meter| QuotaMeter {
                    meter_id: opt_text(meter, "meterId").unwrap_or_default(),
                    label: opt_text(meter, "label"),
                    unit: opt_text(meter, "unit"),
                    used: opt_f64(meter, "used"),
                    limit: opt_f64(meter, "limit"),
                    remaining: opt_f64(meter, "remaining"),
                    percent: opt_f64(meter, "percent"),
                    status: opt_text(meter, "status"),
                    reset_at: opt_text_any(meter, "resetAt"),
                })
                .collect();
            if pool_id.is_empty() && label.is_none() && meters.is_empty() {
                return None;
            }
            Some(QuotaPool {
                pool_id,
                label,
                description: opt_text(pool, "description"),
                url: opt_text(pool, "url"),
                state: opt_text(pool, "state"),
                meters,
            })
        })
        .collect();
    QuotaStatus { pools }
}

fn compact_number(value: f64) -> String {
    if (value.fract()).abs() < 0.000001 {
        return format!("{}", value.round() as i64);
    }
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn quota_meter_text(meter: &QuotaMeter) -> Option<String> {
    let label = meter
        .label
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(meter.meter_id.as_str());
    if label.is_empty()
        && meter.used.is_none()
        && meter.limit.is_none()
        && meter.remaining.is_none()
        && meter.percent.is_none()
    {
        return None;
    }
    let mut detail = String::new();
    if let Some(used) = meter.used {
        if let Some(limit) = meter.limit {
            detail.push_str(&format!(
                "{}/{}",
                compact_number(used),
                compact_number(limit)
            ));
        } else {
            detail.push_str(&compact_number(used));
        }
    } else if let Some(limit) = meter.limit {
        detail.push_str(&format!("0/{}", compact_number(limit)));
    } else if let Some(remaining) = meter.remaining {
        detail.push_str(&format!("{} left", compact_number(remaining)));
    }
    if let Some(unit) = meter
        .unit
        .as_deref()
        .map(str::trim)
        .filter(|unit| !unit.is_empty())
    {
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str(unit);
    }
    if let Some(percent) = meter.percent {
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str(&format!("({}%)", compact_number(percent)));
    }
    if let Some(status) = meter
        .status
        .as_deref()
        .map(str::trim)
        .filter(|status| !status.is_empty())
    {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(status);
    }
    if let Some(reset_at) = meter
        .reset_at
        .as_deref()
        .map(str::trim)
        .filter(|reset| !reset.is_empty())
    {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&format!("resets {reset_at}"));
    }
    if detail.is_empty() {
        Some(label.to_owned())
    } else if label.is_empty() {
        Some(detail)
    } else {
        Some(format!("{label}: {detail}"))
    }
}

/// Concise human-readable quota status text for the status notice.
pub fn quota_status_text(value: &Value) -> String {
    let status = quota_status(value);
    let lines: Vec<String> = status
        .pools
        .iter()
        .filter_map(|pool| {
            let label = pool
                .label
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .unwrap_or(pool.pool_id.as_str());
            let mut head = label.to_owned();
            if let Some(state) = pool
                .state
                .as_deref()
                .map(str::trim)
                .filter(|state| !state.is_empty())
            {
                head.push_str(&format!(" ({state})"));
            }
            let meters: Vec<String> = pool
                .meters
                .iter()
                .filter_map(quota_meter_text)
                .collect();
            if head.is_empty() && meters.is_empty() {
                return None;
            }
            if meters.is_empty() {
                Some(head)
            } else if head.is_empty() {
                Some(meters.join("; "))
            } else {
                Some(format!("{head}: {}", meters.join("; ")))
            }
        })
        .collect();
    lines.join("\n")
}

/// Reads a `providers/list` result.
pub fn providers(value: &Value) -> Vec<ProviderInfo> {
    let list = value
        .get("providers")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    list.iter()
        .filter_map(|item| {
            let provider_id = opt_text(item, "providerId")?;
            let mut supported = Vec::new();
            for api_type in item["supported"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
            {
                let Some(api_type) = api_type
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                else {
                    continue;
                };
                if !supported.iter().any(|known: &String| known == api_type) {
                    supported.push(api_type.to_owned());
                }
            }
            let current = match item.get("current") {
                Some(Value::Object(_)) => Some(ProviderCurrentConfig {
                    api_type: opt_text(&item["current"], "apiType")
                        .or_else(|| opt_text(&item["current"], "api_type")),
                    base_url: opt_text(&item["current"], "baseUrl")
                        .or_else(|| opt_text(&item["current"], "base_url")),
                    headers: headers_pairs(&item["current"]["headers"]),
                }),
                _ => None,
            };
            Some(ProviderInfo {
                provider_id,
                supported,
                required: item["required"].as_bool().unwrap_or(false),
                enabled: item["enabled"].as_bool(),
                current,
            })
        })
        .collect()
}
