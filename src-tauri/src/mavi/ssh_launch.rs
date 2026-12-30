// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What starting one thread's agents on an ssh host takes, at first and again
//! after a dropped connection: the ssh command, the connection it runs over, and
//! the Mac's Claude sign-in when the host is set to use it.
//!
//! The sign-in is asked for anew for every agent, through the caller's
//! `sign_in` (the person's approval of this host, checked against the host as it
//! is now). Nothing here keeps a token once it was written to the host.

use super::session::{EndRemote, Session};
use super::ssh;
use crate::runner::mac_signin::Token;
use crate::runner::ssh::SshEnv;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// The Mac's sign-in for this thread's host now, `None` when it uses none.
pub(super) type SignIn = Box<dyn Fn() -> Result<Option<Token>, String> + Send + Sync>;

pub(super) struct SshLaunch {
    env: SshEnv,
    host: String,
    /// Marks every agent of this thread on the host ([`ssh::RemoteAgent`]).
    owner: String,
    sign_in: SignIn,
    /// Whether an agent of this thread was handed the sign-in.
    signed_in: AtomicBool,
    /// Counts the agents, so that a sign-in meant for an earlier one is told
    /// from the latest.
    starts: AtomicUsize,
    session: OnceLock<Weak<Session>>,
    /// The last trouble said in the thread: each retry would repeat it.
    said: Mutex<Option<String>>,
    /// Remote `waylode-hook` path confirmed by pre-launch probe, when present.
    remote_hook: Option<String>,
}

/// A sign-in on its way to the agent waiting at `pipe`.
pub(super) struct Handover {
    pipe: String,
    token: Token,
    start: usize,
}

impl SshLaunch {
    #[cfg(test)]
    pub(super) fn new(env: SshEnv, host: &str, sign_in: SignIn) -> Result<Arc<Self>, String> {
        Self::new_with_hook(env, host, sign_in, None)
    }

