//! `ottirid inbox`: Pi's extension runs it inside a Pi Terminal. It prints every message from
//! the user as one line of JSON (`{"reply":…,"text":…}`). The extension answers each with its
//! `reply` on a line of its own once Pi has it. It ends with its standard input.

use crate::agent_client::{call, call_timeout, claim_from_env, CallError};
use ottiri_protocol::agent_control::{AgentOp, ErrorCode, InboxMessages, INBOX_WAIT_MAX_S};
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
    let [flag, socket] = args else {
        eprintln!("usage: ottirid inbox --socket PATH");
        return 2;
    };
    let claim = claim_from_env(&|name| std::env::var_os(name));
    let (true, Ok(Some(claim))) = (flag == "--socket", claim) else {
        eprintln!("ottiri: inbox works only inside a Terminal of Ottiri");
        return 2;
    };
    let socket = PathBuf::from(socket);
    let (accepted, answers) = channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(reply) = line.trim().parse::<Uuid>() {
                let _ = accepted.send(reply);
            }
        }
        // Pi is gone.
        std::process::exit(0);
    });
    let (mut taken, mut fresh) = (Vec::new(), true);
    loop {
        let op = AgentOp::Inbox {
            taken: taken.clone(),
            fresh,
            timeout_s: Some(INBOX_WAIT_MAX_S),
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
        (taken, fresh) = (Vec::new(), false);
        let got: InboxMessages = serde_json::from_value(answer).unwrap_or_default();
        for message in got.messages {
            let line = serde_json::to_string(&message).expect("a message serializes");
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                return 0;
            }
            drop(out);
            while let Ok(reply) = answers.recv_timeout(ACCEPT) {
                taken.push(reply);
                if reply == message.reply {
                    break;
                }
            }
        }
    }
}
