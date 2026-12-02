use super::*;

pub(super) async fn doc_get(core: Ctx<'_>, p: DocGetParams) -> Result<DocGetResult, RpcError> {
    crate::addr::check_name(&p.name)?;
    Ok(core.lock().docs.get(&p.name).cloned().unwrap_or_default())
}

pub(super) async fn doc_set(core: Ctx<'_>, p: DocSetParams) -> Result<DocSetResult, RpcError> {
    crate::addr::check_name(&p.name)?;
    if serde_json::to_vec(&p.value).map_err(|e| RpcError::invalid_params(e.to_string()))?.len() > 1024 * 1024 {
        return Err(RpcError::invalid_params("document exceeds 1 MiB of JSON"));
    }
    let mut st = core.lock();
    let name = p.name;
    let current = st.docs.get(&name);
    let version = current.map_or(0, |d| d.version);
    if p.version != version {
        return Err(conflict(&name, p.version, version));
    }
    let version = current
        .map_or_else(|| st.docs.deleted_version_floor(), |d| d.version)
        .checked_add(1)
        .ok_or_else(|| RpcError::internal("document version exhausted"))?;
    st.docs
        .save(&core.paths.state, &name, DocGetResult { value: p.value, version })
        .map_err(|e| RpcError::internal(format!("cannot save document: {e}")))?;
    core.doc_event(&mut st, &name, json!({"name": name, "version": version}), None);
    Ok(DocSetResult { version })
}

pub(super) async fn doc_delete(core: Ctx<'_>, p: DocDeleteParams) -> Result<DocDeleteResult, RpcError> {
    crate::addr::check_name(&p.name)?;
    core.wait_for_document_import().await?;
    let mut st = core.lock();
    let current = st.docs.get(&p.name).map(|d| d.version);
    if current != Some(p.version) {
        return Err(conflict(&p.name, p.version, current.unwrap_or(0)));
    }
    st.docs
        .delete(&core.paths.state, &p.name, p.version)
        .map_err(|e| RpcError::internal(format!("cannot delete document: {e}")))?;
    core.doc_event(&mut st, &p.name, json!({"name": p.name, "version": 0}), None);
    Ok(DocDeleteResult { removed: p.name })
}

pub(super) async fn doc_list(core: Ctx<'_>, p: DocListParams) -> Result<DocListResult, RpcError> {
    let docs = core.lock().docs.list(&p.prefix);
    Ok(DocListResult { docs })
}

fn conflict(name: &str, requested: u64, current: u64) -> RpcError {
    let message = if current == 0 && requested == 0 {
        format!("document {name:?} is absent")
    } else {
        format!("document {name:?} is at version {current}, not {requested}")
    };
    RpcError::new("conflict", message, "read doc.get and retry with its version")
}
