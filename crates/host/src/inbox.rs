//! `ottirid inbox`: an agent's extension runs it inside the agent's Terminal (Pi's does).
//!
//! It prints every message for the agent as one line of JSON, `InboxMessage`: `reply` is its
//! id, `text` what to say, `files` the pictures that go with it, `command` a command of the
//! agent's own to run, and `act` something else to do (`InboxAct`: stop, compact, a new
//! session). The extension writes the `reply` on a line of its own once the agent has the
//! message, with a `!` before it when the agent refused it.
//!
//! With `--acts` the extension knows `files`, `command` and `act`, and its first line is the
//! list of what the agent takes after a `/` ([`AgentCommand`] as JSON). Without it only texts
//! come. The program ends when its standard input does.

use crate::agent_client::{call, call_timeout, claim_from_env, CallError};
use ottiri_protocol::agent_control::{AgentOp, ErrorCode, InboxMessages, INBOX_WAIT_MAX_S};
use ottiri_protocol::msg::AgentCommand;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::Duration;
use uuid::Uuid;

/// How long Pi may take to accept a message.
const ACCEPT: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_secs(2);

pub fn inbox_cli(args: &[OsString]) -> i32 {
    let acts = args.get(2).is_some_and(|a| a == "--acts");
    let (Some([flag, socket]), true) = (args.get(..2), args.len() == 2 + usize::from(acts)) else {
        eprintln!("usage: ottirid inbox --socket PATH [--acts]");
        return 2;
    };
    let claim = claim_from_env(&|name| std::env::var_os(name));
    let (true, Ok(Some(claim))) = (flag == "--socket", claim) else {
        eprintln!("ottiri: inbox works only inside a Terminal of Ottiri");
        return 2;
    };
    let socket = PathBuf::from(socket);
    let (accepted, answers) = channel();
    let (offer, offers) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let (said, no) = match line.trim().strip_prefix('!') {
                Some(said) => (said, true),
                None => (line.trim(), false),
            };
            if let Ok(reply) = said.parse::<Uuid>() {
                let _ = accepted.send((reply, no));
            } else if let Ok(list) = serde_json::from_str::<Vec<AgentCommand>>(&line) {
                let _ = offer.send(list);
            }
        }
        // Pi is gone.
        std::process::exit(0);
    });
    let commands = acts.then(|| offers.recv_timeout(ACCEPT).unwrap_or_default());
    let (mut taken, mut refused, mut fresh) = (Vec::new(), Vec::new(), true);
    loop {
        let op = AgentOp::Inbox {
            taken: taken.clone(),
            refused: refused.clone(),
            fresh,
            timeout_s: Some(INBOX_WAIT_MAX_S),
            commands: commands.clone(),
        };
        let answer = match call(&socket, Some(&claim), &op, call_timeout(&op)) {
            Ok(answer) => answer,
            // Too much at once, or the Host is about to end: only for now.
            Err(CallError::Refused(e))
                if !matches!(
                    e.code,
                    ErrorCode::ShuttingDown | ErrorCode::RateLimited | ErrorCode::Busy
                ) =>
            {
                // An older Host, or a Terminal that ended: asking again changes nothing.
                return 1;
            }
            Err(_) => {
                std::thread::sleep(RETRY);
                continue;
            }
        };
        (taken, refused, fresh) = (Vec::new(), Vec::new(), false);
        let got: InboxMessages = serde_json::from_value(answer).unwrap_or_default();
        for message in got.messages {
            let line = serde_json::to_string(&message).expect("a message serializes");
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                return 0;
            }
            drop(out);
            while let Ok((reply, no)) = answers.recv_timeout(ACCEPT) {
                if no { &mut refused } else { &mut taken }.push(reply);
                if reply == message.reply {
                    break;
                }
            }
        }
    }
}
