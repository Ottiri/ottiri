"""Linux only: new versions of Ottiri, from an update server on this machine or from a folder
beside the running build, for this computer, a Ring Host and an SSH Host.

The newer builds are copies of the pair with another build stamp. SIGN is the example `sign` of
the crate `ottiri-release` (feature `test-sign`), with a key made for this run. Like `ring.py` it
needs `WORKERD` and `OTTIRI_RELAY_DIR`."""
import argparse
import functools
import http.server
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
import uuid

from host_client import ProtocolClient
from pair import state_of, stop, wait_for
from ring import Machine, Relay, below, form
from settings import build, host_program, update, window_program
from workspace import Desk, add_host, folders, second_host

TOOL = Path(__file__).parents[3]/'tools/ottiri'
SIGN = None
# **Update all**, above the list.
ALL = 925, 192


class Server:
    """What get.ottiri.com is for the released programs."""
    def __init__(self, tmp):
        self.root, self.asked = tmp/'served', []
        self.root.mkdir()
        sp.run([SIGN, 'keygen', tmp/'key'], check=True, stdout=sp.DEVNULL)
        self.key = tmp/'key/update.key'
        # Like a release, the programs trust a second key too.
        sp.run([SIGN, 'keygen', tmp/'reserve'], check=True, stdout=sp.DEVNULL)
        self.reserve = tmp/'reserve/update.key'
        public = Path(f'{self.key}.pub')
        public.write_text(f"{public.read_text()} {Path(f'{self.reserve}.pub').read_text()}\n")
        server = self

        class Handler(http.server.SimpleHTTPRequestHandler):
            def do_GET(self):
                server.asked.append(self.path)
                super().do_GET()

            def log_message(self, *_):
                pass
        self.http = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Handler, directory=self.root))
        threading.Thread(target=self.http.serve_forever, daemon=True).start()
        self.setting = f'http://127.0.0.1:{self.http.server_port} {self.key}.pub'
        self.dead = f'http://127.0.0.1:9 {self.key}.pub'

    def publish(self, pair, *keys):
        signers = [word for key in keys or [self.key] for word in ('--sign', SIGN, key)]
        sp.run([sys.executable, TOOL, 'feed', pair, self.root, '--public', f'{self.key}.pub', '--unkeyed',
                *signers], check=True, stdout=sp.DEVNULL)

    def programs(self):
        """The programs somebody downloaded since the last question."""
        asked, self.asked = self.asked, []
        return sorted(path.rsplit('/', 1)[1] for path in asked if not path.endswith('.json'))


def look(desk, name):
    """Open Settings and wait for the answer about new versions."""
    desk.xd('key', 'ctrl+comma', 'sleep', '.3', 'key', 'Down')
    time.sleep(4)
    desk.shot(name)


def press(desk, row, name):
    """**Update** of one computer in the list."""
    update(desk, row)
    desk.shot(f'{name}-pressed')


def press_all(desk, name):
    desk.click(*ALL)
    desk.shot(f'{name}-pressed')


def endpoint_pid(desk):
    return int((state_of(desk.profile/'home')/'run/daemon.endpoint').read_bytes().splitlines()[0])


def pin(profile):
    return (profile/'xdg/state/host.build').read_bytes().split(b'\n')[1].decode()


def sha(file):
    return sp.check_output(['sha256sum', file], text=True).split()[0]


def reaches(one, two, folder, work, what, wait=60):
    """The Host of `two` runs the build in `folder`, and `one` types into its session there."""
    program = folder/'ottirid'
    wait_for(lambda: host_program(two) == program, what, one.window, seconds=wait)
    two.daemon = program
    pid = two.host_pid()

    def fresh():
        (one.tmp/'back').unlink(missing_ok=True)
        one.submit(f'echo $PWD $$ > {one.tmp}/back')
        time.sleep(.7)
        return (one.tmp/'back').exists() and (one.tmp/'back').read_text().split()
    where, shell = wait_for(fresh, f'{what}: its session', one.window)
    assert where == str(work) and below(int(shell), pid), (where, shell)
    assert pin(two.profile) == sha(program)
    return pid


