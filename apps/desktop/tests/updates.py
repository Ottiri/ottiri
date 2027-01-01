"""Linux, and `ring` on Windows too: new versions of Ottiri, from an update server on this machine or from a folder
beside the running build, for this computer (`here`), a Ring Host and an SSH Host.

The newer builds are copies of the pair with another build stamp. SIGN is the example `sign` of
the crate `ottiri-release` (feature `test-sign`), with a key made for this run. Like `ring.py` it
needs `WORKERD` and `OTTIRI_RELAY_DIR`."""
import argparse
import contextlib
import functools
import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import threading
import time
import uuid

from endpoint import connect
from host_client import ProtocolClient, stop_group
from pair import state_of, stop, wait_for
from ring import Machine, Relay, below, form
from settings import HOST, STAMP, WINDOW, build, host_program, own_windows, runs, update, window_program
from workspace import HERE, MAC, WINDOWS, Desk, add_host, arguments, environment_of, folders, second_host
from workspace import program as program_of

TOOL = Path(__file__).parents[3]/'tools/ottiri'
SIGN = None
# What a computer with a window downloads.
ALL_PROGRAMS = sorted([WINDOW, HOST, *(['conpty.dll', 'OpenConsole.exe'] if WINDOWS else [])])
# **Update all**, above the list.
ALL = 925, 192
# The buttons of the message over the terminal.
ANSWER, LATER = (1090, 142), (1000, 142)


