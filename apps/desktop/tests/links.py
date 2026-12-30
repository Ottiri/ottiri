"""Linux only: what a click on printed text opens, and what the Conversation copies.

`terminal` prints paths in a shell here and on a Host behind a fake `ssh`. `agents` lets the real
Claude, Codex and Pi CLIs name a file. `conversation` clicks and copies in an answer of Claude. What
the desktop would open is written down."""
import argparse
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

from conversation import Sessions
from pair import stop, wait_for
from workspace import MAC, READ_ONLY, WINDOWS, Desk, add_host, cell, folders, links, second_host

# A file that says what to start.
BAD = 'bad.command' if MAC else 'bad.cmd' if WINDOWS else 'bad.desktop'


class Opened:
    """What the desktop was asked to open. Each entry is the number of its arguments and the argument."""

    def __init__(self, desk, tmp):
        self.desk, self.read, self.seen = desk, links(desk, tmp), 0

    def next(self, what):
        wait_for(lambda: len(self.read()) > self.seen, what, self.desk.window)
        time.sleep(.3)
        lines = self.read()[self.seen:]
        assert len(lines) == 2 and lines[0] == '1', f'{what}: {lines}'
        self.seen += 2
        return lines[1].replace('\\', '/') if WINDOWS else lines[1]

    def nothing(self, what):
        time.sleep(1)
        assert len(self.read()) == self.seen, f'{what}: {self.read()[self.seen:]}'


def follow(desk, x, y):
    desk.xd('mousemove', x, y, 'keydown', 'ctrl', 'sleep', '.1', 'click', 1, 'sleep', '.1', 'keyup', 'ctrl')


def clipboard(desk):
    return desk.copied().decode()


