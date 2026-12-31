"""Linux only: Settings, and the move of a profile to a newer build and back.

The other builds are copies of the pair with another build stamp, laid beside it as a person
would. Nothing is downloaded and only temporary profiles are used."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess as sp
import tempfile
import time

from endpoint import installed
from pair import state_of, wait_for
from workspace import HOST, MAC, WINDOW, WINDOWS, Desk, folders, program

STAMP = re.compile(rb'@@OTTIRI-BUILD-V1:([0-9a-f]{12})(\+d\.[0-9a-f]{12})?:(\d{10})@@')


def build(source, target, commit, later):
    """A copy of a pair that says it is another build."""
    # On Windows a new folder there belongs to everybody, but for this mode.
    target.mkdir(mode=0o700 if WINDOWS else 0o755)
    for name in (WINDOW, HOST):
        data = (source/name).read_bytes()
        assert name == WINDOW or STAMP.search(data), 'the Host has no build stamp'
        def other(found):
            return found[0].replace(found[1], commit).replace(found[3], b'%d' % (int(found[3]) + later))
        (target/name).write_bytes(STAMP.sub(other, data))
        (target/name).chmod(0o755)
        if WINDOWS:
            installed(source/HOST, target)
            (target/name).write_bytes(STAMP.sub(other, data))
        if MAC:
            # The system ends a program at once whose bytes are not the signed ones.
            sp.run(['codesign', '--force', '--sign', '-', str(target/name)], check=True, stderr=sp.DEVNULL)
    return target


def refuses(folder):
    """A Host for Windows that does everything but serve."""
    from startup_failure import compiled
    stamp = STAMP.search((folder/'real.exe').read_bytes())[0]
    compiled(folder/HOST, '''
if (Array.IndexOf(words, "serve") >= 0) return 3;
var start = new System.Diagnostics.ProcessStartInfo(AppDomain.CurrentDomain.BaseDirectory + "real.exe",
    "\\"" + string.Join("\\" \\"", words) + "\\"") { UseShellExecute = false };
using (var real = System.Diagnostics.Process.Start(start)) { real.WaitForExit(); return real.ExitCode; }
''')
    with (folder/HOST).open('ab') as program:
        program.write(stamp)


def look(desk):
    file = desk.profile/'xdg/config/window.json'
    return json.loads(file.read_text()) if file.exists() else {}


def host_program(desk):
    try:
        pid = int((state_of(desk.profile/'home')/'run/daemon.endpoint').read_bytes().splitlines()[0])
        return program(pid)
    except (OSError, IndexError, ValueError):
        return None


def window_program(desk):
    try:
        return program(desk.window.pid)
    except OSError:
        return None


def own_windows(desk):
    """On Windows those of every computer of a test are on one desktop."""
    return [it for it in desk.windows() if not WINDOWS or desk.display.process(it) == desk.window.pid]


def runs(desk, folder, what):
    """The Host and the window of `folder` run, in the process that was the old window."""
    wait_for(lambda: host_program(desk) == folder/HOST, f'{what}: Host', *([] if WINDOWS else [desk.window]), seconds=30)
    desk.daemon = folder/HOST
    desk.host_pid()
    if WINDOWS:  # A program cannot become another one there. The old window opens the new one.
        desk.window.wait(20)
        desk.window = wait_for(lambda: desk.window_of(folder/WINDOW), f'{what}: the new window')
    wait_for(lambda: window_program(desk) == folder/WINDOW, f'{what}: window', desk.window)
    win = wait_for(lambda: own_windows(desk), f'{what}: window shown', desk.window)[0]
    desk.xd('windowsize', '--sync', win, 1440, 900)
    desk.xd('windowfocus', '--sync', win)
    time.sleep(2)


def offer(desk, name):
    """Open Settings and look at the offer for this computer."""
    desk.xd('key', 'ctrl+comma', 'sleep', '.3', 'key', 'Down')
    # The button appears when the programs were read.
    time.sleep(4)
    desk.shot(f'{name}-offer')


def update(desk, row=0):
    """**Update** of one computer in the list, with or without a menu beside it."""
    desk.click(1030, 251 + 58 * row)


def go_back(desk, newer, older):
    """Close the window, stop the Host, return to the earlier build with the command, open it."""
    desk.window.terminate()
    desk.window.wait(10)
    desk.signal_host(signal.SIGTERM)
    wait_for(lambda: host_program(desk) is None, 'the Host stopped')
    done = sp.run([str(newer/WINDOW), '--profile', str(desk.profile), 'back'], env=desk.env, text=True,
                  timeout=60, capture_output=True)
    told = done.stdout
    assert done.returncode == 0, done.stderr + (desk.profile/'xdg/state/ottirid.log').read_text()[-4000:]
    assert Path(told.splitlines()[-1].removeprefix('Now open ')) == Path(older/WINDOW), told
    desk.daemon = older/HOST
    desk.open()


def shell_pid(desk, project):
    receipt = project/'receipt'
    receipt.unlink(missing_ok=True)
    desk.ready()
    desk.submit(f'echo $$ > {receipt}.tmp; mv {receipt}.tmp {receipt}')
    return int(wait_for(lambda: receipt.exists() and receipt.read_text().strip(), 'shell answers', desk.window))


def settings(desk):
    river, = folders(desk.tmp, 'riverbank')
    pair = desk.daemon.parent
    desk.open()
    desk.create(river)
    first = desk.listing()
    assert len(first) == 1

    # Each choice works at once and is kept.
    desk.xd('key', 'ctrl+comma', 'sleep', '4')
    desk.shot('g0-open')
    desk.click(1010, 240)
    desk.click(1010, 240)
    assert look(desk)['textSize'] == 16
    desk.click(1030, 333)
    desk.click(536, 471 if WINDOWS else 395)  # Below the choice of the shell there.
    assert (look(desk)['agent'], look(desk)['notify']) == ('', False), look(desk)
    time.sleep(3)
    desk.shot('g1-settings')
    desk.xd('key', 'Escape', 'sleep', '.3')
    desk.xd('key', 'ctrl+shift+t', 'sleep', '.8')
    desk.shot('g2-shell-first')
    desk.xd('key', 'Escape', 'sleep', '.3')
    before = shell_pid(desk, river)
    print('PASS settings are used at once and kept')

    # An older build and one that others could have changed are not offered.
    build(pair, desk.tmp/'older', b'00000000000a', -5000)
    build(pair, desk.tmp/'open', b'00000000000b', 9000)
    if WINDOWS:
        sp.run(['icacls', str(Path(desk.tmp/'open'/HOST)), '/grant', '*S-1-1-0:F'], check=True, stdout=sp.DEVNULL)
    else:
        (desk.tmp/'open'/HOST).chmod(0o777)
    newer = build(pair, desk.tmp/'newer', b'0123456789ab', 5000)
    offer(desk, 'g3')
    # The list of pages has the keys: Return changes nothing.
    host = desk.host_pid()
    desk.xd('key', 'Return', 'sleep', 1, 'key', 'Escape', 'sleep', '.3')
    assert desk.host_pid() == host and shell_pid(desk, river) == before
    print('PASS only a newer build that nobody else could change is offered, and Return starts nothing')

    offer(desk, 'g4')
    window = desk.window.pid
    update(desk)
    time.sleep(.3)
    with contextlib.suppress(RuntimeError, AssertionError): # The change can be done before the picture is.
        desk.shot('g4-working')
    runs(desk, newer, 'upgrade')
    assert (WINDOWS or desk.window.pid == window) and desk.window.poll() is None
    assert desk.listing() == first
    desk.shot('g5-upgraded')
    desk.click(160, 192)
    after = shell_pid(desk, river)
    assert after != before
    assert look(desk)['textSize'] == 16
    print('PASS the upgrade restarts the Host and opens the new window with the same session')

    # Settings has no way back; the command for emergencies is below.
    offer(desk, 'g6-newest')
    desk.xd('key', 'Escape', 'sleep', '.3')
    go_back(desk, newer, pair)
    assert desk.listing() == first
    desk.click(160, 192)
    before = shell_pid(desk, river)
    print('PASS the command `back` returns to the earlier Host and window')

    # A newer Host that upgrades the profile but cannot serve it.
    shutil.move(newer, desk.tmp/'aside')
    broken = desk.tmp/'broken'
    build(pair, broken, b'0123456789cd', 7000)
    if WINDOWS:
        (broken/HOST).rename(broken/'real.exe')
        refuses(broken)
    else:
        (broken/HOST).rename(broken/'real')
        stamp = STAMP.search((broken/'real').read_bytes())[0].decode()
        (broken/HOST).write_text(f'#!/bin/sh\n# {stamp}\ncase "$*" in *serve*) exit 3;; esac\n'
                                 f'exec {broken}/real "$@"\n')
        (broken/HOST).chmod(0o755)
    stopped = desk.host_pid()
    offer(desk, 'g7')
    update(desk)
    began = time.monotonic()
    wait_for(lambda: 'broken' not in str(host_program(desk)) and host_program(desk) == pair/HOST
             and desk.host_pid() != stopped, 'the old Host again', desk.window, seconds=60)
    print('NOTE the return to the old Host took', round(time.monotonic() - began, 1), 's')
    time.sleep(4)
    desk.shot('g7-failed')
    assert window_program(desk) == pair/WINDOW and desk.listing() == first
    desk.xd('key', 'Escape', 'sleep', '.5')
    desk.shot('g7-after')
    assert shell_pid(desk, river) != before
    print('PASS a build that does not start is undone and the old one runs again')

    # The way back without a window, for a new window that is no use.
    shutil.rmtree(broken)
    shutil.move(desk.tmp/'aside', newer)
    offer(desk, 'g8')
    update(desk)
    runs(desk, newer, 'second upgrade')
    desk.click(160, 192)
    said = river/'said'
    back = [str(newer/WINDOW), '--profile', str(desk.profile), 'back']
    desk.submit(f'{" ".join(back)} > {said}.part 2>&1; mv {said}.part {said}')
    wait_for(said.exists, 'the refusal', desk.window)
    assert 'inside a session' in said.read_text() and host_program(desk) == newer/HOST, said.read_text()
    print('PASS a session cannot end its own Host by going back')

    desk.window.terminate()
    desk.window.wait(10)
    desk.signal_host(signal.SIGTERM)
    wait_for(lambda: host_program(desk) is None, 'the Host stopped')
    # The program of the earlier build, as an old starter would call it.
    assert desk.command[0] == str(pair/WINDOW)
    desk.window = sp.Popen(desk.command, env=desk.env, cwd=desk.tmp)
    runs(desk, newer, 'an old starter')
    assert desk.listing() == first
    print('PASS an old starter opens the build that the profile belongs to')

    go_back(desk, newer, pair)
    assert desk.listing() == first
    print('PASS the command `back` does the same without a window and without a running Host')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='og-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            settings(desk)
        finally:
            desk.close()


if __name__ == '__main__':
    main()
