//! Durable exit-fallback policy. Runtime environment, tty and process handles stay in the holder.

use crate::holder_proto::{Exit, FallbackPlan};
use crate::rpc::RpcError;
use crate::runtime::Core;
use crate::terminals::Terminal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const FEATURE: &str = "exit_fallback";
pub(crate) const READY_FEATURE: &str = "exit_fallback_ready";
pub(crate) const FENCED_RECOVERY_FEATURE: &str = "exit_fallback_fenced_recovery";

#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Shell argv as executed on the target machine, including the interactive/login options it supports.
    pub argv: Vec<String>,
    /// Use the core's base terminal environment; let the login shell source startup files.
    pub env_policy: EnvPolicy,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvPolicy {
    Login,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct Started {
    pub previous_pid: u32,
    pub exit: Exit,
}

impl Record {
    pub(crate) fn validate(&self, keep: bool) -> Result<(), RpcError> {
        if !crate::platform::EXIT_FALLBACK_SUPPORTED {
            return Err(RpcError::new("unsupported", "exit fallback needs a Linux holder", ""));
        }
        if !keep || self.argv.first().is_none_or(String::is_empty) || self.argv.iter().any(|a| a.contains('\0')) {
            return Err(RpcError::invalid_params("exit_fallback needs keep and a valid shell argv"));
        }
        Ok(())
    }

    pub(crate) fn plan(
        &self,
        core: &Core,
        id: u32,
        base: BTreeMap<String, String>,
        term: &Terminal,
        delay_ms: u64,
    ) -> FallbackPlan {
        let base = crate::api::child_env(base, BTreeMap::new());
        let identity = crate::api::terminal_identity(&base);
        let (mut env, _) = crate::api::terminal_env(core, id, &term.cwd, base, None);
        if let Some(scope) = &term.scope {
            env.insert(crate::sweep::VAR.into(), scope.clone());
        }
        FallbackPlan { record: self.clone(), env, identity, delay_ms, paused: term.input_fence.is_some() }
    }
}
