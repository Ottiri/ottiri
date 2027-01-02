"""Mac only: the disk image. It installs Ottiri.app from it, opens it as the Dock does, takes an
update as a whole app and signs in. The home folder is a temporary one."""
import argparse
import os
from pathlib import Path
import plistlib
import signal
import subprocess as sp
import tempfile
import time

from host_client import ProtocolClient
from mac import Handle
from pair import wait_for
from settings import STAMP, build, host_program, offer, update, window_program
import updates
from updates import ANSWER, Server, accepted, version
from workspace import Desk

INSIDE = 'Ottiri.app/Contents/MacOS'
HERE = Path(__file__).resolve().parent


class Installed(Desk):
    """The app as the Dock starts it: with next to nothing in its environment."""

    def __init__(self, tmp, app, updates_from, shots):
        self.tmp, self.shots, self.window, self.hosts = tmp, shots, None, []
        self.home, self.daemon = tmp/'home', app/'ottirid'
        self.env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin', 'SHELL': '/bin/zsh',
                    'USER': os.environ['USER'], 'OTTIRI_LOCAL_UPDATES': updates_from}
        self.start_display()
        del self.env['LANG']
        self.profile = self.home/'.ottiri-local'
        self.command = [str(app/'ottiri')]


def environment(pid):
    return sp.check_output(['ps', 'eww', '-o', 'command=', '-p', str(pid)], text=True)


def signed(app):
    sp.run(['codesign', '--verify', '--strict', app], check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('image', type=Path)
    parser.add_argument('--sign', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    updates.SIGN = args.sign.resolve()
    with tempfile.TemporaryDirectory(dir='/private/tmp', prefix='oi-', ignore_cleanup_errors=True) as tmp:
        tmp = Path(tmp)
        home, disk = tmp/'home', tmp/'disk'
        for folder in (home, disk, home/'Applications', home/'tools'):
            folder.mkdir(mode=0o755)
        (home/'.zshrc').write_text('echo Hello\nexport PATH="$HOME/tools:$PATH"\n')
        sp.run(['hdiutil', 'attach', '-quiet', '-nobrowse', '-readonly', '-mountpoint', disk, args.image], check=True)
        try:
            assert os.readlink(disk/'Applications') == '/Applications'
            sp.run(['ditto', disk/'Ottiri.app', home/'Applications/Ottiri.app'], check=True)
        finally:
            sp.run(['hdiutil', 'detach', '-quiet', disk], check=True)
        app = home/'Applications'/INSIDE
        signed(home/'Applications/Ottiri.app')
        server = Server(tmp)
        desk, login = Installed(tmp, app, server.setting, args.shots), f'com.ottiri.test-{os.getpid()}'
        try:
            desk.open()
            time.sleep(1)
            desk.shot('i1-opened')
            told = environment(desk.host_pid())
            assert f'PATH={home}/tools:' in told and 'LANG=' in told, told
            print('PASS: installed from the image; its Terminals have the programs and the language of the user')

            entry = home/'Library/LaunchAgents/com.ottiri.desktop.plist'
            asked = plistlib.loads(entry.read_bytes())
            assert asked['ProgramArguments'] == [str(app/'ottiri'), '--host'], asked

            other = build(app, tmp/'other', b'2222222222aa', 10000)
            sp.run([HERE.parent/'macos/pack.sh', other, tmp], check=True, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
            server.publish(tmp/INSIDE)
            newer = home/'Library/Application Support/Ottiri/builds/2222222222aa'
            offer(desk, 'i2')
            update(desk)
            desk.says(f'{version(desk)} is ready.')
            desk.xd('key', 'Escape', 'sleep', '.3')
            desk.shot('i2-ready')
            assert host_program(desk) == app/'ottirid', 'it did not ask'
            # Without a session there is no title above the message.
            desk.click(ANSWER[0], ANSWER[1] - 40)
            wait_for(lambda: host_program(desk) == newer/INSIDE/'ottirid', 'the new Host', desk.window, seconds=60)
            wait_for(lambda: window_program(desk) == newer/INSIDE/'ottiri', 'the new window', desk.window, seconds=60)
            desk.daemon = newer/INSIDE/'ottirid'
            accepted(desk, 'the update')
            signed(newer/'Ottiri.app')
            signed(home/'Applications/Ottiri.app')
            time.sleep(2)
            desk.shot('i3-updated')
            print('PASS: the update is a whole signed app of its own, and the installed one stays')

            def end():
                desk.window.terminate()
                desk.window.wait(10)
                desk.signal_host(signal.SIGTERM)
                assert desk.host_ended(10)
            end()
            desk.open()
            assert window_program(desk) == newer/INSIDE/'ottiri'
            assert plistlib.loads(entry.read_bytes()) == asked, 'the entry for the login moved'
            print('PASS: the installed app opens the build that it was updated to')

            # Another device of the user asks the Host for the next one, and no window is open there.
            other = build(app, tmp/'third', b'3333333333aa', 20000)
            sp.run([HERE.parent/'macos/pack.sh', other, tmp], check=True, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
            server.publish(tmp/INSIDE)
            desk.window.terminate()
            desk.window.wait(10)
            client = ProtocolClient(desk.profile/'xdg/runtime/ottirid.sock')
            about = {'commit': '3333333333aa', 'time': int(STAMP.search((tmp/INSIDE/'ottirid').read_bytes())[3])}
            call = lambda id, method, **params: client.request(id, {'t': 'call', 'method': f'host_update_{method}', 'params': params})
            call(1, 'fetch', build=about)
            number = iter(range(2, 1000))
            wait_for(lambda: call(next(number), 'info')['state']['is'] == 'ready', 'the download of the Host', seconds=60)
            call(1000, 'apply', build=about)
            newer = newer.with_name('3333333333aa')
            wait_for(lambda: host_program(desk) == newer/INSIDE/'ottirid', 'the third Host', seconds=60)
            desk.daemon = newer/INSIDE/'ottirid'
            desk.open()
            assert window_program(desk) == newer/INSIDE/'ottiri'
            accepted(desk, 'the third build')
            print('PASS: the installed app opens the build that the Host took for another device')

            # What the system does at the next login, under another name and with this home.
            end()
            assert host_program(desk) is None
            test = tmp/f'{login}.plist'
            test.write_bytes(plistlib.dumps(asked | {'Label': login, 'EnvironmentVariables': {'HOME': str(home)}}))
            domain = f'gui/{os.getuid()}'
            sp.run(['launchctl', 'bootstrap', domain, test], check=True)
            try:
                wait_for(lambda: host_program(desk) == newer/INSIDE/'ottirid',
                         'the Host after the login', seconds=30)
                told = lambda: sp.run(['launchctl', 'print', f'{domain}/{login}'], text=True, capture_output=True).stdout
                wait_for(lambda: 'state = not running' in told(), 'the end of the program that started it')
                assert 'last exit code = 0' in told(), told()
                time.sleep(2)
                pid = desk.host_pid()
                assert not Handle(pid).ended(.01), 'the system ended the Host too'
                assert f'PATH={home}/tools:' in environment(pid)
            finally:
                sp.run(['launchctl', 'bootout', f'{domain}/{login}'], check=True)
            assert not Handle(pid).ended(1), 'the Host ended with the entry'
            print('PASS: the Host starts at login, in the newest build and without a window')
        finally:
            desk.close()


if __name__ == '__main__':
    main()