class Agent:
    """A session of an agent on this computer. Its program does nothing; the test reports for it."""
    def __init__(self, desk):
        folder, = folders(desk.tmp, 'agent')
        self.host = ProtocolClient(desk.profile/'xdg/runtime/ottirid.sock')
        self.id = str(uuid.uuid4())
        self.host.request(1, {'t': 'term.open', 'spec': {
            'terminal': self.id, 'cwd': str(folder), 'agent': 'claude', 'shellMode': 'claude', 'cols': 80, 'rows': 24,
            'meta': {}}})
        wait_for((folder/'run').exists, 'the agent', desk.window)
        self.run = int((folder/'run').read_text().rsplit('.', 1)[1])

    def says(self, status):
        self.host.request(2, {'t': 'term.event', 'terminal': self.id, 'run': self.run, 'status': status})

    def end(self):
        self.host.request(3, {'t': 'term.close', 'terminal': self.id})
        self.host.close()


def ring(tmp, viewer, daemon, shots):
    server, relay, machines = Server(tmp), Relay(tmp), []
    idle, = folders(tmp, 'agents')
    (idle/'claude').write_text('#!/bin/sh\necho $OTTIRI_TERMINAL_ID > run.new; mv run.new run\nexec sleep 1000\n')
    (idle/'claude').chmod(0o755)
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
            machines[-1].env['OTTIRI_LOCAL_UPDATES'] = server.setting
            machines[-1].env['PATH'] = f'{idle}:{machines[-1].env["PATH"]}'
        one, two = machines
        source = one.daemon.parent
        builds, = folders(tmp, 'builds')
        work, = folders(two.tmp, 'riverbank')
        form(one, two, relay)
        one.create_on(1, work)
        look(one, 'u0-nothing-published')
        one.xd('key', 'Escape')

        # A description that somebody else signed offers nothing.
        first = build(source, builds/'first', b'1111111111aa', 5000)
        sp.run([SIGN, 'keygen', tmp/'foreign'], check=True, stdout=sp.DEVNULL)
        server.publish(first, tmp/'foreign/update.key')
        look(one, 'u1-foreign')
        press(one, 1, 'u1')
        time.sleep(1)
        assert host_program(two) == two.daemon and server.programs() == []
        one.xd('key', 'Escape')
        shutil.rmtree(server.root/'v1')
        print('PASS: a build with a foreign signature is not offered')

        # A key that these programs do not know signed it too, as while the key changes.
        server.publish(first, tmp/'foreign/update.key', server.key)
        old = two.host_pid()
        look(one, 'u2-offered')
        press(one, 1, 'u3')
        time.sleep(.5)
        one.shot('u4-working')
        one.xd('key', 'Escape')
        assert reaches(one, two, two.tmp/'1111111111aa', work, 'the Host updates itself') == old, 'another process'
        # Both programs, for the window of that computer too. Its old build stays.
        assert server.programs() == ['ottiri', 'ottirid']
        assert (two.tmp/'pair/ottirid').is_file() and host_program(one) == source/'ottirid'
        assert one.members() == two.members() == 4
        print('PASS: a Ring Host downloads the new version itself and goes on as the same process, in the Ring')
        print('PASS: one known signature among several is enough')

        # Update all. The other computer has no internet: this window sends it the build, and
        # updates this computer only after that.
        # Until then the new Host is watched, and one that ends would be given up.
        time.sleep(4)
        two.halt()
        two.env['OTTIRI_LOCAL_UPDATES'] = server.dead
        two.open()
        wait_for(lambda: window_program(two) == two.tmp/'1111111111aa/ottiri', 'the new window', two.window)
        second = build(source, builds/'second', b'2222222222aa', 10000)
        shutil.rmtree(server.root/'v1')
        server.publish(second, server.reserve)
        time.sleep(3)
        look(one, 'u5-second')
        window = one.window.pid
        press_all(one, 'u6')
        time.sleep(3)
        one.shot('u6-sending')
        assert host_program(one) == source/'ottirid', 'this computer did not wait'
        wait_for(lambda: host_program(two) == two.tmp/'2222222222aa/ottirid', 'the Host gets it from here', one.window,
                 seconds=120)
        wait_for(lambda: host_program(one) == one.tmp/'2222222222aa/ottirid', 'the update here', one.window)
        wait_for(lambda: window_program(one) == one.tmp/'2222222222aa/ottiri', 'the window here', one.window)
        assert one.window.pid == window
        one.daemon = one.tmp/'2222222222aa/ottirid'
        one.host_pid()
        focus(one)
        one.click(160, 192)
        reaches(one, two, two.tmp/'2222222222aa', work, 'its session from the new window')
        assert server.programs() == ['ottiri', 'ottirid'], 'one download, here'
        print('PASS: Update all: a Host without internet gets the new version from here, then this computer updates')
        print('PASS: the reserve key alone is enough')

        # Nobody has internet: a folder put beside this build is the new version, everywhere.
        third = build(source, one.tmp/'by-hand', b'3333333333aa', 15000)
        shutil.rmtree(server.root/'v1')
        agent = Agent(one)
        look(one, 'u9-by-hand')
        press_all(one, 'u10')
        # Nobody was asked about this one: it had nothing to do when the updates began.
        agent.says('working')
        one.xd('key', 'Escape')
        wait_for(lambda: host_program(two) == two.tmp/'3333333333aa/ottirid', 'the build put beside this one', one.window,
                 seconds=120)
        try:
            one.says('This computer is not updated yet: sessions work here now.')
        finally:
            assert host_program(one) == one.tmp/'2222222222aa/ottirid', 'the update interrupted an agent without a question'
        one.shot('u10-works-here')
        reaches(one, two, two.tmp/'3333333333aa', work, 'the build put beside this one')
        agent.end()
        print('PASS: without a server, a build put beside this one reaches the other computer')
        print('PASS: Update all leaves this computer alone when an agent started to work here meanwhile')

        # One that does not come up there: before it moved the profile, and right after.
        shutil.rmtree(third)
        kept = two.tmp/'3333333333aa'
        note = two.profile/'xdg/state/host.update-failed'
        for name, commit, later in (('dead', b'4444444444aa', 20000), ('killed', b'5555555555aa', 25000)):
            bad = build(source, one.tmp/name, commit, later)
            if name == 'dead':
                fail_to_serve(bad)
            look(one, f'u11-{name}')
            before = two.host_pid()
            # A build that fails there does not come here.
            press_all(one, f'u12-{name}') if name == 'dead' else press(one, 1, f'u12-{name}')
            if name == 'killed':
                new = two.tmp/f'{commit.decode()}/ottirid'
                wait_for(lambda: new.exists() and pin(two.profile) == sha(new), 'the move', one.window, seconds=120)
                os.kill(before, signal.SIGKILL)
            wait_for(lambda: host_program(two) == kept/'ottirid' and endpoint_pid(two) != before,
                     'the old Host again', one.window, seconds=120)
            time.sleep(4)
            one.shot(f'u13-{name}')
            one.xd('key', 'Escape')
            reaches(one, two, kept, work, 'the old Host again')
            assert 'does not work here' in note.read_text()
            assert one.members() == two.members() == 4
            assert host_program(one) == one.tmp/'2222222222aa/ottirid', 'this computer took a build that failed'
            shutil.rmtree(bad)
        print('PASS: a version that does not come up is undone there, and this window says so')
    finally:
        for machine in machines:
            if machine.xvfb.poll() is None:
                machine.shot('last')
            machine.close()
        relay.close()


