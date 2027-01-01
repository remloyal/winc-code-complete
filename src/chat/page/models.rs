use super::*;

/// Button that selects all available candidate models or clears the selection.
pub fn model_picker_select_all_button(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let label = if picker.all_selected() {
        match locale {
            UiLocale::En => "Clear all",
            UiLocale::Zh => "清空",
        }
    } else {
        match locale {
            UiLocale::En => "Select all",
            UiLocale::Zh => "全选",
        }
    };
    let tip = match locale {
        UiLocale::En => "Select all available models / clear selection",
        UiLocale::Zh => "全选所有可用模型 / 清空选择",
    };
    button("model_picker_select_all", label, false, true, true, tip)
}

/// Candidate checkbox list (also sent through `winc/update` while filtering or checking).
pub fn model_picker_list_node(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let total = picker.available.len();
    let selected = picker.selected_count();
    let filtered = picker.filtered();
    let mut summary = match locale {
        UiLocale::En => format!("Selected {selected} of {total} models"),
        UiLocale::Zh => format!("已选 {selected}/{total} 个模型"),
    };
    let query = picker.query.trim();
    if !query.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" · Showing {}", filtered.len()),
            UiLocale::Zh => format!(" · 显示 {} 个", filtered.len()),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        let message = if query.is_empty() {
            match locale {
                UiLocale::En => "No models available.".to_owned(),
                UiLocale::Zh => "没有可用模型。".to_owned(),
            }
        } else {
            match locale {
                UiLocale::En => format!("No models match \"{query}\"."),
                UiLocale::Zh => format!("没有匹配“{query}”的模型。"),
            }
        };
        children.push(muted_text(&message));
    } else {
        for (idx, id) in filtered {
            children.push(json!({
                "type": "checkbox",
                "id": format!("model_pick:{idx}"),
                "label": id,
                "value": picker.selected.contains(id),
                "tooltip": id
            }));
        }
    }
    json!({
        "type": "box",
        "id": MODEL_PICKER_LIST_ID,
        "gap": 4,
        "children": children
    })
}

pub(super) fn build_model_picker_popup(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let title = match locale {
        UiLocale::En => "Select models",
        UiLocale::Zh => "选择模型",
    };
    let provider = picker.provider_name.trim();
    let intro = match locale {
        UiLocale::En if provider.is_empty() => {
            "Available models from this provider. Checked models become the model list.".to_owned()
        }
        UiLocale::En => {
            format!("Available models from {provider}. Checked models become the model list.")
        }
        UiLocale::Zh if provider.is_empty() => {
            "以下是模型提供商的可用模型，勾选的模型即为模型列表。".to_owned()
        }
        UiLocale::Zh => format!("以下是 {provider} 的可用模型，勾选的模型即为模型列表。"),
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search models",
        UiLocale::Zh => "搜索模型",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let update_label = match locale {
        UiLocale::En => "Update list",
        UiLocale::Zh => "更新列表",
    };
    let mut children = vec![
        bold_text(title),
        muted_text(&intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": MODEL_PICKER_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                model_picker_select_all_button(picker, locale)
            ]
        }),
        json!({
            "type": "box",
            "id": "model_picker_list_scroll",
            "maxHeight": 240,
            "gap": 2,
            "children": [model_picker_list_node(picker, locale)]
        }),
    ];
    if picker.selected_count() == 0 {
        children.push(muted_text(match locale {
            UiLocale::En => "Select at least one model to update the list.",
            UiLocale::Zh => "请至少选择一个模型后再更新列表。",
        }));
    }
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button("model_picker_cancel", cancel_label, false, true, false, cancel_label),
            button("model_picker_apply", update_label, true, false, false, update_label)
        ]
    }));
    json!({
        "type": "box",
        "id": "model_picker_popup",
        "float": "above",
        "maxHeight": 520,
        "gap": 6,
        "children": children
    })
}

