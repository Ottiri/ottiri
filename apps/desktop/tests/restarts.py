"""Linux only: what a person finds after the Host restarted under an open window, and after a
logout ended two windows at once."""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import time

from conversation import Sessions
from pair import stop, wait_for
from workspace import MAC, WINDOWS, Desk, ask_to_end, folders, gone


def restarts(desk):
    river, beacon = folders(desk.tmp, 'riverbank', 'beacon')
    talks = Sessions(desk, river)
    desk.open()
    # A session that ended, and a shell with a job in the background.
    ended = talks.begin(4)
    desk.submit('exit 3')
    talks.until(lambda: talks.info(ended).get('exitCode') == 3, 'the end of the shell')
    shell = talks.begin(4, beacon)
    # Under Windows a program gets another process than the shell that starts it, a moment later.
    desk.submit('set -m; nohup sleep 5000 >/dev/null 2>&1 & ' + ('sleep 1; cat /proc/$!/winpid > job' if WINDOWS else 'echo $! > job'))
    talks.until(lambda: (beacon/'job').exists() and (beacon/'job').read_text().strip(), 'the job')
    job = int((beacon/'job').read_text())
    assert not gone(job)
    time.sleep(4)
    pid = talks.info(shell)['pid']
    desk.signal_host(signal.SIGTERM)
    talks.until(lambda: gone(job), 'the end of the job')
    time.sleep(3)
    again = sp.Popen([str(desk.daemon), *desk.command[1:], 'serve'], env=desk.env, cwd=desk.tmp,
                     stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    desk.watch(again.pid)
    try:
        time.sleep(7)
        desk.shot('restarted')
        info = talks.info(shell)
        assert info.get('exitCode') is None and info['pid'] != pid, info
        assert talks.info(ended).get('exitCode') == 3, talks.info(ended)
        where, _ = desk.shell()
        assert where == beacon, where
        print('PASS: the shell with a job is back in its folder, and the ended one stays ended')

        claude = talks.begin(1)
        time.sleep(4)
        desk.shot('new-chat')
        talks.switch()
        desk.xd('type', '--delay', 8, '--', 'from the first window')
        talks.draft(claude, 'from the first window')
        first, old = desk.window, desk.windows()
        desk.window = None
        second = sp.Popen(desk.command, env=desk.env, cwd=desk.tmp)
        try:
            win, = wait_for(lambda: [win for win in desk.windows() if win not in old], 'the second window', second)
            desk.xd('windowsize', '--sync', win, 1440, 900)
            # It opens the session that was started last in the first one.
            desk.xd('windowfocus', '--sync', win, 'sleep', 2)
            # The last keys come less than a second before the end, when nothing is saved yet.
            desk.xd('type', '--delay', 8, '--', ' and more')
            desk.shot('two-windows')
            for window in (first, second):
                # What is started from a window inherits a blocked signal and cannot be ended.
                blocked = '0' if WINDOWS else sp.check_output(['ps', '-o', 'sigmask=' if MAC else 'blocked=', '-p', str(window.pid)], text=True)
                assert int(blocked, 16) & 0x4003 == 0, blocked
                ask_to_end(window)
            for window in (first, second):
                assert window.wait(10) == 0, window.returncode
        finally:
            stop(first)
            stop(second)
        kept = json.dumps(talks.kept(claude))
        assert 'from the first window' in kept and 'and more' in kept, kept
        print('PASS: two windows that a logout ends keep what was written in them')
        desk.open()
        time.sleep(2)
        desk.shot('draft-back')
    finally:
        stop(desk.window)
        stop(again)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='oz-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            restarts(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
