"""Linux only: faults that people met while they worked in the window. Dead keys, output that a
reopened window ate, a mistyped folder, ended sessions, the way back from old output."""
import argparse
from pathlib import Path
import subprocess as sp
import tempfile
import time

from pair import stop, wait_for
from workspace import LINUX, MAC, WINDOWS, Desk, cell, folders

SIZES = '''import os, signal, time
last = None
def note(*_):
    global last
    size = os.get_terminal_size()
    if size != last:
        open('sizes', 'a').write(f'{size.columns}x{size.lines}\\n')
    last = size
if hasattr(signal, 'SIGWINCH'):
    signal.signal(signal.SIGWINCH, note)
end = time.time() + 60
while time.time() < end and not os.path.exists('enough'):
    # Windows tells a program nothing about its size.
    note()
    time.sleep(.01)
'''


def clip(desk):
    return desk.copied()


def copy(desk, start, end):
    desk.xd('mousemove', *cell(*start), 'mousedown', 1, 'mousemove', *cell(end[0] - 1, end[1]), 'mousemove', *cell(*end),
            'mouseup', 1, 'sleep', '.1', 'key', 'ctrl+c', 'sleep', '.3')
    return clip(desk).decode()


def reopen(desk):
    """As a person does it: nothing sets the size from outside."""
    desk.xd('sleep', '1.5')
    stop(desk.window)
    desk.window = sp.Popen(desk.command, env=desk.env, cwd=desk.tmp)
    window = wait_for(desk.windows, 'the window again', desk.window)[0]
    desk.host_pid()
    desk.xd('windowfocus', '--sync', window)
    time.sleep(2)
    return window


def accents(desk, river):
    """A German keyboard: a dead key and Space give the accent, a dead key and a letter compose."""
    sp.run(['setxkbmap', 'de'], env=desk.env, check=True, timeout=10, stderr=sp.DEVNULL)
    time.sleep(.5)
    desk.xd('type', '--delay', 20, '--', "printf %s '")
    desk.xd('key', '--delay', 60, 'dead_circumflex', 'space', 'dead_grave', 'space',
            'dead_circumflex', 'a', 'dead_acute', 'e', 'space', 'x')
    desk.xd('type', '--delay', 20, '--', "' > accents")
    desk.shot('d-accents')
    desk.xd('key', 'Return')
    wait_for((river/'accents').exists, 'the accents', desk.window)
    time.sleep(.3)
    got = (river/'accents').read_text()
    assert got == '^`\u00e2\u00e9 x', repr(got)
    sp.run(['setxkbmap', 'us'], env=desk.env, check=True, timeout=10, stderr=sp.DEVNULL)
    time.sleep(.5)
    print('PASS dead keys give accents and accented letters')


def reader(desk):
    """VoiceOver reads the terminal: its text, its place and the cursor."""
    desk.submit('clear; echo a word for the reader; echo zwei')
    def terminal():
        return next((part for part in desk.display.spoken() if part[0] == 'AXTextArea'), None)
    part = wait_for(lambda: (terminal() or [''] * 3)[2].startswith('a word for the reader\nzwei\n') and terminal(),
                    'the text for a screen reader', desk.window)
    role, name, text, (x, y, width, height), start, length = part
    assert name == 'Terminal', part
    left, top = cell(0, 0)
    assert x <= left <= x + 20 and y <= top <= y + 20 and width > 400 and height > 300, part
    assert length == 0 and text[:start].count('\n') == 2, part
    desk.xd('type', '--', 'later')
    wait_for(lambda: 'later' in terminal()[2] and terminal()[4] == start + 5, 'the typed word for a screen reader', desk.window)
    desk.xd('key', 'control+u')
    print('PASS a screen reader gets the text, the place and the cursor of the terminal')


