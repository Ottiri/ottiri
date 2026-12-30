"""Smoke for the real, isolated native pair. On Linux it starts its own Xvfb server; elsewhere only
the start of two windows at once is tested here, and the other tests have the rest."""
import argparse
import os
from pathlib import Path
import shutil
import signal
import subprocess as sp
import sys
import tempfile
import time
import uuid


def wait_for(check, description, *procs, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        for p in procs:
            if p.poll() is not None:
                raise RuntimeError(f'{p.args[0]} exited ({p.returncode}) waiting for {description}')
        result = check()
        if result:
            return result
        time.sleep(.05)
    raise TimeoutError(description)


def state_of(home):
    """Where the Host with this home keeps its state."""
    return home/'.ottiri'


def display_number(pipe):
    """What Xvfb reports. It ends itself when the pipe closes before its last byte, the newline."""
    text = b''
    while not text.endswith(b'\n'):
        part = os.read(pipe, 20)
        if not part:
            raise RuntimeError('Xvfb did not start')
        text += part
    return text.decode().strip()


def stop(p):
    if p is not None and p.poll() is None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except sp.TimeoutExpired:
            p.kill()
            p.wait()


def managed(root, viewer, daemon, env):
    profile = root / 'managed'
    command = [viewer, '--profile', str(profile)]
    endpoint = state_of(profile/'home')/'run/daemon.endpoint'
    windows = []
    owned = None

    def discover():
        if not endpoint.exists():
            return None
        pid = int(endpoint.read_bytes().splitlines()[0])
        try:
            if not Path(f'/proc/{pid}/exe').samefile(daemon):
                return None
            if int(Path(f'/proc/{pid}/stat').read_text().split()[3]) not in [p.pid for p in windows]:
                return None
            return os.pidfd_open(pid)
        except FileNotFoundError:
            return None

    def ready(p):
        return sp.run(['xdotool', 'search', '--onlyvisible', '--pid', str(p.pid)],
                      env=env, stdout=sp.DEVNULL).returncode == 0

    try:
        for attempt in range(2):
            windows = [sp.Popen(command, env=env, cwd=root) for _ in range(2)]
            owned = wait_for(discover, 'profile-owned Host', *windows)
            wait_for(lambda: all(ready(p) for p in windows), 'both workspace windows', *windows)
            before = endpoint.read_bytes()
            for window in windows:
                stop(window)
            sp.run(command+['list'], env=env, timeout=10, check=True)
            assert endpoint.read_bytes() == before
            signal.pidfd_send_signal(owned, signal.SIGKILL if attempt == 0 else signal.SIGTERM)
            import select
            assert select.select([owned], [], [], 10)[0], 'Host did not stop'
            os.close(owned)
            owned = None
        print('PASS: concurrent workspace startup, close all windows, Host crash and relaunch')
    finally:
        if owned is not None:
            try:
                signal.pidfd_send_signal(owned, signal.SIGTERM)
            except ProcessLookupError:
                pass
            os.close(owned)
        for p in windows:
            stop(p)


def together(root, viewer, daemon):
    """What `managed` tests, for Windows and the Mac."""
    from workspace import Desk
    desk = Desk(root, viewer, daemon, None)
    windows = []
    try:
        for number in (signal.SIGKILL, signal.SIGTERM):
            windows = [sp.Popen(desk.command, env=desk.env, cwd=root) for _ in range(2)]
            wait_for(lambda: len(desk.windows()) == 2, 'both workspace windows', *windows, seconds=30)
            host = desk.host_pid()
            for window in windows:
                stop(window)
            sp.run([*desk.command, 'list'], env=desk.env, timeout=10, check=True)
            assert desk.host_pid() == host, 'the Host ended with its windows'
            desk.signal_host(number)
            assert desk.host_ended(10), 'Host did not stop'
        print('PASS: concurrent workspace startup, close all windows, Host crash and relaunch')
    finally:
        for window in windows:
            stop(window)
        desk.close()


def user_mode(root, viewer, daemon, env):
    # Synthetic user profile only. Do not copy any actual login files or keys.
    home = Path(env['HOME'])
    (home/'.bashrc').write_text('printf "user-dotfile" > "$HOME/loaded"\n')
    profile = root / 'personal-test'
    flags = ['--user-shell-env', '--profile', str(profile)]
    # As inside a session of another Host.
    decoys = {f'OTTIRI_{name}': '/invalid/decoy' for name in
              ('TERMINAL_ID', 'TERMINAL_KEY', 'EVENT_SOCKET', 'EVENT_EXE', 'BROWSER_ID')}
    env = dict(env, SHELL='/bin/bash', NO_PROXY='localhost', **{'OTTIRI_LOCAL_RELAY': '1'} | decoys)
    host = sp.Popen([daemon, *flags, 'serve'], env=env, cwd=root)
    window = None
    try:
        wait_for(lambda: (profile/'xdg/runtime/ottirid.sock').is_socket(), 'user-mode socket', host)
        assert sp.run([viewer, '--profile', str(profile), 'list'], env=env,
                      capture_output=True, timeout=10).returncode != 0
        window = sp.Popen([viewer, *flags, 'new', str(root)], env=env)
        win = sp.check_output(['xdotool', 'search', '--sync', '--onlyvisible', '--pid',
                              str(window.pid)], env=env, timeout=10, text=True).splitlines()[0]
        sp.run(['xdotool', 'windowfocus', win], env=env, check=True)
        wait_for(lambda: (home/'loaded').exists(), 'user shell dotfile', window, host)
        assert (home/'loaded').read_text() == 'user-dotfile'
        sp.run(['xdotool', 'type', '--delay', '12', '--',
                'printf "%s\\n" "$HOME" "$XDG_RUNTIME_DIR" "$NO_PROXY" > marker; env > names'],
               env=env, check=True)
        sp.run(['xdotool', 'key', 'Return'], env=env, check=True)
        wait_for(lambda: (root/'names').exists() and (root/'names').read_text().endswith('\n'), 'shell environment', window, host)
        assert (root/'marker').read_text().splitlines() == [str(home), env['XDG_RUNTIME_DIR'], 'localhost']
        names = (root/'names').read_text()
        assert 'decoy' not in names, names
        assert not (home/'.ottiri').exists()
        uid = sp.check_output([viewer, *flags, 'list'], env=env, text=True, timeout=10).split()[0]
        sp.run([viewer, *flags, 'end', uid], env=env, timeout=10, check=True)
        print('PASS: opt-in simulated login environment, private Host state, mode mismatch refused')
    finally:
        stop(window)
        stop(host)


def test(root, viewer, daemon):
    profile = root / 'profile'
    project = root / 'project with spaces'
    project.mkdir()
    home = root / 'home'
    home.mkdir(mode=0o700)
    runtime = root / 'run'
    runtime.mkdir(mode=0o700)
    env = {k: os.environ[k] for k in ('PATH', 'LD_LIBRARY_PATH') if k in os.environ}
    env.update(HOME=str(home), XDG_RUNTIME_DIR=str(runtime), XDG_CONFIG_HOME=str(home/'config'),
               XDG_CACHE_HOME=str(home/'cache'), XDG_DATA_HOME=str(home/'data'),
               PI_OFFLINE='1', SHELL='/bin/sh', LANG='C.UTF-8')
    cmd = [viewer, '--profile', str(profile)]
    xvfb = host = window = None
    try:
        # Never inherit DISPLAY, Wayland, a clipboard or an agent socket.
        xvfb = sp.Popen(['Xvfb', '-displayfd', '1', '-noreset', '-nolisten', 'tcp', '-screen', '0',
                         '1400x900x24'], env=env, stdout=sp.PIPE, text=True)
        env['DISPLAY'] = f':{int(xvfb.stdout.readline())}'
        managed(root, viewer, daemon, env)
        user_mode(root, viewer, daemon, env)
        host = sp.Popen([daemon, '--profile', str(profile), 'serve'], env=env)

        def listing():
            return sp.run(cmd+['list'], env=env, capture_output=True, timeout=10, text=True)

        def xd(*args):
            return sp.check_output(['xdotool', *args], env=env, timeout=10, text=True).strip()

        def focus():
            win = xd('search', '--sync', '--onlyvisible', '--pid', str(window.pid)).splitlines()[0]
            xd('windowfocus', '--sync', win)
            time.sleep(.3)
            return win

        def copied_screen(win):
            # Shift: Pi asks for the mouse.
            xd('keydown', 'shift', 'mousemove', '--window', win, '1', '8', 'mousedown', '1', 'sleep', '.1',
               'mousemove', '--window', win, '1000', '715', 'sleep', '.1', 'mouseup', '1',
               'keyup', 'shift', 'key', 'ctrl+c', 'sleep', '.15')
            return sp.check_output(['xclip', '-selection', 'clipboard', '-o'], env=env, timeout=5)

        def submit(line):
            xd('type', '--delay', '8', '--', line)
            xd('key', 'Return')

        wait_for(lambda: listing().returncode == 0, 'Host ready', host)
        assert not listing().stdout.strip()
        window = sp.Popen(cmd+['new', str(project), '/bin/sh'], env=env)
        focus()
        uid = str(uuid.UUID(listing().stdout.split()[0]))
        submit('echo $$ > first; pwd > cwd')
        wait_for(lambda: (project/'cwd').exists(), 'first command', window, host)
        assert (project/'cwd').read_text().strip() == str(project)
        pid = int((project/'first').read_text())
        stat = Path(f'/proc/{pid}/stat')
        started = stat.read_text().split()[21]
        # Issue a query while no client is attached, then wait across reattach
        # for a duplicate reply. This requires the real Host, not a fixture.
        (project/'query.py').write_text('''import os, select, tty, termios, time
from pathlib import Path
saved = termios.tcgetattr(0)
try:
    tty.setraw(0)
    Path('ready').touch()
    while not Path('go').exists(): time.sleep(.02)
    os.write(1, bytes([27]) + b'[6')
    time.sleep(.03)
    os.write(1, b'n')
    if select.select([0],[],[],3)[0]:
        Path('answer').write_bytes(os.read(0,128))
    while not Path('attached').exists(): time.sleep(.02)
    if select.select([0],[],[],.5)[0]: Path('duplicate').write_bytes(os.read(0,128))
finally:
    termios.tcsetattr(0,termios.TCSANOW,saved)
    Path('done').touch()
''')
        submit('python3 query.py')
        wait_for(lambda: (project/'ready').exists(), 'query fixture', window, host)
        window.kill()
        window.wait()
        (project/'go').touch()
        wait_for(lambda: (project/'answer').exists(), 'detached cursor report', host)
        import re
        assert re.fullmatch(rb'\x1b\[\d+;\d+R', (project/'answer').read_bytes())
        assert uid in listing().stdout and stat.read_text().split()[21] == started
        window = sp.Popen(cmd+['attach', uid], env=env)
        focus()
        (project/'attached').touch()
        wait_for(lambda: (project/'done').exists(), 'restored shell', window, host)
        assert not (project/'duplicate').exists()
        submit('echo $$ >> second')
        wait_for(lambda: (project/'second').exists(), 'reattached shell', window, host)
        assert (project/'second').read_text().splitlines() == [str(pid)]
        assert stat.read_text().split()[21] == started
        sp.run(cmd+['end', uid], check=True, env=env, timeout=10)
        wait_for(lambda: not stat.exists(), 'shell exit', host)
        assert uid not in listing().stdout
        print('PASS: new, list, keyboard, cwd, detached CPR, SIGKILL viewer, same PID/start time, attach, end')
        stop(window)
        # A real, offline Pi in the ordinary shell. No Enter after the draft.
        window = sp.Popen(cmd+['new', str(project), '/bin/sh'], env=env)
        win = focus()
        pi_uid = str(uuid.UUID(listing().stdout.split()[0]))
        submit('echo $$ > pi-pid; exec pi --no-session')
        wait_for(lambda: (project/'pi-pid').exists(), 'Pi process', window, host)
        pi_stat = Path(f"/proc/{int((project/'pi-pid').read_text())}/stat")
        pi_start = pi_stat.read_text().split()[21]
        time.sleep(3)
        draft = 'ottiri-offline-draft'
        xd('type', '--delay', '30', '--', draft)
        time.sleep(.5)
        assert draft.encode() in copied_screen(win), 'Pi draft not visible'
        window.kill()
        window.wait()
        # Clear the selection before testing the second viewer.
        sp.run(['xclip', '-selection', 'clipboard', '-i'], env=env, input=b'cleared', check=True)
        window = sp.Popen(cmd+['attach', pi_uid], env=env)
        win = focus()
        time.sleep(.6)
        assert draft.encode() in copied_screen(win), 'Pi draft missing after reattach'
        assert pi_stat.read_text().split()[21] == pi_start
        sp.run(cmd+['end', pi_uid], check=True, env=env, timeout=10)
        print('PASS: offline Pi, Ctrl+C selection, draft survives viewer loss with same process')
    finally:
        for p in (window, host, xvfb):
            stop(p)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    args = parser.parse_args()
    linux = sys.platform == 'linux'
    for tool in ('Xvfb', 'xdotool', 'xclip', 'pi') if linux else ():
        if not shutil.which(tool):
            raise SystemExit(f'Missing {tool}')
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=not linux) as tmp:
        (test if linux else together)(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True))