    pub(super) fn new_with_hook(
        env: SshEnv,
        host: &str,
        sign_in: SignIn,
        remote_hook: Option<String>,
    ) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            env,
            host: host.to_owned(),
            owner: ssh::new_uuid()?,
            sign_in,
            signed_in: AtomicBool::new(false),
            starts: AtomicUsize::new(0),
            session: OnceLock::new(),
            said: Mutex::new(None),
            remote_hook,
        }))
    }

    /// Where `dir` is on the host ([`ssh::resolve_agent_dir`]).
    pub(super) fn resolve_dir(
        &self,
        dir: &str,
        agent: &ssh::AgentProgram,
    ) -> Result<String, String> {
        ssh::resolve_agent_dir(&self.env, &self.host, dir, agent)
    }

    pub(super) fn program(&self) -> &std::path::Path {
        &self.env.ssh
    }

    /// The arguments ssh takes to start `program` in `dir`.
    pub(super) fn args(
        &self,
        dir: &str,
        program: &str,
        args: &[String],
        conversation: &str,
    ) -> Result<Vec<String>, String> {
        self.agent_args(dir, program, args, conversation, None, false)
    }

    fn agent_args(
        &self,
        dir: &str,
        program: &str,
        args: &[String],
        conversation: &str,
        signin_pipe: Option<&str>,
        again: bool,
    ) -> Result<Vec<String>, String> {
        let agent = ssh::RemoteAgent {
            conversation,
            owner: &self.owner,
        };
        let remote = ssh::remote_agent_command_with_hook(
            dir,
            program,
            args,
            &agent,
            signin_pipe,
            again,
            self.remote_hook.as_deref(),
        );
        ssh::agent_ssh_args(&self.env, &self.host, &remote)
    }

    /// The command that starts Claude Code, and the sign-in to hand it
    /// ([`Self::hand_over`]) once it runs. `again` for a reconnect.
    fn claude_command(
        &self,
        dir: &str,
        args: &[String],
        conversation: &str,
        again: bool,
    ) -> Result<(Command, Option<Handover>), String> {
        let start = self.starts.fetch_add(1, Ordering::AcqRel) + 1;
        let handover =
            match (self.sign_in)()? {
                Some(token) => Some(Handover {
                    pipe: ssh::make_signin_pipe(&self.env, &self.host)?,
                    token,
                    start,
                }),
                // It would run signed out, or as somebody else.
                None if self.signed_in.load(Ordering::Acquire) => return Err(
                    "This host no longer uses your Mac's sign-in, so the agent was not started \
                     there again."
                        .into(),
                ),
                None => None,
            };
        let pipe = handover.as_ref().map(|handover| handover.pipe.as_str());
        let args = self.agent_args(dir, "claude", args, conversation, pipe, again)?;
        let mut command =
            super::ssh_command(&self.env.ssh.to_string_lossy(), std::env::var_os("PATH"));
        command.args(args);
        if handover.is_some() {
            self.signed_in.store(true, Ordering::Release);
        }
        Ok((command, handover))
    }

    /// The first agent's command.
    pub(super) fn start_claude(
        &self,
        dir: &str,
        args: &[String],
        conversation: &str,
    ) -> Result<(Command, Option<Handover>), String> {
        self.claude_command(dir, args, conversation, false)
    }

    /// The command of an agent that takes the place of one whose connection
    /// dropped, signed in as that one was. What prevents it is said in the thread.
    pub(super) fn restart_claude(
        self: &Arc<Self>,
        dir: &str,
        args: &[String],
        conversation: &str,
    ) -> Result<Command, String> {
        let (command, handover) = self
            .claude_command(dir, args, conversation, true)
            .inspect_err(|why| self.say(why))?;
        // Written now, read once the agent's script is there: the write waits.
        if let Some(handover) = handover {
            self.hand_over(handover);
        }
        Ok(command)
    }

    /// Names the thread that `self` starts agents for, before its first sign-in
    /// is handed over.
    pub(super) fn attach(&self, session: &Arc<Session>) {
        let _ = self.session.set(Arc::downgrade(session));
    }

    /// Hands the sign-in over off the caller's thread. When it does not get
    /// there the thread says so, and the agent's script ends without starting the
    /// agent: at once when the host can still be told, else by itself after
    /// [`MAC_SIGNIN_WAIT_SECS`](crate::runner::launch::MAC_SIGNIN_WAIT_SECS).
    pub(super) fn hand_over(self: &Arc<Self>, handover: Handover) {
        let launch = Arc::clone(self);
        let started = crate::supervisor::spawn_one_of_many("mavi-signin", "mavi", move || {
            let Handover { pipe, token, start } = handover;
            let sent = ssh::deliver_signin(&launch.env, &launch.host, &pipe, &token);
            drop(token);
            if let Err(why) = sent {
                // A later agent has a sign-in of its own on the way.
                if launch.starts.load(Ordering::Acquire) == start {
                    launch.say(&format!(
                        "Your Mac's sign-in did not reach the host, so the agent there does not start: {why}"
                    ));
                }
            }
        });
        if let Err(why) = started {
            self.say(&format!(
                "Your Mac's sign-in could not be sent, so the agent on the host does not start: {why}"
            ));
        }
    }

    /// Ends this thread's agents on the host.
    pub(super) fn end(&self) -> EndRemote {
        let (env, host, owner) = (self.env.clone(), self.host.clone(), self.owner.clone());
        Box::new(move |uploads| ssh::end_remote_agents_in_env(&env, &host, &owner, uploads))
    }

    fn say(&self, text: &str) {
        let mut said = self.said.lock().unwrap_or_else(|p| p.into_inner());
        if said.as_deref() == Some(text) {
            return;
        }
        *said = Some(text.to_owned());
        match self.session.get().and_then(Weak::upgrade) {
            Some(session) => session.notice(text),
            None => log::warn!(target: "mavi", "{text}"),
        }
    }
}
