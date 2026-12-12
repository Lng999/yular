//! Permission checks, approval settlement and cooperative tool execution.

use std::panic::AssertUnwindSafe;

use futures::FutureExt;
use yular_permissions::{Request as PermissionRequest, Verdict};
use yular_protocol::{ApprovalDecision, ApprovalRequest, Event, ToolResult, ToolStatus, ToolUse};
use yular_tools::ToolContext;

use crate::{
    actor::Actor,
    permissions,
    turn::{result, tool_crashed},
};

impl Actor {
    pub(crate) async fn tool_call(
        &mut self,
        call: &ToolUse,
        tool: Option<std::sync::Arc<dyn yular_tools::Tool>>,
        summary: String,
    ) -> ToolResult {
        let Some(tool) = tool else {
            let names: Vec<_> = self.specs.iter().map(|spec| spec.name.as_str()).collect();
            return result(
                call,
                ToolStatus::Error,
                format!(
                    "There is no tool named '{}'. Available tools: {}.",
                    call.name,
                    if names.is_empty() {
                        "none".to_owned()
                    } else {
                        names.join(", ")
                    }
                ),
            );
        };
        let context = ToolContext {
            cwd: self.record.cwd.clone(),
            cancel: self.control.cancel.clone(),
        };
        let access =
            match std::panic::catch_unwind(AssertUnwindSafe(|| tool.access(&call.input, &context)))
            {
                Ok(access) => access,
                Err(payload) => return tool_crashed(call, &*payload, false),
            };
        let (access, access_info) = permissions::access(access);
        // Engine checks resolve paths; perform this filesystem work off the
        // runtime while leaving command processing with the actor.
        let engine = self.engine.clone();
        let name = call.name.clone();
        let worker = tokio::task::spawn_blocking(move || {
            engine.check(&PermissionRequest {
                tool: &name,
                access: &access,
            })
        });
        let verdict = match self.control.wait(worker, false).await {
            Some(Ok(verdict)) => verdict,
            _ => {
                return result(
                    call,
                    ToolStatus::Error,
                    "The permission check worker failed.",
                );
            }
        };
        if self.control.cancel.is_cancelled() {
            return result(
                call,
                ToolStatus::Cancelled,
                "The tool call was cancelled before it finished.",
            );
        }
        match verdict {
            Verdict::Deny { reason, .. } => return result(call, ToolStatus::Denied, reason),
            Verdict::Ask { options } => {
                // A stale answer from a previous actor must never settle a
                // different question after this saved session is reopened.
                let request_id = uuid::Uuid::now_v7().to_string();
                self.control.hub.emit(Event::ApprovalRequested {
                    request: ApprovalRequest {
                        request_id: request_id.clone(),
                        tool_use_id: call.id.clone(),
                        tool_name: call.name.clone(),
                        summary,
                        input: call.input.clone(),
                        access: access_info,
                        options: options.iter().map(permissions::option).collect(),
                    },
                });
                let Some(decision) = self.control.approval(&request_id, &options).await else {
                    return result(
                        call,
                        ToolStatus::Cancelled,
                        "The tool call was cancelled before it finished.",
                    );
                };
                if let ApprovalDecision::AllowAndRemember { option_id } = &decision {
                    let option = options
                        .iter()
                        .find(|option| option.id == *option_id)
                        .expect("validated approval option")
                        .clone();
                    let mut engine = self.engine.clone();
                    let worker = tokio::task::spawn_blocking(move || {
                        let saved = engine.remember(&option);
                        (engine, saved)
                    });
                    match self.control.wait(worker, false).await {
                        Some(Ok((engine, saved))) => {
                            self.engine = engine;
                            if let Err(error) = saved {
                                self.control.hub.emit(Event::Warning {
                                    message: format!(
                                        "The permission choice could not be saved: {error}"
                                    ),
                                });
                            }
                        }
                        _ => self.control.hub.emit(Event::Warning {
                            message: "The permission choice could not be saved: worker failed."
                                .into(),
                        }),
                    }
                }
                self.control.hub.emit(Event::ApprovalResolved {
                    request_id,
                    decision: decision.clone(),
                });
                if let ApprovalDecision::Deny { reason } = decision {
                    return result(
                        call,
                        ToolStatus::Denied,
                        match reason {
                            Some(reason) => format!(
                                "The user denied this tool call, so it did not run. Their reason: {reason}"
                            ),
                            None => "The user denied this tool call, so it did not run.".into(),
                        },
                    );
                }
            }
            Verdict::Allow { .. } => {}
        }
        if self.control.cancel.is_cancelled() {
            return result(
                call,
                ToolStatus::Cancelled,
                "The tool call was cancelled before it finished.",
            );
        }
        self.control.hub.emit(Event::ToolCallStarted {
            id: call.id.clone(),
        });
        // A panicking tool becomes a failed call instead of unwinding the
        // actor. The tool's future and its guards are still dropped normally,
        // so cleanup such as killing a child process happens as usual.
        let output = self
            .control
            .wait(
                AssertUnwindSafe(tool.call(call.input.clone(), &context)).catch_unwind(),
                false,
            )
            .await
            .expect("tool cleanup completes");
        if self.control.cancel.is_cancelled() {
            result(
                call,
                ToolStatus::Cancelled,
                "The tool call was cancelled before it finished; its effects may be partial.",
            )
        } else {
            match output {
                Ok(output) => result(
                    call,
                    if output.is_error {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    },
                    output.content,
                ),
                Err(payload) => tool_crashed(call, &*payload, true),
            }
        }
    }
}