def terminal(desk, tmp):
    here, away, tower, tools = folders(tmp, 'river', 'away', 'tower', 'tools')
    (here/'src').mkdir()
    (here/'src/main.rs').write_text('fn main() {}\n')
    (here/'my notes.txt').write_text('notes\n')
    (here/'page.html').write_text('<p>page</p>\n')
    (here/'run.sh').write_text('#!/bin/sh\ntouch started\n')
    (here/'run.sh').chmod(0o755)
    (here/BAD).write_text('[Desktop Entry]\nExec=touch started\n')
    deep = away/'-'.join(['a-long-name'] * 9)/'and-more'
    deep.mkdir(parents=True)
    (deep/'crop.png').write_bytes(b'picture')
    (away/'crop.png').write_bytes(b'small')
    opened = Opened(desk, tmp)
    host = second_host(desk, tower, tools)

    def show(text):
        (tmp/'said').write_text(text)
        desk.submit(f'clear; cat {tmp}/said')
        time.sleep(.6)

    try:
        desk.open()
        # The home folder of a session is the profile's own.
        desk.create(here)
        home = desk.profile/'home'
        (home/'at-home.txt').write_text('home\n')
        root = '/' if WINDOWS else ''
        lines = [
            (f'see {away}/crop.png now', 10, away/'crop.png'),
            ('see ~/at-home.txt.', 8, home/'at-home.txt'),
            ('see src/main.rs:42, then', 8, here/'src/main.rs'),
            ('see (src/main.rs:42:7)', 8, here/'src/main.rs'),
            ('see `src/main.rs`.', 8, here/'src/main.rs'),
            ("see 'my notes.txt'", 9, here/'my notes.txt'),
            (f'see "{here}/my notes.txt"', 9, here/'my notes.txt'),
            (f'see file://{root}{here}/my%20notes.txt', 9, here/'my notes.txt'),
            ('see page.html', 8, here/'page.html'),
            (f'see \033]8;;file://tower{root}{here}/src/main.rs\033\\this one\033]8;;\033\\', 8, here/'src/main.rs'),
        ]
        show('\n'.join(line for line, *_ in lines) + '\n')
        desk.shot('forms')
        for row, (line, column, file) in enumerate(lines):
            follow(desk, *cell(column, row))
            assert opened.next(line) == str(file), line
        print('PASS: each way to name a file opens it')

        long = str(deep/'crop.png')
        show(f'see {long} now\n')
        for place in ((10, 0), (3, 1)):
            follow(desk, *cell(*place))
            assert opened.next('a wrapped path') == long
        # Near the edge, where a program breaks a line.
        cut = 106
        show(f'  see {long[:cut]}\n  {long[cut:]} now\n')
        desk.shot('broken')
        for place in ((10, 0), (5, 1)):
            follow(desk, *cell(*place))
            assert opened.next('a path that the program broke') == long
        print('PASS: a path on two lines opens from both')

        show(f'https://example.test/a.png\n{away}/none.png\n{away}\n{here}/{BAD}\nand/or\n{here}/run.sh\n')
        follow(desk, *cell(5, 0))
        assert opened.next('a web link') == 'https://example.test/a.png'
        for row, name in ((1, 'missing'), (2, 'folder'), (3, 'starter'), (4, 'words')):
            follow(desk, *cell(4, row))
            opened.nothing(name)
            desk.shot(f'not-{name}')
        if not WINDOWS:
            os.mkfifo(away/'pipe.txt')
        show(f'{away}/pipe.txt\n\n\n\n\n{here}/run.sh\n')
        follow(desk, *cell(5, 0))
        opened.nothing('a pipe')
        desk.shot('not-pipe')
        follow(desk, *cell(5, 5))
        if WINDOWS:  # Its name alone starts it, also that of a copy.
            opened.nothing('a program')
        else:
            copied = Path(opened.next('a program'))
            assert copied != here/'run.sh' and copied.stat().st_mode & 0o777 == READ_ONLY
        # Without Ctrl nothing opens.
        desk.click(*cell(5, 0))
        desk.click(*cell(5, 5))
        opened.nothing('a click without Ctrl')
        assert not (here/'started').exists()
        print('PASS: what is no file says so, a program is only read, and a plain click opens nothing')

        (tower/'lake').mkdir()
        (tower/'lake/there.png').write_bytes(b'from the other Host')
        (tower/'outside.png').write_bytes(b'outside')
        add_host(desk, 'tower')
        desk.create_on(1, tower/'lake')
        show(f'see there.png\nsee {tower}/outside.png\n')
        for row, text in ((0, b'from the other Host'), (1, b'outside')):
            follow(desk, *cell(8, row))
            copied = Path(opened.next('a file of the other Host'))
            assert copied.is_relative_to(desk.profile) and copied.read_bytes() == text
            assert copied.stat().st_mode & 0o777 == READ_ONLY
        desk.shot('other-host')
        stop(host)
        time.sleep(3)
        follow(desk, *cell(8, 0))
        opened.nothing('a Host that is gone')
        desk.shot('offline')
        print('PASS: a file of another Host opens as a copy, also outside the project')
    finally:
        stop(host)


def agents(desk, tmp):
    project, = folders(tmp, 'riverbank')
    file = tmp/'shown'/'crop.png'
    file.parent.mkdir()
    file.write_bytes(b'picture')
    # The end of a window's width is where each agent breaks its lines in its own way.
    long = tmp/'-'.join(['a-long-name'] * 9)/'and-more'/'crop.png'
    long.parent.mkdir(parents=True)
    long.write_bytes(b'long')
    talks = Sessions(desk, project, {'short': f'I looked at it: {file}',
                                    'broken': f'I looked at it: {long} and more'})
    opened = Opened(desk, tmp)
    # Claude copies a line that is clicked quickly.
    desk.own_clipboard()
    desk.open()
    for tabs, name in ((1, 'claude'), (2, 'codex'), (3, 'pi')):
        id = talks.begin(tabs)
        time.sleep(5)
        for word, target in (('short', file), ('broken', long)):
            desk.xd('type', '--delay', 8, '--', f'the {word} one for {name}')
            desk.xd('sleep', '.6', 'key', 'Return')
            talks.finished(id, f'the {word} one for {name}')
            time.sleep(1)
            desk.shot(f'{name}-{word}')
            # Where the answer is differs. The first row of it from below that opens counts.
            before = opened.seen
            for row in reversed(range(36)):
                follow(desk, *cell(30, row))
                time.sleep(.15)
                if len(opened.read()) > before:
                    break
            assert opened.next(f'{name}: the {word} path') == str(target)
        print(f'PASS: a path that {name} names opens')