def end_watchers(folder):
    """Kill whatever watches a Host below `folder`."""
    found = []
    for process in Path('/proc').glob('[0-9]*'):
        try:
            words = (process/'cmdline').read_bytes().split(b'\0')
        except OSError:
            continue
        if b'watch-over' in words and any(word.startswith(f'{folder}/'.encode()) for word in words):
            os.kill(int(process.name), signal.SIGKILL)
            found.append(process.name)
    return found


def fail_to_serve(folder):
    """The Host in `folder` says its version, and ends when it should do anything else."""
    (folder/'ottirid').rename(folder/'real')
    stamp = [line for line in sp.check_output(['strings', '-n', '20', folder/'real'], text=True).splitlines()
             if '@@OTTIRI-BUILD-V1:' in line][0]
    stamp = stamp[stamp.index('@@OTTIRI'):]
    (folder/'real').unlink()
    (folder/'ottirid').write_text(f'''#!/bin/sh
# {stamp[:stamp.index('@@', 2) + 2]}
case "$*" in
  --version) exit 0;;
  *) exit 7;;
esac
''')
    (folder/'ottirid').chmod(0o755)


def focus(desk):
    win = wait_for(desk.windows, 'the window', desk.window)[0]
    desk.xd('windowsize', '--sync', win, 1440, 900)
    desk.xd('windowfocus', '--sync', win)
    time.sleep(3)


