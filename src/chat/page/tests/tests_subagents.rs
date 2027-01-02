use super::*;

#[test]
fn renders_acp_subagent_cards_and_expanded_log() {
    let mut sub = AcpSubagent {
        session_id: "child-1".into(),
        title: Some("Research helper".into()),
        description: Some("Inspects repository".into()),
        status: "in_progress".into(),
        error: None,
        can_cancel: true,
        entries: Vec::new(),
        ..Default::default()
    };
    sub.push_message(Some("m1".into()), "Inspecting files.");
    sub.push_thought(Some("t1".into()), "Looking for entry points.");
    sub.push_tool(&crate::acp::ToolReport {
        id: "tool-1".into(),
        title: Some("Read repository".into()),
        status: Some("completed".into()),
        ..Default::default()
    });
    sub.push_directed("a1", "Found 3 files.", false, true);
    let subs = vec![sub];
    let session = sample_session();
    let mut opts = base_opts("ACP · Mock", UiLocale::En);
    opts.work_mode = WorkMode::Agent;
    opts.acp_subagents = &subs;
    opts.acp_subagent_open = Some(0);
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text.contains("\"id\":\"acp_subagents_card\""), "{text}");
    assert!(text.contains("\"id\":\"acp_subagent:0\""), "{text}");
    assert!(text.contains("Research helper"), "{text}");
    assert!(text.contains("Running"), "{text}");
    assert!(text.contains("acp_subagent_stop:0"), "{text}");
    assert!(text.contains("acp_subagent_toggle:0"), "{text}");
    assert!(text.contains("Hide"), "{text}");
    assert!(text.contains("Inspecting files."), "{text}");
    assert!(text.contains("Looking for entry points."), "{text}");
    assert!(text.contains("Read repository · completed"), "{text}");
    assert!(text.contains("Found 3 files."), "{text}");

    let mut done = subs.clone();
    done[0].status = "cancelled".into();
    done[0].can_cancel = false;
    done[0].error = Some("stopped by user".into());
    opts.acp_subagents = &done;
    opts.acp_subagent_open = None;
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text.contains("Cancelled"), "{text}");
    assert!(text.contains("stopped by user"), "{text}");
    assert!(!text.contains("acp_subagent_stop:0"), "{text}");
    assert!(text.contains("View"), "{text}");
}

