//! The Host answers what a program asks its terminal. The programs read their own PTY input.

mod common;

use common::*;
use ottiri_host::server::{TestHook, TestPoint};
use ottiri_protocol::msg::ClientMsg;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use uuid::Uuid;

fn client(server: &ottiri_host::server::ServerHandle) -> Client {
    let mut client = Client::connect(&server.socket);
    client.hello(range(1, 1));
    client
}

#[test]
fn status_position_and_device_attributes_are_answered() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-basics",
        r#"stty raw -echo
hex() { dd bs=1 count="$1" 2>/dev/null | od -An -tx1 | tr -d ' \n'; }
printf '\033[5n'
printf '\r\nDSR:%s\r\n' "$(hex 4)"
printf '\033[4;7H\033[6n'
printf '\r\nCPR:%s\r\n' "$(hex 6)"
printf '\033[c'
printf '\r\nDA:%s\r\n' "$(hex 9)"
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);
    desktop.output_until(terminal, "DSR:1b5b306e");
    desktop.output_until(terminal, "CPR:1b5b343b3752");
    desktop.output_until(terminal, "DA:1b5b3f36323b323263");
}

#[test]
fn default_color_queries_use_ghostty_replies() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-colors",
        r#"stty raw -echo min 0 time 5
printf '\033]10;?\007'
fg=$(dd bs=64 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
printf '\033]11;?\007'
bg=$(dd bs=64 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
printf '\r\nFG:%s\r\nBG:%s\r\n' "$fg" "$bg"
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);

    desktop.output_until(
        terminal,
        "FG:1b5d31303b7267623a656465642f663366332f6565656507",
    );
    desktop.output_until(
        terminal,
        "BG:1b5d31313b7267623a313031302f313731372f3138313807",
    );
}

#[test]
fn a_query_split_across_live_output_reads_gets_one_reply() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-split",
        r#"stty raw -echo
printf '\033['
sleep .05
printf '6n'
reply=$(dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \n')
printf '\r\nSPLIT:%s\r\n' "$reply"
stty min 0 time 3
extra=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
[ -z "$extra" ] && printf 'ONE_REPLY\r\n' || printf 'DOUBLE:%s\r\n' "$extra"
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);

    desktop.output_until(terminal, "SPLIT:1b5b313b3152");
    let output = desktop.output_until(terminal, "ONE_REPLY");
    assert!(!output.windows(7).any(|window| window == b"DOUBLE:"));
}

#[test]
fn mode_2048_reports_initial_and_resized_geometry() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-size",
        r#"stty raw -echo
hex15() { dd bs=1 count=15 2>/dev/null | od -An -tx1 | tr -d ' \n'; }
printf '\033[?2048h'
printf '\r\nINITIAL_SIZE:%s\r\n' "$(hex15)"
printf 'WAIT_RESIZE\r\n'
printf 'RESIZED:%s\r\n' "$(hex15)"
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);
    desktop.output_until(terminal, "INITIAL_SIZE:1b5b34383b32343b38303b303b3074");
    desktop.output_until(terminal, "WAIT_RESIZE");

    desktop.resize(terminal, 90, 30);
    desktop.output_until(terminal, "RESIZED:1b5b34383b33303b39303b303b3074");
}

#[test]
fn concurrent_reply_sources_keep_order_during_input_contention() {
    let home = TestHome::new();
    let terminal = Uuid::new_v4();
    // reply reached, release reply, ordinary input reached, release ordinary input.
    let gate = Arc::new((Mutex::new([false; 4]), Condvar::new()));
    let held = gate.clone();
    let server = start(&home, |cfg| {
        cfg.test_hook = Some(TestHook(Arc::new(move |id, point| {
            if id != terminal {
                return false;
            }
            let (reached, release) = match point {
                TestPoint::ReplyDrain => (0, 1),
                TestPoint::InputLocked => (2, 3),
                _ => return false,
            };
            let (lock, cv) = &*held;
            let mut state = lock.lock().unwrap();
            state[reached] = true;
            cv.notify_all();
            while !state[release] {
                state = cv.wait(state).unwrap();
            }
            false
        })));
    });
    let program = home.script(
        "query-order",
        r#"stty raw -echo
hex15() { dd bs=1 count=15 2>/dev/null | od -An -tx1 | tr -d ' \n'; }
printf '\033[?2048h'
first=$(hex15)
second=$(hex15)
printf '\r\nORDER:%s:%s\r\n' "$first" "$second"
exec sleep 1000"#,
    );
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);

    {
        let (lock, cv) = &*gate;
        let mut state = lock.lock().unwrap();
        while !state[0] {
            state = cv.wait(state).unwrap();
        }
    }
    let mut resizer = client(&server);
    resizer.resize(terminal, 90, 30);
    let mut contender = client(&server);
    contender.input(terminal, "");
    {
        let (lock, cv) = &*gate;
        let mut state = lock.lock().unwrap();
        while !state[2] {
            state = cv.wait(state).unwrap();
        }
        state[1] = true;
        cv.notify_all();
    }
    // The ordered drainer now contends on `input`; it must wait, not drop the CPR.
    std::thread::sleep(Duration::from_millis(50));
    {
        let (lock, cv) = &*gate;
        let mut state = lock.lock().unwrap();
        state[3] = true;
        cv.notify_all();
    }

    desktop.output_until(
        terminal,
        "ORDER:1b5b34383b32343b38303b303b3074:1b5b34383b33303b39303b303b3074",
    );
}

#[test]
fn query_flood_cannot_block_live_output_drain() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-flood",
        r#"stty raw -echo
n=0
while [ "$n" -lt 5000 ]; do
    printf '\033[5n'
    n=$((n + 1))
done
printf '\r\nFLOOD_DRAINED\r\n'
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut desktop = client(&server);
    desktop.open(terminal, raw_spec(&home.project("p"), &program));
    desktop.attach(terminal);

    desktop.output_until(terminal, "FLOOD_DRAINED");
}

#[test]
fn detached_live_query_is_answered_but_reattach_projection_is_not() {
    let home = TestHome::new();
    let server = start(&home, |_| {});
    let program = home.script(
        "query-detached",
        r#"stty raw -echo
sleep .15
printf '\033[5n'
reply=$(dd bs=1 count=4 2>/dev/null | od -An -tx1 | tr -d ' \n')
printf '\r\nDETACHED:%s\r\n' "$reply"
while [ "$(stty size)" = "24 80" ]; do sleep .02; done
printf 'REATTACHED_CHECK\r\n'
stty min 0 time 5
extra=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n')
[ -z "$extra" ] && printf 'PROJECTION_SILENT\r\n' || printf 'PROJECTION_REPLIED:%s\r\n' "$extra"
exec sleep 1000"#,
    );
    let terminal = Uuid::new_v4();
    let mut owner = client(&server);
    owner.open(terminal, raw_spec(&home.project("p"), &program));
    std::thread::sleep(Duration::from_millis(350));

    let mut first_viewer = client(&server);
    first_viewer.attach(terminal);
    first_viewer.output_until(terminal, "DETACHED:1b5b306e");
    first_viewer
        .request(&ClientMsg::TermDetach { terminal })
        .unwrap();

    let mut second_viewer = client(&server);
    second_viewer.attach(terminal);
    second_viewer.resize(terminal, 81, 24);
    second_viewer.output_until(terminal, "REATTACHED_CHECK");
    let output = second_viewer.output_until(terminal, "PROJECTION_SILENT");
    assert!(!output
        .windows(b"PROJECTION_REPLIED:".len())
        .any(|window| window == b"PROJECTION_REPLIED:"));
}
