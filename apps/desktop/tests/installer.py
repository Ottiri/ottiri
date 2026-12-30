"""Windows only: the installer. It installs for the user who runs this, opens Ottiri as the start
menu does, signs in as Windows does, and removes everything again. The profile is a temporary one."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import time
import winreg

from pair import wait_for
import win

RUN = r'Software\Microsoft\Windows\CurrentVersion\Run'
PROGRAMS = Path(os.environ['LOCALAPPDATA'])/'Programs/Ottiri'
ENTRY = Path(os.environ['APPDATA'])/'Microsoft/Windows/Start Menu/Programs/Ottiri.lnk'
ENTRY_SAYS = '''$link = (New-Object -ComObject WScript.Shell).CreateShortcut($env:ENTRY)
$name = (New-Object -ComObject Shell.Application).Namespace((Split-Path $env:ENTRY)).ParseName((Split-Path -Leaf $env:ENTRY))
@{target = $link.TargetPath; words = $link.Arguments; id = $name.ExtendedProperty('System.AppUserModel.ID')} | ConvertTo-Json'''


def at_login():
    with contextlib.suppress(FileNotFoundError), winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN) as key:
        return winreg.QueryValueEx(key, 'Ottiri')[0]
    return None


def running():
    """The programs of the installed Ottiri, by name."""
    found = {}
    for pid in win.everything():
        with contextlib.suppress(OSError):
            program = Path(win.Handle(pid).program())
            if PROGRAMS in program.parents:
                found.setdefault(program.name, []).append(pid)
    return found


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('setup', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    assert not PROGRAMS.exists() and not ENTRY.exists() and at_login() is None, 'Ottiri is installed here'
    silent = ['/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART']
    screen = win.Screen()
    with tempfile.TemporaryDirectory(dir='/tmp', prefix='oi-', ignore_cleanup_errors=True) as home:
        home = Path(home).resolve()
        env = os.environ | {'USERPROFILE': str(home)}
        profile = home/'.ottiri-local'
        try:
            sp.run([args.setup, *silent], check=True, timeout=120)
            build, = [it for it in PROGRAMS.iterdir() if it.is_dir()]
            assert {it.name for it in build.iterdir()} == {'ottiri.exe', 'ottirid.exe', 'conpty.dll', 'OpenConsole.exe'}
            assert 'Microsoft' in (PROGRAMS/'console-license.txt').read_text(encoding='utf-8')
            entry = json.loads(sp.check_output(['powershell', '-NoProfile', '-Command', ENTRY_SAYS], env=os.environ | {'ENTRY': str(ENTRY)}))
            assert entry == {'target': str(build/'ottiri.exe'), 'words': '', 'id': 'com.ottiri.desktop'}, entry
            assert not running(), 'a silent installation opened something'
            print('PASS: installed without administrator rights, with an entry in the start menu')

            login = at_login()
            assert login == f'"{build/"ottiri.exe"}" --host', login
            sp.run(login, env=env, check=True, timeout=30)
            assert not profile.exists() and not running(), 'something ran before Ottiri was opened once'

            window = sp.Popen([entry['target']], env=env, cwd=home)
            shown, = wait_for(screen.windows, 'the window', window)
            wait_for(lambda: 'ottirid.exe' in running(), 'the Host', window)
            assert (profile/'home/.ottiri').is_dir()
            screen.window = shown
            time.sleep(1)
            if args.shots:
                screen.shot(args.shots/'opened.png')
            for pid in sum(running().values(), []):
                win.Handle(pid).send(signal.SIGKILL)
            wait_for(lambda: not running(), 'the end of both')
            print('PASS: the entry opens the profile of the user')

            sp.run(login, env=env, check=True, timeout=60)
            assert list(running()) == ['ottirid.exe'] and not screen.windows(), running()
            host = running()['ottirid.exe']
            sp.run(login, env=env, check=True, timeout=60)
            assert running() == {'ottirid.exe': host}, 'a second Host'
            print('PASS: the Host starts when the user signs in, without a window')
        finally:
            remove, = PROGRAMS.glob('unins*.exe')
            sp.run([remove, *silent], check=True, timeout=120)
            wait_for(lambda: not PROGRAMS.exists(), 'an empty place')
        left = running(), ENTRY.exists(), at_login()
        assert left == ({}, False, None), left
        assert (profile/'home/.ottiri').is_dir(), 'the sessions of the user are gone'
        print('PASS: removed with its running Host; the profile stays')


if __name__ == '__main__':
    main()