ANSWER = '''The picture is {file}, and `src/main.rs:3` has the code. See [the notes](notes.md).

```sh
echo "first"
  echo second
```

| File | What it does | Result |
|---|---|---|
| `src/main.rs` | {words} | done |
| src/other.rs | short | open |

{more}
'''


def conversation(desk, tmp):
    project, = folders(tmp, 'riverbank')
    (project/'src').mkdir()
    (project/'src/main.rs').write_text('fn main() {}\n')
    (project/'notes.md').write_text('notes\n')
    (tmp/'crop.png').write_bytes(b'picture')
    # The short name on a Mac too: the places of the links depend on its length.
    answer = ANSWER.format(file=str(tmp/'crop.png').removeprefix('/private'), words='many words about it ' * 6, more='').rstrip()
    long = '\n\n'.join(f'Paragraph {number}. ' + 'It has some words. ' * (number * 7 % 40) for number in range(60))
    talks = Sessions(desk, project, {'the answer': answer, 'the long one': long}, {'lookaround': 'echo one; echo two'})
    opened = Opened(desk, tmp)
    desk.open()
    claude = talks.begin(1)
    time.sleep(5)
    talks.switch()
    desk.submit('give me the answer')
    talks.finished(claude, 'give me the answer')
    time.sleep(1.5)
    desk.shot('answer')
    for x, y, target in ((719, 281, tmp/'crop.png'), (907, 282, project/'src/main.rs'), (1127, 281, project/'notes.md'),
                         (570, 426, project/'src/main.rs')):
        desk.click(x, y)
        assert Path(opened.next(f'the link at {x}, {y}')).resolve() == target
    # This one is not there.
    desk.click(574, 475)
    opened.nothing('a missing file')
    desk.shot('missing')
    print('PASS: paths in an answer, in backticks, in a table and behind a name open with a click')

    desk.own_clipboard()
    for y, text in ((169, 'give me the answer'), (255, answer)):
        desk.click(1233, y)
        assert clipboard(desk) == text, clipboard(desk)
    desk.shot('copied')
    desk.click(1204, 333)
    assert clipboard(desk) == 'echo "first"\n  echo second', clipboard(desk)
    desk.click(1204, 392)
    table = clipboard(desk).split('\n')
    assert table[:2] == ['| File | What it does | Result |', '|---|---|---|'] and len(table) == 4, table
    # The keys still go to the reply.
    desk.click(861, 827)
    print('PASS: a message, a block of code and a table are copied whole')

    desk.submit('lookaround')
    talks.until(lambda: talks.prompts('lookaround') == 1 and talks.info(claude).get('agentStatus') == 'finished', 'the command')
    time.sleep(1.5)
    desk.click(596, 629)
    desk.xd('sleep', '.5')
    desk.shot('tool')
    desk.click(1194, 646)
    assert clipboard(desk) == 'one\ntwo', clipboard(desk)
    print('PASS: a step shows what it did and what came out, not JSON')

    desk.submit('now the long one')
    talks.finished(claude, 'now the long one')
    time.sleep(1.5)
    desk.shot('long')
    window = desk.windows()[0]
    # Home from the list, not from the box, where it moves the cursor.
    desk.click(420, 400)
    desk.xd('key', 'Home', 'sleep', '.6')
    desk.shot('home')
    desk.click(1233, 169)
    assert clipboard(desk) == 'give me the answer', 'the first message is not at the top'
    print('PASS: Home shows the first message at its place')
    desk.xd('windowsize', '--sync', window, 720, 560, 'sleep', 1)
    desk.xd('key', 'Home', 'sleep', '.6')
    desk.shot('small')


def main():
    parts = {'terminal': terminal, 'agents': agents, 'conversation': conversation}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('part', choices=parts)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='ol-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            parts[args.part](desk, desk.tmp)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