class Server:
    """What get.ottiri.com is for the released programs."""
    def __init__(self, tmp):
        self.root, self.asked = tmp/'served', []
        # How many seconds a program takes, and after which part of it the connection ends.
        self.slow, self.cut = 0, None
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

            def copyfile(self, source, target):
                if self.path.endswith('.json'):
                    return super().copyfile(source, target)
                data = source.read()
                for at in range(100):
                    if server.cut is not None and at >= server.cut:
                        return
                    with contextlib.suppress(OSError): # The window was closed.
                        target.write(data[len(data)*at//100:len(data)*(at + 1)//100])
                    time.sleep(server.slow/100)

            def log_message(self, *_):
                pass
        self.handler, self.http = functools.partial(Handler, directory=self.root), None
        self.open()
        self.setting = f'http://127.0.0.1:{self.http.server_port} {self.key}.pub'
        self.dead = f'http://127.0.0.1:9 {self.key}.pub'

    def open(self):
        port = self.http.server_port if self.http else 0
        self.http = http.server.ThreadingHTTPServer(('127.0.0.1', port), self.handler)
        threading.Thread(target=self.http.serve_forever, daemon=True).start()

    def gone(self):
        """Nobody answers at its address any more, and what was on its way ends."""
        self.http.shutdown()
        self.http.server_close()
        self.cut = 0

    def publish(self, pair, *keys):
        if MAC and not pair.match('Ottiri.app/Contents/MacOS'): # What is published there is an app.
            contents = Path(tempfile.mkdtemp(dir=self.root.parent))/'Ottiri.app/Contents'
            shutil.copytree(pair, contents/'MacOS')
            for part in ('Info.plist', 'Resources/ottiri.icns', '_CodeSignature/CodeResources'):
                (contents/part).parent.mkdir(exist_ok=True)
                (contents/part).write_text(part)
            pair = contents/'MacOS'
        signers = [word for key in keys or [self.key] for word in ('--sign', SIGN, key)]
        sp.run([sys.executable, TOOL, 'feed', pair, self.root, '--public', f'{self.key}.pub', '--unkeyed',
                *signers], check=True, stdout=sp.DEVNULL)

    def programs(self):
        """The programs somebody downloaded since the last question."""
        asked, self.asked = self.asked, []
        return sorted(path.rsplit('/', 1)[1] for path in asked if not path.endswith('.json'))


def accepted(desk, what):
    """The new Host of this computer is not on trial any more, and was not undone."""
    state = desk.profile/'xdg/state'
    wait_for(lambda: not (state/'host.trial').exists(), f'{what} is accepted', seconds=60)
    assert not (state/'host.update-failed').exists(), (state/'host.update-failed').read_text()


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
    return hashlib.sha256(Path(file).read_bytes()).hexdigest()


def reaches(one, two, folder, work, what, wait=60):
    """The Host of `two` runs the build in `folder`, and `one` types into its session there."""
    program = folder/HOST
    wait_for(lambda: host_program(two) == program, what, one.window, seconds=wait)
    two.daemon = program
    pid = two.host_pid()

    def fresh():
        (one.tmp/'back').unlink(missing_ok=True)
        one.ready()
        one.submit(f'echo {HERE} > {one.tmp}/back')
        time.sleep(.7)
        return (one.tmp/'back').exists() and (one.tmp/'back').read_text().split()
    where, shell = wait_for(fresh, f'{what}: its session', one.window)
    assert Path(where) == Path(str(work)) and below(int(shell), pid), (where, shell)
    assert pin(two.profile) == sha(program)
    return pid


def idle_agent(folder):
    """An agent `claude` that says who it is and waits."""
    if WINDOWS:
        from startup_failure import COMPILER
        (folder/'claude.cs').write_text('''using System; using System.IO;
class Agent { static void Main() {
File.WriteAllText("run.new", Environment.GetEnvironmentVariable("OTTIRI_TERMINAL_ID")); File.Move("run.new", "run");
System.Threading.Thread.Sleep(1000000); } }''')
        sp.run([COMPILER, '/nologo', f'/out:{folder/"claude.exe"}', str(folder/'claude.cs')], check=True)
        return
    (folder/'claude').write_text('#!/bin/sh\necho $OTTIRI_TERMINAL_ID > run.new; mv run.new run\nexec sleep 1000\n')
    (folder/'claude').chmod(0o755)


def followed(desk, folder, what):
    """The window goes on as the one in `folder`. On Windows that is another process."""
    if WINDOWS:
        desk.window.wait(60)
        desk.window = wait_for(lambda: desk.window_of(folder/WINDOW), what)
    wait_for(lambda: window_program(desk) == folder/WINDOW, what, desk.window)


class Agent:
    """A session of an agent on this computer. Its program does nothing; the test reports for it."""
    def __init__(self, desk, name='agent'):
        folder, = folders(desk.tmp, name)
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


def here(tmp, viewer, daemon, shots):
    """This computer: Ottiri can be used during the download, and restarts only when it is told to."""
    server, desk = Server(tmp), Desk(tmp, viewer, daemon, shots)
    desk.env['OTTIRI_LOCAL_UPDATES'] = server.setting
    source = desk.daemon.parent
    river, harbour, builds = folders(tmp, 'riverbank', 'harbour', 'builds')
    new = tmp/'1111111111aa'
    parts = lambda: list(tmp.glob('.ottiri-part-*'))
    try:
        desk.open()
        desk.create(river)
        server.publish(build(source, builds/'first', b'1111111111aa', 5000))

        def begin(name):
            look(desk, f'{name}-offered')
            update(desk)
            wait_for(parts, 'the download', desk.window)

        def untouched():
            assert host_program(desk) == source/HOST and window_program(desk) == source/WINDOW

        server.slow = 15
        begin('h0')
        desk.shot('h0-downloading')
        desk.xd('key', 'Escape', 'sleep', '.3')
        assert desk.shell()[0] == river
        desk.create(harbour)
        assert desk.shell()[0] == harbour and parts()
        desk.shot('h1-works')
        small(desk, 'h1-small')
        print('PASS: Settings closes during a download, and sessions can be used and started')

        desk.window.terminate()
        desk.window.wait(10)
        assert not parts() and not new.exists()
        assert host_program(desk) == source/HOST
        desk.open()
        print('PASS: the window closes during a download and leaves nothing of it')

        server.slow = 10
        begin('h2')
        desk.xd('key', 'Escape')
        server.gone()
        desk.says('Ottiri was not updated. The download stopped')
        desk.shot('h2-failed')
        small(desk, 'h2-small')
        untouched()
        assert not parts() and not new.exists()
        # The look for versions after that fails too. The window's own build is no update.
        time.sleep(3)
        desk.click(*ANSWER)
        desk.says(f'Ottiri was not updated. 127.0.0.1:{server.http.server_port} cannot be reached')
        desk.shot('h2-gone')
        untouched()
        time.sleep(3)
        server.open()
        server.slow, server.cut = 6, None
        server.programs()
        desk.click(*ANSWER)
        wait_for(parts, 'the second try', desk.window)
        print('PASS: a download that fails says so with Settings closed, and the next try works')

        # The same in a second window, which waits for the first.
        first, = desk.windows()
        second = sp.Popen(desk.command, env=desk.env, cwd=tmp)
        try:
            other, = wait_for(lambda: [it for it in desk.windows() if it != first], 'the second window', second)
            desk.xd('windowsize', '--sync', other, 1440, 900, 'windowraise', other, 'windowfocus', '--sync', other)
            look(desk, 'h3-second')
            update(desk)
            desk.shot('h3-second-waits')
            desk.says(f'{version(desk)} is ready.', desk.window)
            wait_for(new.exists, 'the build', desk.window)
            time.sleep(4)
            desk.xd('key', 'Escape')
            desk.shot('h3-second-after')
            assert not desk.holds(f'{version(desk)} is ready.', second), 'the message in both windows'
        finally:
            stop(second)
        desk.xd('windowfocus', '--sync', first)
        assert server.programs() == ALL_PROGRAMS, 'one download'
        # It takes no keys: what is typed goes to the session.
        assert desk.shell()[0] in (river, harbour)
        desk.shot('h4-ready')
        small(desk, 'h4-small')
        untouched()
        desk.click(*LATER)
        desk.shot('h5-later')
        desk.window.terminate()
        desk.window.wait(10)
        desk.open()
        desk.says('Update ready')
        desk.shot('h6-reopened')
        small(desk, 'h6-small')
        look(desk, 'h7-settings')
        untouched()
        update(desk)
        runs(desk, new, 'the update')
        assert server.programs() == [], 'downloaded twice'
        print('PASS: the update waits for its answer, also in the next window, and is downloaded once')

        # It was damaged while it waited. Nothing touches that folder: it could be anybody's.
        server.slow = 1
        server.publish(build(source, builds/'second', b'2222222222aa', 10000))
        later = tmp/'2222222222aa'
        look(desk, 'h8-offered')
        update(desk)
        wait_for(later.exists, 'the next version', desk.window, seconds=30)
        time.sleep(3)
        desk.xd('key', 'Escape')
        server.programs()
        # First the window does not start, then the Host does not even say what it is.
        for name in (WINDOW, HOST, None):
            if name:
                os.truncate(later/name, 1000000)
            desk.click(*ANSWER)
            time.sleep(4)
            desk.says('The downloaded build is damaged. Delete this folder')
            assert desk.holds(str(later)), 'which folder'
            desk.shot(f'h8-damaged-{name}')
            assert host_program(desk) == new/HOST and window_program(desk) == new/WINDOW
            assert (later/WINDOW).stat().st_size == 1000000 and server.programs() == []
        small(desk, 'h8-small')
        shutil.rmtree(later)
        desk.click(*ANSWER)
        wait_for(later.exists, 'another download', desk.window, seconds=30)
        desk.says(f'{version(desk)} is ready.')
        assert server.programs() == ALL_PROGRAMS
        desk.shot('h9-again')
        desk.click(*ANSWER)
        runs(desk, later, 'the undamaged one')
        print('PASS: a build that was damaged while it waited is named, and downloaded again once it is deleted')
    finally:
        with contextlib.suppress(Exception):
            desk.shot('last')
        desk.close()


def version(desk):
    return json.loads(sp.check_output([desk.daemon, '--version'], text=True))['version']


def small(desk, name):
    """Pictures of the smallest window and of one between that and the usual one."""
    win = own_windows(desk)[0]
    desk.xd('windowsize', '--sync', win, 720, 480, 'sleep', 1)
    desk.shot(name)
    desk.xd('windowsize', '--sync', win, 960, 600, 'sleep', 1)
    desk.shot(f'{name}-middle')
    desk.xd('windowsize', '--sync', win, 1440, 900, 'sleep', 1)


def ring(tmp, viewer, daemon, shots):
    server, relay, machines = Server(tmp), Relay(tmp), []
    idle, = folders(tmp, 'agents')
    idle_agent(idle)
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
            machines[-1].env['OTTIRI_LOCAL_UPDATES'] = server.setting
            machines[-1].env['PATH'] = f'{idle}{os.pathsep}{machines[-1].env["PATH"]}'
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
        new = reaches(one, two, two.tmp/'1111111111aa', work, 'the Host updates itself')
        assert below(new, old) if WINDOWS else new == old, 'another process'
        # Both programs, for the window of that computer too. Its old build stays.
        assert server.programs() == ALL_PROGRAMS
        assert (two.tmp/'pair'/HOST).is_file() and host_program(one) == source/HOST
        assert one.members() == two.members() == 4
        print('PASS: a Ring Host downloads the new version itself and goes on in the Ring')
        print('PASS: one known signature among several is enough')

        # Update all. The other computer has no internet: this window sends it the build, and
        # says only after that that this computer can be updated.
        # Until then the new Host is watched, and one that ends would be given up.
        accepted(two, 'the first update')
        two.halt()
        two.env['OTTIRI_LOCAL_UPDATES'] = server.dead
        if WINDOWS: # The old program opens the new one and ends.
            two.window = sp.Popen(two.command, env=two.env, cwd=two.tmp)
        else:
            two.open()
        followed(two, two.tmp/'1111111111aa', 'the new window')
        if WINDOWS:
            focus(two)
            two.host_pid()
        second = build(source, builds/'second', b'2222222222aa', 10000)
        shutil.rmtree(server.root/'v1')
        server.publish(second, server.reserve)
        time.sleep(3)
        look(one, 'u5-second')
        window = one.window.pid
        began = time.monotonic()
        press_all(one, 'u6')
        time.sleep(3)
        one.shot('u6-sending')
        assert host_program(one) == source/HOST, 'this computer did not wait'
        wait_for(lambda: host_program(two) == two.tmp/'2222222222aa'/HOST, 'the Host gets it from here', one.window,
                 seconds=300 if WINDOWS else 120)
        print(f'NOTE sent and changed after {time.monotonic() - began:.0f} s')
        one.xd('key', 'Escape')
        one.says(f'{version(one)} is ready.')
        one.shot('u7-ready')
        time.sleep(3)
        assert host_program(one) == source/HOST, 'this computer did not ask'
        one.click(*ANSWER)
        wait_for(lambda: host_program(one) == one.tmp/'2222222222aa'/HOST, 'the update here', seconds=60)
        followed(one, one.tmp/'2222222222aa', 'the window here')
        assert WINDOWS or one.window.pid == window
        one.daemon = one.tmp/'2222222222aa'/HOST
        one.host_pid()
        focus(one)
        one.click(160, 192)
        reaches(one, two, two.tmp/'2222222222aa', work, 'its session from the new window')
        accepted(two, 'the second update')
        assert server.programs() == ALL_PROGRAMS, 'one download, here'
        print('PASS: Update all: a Host without internet gets the new version from here, then this computer asks and updates')
        print('PASS: the reserve key alone is enough')

        # Nobody has internet: a folder put beside this build is the new version, everywhere.
        third = build(source, one.tmp/'by-hand', b'3333333333aa', 15000)
        shutil.rmtree(server.root/'v1')
        agent, there, agreed = Agent(one), Agent(two), Agent(two, 'agreed')
        agreed.says('working')
        look(one, 'u9-by-hand')
        press_all(one, 'u10')
        one.says('1 session is working. The update interrupts it.')
        one.xd('key', 'Tab', 'sleep', '.2', 'key', 'Return')
        # That one is done during the download. Nobody was asked about these, which begin now.
        agreed.says('finished')
        for it in (agent, there):
            it.says('working')
        one.xd('key', 'Escape')
        wait_for((two.tmp/'3333333333aa').exists, 'the build there', one.window, seconds=300 if WINDOWS else 120)
        one.says('3333333333aa is ready on ')
        one.shot('u10-works-there')
        assert host_program(two) == two.tmp/'2222222222aa'/HOST, 'the update interrupted an agent without a question'
        # Here there is a newer one meanwhile, and then none at all. That one still waits there.
        newer = build(source, one.tmp/'newer', b'3434343434aa', 17500)
        look(one, 'u10-newer')
        assert not one.holds('3434343434aa is ready on '), 'not there'
        one.xd('key', 'Escape')
        shutil.rmtree(newer)
        third.rename(one.tmp.parent/'aside')
        look(one, 'u10-none')
        one.xd('key', 'Escape', 'sleep', '.3')
        one.shot('u10-still-there')
        one.click(*ANSWER)
        one.shot('u10-question-there')
        one.xd('key', 'Tab', 'sleep', '.2', 'key', 'Return')
        there.host.close()
        agreed.host.close()
        wait_for(lambda: host_program(two) == two.tmp/'3333333333aa'/HOST, 'the build put beside this one', one.window,
                 seconds=120)
        one.xd('key', 'Escape')
        assert not (two.tmp/'3434343434aa').exists()
        (one.tmp.parent/'aside').rename(third)
        look(one, 'u10-back')
        one.xd('key', 'Escape')
        one.says('3333333333aa is ready.')
        one.shot('u10-ready')
        one.click(*ANSWER)
        one.says('1 session is working. The update interrupts it.')
        one.shot('u10-question-here')
        one.xd('key', 'Escape', 'sleep', '.3', 'key', 'Escape')
        time.sleep(1)
        assert host_program(one) == one.tmp/'2222222222aa'/HOST, 'the update interrupted an agent without a question'
        one.click(*LATER)
        reaches(one, two, two.tmp/'3333333333aa', work, 'the build put beside this one')
        agent.end()
        print('PASS: without a server, a build put beside this one reaches the other computer')
        print('PASS: the build that waits on another computer is the one that starts there')
        print('PASS: agents that started to work meanwhile, here or there, are not interrupted without a question')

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
                new = two.tmp/commit.decode()/HOST
                wait_for(lambda: new.exists() and pin(two.profile) == sha(new), 'the move', one.window, seconds=120)
                if WINDOWS:
                    import win
                    win.Handle(before).send(signal.SIGKILL)
                else:
                    os.kill(before, signal.SIGKILL)
            wait_for(lambda: host_program(two) == kept/HOST and endpoint_pid(two) != before,
                     'the old Host again', one.window, seconds=120)
            time.sleep(4)
            one.shot(f'u13-{name}')
            one.xd('key', 'Escape')
            if name == 'dead':
                one.says('4444444444aa is ready. ')
                one.shot('u13-told')
            reaches(one, two, kept, work, 'the old Host again')
            assert 'does not work here' in note.read_text()
            assert one.members() == two.members() == 4
            assert host_program(one) == one.tmp/'2222222222aa'/HOST, 'this computer took a build that failed'
            shutil.rmtree(bad)
        print('PASS: a version that does not come up is undone there, and this window says so')
    finally:
        for machine in machines:
            with contextlib.suppress(Exception):
                machine.shot('last')
            machine.close()
            if sys.exc_info()[0]:
                for log in [*machine.tmp.rglob('*.log'), *machine.tmp.rglob('host.update-failed')]:
                    print('LOG', machine.tmp.name, log.name, log.read_text(errors='replace')[-6000:])
        relay.close()


def end_watchers(folder):
    """Kill whatever watches a Host below `folder`."""
    found = []
    for pid in every_process():
        try:
            words = arguments(pid).replace('\\', '/').split('\0')
        except (OSError, AssertionError, ValueError):
            continue
        if 'watch-over' in words and any(word.startswith(f'{folder}/') for word in words):
            send(pid, signal.SIGKILL)
            found.append(pid)
    return found


def every_process():
    if WINDOWS:
        import win
        return win.everything()
    return list(map(int, sp.check_output(['ps', '-A', '-o', 'pid='], text=True).split()))


def send(pid, number):
    if WINDOWS:
        import win
        win.Handle(pid).send(number)
    else:
        os.kill(pid, number)


def fail_to_serve(folder):
    """The Host in `folder` says its version, and ends when it should do anything else."""
    if WINDOWS:
        from startup_failure import compiled
        stamp = STAMP.search((folder/HOST).read_bytes())[0]
        compiled(folder/HOST, 'if (words[0] == "--version") return 0; return 7;')
        with (folder/HOST).open('ab') as program:
            program.write(stamp)
        return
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
    win = wait_for(lambda: own_windows(desk), 'the window', desk.window)[0]
    desk.xd('windowsize', '--sync', win, 1440, 900)
    desk.xd('windowfocus', '--sync', win)
    time.sleep(3)


def ssh(tmp, viewer, daemon, shots):
    """A Host without a window, reached over SSH only, whose PATH keeps naming the first build."""
    server = Server(tmp)
    desk = Desk(tmp, viewer, daemon, shots)
    tmp = desk.tmp
    desk.env['OTTIRI_LOCAL_UPDATES'] = server.setting
    tower, tools, builds = folders(tmp, 'tower', 'tools', 'builds')
    (tower/'work').mkdir()
    host = None
    endpoint = state_of(tower/'.ottiri-local/home')/'run/daemon.endpoint'

    def serving():
        # On Windows the Host that an update started is another process.
        return int(endpoint.read_bytes().splitlines()[0]) if WINDOWS else host.pid

    def program():
        with contextlib.suppress(OSError, ValueError, IndexError):
            return program_of(serving())

    try:
        host = second_host(desk, tower, tools, env={'OTTIRI_LOCAL_UPDATES': server.setting})
        desk.open()
        add_host(desk, 'tower')
        desk.create_on(1, tower/'work')
        first = build(desk.daemon.parent, builds/'first', b'1111111111aa', 5000)
        server.publish(first)
        look(desk, 's1-offered')
        press(desk, 1, 's2')
        new = tower/'1111111111aa'/HOST
        wait_for(lambda: program() == new, 'the update over SSH', desk.window, seconds=60)
        assert host.poll() is None and server.programs() == [it for it in ALL_PROGRAMS if it != WINDOW], 'a Host without a window needs none'
        trial_file = tower/'.ottiri-local/xdg/state/host.trial'
        wait_for(lambda: not trial_file.exists(), 'the update is accepted', seconds=60)
        desk.xd('key', 'Escape')

        def works():
            (tmp/'back').unlink(missing_ok=True)
            desk.submit(f'echo {HERE} > {tmp}/back')
            time.sleep(.7)
            return (tmp/'back').exists()
        # The command on the PATH is still the first build.
        wait_for(works, 'the session after the update', desk.window)
        desk.shot('s3-updated')
        assert tower/'work' == Path((tmp/'back').read_text().split()[0])
        print('PASS: an SSH Host updates itself; the old command on the PATH still reaches it')

        # So does whatever starts the Host with that command.
        send(serving(), signal.SIGTERM)
        host.wait(30)
        environment = environment_of(tower, desk) | {'OTTIRI_LOCAL_RELAY': '1'}
        command = [tower/'bin'/HOST, '--profile', tower/'.ottiri-local']
        host = sp.Popen([*command, 'serve'], cwd=tower, env=environment, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        wait_for(lambda: program() == new, 'the new build from the old command', host)
        wait_for(works, 'the session after the restart', desk.window)
        print('PASS: the old command starts the build that the profile was moved to')

        state = tower/'.ottiri-local/xdg/state'
        third = build(desk.daemon.parent, builds/'third', b'3333333333aa', 7000)
        server.publish(third)
        trial = tower/'3333333333aa'/HOST

        def begin(name):
            """Update the Host; return once the profile moved, before anybody accepted it."""
            look(desk, f'{name}-offered')
            press(desk, 1, name)
            wait_for(lambda: trial.exists() and sha(trial) in (state/'host.build').read_text(), 'the move', desk.window,
                     seconds=60)
            assert (state/'host.trial').exists(), 'accepted too early'

        # The power fails right then: nobody watches any more, and the old command starts it.
        begin('s4-power')
        if WINDOWS: # There the old and the new Host are two programs, at times only the old one.
            assert end_watchers(tower), 'nobody watched'
            stop_group(host, force=True)
        else:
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
            try:
                connect(endpoint.read_text().split('\n')[1]).close()
                return True
            except (OSError, IndexError):
                return False
        wait_for(serves, 'the new Host', host, seconds=30)
        assert (state/'host.trial').exists(), 'too late for this test'
        send(serving(), signal.SIGTERM)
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
        (second/WINDOW).unlink()
        by_hand = f'{second}/{HOST} --profile {tower}/.ottiri-local update'
        if WINDOWS: # A session cannot outlive its Host there. It says so, and another terminal does it.
            before = serving()
            desk.submit(f'USERPROFILE={tower} {by_hand} > {tmp}/refused 2>&1')
            wait_for(lambda: 'inside a session' in (tmp/'refused').read_text() if (tmp/'refused').exists() else None,
                     'the refusal', desk.window)
            assert serving() == before and program() == trial
            sp.run(by_hand.split(), env=environment, cwd=tower, check=True, timeout=120)
        else:
            desk.submit(f'export FROM_SESSION=1; HOME={tower} {by_hand}')
        host.wait(60)

        def moved():
            with contextlib.suppress(OSError, ValueError, IndexError):
                pid = int(endpoint.read_bytes().splitlines()[0])
                return program_of(pid) == second/HOST and pid
        pid = wait_for(moved, 'the update by hand', desk.window, seconds=60)
        desk.watch(pid)
        if not WINDOWS: # Nothing there tells the environment of another program.
            now = sp.check_output(['ps', 'eww', '-o', 'command=', '-p', str(pid)], text=True).split()
            assert 'FROM_SESSION=1' not in now and 'LANG=C.UTF-8' in now, 'the environment of the session'
        start = time.monotonic()
        wait_for(works, 'the session after the update by hand', desk.window, seconds=60)
        print(f'      its session came back after {time.monotonic() - start:.0f} s')
        print('PASS: `ottirid update` works' + ('' if WINDOWS else ', also from a session of the Host that it restarts'))
    finally:
        with contextlib.suppress(Exception):
            desk.shot('last')
        with contextlib.suppress(OSError, ValueError, IndexError, UnboundLocalError):
            desk.watch(int(endpoint.read_bytes().splitlines()[0]))
        stop(host)
        desk.close()


def main():
    global SIGN
    parser = argparse.ArgumentParser()
    parser.add_argument('part', choices=['here', 'ring', 'ssh'])
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--sign', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    SIGN = args.sign.resolve()
    if args.shots:
        args.shots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='ou-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as tmp:
        globals()[args.part](Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)


if __name__ == '__main__':
    main()
