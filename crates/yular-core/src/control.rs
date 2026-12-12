//! Keep commands responsive while the owner waits for a model, tool or disk.

use std::future::Future;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use yular_protocol::{ApprovalDecision, Command, Event};

use crate::actor::Hub;

pub(crate) struct Control {
    pub receiver: mpsc::UnboundedReceiver<Command>,
    pub hub: Arc<Hub>,
    pub cancel: CancellationToken,
    pub shutdown: bool,
    /// What is running, so that a refused command can say why.
    activity: Activity,
}

/// The two things that keep the session busy. Both refuse new input and
/// compaction requests, and both stop on `Interrupt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    /// A turn, which may itself compact the history between model calls.
    Turn,
    /// A compaction asked for with `Command::Compact`.
    Compaction,
}

impl Control {
    pub fn new(receiver: mpsc::UnboundedReceiver<Command>, hub: Arc<Hub>) -> Self {
        Self {
            receiver,
            hub,
            cancel: CancellationToken::new(),
            shutdown: false,
            activity: Activity::Turn,
        }
    }

    /// Starts a turn or a manual compaction with a fresh cancellation token.
    pub fn begin(&mut self, activity: Activity) {
        self.cancel = CancellationToken::new();
        self.activity = activity;
    }

    pub fn reject(&self, reason: &str) {
        self.hub.emit(Event::CommandRejected {
            reason: reason.to_owned(),
        });
    }

    fn running_command(&mut self, command: Option<Command>) {
        match command {
            Some(Command::Interrupt) => self.cancel.cancel(),
            Some(Command::Shutdown) | None => {
                self.shutdown = true;
                self.cancel.cancel();
            }
            Some(Command::SendInput { .. }) => self.reject(match self.activity {
                Activity::Turn => "a turn is already running; input is not queued",
                Activity::Compaction => {
                    "the conversation is being compacted; input is not queued, send it again \
                     once compacting has finished"
                }
            }),
            Some(Command::Compact) => self.reject(match self.activity {
                Activity::Turn => {
                    "a turn is running; compact the conversation after the turn has ended"
                }
                Activity::Compaction => "the conversation is already being compacted",
            }),
            Some(Command::ResolveApproval { .. }) => {
                self.reject("there is no matching pending approval request")
            }
        }
    }

    /// Provider futures may be dropped on cancellation; tools and disk writes
    /// must finish their cooperative cleanup/commit before their future drops.
    pub async fn wait<F: Future>(&mut self, future: F, interruptible: bool) -> Option<F::Output> {
        tokio::pin!(future);
        loop {
            tokio::select! {
                biased;
                command = self.receiver.recv(), if !self.shutdown => self.running_command(command),
                _ = self.cancel.cancelled(), if interruptible => return None,
                value = &mut future => return Some(value),
            }
        }
    }

    pub async fn approval(
        &mut self,
        request_id: &str,
        options: &[yular_permissions::RememberOption],
    ) -> Option<ApprovalDecision> {
        loop {
            tokio::select! {
                biased;
                command = self.receiver.recv(), if !self.shutdown => {
                    match command {
                        Some(Command::ResolveApproval { request_id: id, decision }) if id == request_id => {
                            if let ApprovalDecision::AllowAndRemember { option_id } = &decision {
                                if !options.iter().any(|option| option.id == *option_id) {
                                    self.reject("the remember option is not offered by this request");
                                    continue;
                                }
                            }
                            if self.cancel.is_cancelled() {
                                self.reject("the approval request was interrupted");
                                continue;
                            }
                            return Some(decision);
                        }
                        other => self.running_command(other),
                    }
                }
                _ = self.cancel.cancelled() => return None,
            }
        }
    }
}