def ssh(tmp, viewer, daemon, shots):
    """A Host without a window, reached over SSH only, whose PATH keeps naming the first build."""
    server = Server(tmp)
    desk = Desk(tmp, viewer, daemon, shots)
    desk.env['OTTIRI_LOCAL_UPDATES'] = server.setting
    tower, tools, builds = folders(tmp, 'tower', 'tools', 'builds')
    (tower/'work').mkdir()
    host = None
    try:
        host = second_host(desk, tower, tools, env={'OTTIRI_LOCAL_UPDATES': server.setting})
        desk.open()
        add_host(desk, 'tower')
        desk.create_on(1, tower/'work')
        first = build(desk.daemon.parent, builds/'first', b'1111111111aa', 5000)
        server.publish(first)
        look(desk, 's1-offered')
        press(desk, 1, 's2')
        new = tower/'1111111111aa/ottirid'
        program = lambda: Path(os.readlink(f'/proc/{host.pid}/exe'))
        wait_for(lambda: program() == new, 'the update over SSH', desk.window, seconds=60)
        assert host.poll() is None and server.programs() == ['ottirid'], 'a Host without a window needs none'
        desk.xd('key', 'Escape')

        def works():
            (tmp/'back').unlink(missing_ok=True)
            desk.submit(f'echo $PWD > {tmp}/back')
            time.sleep(.7)
            return (tmp/'back').exists()
        # The command on the PATH is still the first build.
        wait_for(works, 'the session after the update', desk.window)
        desk.shot('s3-updated')
        assert (tmp/'back').read_text().strip() == str(tower/'work')
        print('PASS: an SSH Host updates itself; the old command on the PATH still reaches it')

        # So does whatever starts the Host with that command.
        host.send_signal(signal.SIGTERM)
        host.wait(30)
        environment = {'PATH': '/usr/bin:/bin', 'SHELL': '/bin/sh', 'LANG': 'C.UTF-8', 'HOME': str(tower), 'LD_LIBRARY_PATH': desk.env.get('LD_LIBRARY_PATH', ''),
                       'OTTIRI_LOCAL_RELAY': '1'}
        command = [tower/'bin/ottirid', '--profile', tower/'.ottiri-local']
        host = sp.Popen([*command, 'serve'], cwd=tower, env=environment, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        wait_for(lambda: program() == new, 'the new build from the old command', host)
        wait_for(works, 'the session after the restart', desk.window)
        print('PASS: the old command starts the build that the profile was moved to')

        state = tower/'.ottiri-local/xdg/state'
        endpoint = state_of(tower/'.ottiri-local/home')/'run/daemon.endpoint'
        third = build(desk.daemon.parent, builds/'third', b'3333333333aa', 7000)
        server.publish(third)
        trial = tower/'3333333333aa/ottirid'

        def begin(name):
            """Update the Host; return once the profile moved, before anybody accepted it."""
            look(desk, f'{name}-offered')
            press(desk, 1, name)
            wait_for(lambda: trial.exists() and sha(trial) in (state/'host.build').read_text(), 'the move', desk.window,
                     seconds=60)
            assert (state/'host.trial').exists(), 'accepted too early'

        # The power fails right then: nobody watches any more, and the old command starts it.
        begin('s4-power')
        os.kill(host.pid, signal.SIGKILL)
        assert end_watchers(tower), 'nobody watched'
        host.wait()
        assert sha(trial) in (state/'host.build').read_text()
        host = sp.Popen([*command, 'serve'], cwd=tower, env=environment, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        wait_for(lambda: program() == new and sha(new) in (state/'host.build').read_text(), 'the way back', host)
        desk.xd('key', 'Escape')
        wait_for(works, 'the session after the power failure', desk.window, seconds=60)
        assert not (state/'host.trial').exists() and 'interrupted' in (state/'host.update-failed').read_text()
        print('PASS: an update that a crash or reboot interrupts is undone at the next start')

        # Somebody stops it in that moment, which is no failure and starts nothing.
        begin('s5-stop')

        def serves():
            with socket.socket(socket.AF_UNIX) as probe:
                try:
                    probe.connect(endpoint.read_text().split('\n')[1])
                    return True
                except (OSError, IndexError):
                    return False
        wait_for(serves, 'the new Host', host, seconds=30)
        assert (state/'host.trial').exists(), 'too late for this test'
        host.send_signal(signal.SIGTERM)
        host.wait(30)
        time.sleep(6)
        assert not serves() and sha(trial) in (state/'host.build').read_text() and not (state/'host.trial').exists()
        host = sp.Popen([*command, 'serve'], cwd=tower, env=environment, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        wait_for(lambda: program() == trial, 'the new build again', host)
        desk.xd('key', 'Escape')
        wait_for(works, 'the session after the stop', desk.window, seconds=60)
        print('PASS: a Host that somebody stops while it is on trial stays stopped, and is not undone')

        # The step by hand, typed into a session of that very Host.
        second = build(desk.daemon.parent, tower/'second', b'2222222222aa', 10000)
        (second/'ottiri').unlink()
        gone = os.pidfd_open(host.pid)
        desk.submit(f'export FROM_SESSION=1; HOME={tower} {second}/ottirid --profile {tower}/.ottiri-local update')
        assert select.select([gone], [], [], 60)[0], 'the old Host does not stop'

        def moved():
            try:
                pid = int(endpoint.read_bytes().splitlines()[0])
                return Path(os.readlink(f'/proc/{pid}/exe')) == second/'ottirid' and pid
            except (OSError, ValueError, IndexError):
                return None
        pid = wait_for(moved, 'the update by hand', desk.window, seconds=60)
        desk.hosts.append(os.pidfd_open(pid))
        now = Path(f'/proc/{pid}/environ').read_bytes().split(b'\0')
        assert b'FROM_SESSION=1' not in now and b'LANG=C.UTF-8' in now, 'the environment of the session'
        start = time.monotonic()
        wait_for(works, 'the session after the update by hand', desk.window, seconds=60)
        print(f'      its session came back after {time.monotonic() - start:.0f} s')
        print('PASS: `ottirid update` works, also from a session of the Host that it restarts')
    finally:
        if desk.xvfb.poll() is None:
            desk.shot('last')
        stop(host)
        desk.close()


def main():
    global SIGN
    parser = argparse.ArgumentParser()
    parser.add_argument('part', choices=['ring', 'ssh'])
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--sign', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    SIGN = args.sign
    if args.shots:
        args.shots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='ou-', dir='/tmp') as tmp:
        globals()[args.part](Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)


if __name__ == '__main__':
    main()
