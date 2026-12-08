//! Opt-in terminal replies. A projected get serializes only the selected
//! facts; an acknowledgement does not clone a terminal for the reply.

use super::{Ctx, LabelParams, labels, record_or_removed, resolve};
use crate::rpc::RpcError;
use crate::terminals::{Public, Terminal};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize, JsonSchema)]
pub(super) struct GetParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    terminal: String,
    /// Who is calling; a parent looking at its child has seen its news.
    caller: Option<String>,
    /// Public top-level fields to return. Omit for the full record.
    #[schemars(with = "Option<Vec<TerminalField>>")]
    fields: Option<BTreeSet<TerminalField>>,
}

#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum GetResult {
    Record(Box<Public>),
    Selected(BTreeMap<&'static str, Value>),
}

// Keep the wire names and omission rules in step with the public record.
// The API test compares the allowed field names with the Terminal schema.
macro_rules! terminal_fields {
    ($($variant:ident: $field:ident $(unless $omit:path)?),+ $(,)?) => {
        #[derive(Deserialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord)]
        #[serde(rename_all = "snake_case")]
        enum TerminalField {
            Restartable,
            Recover,
            $($variant),+
        }

        impl TerminalField {
            fn add(self, t: &Terminal, record: &mut BTreeMap<&'static str, Value>) -> Result<(), serde_json::Error> {
                match self {
                    Self::Restartable => {
                        record.insert("restartable", t.restartable().into());
                    }
                    Self::Recover => {
                        if let Some(command) = t.recover_argv() {
                            record.insert("recover", serde_json::to_value(command)?);
                        }
                    }
                    $(Self::$variant => {
                        $(if $omit(&t.$field) {
                            return Ok(());
                        })?
                        record.insert(stringify!($field), serde_json::to_value(&t.$field)?);
                    })+
                }
                Ok(())
            }
        }
    };
}

terminal_fields! {
    Address: address,
    Name: name,
    Labels: labels,
    Argv: argv,
    Cwd: cwd,
    Keep: keep,
    ExitFallback: exit_fallback unless Option::is_none,
    ExitFallbackStarted: exit_fallback_started unless Option::is_none,
    Recovery: recovery unless Option::is_none,
    State: state,
    SleptAt: slept_at,
    SleepAfter: sleep_after,
    EffectiveSleepAfter: effective_sleep_after,
    SleepAfterSource: sleep_after_source,
    Hold: hold,
    WakeError: wake_error,
    WakeAttemptId: wake_attempt_id unless Option::is_none,
    Pid: pid,
    ExitCode: exit_code,
    Signal: signal,
    Reason: reason,
    CreatedMs: created_ms,
    FinishedMs: finished_ms,
    Screen: screen,
    Cols: cols,
    Rows: rows,
    Identity: identity,
    Status: status,
    StatusMs: status_ms,
    Records: records unless BTreeMap::is_empty,
    Turn: turn,
    Reported: reported,
    Title: title,
    Parent: parent,
    Notify: notify,
    DieWithParent: die_with_parent,
    Rm: rm,
    Template: template,
    FirstMessage: first_message unless Option::is_none,
    Submit: submit unless Option::is_none,
    Stop: stop unless Option::is_none,
    PasteGapMs: paste_gap_ms unless Option::is_none,
    Foreground: foreground unless Option::is_none,
}

pub(super) async fn terminal_get(core: Ctx<'_>, p: GetParams) -> Result<GetResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    core.saw(p.caller.as_deref(), id);
    let result = {
        let st = core.lock();
        record_or_removed(&st, id).and_then(|terminal| {
            let Some(fields) = p.fields else { return Ok(GetResult::Record(Box::new(Public(terminal.clone())))) };
            let mut selected = BTreeMap::new();
            for field in fields {
                field.add(terminal, &mut selected).map_err(|e| RpcError::internal(e.to_string()))?;
            }
            Ok(GetResult::Selected(selected))
        })
    };
    core.flush_observed().await?;
    result
}

#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum LabelResult {
    Record(Box<Public>),
    Confirmation(LabelConfirmation),
}

#[derive(Serialize, JsonSchema)]
pub(super) struct LabelConfirmation {
    address: String,
    changed: bool,
}

pub(super) async fn terminal_label(core: Ctx<'_>, p: LabelParams) -> Result<LabelResult, RpcError> {
    let local = crate::addr::local(&p.terminal, &core.info.id, &core.info.name)?;
    let result = {
        let mut st = core.lock();
        let id = st.reg.resolve(local)?;
        let previous = st.reg.label(id, &labels(&p.labels))?;
        let terminal = &st.reg.terminals[&id];
        let result = if p.return_record == Some(false) {
            LabelResult::Confirmation(LabelConfirmation {
                address: terminal.address.clone(),
                changed: previous.is_some(),
            })
        } else {
            LabelResult::Record(Box::new(Public(terminal.clone())))
        };
        if let Some(previous) = previous {
            let data = json!({"labels": terminal.labels});
            core.save_labels(&st, id);
            core.emit_from(&mut st, "labels", id, data, Some(&previous));
        }
        result
    };
    // An identical request may have raced a change still waiting on disk.
    core.flush_saved().await?;
    Ok(result)
}
