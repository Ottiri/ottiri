//! The real `ottirid` keeps an agent up to date, by the command that a person set for it. The
//! ways that belong to npm and other managers are tested in `crates/agent-updates`.
mod common;

use common::*;
use ottiri_protocol::LaunchSpec;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

fn until<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited in vain: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// An npm server that knows one newest version, whatever it is asked.
fn registry(newest: &'static str) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let body = json!({ "latest": newest }).to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}",
                body.len()
            );
            let _ = stream.write_all(format!("{head}\r\n\r\n{body}").as_bytes());
        }
    });
    address
}

fn agent(tools: &Path, version: &str) {
    let text = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && echo codex-cli {version} && exit\nread line\n"
    );
    let file = tools.join("codex.new");
    fs::write(&file, text).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(file, tools.join("codex")).unwrap();
}

fn serve(h: &TestHome, tools: &Path) -> (std::process::Child, DaemonGuard, Client) {
    let mut command = Command::new(bin());
    command.arg("--profile").arg(&h.profile().root).arg("serve");
    command
        .env("OTTIRI_LOCAL_RELAY", "1")
        .env("TEST_NPM_OF_OTTIRI", registry("1.1.0"));
    command.env("PATH", format!("{}:/usr/bin:/bin", tools.display()));
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().unwrap();
    let host = DaemonGuard::new(h);
    until("the Host", || {
        std::os::unix::net::UnixStream::connect(h.paths().socket).ok()
    });
    let mut c = Client::connect(&h.paths().socket);
    c.hello(range(1, 1));
    (child, host, c)
}

/// Codex in the answer of `agent_updates_info`, once this Host has looked.
fn codex(c: &mut Client) -> Option<Value> {
    let info = c.call("agent_updates_info", json!({})).unwrap();
    let mut agents = info["agents"].as_array()?.iter();
    let codex = agents.find(|it| it["agent"] == "codex")?.clone();
    (info["looking"] == false && codex["newest"] == "1.1.0").then_some(codex)
}

/// Neither with the switch off nor after a way back does a Host update an agent by itself, and a
/// person still can, by the command they set.
#[test]
fn an_update_that_a_person_does_not_want_waits_for_them() {
    for (on, held) in [(false, json!({})), (true, json!({ "codex": "1.1.0" }))] {
        let h = TestHome::new();
        // As npm installs it: also there the command of the person counts, not Ottiri's way.
        let (tools, ran) = (h.root().join("npm/bin"), h.root().join("ran"));
        let package = h.root().join("npm/lib/node_modules/@openai/codex");
        fs::create_dir_all(&tools).unwrap();
        fs::create_dir_all(&package).unwrap();
        agent(&package, "1.0.0");
        let lead = "../lib/node_modules/@openai/codex/codex";
        std::os::unix::fs::symlink(lead, tools.join("codex")).unwrap();
        let new = "sed -i.old s/1.0.0/1.1.0/ ";
        let line = format!(
            "{new}{}; echo ran >> {}",
            package.join("codex").display(),
            ran.display()
        );
        let kept =
            json!({ "on": on, "held": held, "commands": { "codex": [line] }, "replaced": [] });
        drop(ottiri_profile::prepare(&h.profile().root).unwrap());
        fs::write(
            h.profile().xdg_config.join("agent-updates.json"),
            kept.to_string(),
        )
        .unwrap();
        let (mut child, host, mut c) = serve(&h, &tools);
        // It looks again when asked, and only looks.
        c.call("agent_updates_now", json!({})).unwrap();
        let seen = until("a look", || codex(&mut c));
        assert_eq!(
            (&seen["version"], ran.exists()),
            (&json!("1.0.0"), false),
            "{on}: {seen}"
        );
        assert_eq!(seen["how"], "npm");
        c.call("agent_updates_now", json!({ "agent": "codex" }))
            .unwrap();
        let seen = until("the update", || codex(&mut c).filter(|_| ran.exists()));
        assert_eq!(seen["version"], "1.1.0", "{on}");
        drop(host);
        let _ = child.wait();
    }
}

