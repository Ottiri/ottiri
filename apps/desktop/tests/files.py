"""Linux only: the changes and files of a session's project, read beside its terminal.

This computer's Host and one behind a fake `ssh`. What the desktop would open is written down."""
import argparse
import os
from pathlib import Path
import subprocess as sp
import tempfile
import time

from pair import stop, wait_for
from workspace import MAC, READ_ONLY, WINDOWS, Desk, add_host, folders, links, second_host

GIT = {'GIT_AUTHOR_NAME': 't', 'GIT_AUTHOR_EMAIL': 't@localhost', 'GIT_COMMITTER_NAME': 't',
       'GIT_COMMITTER_EMAIL': 't@localhost', 'GIT_CONFIG_GLOBAL': '/dev/null'}


def project(at):
    """A repository with one change of every kind."""
    git = lambda *args: sp.check_call(['git', '-C', at, *args], env=os.environ | GIT, stdout=sp.DEVNULL)
    (at/'src/deep').mkdir(parents=True)
    code = [f'let line_{n} = {n};' for n in range(1, 81)]
    (at/'src/main.rs').write_text('\n'.join(code) + '\n')
    (at/'src/deep/old name.rs').write_text('fn kept() {}\n' * 6)
    (at/'gone.txt').write_text('was here\n')
    (at/'run.sh').write_text('#!/bin/sh\necho no\n')
    (at/'run.sh').chmod(0o755)
    (at/('Notes.command' if MAC else 'Notes.cmd' if WINDOWS else 'Notes.desktop')).write_text('[Desktop Entry]\nExec=touch started\n')
    (at/'blob.bin').write_bytes(bytes(range(256)))
    git('init', '-q', '-b', 'main')
    git('add', '.')
    git('commit', '-qm', 'one')
    code[2] = 'let line_3 = "changed";'
    code[70] = 'let line_71 = "' + 'long ' * 60 + '";'
    (at/'src/main.rs').write_text('\n'.join(code) + '\n')
    git('mv', 'src/deep/old name.rs', 'src/deep/new näme.rs')
    (at/'gone.txt').unlink()
    # Escape sequences and marks that reorder text, in a name and in the content.
    (at/'src/evil \u202etxt.rs').write_text('a\u202eb\x1b]0;x\x07c\n<b>not markup</b>\n')


