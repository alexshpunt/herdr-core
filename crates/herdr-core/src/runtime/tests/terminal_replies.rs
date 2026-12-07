use super::*;

fn terminal(core: &Core) -> String {
    let mut st = core.lock();
    let id = st
        .reg
        .create(
            crate::terminals::NewTerminal { argv: vec!["program".into()], keep: true, ..Default::default() },
            now_ms(),
        )
        .unwrap();
    crate::terminals::address(id)
}

#[tokio::test]
async fn terminal_get_can_select_public_fields() {
    let (core, root) = test_core();
    let address = terminal(&core);
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let get = |params| crate::api::dispatch(&call, "terminal.get", params);
    let hello = crate::api::dispatch(&call, "hello", json!({})).await.unwrap();
    let full = get(json!({"terminal": address})).await.unwrap();
    let selected = get(
        json!({"terminal": address, "fields": ["address", "pid", "state", "foreground", "labels", "reason", "state"]}),
    )
    .await
    .unwrap();
    let empty = get(json!({"terminal": address, "fields": []})).await.unwrap();
    let unknown = get(json!({"terminal": address, "fields": ["argv", "unknown"]})).await;
    let private = get(json!({"terminal": address, "fields": ["scope"]})).await;
    drop(core);
    remove_root(root);

    assert_eq!(selected, json!({"address": address, "pid": null, "state": "live", "labels": {}, "reason": null}));
    assert_eq!(empty, json!({}));
    assert_eq!(full["argv"], json!(["program"]));
    assert_eq!(unknown.unwrap_err().kind, "invalid_params");
    assert_eq!(private.unwrap_err().kind, "invalid_params");
    assert!(hello["features"].as_array().unwrap().contains(&json!("terminal_get_fields")));
}

#[tokio::test]
async fn requesting_every_public_field_matches_the_full_terminal_record() {
    let (core, root) = test_core();
    let address = terminal(&core);
    let doc = crate::api::openrpc();
    let props = doc["components"]["schemas"]["Terminal"]["properties"].as_object().unwrap();
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let get = |params| crate::api::dispatch(&call, "terminal.get", params);
    let fields = props.keys().collect::<Vec<_>>();
    let full = get(json!({"terminal": address})).await.unwrap();
    let projected = get(json!({"terminal": address, "fields": fields})).await.unwrap();
    assert_eq!(projected, full);

    {
        let mut st = core.lock();
        let id = st.reg.resolve(&address).unwrap();
        let terminal = st.reg.terminals.get_mut(&id).unwrap();
        terminal.arm_recovery_command(vec!["recover".into()]);
        terminal.foreground = Some(crate::foreground::Foreground {
            pid: 123,
            name: "program".into(),
            argv: vec!["program".into()],
            cwd: "/demo".into(),
        });
    }
    let full = get(json!({"terminal": address})).await.unwrap();
    let projected = get(json!({"terminal": address, "fields": fields})).await.unwrap();
    drop(core);
    remove_root(root);

    assert_eq!(projected, full);
    let field_schema = &doc["components"]["schemas"]["TerminalField"]["enum"];
    assert_eq!(
        field_schema
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>(),
        props.keys().map(String::as_str).collect()
    );
}

#[tokio::test]
async fn terminal_label_can_confirm_a_change_without_returning_the_record() {
    let (core, root) = test_core();
    let address = terminal(&core);
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let label = |params| crate::api::dispatch(&call, "terminal.label", params);
    let hello = crate::api::dispatch(&call, "hello", json!({})).await.unwrap();
    let params = json!({"terminal": address, "labels": {"project": "test"}, "return_record": false});
    let changed = label(params.clone()).await.unwrap();
    let unchanged = label(params).await.unwrap();
    let omitted = label(json!({"terminal": address, "labels": {}})).await.unwrap();
    let explicit = label(json!({"terminal": address, "labels": {}, "return_record": true})).await.unwrap();
    let removed = label(json!({"terminal": address, "labels": {"project": ""}, "return_record": false})).await.unwrap();
    let already_missing =
        label(json!({"terminal": address, "labels": {"project": ""}, "return_record": false})).await.unwrap();
    drop(core);
    remove_root(root);

    assert_eq!(changed, json!({"address": address, "changed": true}));
    assert_eq!(unchanged, json!({"address": address, "changed": false}));
    assert_eq!(removed, changed);
    assert_eq!(already_missing, unchanged);
    assert_eq!(omitted, explicit);
    assert_eq!(omitted["argv"], json!(["program"]));
    assert_eq!(omitted["labels"], json!({"project": "test"}));
    assert!(hello["features"].as_array().unwrap().contains(&json!("terminal_label_return_record")));
}