#[test]
fn a_person_decides_how_an_agent_is_updated_and_open_sessions_go_on() {
    let h = TestHome::new();
    let tools = h.root().join("tools");
    fs::create_dir(&tools).unwrap();
    agent(&tools, "1.0.0");
    let (mut child, host, mut c) = serve(&h, &tools);

    let codex = |info: Value| {
        info["agents"]
            .as_array()?
            .iter()
            .find(|it| it["agent"] == "codex")
            .cloned()
    };
    let seen = until("the first look", || {
        let info = c.call("agent_updates_info", json!({})).unwrap();
        assert_eq!(info["on"], true);
        codex(info).filter(|it| it["newest"] == "1.1.0")
    });
    assert_eq!(
        (&seen["version"], &seen["can"]),
        (&json!("1.0.0"), &json!(false)),
        "{seen}"
    );

    let session = LaunchSpec {
        cwd: h.root().display().to_string(),
        agent: Some("codex".into()),
        ..Default::default()
    };
    c.open(Uuid::new_v4(), session);

    // What runs in a Terminal speaks to the Host as this account too, and sets nothing.
    let (script, said) = (h.root().join("ask.py"), h.root().join("said"));
    let text = format!(
        r#"import json, os, socket, struct
link = socket.socket(socket.AF_UNIX)
link.connect({:?})
def send(it):
    it = json.dumps(it).encode()
    link.sendall(struct.pack('>IB', len(it) + 1, 0) + it)
send({{'t': 'hello', 'protocol': {{'min': 1, 'max': 1}}, 'version': 'test', 'capabilities': []}})
send({{'t': 'call', 'id': 7, 'method': 'agent_updates_commands', 'params': {{'agent': 'codex', 'commands': ['true']}}}})
stream = link.makefile('rb')
while True:
    size, kind = struct.unpack('>IB', stream.read(5))
    body = stream.read(size - 1)
    if kind == 0 and json.loads(body).get('id') == 7:
        break
open({:?}, 'wb').write(body)
os.rename({:?}, {:?})
"#,
        h.paths().socket,
        said.with_extension("part"),
        said.with_extension("part"),
        said,
    );
    fs::write(&script, text).unwrap();
    let shell = Uuid::new_v4();
    c.open(shell, sh_spec(h.root()));
    c.attach(shell);
    c.input(shell, &format!("python3 {}\n", script.display()));
    let said = until("the answer inside the Terminal", || {
        fs::read_to_string(&said).ok()
    });
    assert!(said.contains("person_only"), "{said}");

    // A command that fails says why. The one that works is run once the person sets it.
    let set = |line: String| json!({ "agent": "codex", "commands": [line, ""] });
    c.call(
        "agent_updates_commands",
        set("echo no such mirror; exit 1".into()),
    )
    .unwrap();
    let failed = until("why it failed", || {
        codex(c.call("agent_updates_info", json!({})).unwrap())?["failed"]
            .as_str()
            .map(str::to_owned)
    });
    assert!(failed.contains("no such mirror"), "{failed}");
    let new = tools.join("codex.newer");
    fs::write(&new, "#!/bin/sh\necho codex-cli 1.1.0\n").unwrap();
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
    c.call(
        "agent_updates_commands",
        set(format!("mv {} {}/codex", new.display(), tools.display())),
    )
    .unwrap();
    let list = c.terminals_where(|list| list.iter().any(|it| it.older_agent.is_some()));
    let session = list.iter().find(|it| it.older_agent.is_some()).unwrap();
    assert_eq!(session.exit_code, None);
    let older = session.older_agent.clone().unwrap();
    assert_eq!(
        (older.runs.as_str(), older.installed.as_str()),
        ("1.0.0", "1.1.0")
    );
    let info = c.call("agent_updates_info", json!({})).unwrap();
    assert_eq!(codex(info).unwrap()["failed"], Value::Null);

    c.call("agent_updates_set", json!({ "on": false })).unwrap();
    // It starts again with what was set.
    drop(host);
    let _ = child.wait();
    let (mut child, host, mut c) = serve(&h, &tools);
    c.call("agent_updates_now", json!({})).unwrap();
    let seen = until("a look", || self::codex(&mut c));
    assert_eq!(seen["commands"].as_array().map(Vec::len), Some(1));
    let info = c.call("agent_updates_info", json!({})).unwrap();
    assert_eq!(info["on"], false);
    drop(host);
    let _ = child.wait();
}