def details(desk):
    river, beacon, amber = folders(desk.tmp, 'riverbank', 'beacon', 'amber')
    desk.open()
    desk.create(river)
    river_shell = desk.shell()

    if MAC:
        reader(desk)
    elif LINUX:
        accents(desk, river)

    # A prompt that a narrow pane would wrap. Every line must survive new windows.
    desk.submit("exec bash --norc")
    desk.submit("PS1='a-prompt-that-is-rather-long-and-names-the-folder-it-is-in $ '")
    desk.submit('clear; echo one; echo two; echo three')
    time.sleep(.5)
    for turn in range(3):
        reopen(desk)
        desk.shot(f'd-reopened-{turn}')
        text = copy(desk, (0, 0), (5, 2))
        assert text.split() == ['one', 'two', 'three'], (turn, text)
        # Not Escape: the shell would take the next letter as Alt+letter.
        desk.xd('key', 'Return')
    desk.submit('clear; seq 100 | paste -sd, -')
    reopen(desk)
    text = copy(desk, (0, 0), (66, 2))
    assert text.strip() == ','.join(map(str, range(1, 101))), text
    desk.xd('key', 'Return')
    (river/'sizes.py').write_text(SIZES)
    desk.submit('clear; ' + ('python' if WINDOWS else 'python3') + ' sizes.py')
    wait_for((river/'sizes').exists, 'the first size', desk.window)
    reopen(desk)
    sizes = (river/'sizes').read_text().split()
    (river/'enough').touch()
    assert set(sizes) == {sizes[0]}, f'a new window sent passing sizes: {sizes}'
    print(f'PASS new windows keep the output and its long lines, and the program sees only {sizes[0]}')

    window = desk.windows()[0]
    desk.xd('windowsize', '--sync', window, 1100, 700)
    window = reopen(desk)
    shape = desk.xd('getwindowgeometry', window)
    assert '1100x700' in shape, shape
    desk.xd('windowsize', '--sync', window, 1440, 900)
    time.sleep(.5)
    print('PASS a new window has the size of the one before')

    if WINDOWS:  # There `exec` makes another process.
        river_shell = desk.shell()

    # A mistyped folder: the dialog says so and keeps what was typed.
    before = len(desk.listing())
    desk.xd('key', 'ctrl+shift+t', 'sleep', '.5')
    desk.xd('type', '--delay', 8, '--', f'{desk.tmp}/beacn')  # Replaces the proposal: it is selected.
    desk.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab', 'space', 'Return', 'sleep', '.5')
    desk.shot('d-missing')
    assert len(desk.listing()) == before
    desk.xd('key', 'BackSpace', 'BackSpace', 'sleep', '.8')
    desk.shot('d-completion')
    desk.xd('type', '--delay', 8, '--', 'con')
    desk.xd('key', 'Return')
    wait_for(lambda: len(desk.listing()) == before + 1, 'the session after the correction', desk.window)
    time.sleep(.5)
    beacon_shell = desk.shell()
    assert beacon_shell[0] == beacon, beacon_shell
    print('PASS a mistyped folder is corrected in the dialog')

    desk.create(amber)
    amber_shell = desk.shell()
    desk.xd('key', 'control+Tab', 'sleep', '.4')
    assert desk.shell() == river_shell
    desk.xd('key', 'control+shift+Tab', 'sleep', '.4')
    assert desk.shell() == amber_shell
    desk.xd('key', 'control+shift+Tab', 'sleep', '.4')
    assert desk.shell() == beacon_shell
    desk.submit('exit')
    time.sleep(1)
    desk.shot('d-ended')
    desk.xd('key', 'ctrl+shift+w')
    wait_for(lambda: len(desk.listing()) == before + 1, 'the ended session removed at once', desk.window)
    time.sleep(.6)
    assert desk.shell() == amber_shell, 'the next session is not open'
    print('PASS Ctrl+Tab switches; an ended session goes at once and the next one opens')

    desk.submit('clear; seq 500')
    time.sleep(.6)
    desk.xd('key', 'shift+Home', 'sleep', '.4')
    desk.shot('d-top')
    desk.click(1320, 873)
    desk.shot('d-newest')
    desk.xd('key', 'shift+Home', 'shift+End', 'sleep', '.3')
    assert desk.shell() == amber_shell
    print('PASS Shift+Home and Shift+End')

    # In a small window the files cover the terminal. Nobody types into what is covered.
    window = desk.windows()[0]
    desk.xd('windowsize', '--sync', window, 1000, 640, 'sleep', '.5')
    desk.submit('clear')
    desk.xd('key', 'ctrl+shift+e', 'sleep', '.6', 'key', 'ctrl+shift+t', 'sleep', '.6')
    desk.shot('d-small-new')
    desk.xd('key', 'Escape', 'sleep', '.3')
    desk.submit('touch blind')
    desk.xd('sleep', '.6')
    desk.shot('d-covered')
    assert not (amber/'blind').exists(), 'a covered terminal took the keys'
    desk.xd('key', 'ctrl+shift+e', 'sleep', '.5')
    desk.submit('touch seen')
    wait_for((amber/'seen').exists, 'the terminal after the files closed', desk.window)
    assert not (amber/'blind').exists()
    print('PASS files that cover the terminal take its keys')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='od-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            details(desk)
        finally:
            desk.shot('last')
            desk.close()


if __name__ == '__main__':
    main()
