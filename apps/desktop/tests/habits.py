"""Linux only: what a person does all day without thinking about it. Dialogs keep the keyboard,
sessions stay in their order, long output is copied, the size follows the person, and the
window comes back as it was."""
import argparse
import os
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import time

from pair import stop, wait_for
from workspace import Desk, cell, folders


def clip(desk):
    return sp.run(['xclip', '-selection', 'clipboard', '-o'], env=desk.env, timeout=5, capture_output=True).stdout


def size(desk, project):
    file = project/'size'
    file.unlink(missing_ok=True)
    desk.submit(f'stty size > {file}.part; mv {file}.part {file}')
    wait_for(file.exists, 'the size', desk.window)
    return tuple(int(number) for number in file.read_text().split())


def dialogs(desk, project):
    """Wherever Tab goes, nothing reaches the terminal behind a dialog, and Escape ends it."""
    opening = {'search': ['ctrl+shift+k'], 'settings': ['ctrl+comma'], 'new': ['ctrl+shift+t'], 'end': ['ctrl+shift+w'],
               'hosts': (1210, 34)}
    for name, how in opening.items():
        for turn, key in ((1, 'Tab'), (7, 'Tab'), (3, 'shift+Tab')):
            if isinstance(how, tuple):
                desk.click(*how)
            else:
                desk.xd('key', *how)
            desk.xd('sleep', '.4', 'key', *[key] * turn)
            # Letters only: a space or Return could press a button of the dialog.
            desk.xd('type', '--delay', 5, 'leaked')
            if turn == 7:
                desk.shot(f'h-{name}')
            desk.xd('key', 'Escape', 'sleep', '.3')
            desk.submit(f'touch {name}-{turn}')
            wait_for((project/f'{name}-{turn}').exists, f'{name}: the terminal after {turn} {key}', desk.window)
    names = sorted(file.name for file in project.iterdir())
    assert len(names) == 15, names
    desk.submit('clear')
    print('PASS dialogs keep the keyboard, and Escape ends them wherever the focus is')


def habits(desk):
    river, beacon, amber, coast = folders(desk.tmp, 'riverbank', 'beacon', 'amber', 'coast')
    desk.open()
    shells = []
    for project in (river, beacon, amber, coast):
        desk.create(project)
        shells.append(desk.shell())
    for by, key in ((1, 'ctrl+Page_Down'), (-1, 'ctrl+Page_Up')):
        at = 3
        for _ in range(4):
            at = (at + by) % 4
            desk.xd('key', key, 'sleep', '.4')
            assert desk.shell() == shells[at], 'the sessions are not in the order they were opened'
    desk.shot('h-order')
    desk.xd('key', 'ctrl+Page_Down', 'ctrl+Page_Down', 'sleep', '.4')
    assert desk.shell()[0] == beacon
    # Nothing is typed in the folder field: it holds the project of the open session.
    desk.xd('key', 'ctrl+shift+t', 'sleep', '.6', 'key', 'Tab', 'Tab', 'Tab', 'Tab', 'space', 'Return', 'sleep', 1)
    where, pid = desk.shell()
    assert where == beacon and (where, pid) not in shells, where
    desk.submit('exit')
    print('PASS sessions keep their order, and a new one starts in the open project')
    desk.xd('key', 'ctrl+Page_Down', 'sleep', '.4')
    desk.click(150, 192)
    assert desk.shell() == shells[0]

    dialogs(desk, river)

    # Copy more than fits: drag past the upper edge.
    desk.submit('clear; seq -f "answer %g" 300')
    time.sleep(.8)
    desk.xd('mousemove', *cell(11, 30), 'mousedown', 1, 'mousemove', *cell(6, 5), 'mousemove', cell(2, 0)[0], 150,
            'sleep', 1, 'mousemove', *cell(0, 0), 'sleep', '.1', 'mouseup', 1, 'sleep', '.2')
    desk.shot('h-history')
    desk.xd('key', 'ctrl+c', 'sleep', '.4')
    lines = clip(desk).decode().splitlines()
    numbers = [int(line.split()[1]) for line in lines[1:-1]]
    assert len(lines) > 60 and numbers == list(range(numbers[0], numbers[-1] + 1)), (len(lines), lines[:3], lines[-3:])
    desk.submit('clear; seq 300')
    time.sleep(.5)
    desk.shot('h-bottom')
    desk.xd('key', 'shift+Page_Up', 'shift+Page_Up', 'sleep', '.4')
    desk.shot('h-page-up')
    before = {file.name for file in river.iterdir()}
    desk.submit('touch typed-clean')
    wait_for((river/'typed-clean').exists, 'a clean prompt after Shift+PageUp', desk.window)
    assert {file.name for file in river.iterdir()} == before | {'typed-clean'}
    print(f'PASS {len(lines)} lines are copied in one drag, and Shift+PageUp browses')

    # Another viewer makes the session larger. Coming back takes the size back.
    mine = size(desk, river)
    main = desk.windows()[0]
    other = sp.Popen(desk.command + ['attach', desk.listing()[0]], env=desk.env, cwd=desk.tmp)
    try:
        second = lambda: [found for found in desk.windows() if found != main]
        window = wait_for(second, 'the other viewer', other)[-1]
        desk.xd('windowsize', '--sync', window, 1430, 890)
        time.sleep(1)
    finally:
        stop(other)
    desk.shot('h-larger')
    desk.xd('windowfocus', '--sync', main)
    desk.click(*cell(30, 10))
    time.sleep(.5)
    desk.shot('h-size')
    assert size(desk, river) == mine
    print('PASS the terminal takes its size back from another viewer')

    # Fold the list of this computer away and back.
    desk.click(150, 145)
    desk.shot('h-folded')
    desk.click(150, 145)

    # The Host dies. The window starts it again.
    pid = desk.host_pid()
    os.kill(pid, signal.SIGKILL)
    time.sleep(3)
    desk.shot('h-dead')
    desk.click(1320, 212)
    def again():
        try:
            return desk.host_pid() != pid
        except (OSError, AssertionError, IndexError):
            return False
    wait_for(again, 'the Host started from the window', desk.window)
    time.sleep(3)
    desk.shot('h-again')
    assert desk.shell()[0] == river
    print('PASS a dead Host is started from the window, and the session is there again')

    # Another session and view, then a new window.
    desk.xd('key', 'ctrl+Page_Down', 'sleep', '.5')
    where = desk.shell()
    desk.xd('sleep', '1.5')
    stop(desk.window)
    desk.open()
    time.sleep(1.5)
    desk.shot('h-reopened')
    assert desk.shell() == where, 'the window did not come back to its session'
    print('PASS a new window shows the session of the one before')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='oh-', dir='/tmp') as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            habits(desk)
        finally:
            desk.shot('last')
            desk.close()


if __name__ == '__main__':
    main()