def files(desk, tmp):
    here, plain, tower, tools = folders(tmp, 'river', 'plain', 'tower', 'tools')
    project(here)
    (tower/'lake').mkdir()
    project(tower/'lake')
    opened = links(desk, tmp)
    host = second_host(desk, tower, tools)

    def columns():
        file = tmp/'columns'
        desk.ready()
        desk.submit(f'stty size > {file}.tmp; mv {file}.tmp {file}')
        wait_for(file.exists, 'the terminal size', desk.window)
        size = file.read_text().split()[1]
        file.unlink()
        return int(size)

    def last_opened(count, what):
        wait_for(lambda: len(opened()) >= count * 2, what, desk.window)
        time.sleep(.5)
        assert len(opened()) == count * 2, opened()
        assert opened()[-2] == '1', opened()
        return Path(opened()[-1])

    try:
        desk.open()
        desk.create(str(here))
        wide = columns()
        # The panel takes room from the terminal and gives it back.
        desk.xd('key', 'ctrl+shift+e', 'sleep', 1.5)
        desk.shot('f1-changes')
        desk.click(600, 600)
        narrow = columns()
        assert narrow < wide - 30, (wide, narrow)
        # Dragging the border changes that.
        desk.xd('mousemove', 914, 600, 'mousedown', 1, 'mousemove', 880, 600, 'mousemove', 1014, 600, 'mouseup', 1,
                'sleep', '.5')
        desk.click(600, 600)
        assert columns() > narrow + 5
        desk.xd('mousemove', 1014, 600, 'mousedown', 1, 'mousemove', 980, 600, 'mousemove', 914, 600, 'mouseup', 1,
                'sleep', '.5')
        print('PASS: the changes lie beside the terminal, with a border that moves')

        # Not staged: gone.txt, src/main.rs. Staged: the renamed one. New: the odd one.
        desk.click(1100, 260)
        time.sleep(1)
        desk.shot('f2-diff')
        desk.xd('key', 'End', 'Page_Down', 'Page_Down', 'sleep', '.3')
        desk.shot('f3-diff-end')
        desk.xd('key', 'Right', 'sleep', 1)
        desk.shot('f4-renamed')
        desk.xd('key', 'Right', 'sleep', 1)
        desk.shot('f5-odd')
        # The diff on the screen follows the file.
        desk.xd('key', 'Left', 'Left', 'Left', 'sleep', 1)
        desk.shot('f6-gone')
        desk.xd('key', 'Escape', 'Down', 'sleep', '.3')
        desk.shot('f7-chosen')
        desk.xd('key', 'Return', 'sleep', '.5')
        (here/'src/main.rs').write_text('one line now\n')
        time.sleep(5)
        desk.shot('f8-followed')
        assert not opened()
        print('PASS: every kind of change is shown and follows the file')

        desk.xd('key', 'Return')
        target = last_opened(1, 'the changed file opened')
        assert target == here/'src/main.rs', target
        print('PASS: a changed file opens in the program of the desktop')

        # Files: folders first. blob.bin, Notes.desktop, run.sh follow .git and src.
        desk.click(1049, 130)
        time.sleep(1)
        desk.xd('key', 'Down', 'Down', 'Return', 'sleep', 1)
        desk.shot('f9-tree')
        desk.xd('key', 'Down', 'Return', 'sleep', 1)
        desk.shot('f10-tree-deep')
        desk.click(1100, 169)
        desk.xd('type', '--delay', 20, 'run')
        time.sleep(1.5)
        desk.shot('f11-found')
        desk.xd('key', 'Down', 'Return', 'sleep', 1)
        desk.shot('f12-script')
        desk.click(971, 213)
        if WINDOWS:  # Its name alone starts it, also that of a copy.
            time.sleep(1)
            assert len(opened()) == 2, opened()
        else:
            target = last_opened(2, 'the script opened')
            # A program is shown as a copy that cannot run and cannot be mistaken for the original.
            assert target != here/'run.sh' and target.name == 'run.sh' and target.stat().st_mode & 0o777 == READ_ONLY
            assert target.read_text() == (here/'run.sh').read_text()
        desk.shot('f13-copied')
        desk.xd('key', 'Escape', 'sleep', '.5')
        for name, shot in (('blob', 'f14-binary'), ('notes', 'f15-starter')):
            desk.click(1100, 169)
            desk.xd('key', 'ctrl+a')
            desk.xd('type', '--delay', 20, name)
            desk.xd('sleep', 1.2, 'key', 'Down', 'Return', 'sleep', '.8')
            if name == 'notes':
                desk.click(971, 213)
                time.sleep(1)
            desk.shot(shot)
            desk.xd('key', 'Escape', 'sleep', '.5')
        assert len(opened()) == (2 if WINDOWS else 4), opened()
        print('PASS: files are found and read; programs are not started')

        # Closing gives the keys and the room back to the terminal.
        desk.xd('key', 'Escape', 'sleep', '.5')
        assert columns() == wide
        # The Inbox leads to the changes of the session it shows.
        desk.xd('key', 'ctrl+2', 'sleep', '.8')
        desk.click(520, 150)
        desk.shot('f15b-inbox')
        desk.click(850, 272)
        time.sleep(1)
        desk.shot('f15c-from-inbox')
        desk.xd('key', 'Escape', 'sleep', '.5')
        assert columns() == wide
        # A folder without Git, then the other Host.
        desk.create(str(plain))
        desk.xd('key', 'ctrl+shift+e', 'sleep', 1.5)
        desk.click(964, 130)
        time.sleep(1)
        desk.shot('f16-no-git')
        desk.xd('key', 'Escape')
        add_host(desk, 'tower')
        desk.create_on(1, tower/'lake')
        desk.xd('key', 'ctrl+shift+e', 'sleep', 1.5)
        desk.shot('f17-other-host')
        desk.click(1100, 260)
        time.sleep(1)
        desk.click(1026, 213)
        target = last_opened(2 if WINDOWS else 3, 'a copy from the other Host opened')
        assert target.is_relative_to(desk.profile) and target.name == 'main.rs', target
        assert target.read_text() == (tower/'lake/src/main.rs').read_text()
        assert target.stat().st_mode & 0o777 == READ_ONLY
        desk.shot('f18-copy')
        print('PASS: the project of another Host is read the same way and opened as a copy')

        # That Host goes away while the panel is open, and the window goes on.
        stop(host)
        time.sleep(5)
        desk.shot('f19-offline')
        desk.xd('key', 'ctrl+shift+e', 'sleep', '.5')
        desk.xd('key', 'ctrl+Page_Up', 'sleep', 1)
        desk.xd('windowsize', '--sync', desk.windows()[0], 760, 700)
        desk.xd('key', 'ctrl+shift+e', 'sleep', 1.5)
        desk.shot('f20-narrow')
        desk.xd('key', 'Escape', 'sleep', '.5')
        columns()
        print('PASS: a lost Host and a narrow window')
    finally:
        stop(host)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='of-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            files(desk, desk.tmp)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
