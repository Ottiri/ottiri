"""Linux only: what is around the terminal: the top bar, the list with its menus, and the bar beside it.

`menus` uses shells on this computer and on one behind a fake `ssh`, `bar` the installed Claude Code CLI
with a mock model."""
import argparse
import json
from http.server import ThreadingHTTPServer
from pathlib import Path
import subprocess as sp
import tempfile
import threading
import time

from agents import Model, configure, reported
from files import project as repository
from pair import stop, wait_for
from workspace import ACCESS, CHANGES, FILES, OPTIONS, Desk, add_host, device_menu, folders, repositories, second_host

# The middle of a menu's first entry, seen from where the menu was opened, and the step to the next.
FIRST, STEP = 23, 34
# What ends or removes something stands below a line.
LINE = 9


def names(desk):
    return {it['terminal']: it['meta'].get('customTitle') for it in reported(desk)}


def menu(desk, x, y, entry=None):
    """Right click, then choose an entry by its place."""
    desk.xd('mousemove', x, y, 'sleep', '.05', 'click', 3, 'sleep', '.4')
    if entry is not None:
        desk.click(x + 60, y + FIRST + STEP * entry)


def rename(desk, name):
    desk.xd('key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', name)
    desk.xd('key', 'Return', 'sleep', '.4')


def top(desk):
    """The views stay in the middle and everything stays inside, at every width."""
    project, = repositories(desk.tmp, 'a-project-with-a-really-long-name')
    desk.open()
    desk.create(project)
    window = desk.windows()[0]
    desk.click(235, 34)
    desk.click(235, 134)
    for width, step in ((1440, 95), (1280, 95), (1000, 95), (720, 48)):
        desk.xd('windowsize', '--sync', window, width, 560, 'sleep', '.5')
        desk.shot(f'top-{width}')
        # Another view, then the terminal again, each by its place seen from the middle.
        desk.click(width // 2 - step, 34)
        desk.shot(f'board-{width}')
        desk.click(width // 2 + step, 34)
        assert desk.shell()[0] == project, width
        # New session is whole: a click near its right end opens the dialog.
        desk.click(width - 22, 34)
        desk.xd('key', 'Escape', 'sleep', '.3')
        assert desk.shell()[0] == project, width
    print('PASS: the views are in the middle and lead somewhere at every width')


def menus(desk):
    first, second = repositories(desk.tmp, 'riverbank', 'beacon')
    tower, tools = folders(desk.tmp, 'tower', 'tools')
    host = second_host(desk, tower, tools)
    try:
        desk.open()
        desk.create(first)
        desk.create(second)
        a, b = (it['terminal'] for it in sorted(reported(desk), key=lambda it: it['createdAtMs']))
        assert desk.shell()[0] == second

        # Both sessions, but only one is on the screen: the menu is about the other.
        menu(desk, 150, 190)
        desk.shot('menu-session')
        desk.xd('key', 'Escape', 'sleep', '.3')
        assert desk.shell()[0] == second, 'a right click or Escape changed the session'
        menu(desk, 150, 190)
        desk.click(60, 190)
        assert desk.shell()[0] == second, 'the click that closes a menu went through it'
        menu(desk, 150, 190, 0)
        rename(desk, 'Upstream')
        wait_for(lambda: names(desk) == {a: 'Upstream', b: None}, 'the name of the other session', desk.window)
        assert desk.shell()[0] == second
        print('PASS: the menu of a session that is not on the screen renames that one')

        menu(desk, 150, 190)
        desk.xd('key', 'Down', 'Down', 'Down', 'Down', 'Return', 'sleep', '.4')
        desk.shot('menu-end')
        desk.xd('key', 'Return', 'sleep', '.5')
        assert len(names(desk)) == 2, 'Return ended a session'
        # The row above goes away while the menu of the second one is open.
        menu(desk, 150, 246)
        sp.run(desk.command + ['end', a], env=desk.env, timeout=20, check=True, stdout=sp.DEVNULL)
        wait_for(lambda: a not in names(desk), 'the end of the first', desk.window)
        time.sleep(1)
        desk.click(210, 246 + FIRST)
        rename(desk, 'Downstream')
        wait_for(lambda: names(desk) == {b: 'Downstream'}, 'the right name after rows moved', desk.window)
        # A menu whose session is gone closes.
        menu(desk, 150, 190)
        sp.run(desk.command + ['end', b], env=desk.env, timeout=20, check=True, stdout=sp.DEVNULL)
        wait_for(lambda: not names(desk), 'the end of the second', desk.window)
        time.sleep(1)
        desk.shot('menu-gone')
        print('PASS: a menu stays with its session while rows move, and closes with it')

        desk.create(first)
        add_host(desk, 'tower')
        desk.shot('hosts')
        # This computer, its session, then the other Host. The dialog has the other Host chosen.
        menu(desk, 150, 240)
        desk.shot('menu-host')
        desk.click(210, 240 + FIRST)
        desk.shot('new-there')
        desk.xd('key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', tower)
        desk.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab', 'space', 'Return', 'sleep', 1.5)
        assert desk.shell()[0] == tower
        menu(desk, 150, 286, 0)
        rename(desk, 'Lighthouse')
        print('PASS: the menu of a Host starts a session there')

        # Fold that Host, go to the other session, and find the hidden one.
        desk.click(150, 240)
        desk.click(150, 190)
        assert desk.shell()[0] == first
        desk.shot('folded')
        desk.xd('key', 'ctrl+shift+k', 'sleep', '.5')
        desk.xd('type', '--delay', 12, '--', 'lighthouse')
        desk.xd('sleep', 1, 'key', 'Return', 'sleep', 1)
        desk.shot('revealed')
        assert desk.shell()[0] == tower
        desk.click(150, 190)
        desk.click(150, 286)
        assert desk.shell()[0] == tower, 'the session is not in the list'
        print('PASS: Search shows a session of a folded Host in the list')

        stop(host)
        time.sleep(2)
        menu(desk, 150, 240)
        desk.shot('menu-offline')
        # Not possible now, so nothing opens and the menu stays.
        desk.click(210, 240 + FIRST)
        desk.xd('key', 'Escape', 'sleep', '.3')
        menu(desk, 150, 286)
        desk.shot('menu-offline-session')
        desk.xd('key', 'Escape', 'sleep', '.3')
        desk.click(150, 190)
        assert desk.shell()[0] == first
        print('PASS: an offline Host offers to connect again')

        # Removing it asks first, also from here. Return is on Cancel, and Escape leads back to the list.
        saved = lambda: [it['sshTarget'] for it in json.loads((desk.profile/'xdg/config/hosts.json').read_text())]
        for answer in ('Return', 'Escape'):
            menu(desk, 150, 240)
            desk.click(210, 240 + FIRST + 2 * STEP + LINE)
            desk.shot(f'menu-remove-{answer}')
            desk.xd('key', answer, 'sleep', '.4', 'key', 'Escape', 'sleep', '.4')
            assert saved() == ['tower'] and desk.shell()[0] == first, answer
        # The same from the menu inside Settings.
        desk.click(1210, 34)
        device_menu(desk, 1, 2, danger=True)
        desk.shot('settings-remove')
        desk.xd('key', 'Tab', 'Return', 'sleep', '.6', 'key', 'Escape', 'sleep', '.4')
        assert saved() == [] and desk.shell()[0] == first
        print('PASS: an SSH computer is removed after a question, from both menus')

        # The project menu with the keyboard: the second project, then all of them again.
        desk.create(second)
        desk.click(235, 34)
        desk.xd('key', 'Down', 'Down', 'sleep', '.2')
        desk.shot('menu-projects')
        desk.xd('key', 'Return', 'sleep', '.6')
        desk.click(150, 190)
        one = desk.shell()[0]
        desk.click(235, 34)
        desk.shot('menu-projects-marked')
        desk.xd('key', 'Up', 'Return', 'sleep', '.6')
        desk.click(150, 190)
        other = desk.shell()[0]
        assert sorted((one, other)) == sorted((first, second)), (one, other)
        desk.click(235, 34)
        desk.xd('key', 'Home', 'Return', 'sleep', '.6')
        print('PASS: the project menu works with the keyboard')

        # A click beside a dialog closes it, unless something was typed there.
        menu(desk, 150, 190, 0)
        desk.click(60, 700)
        assert desk.shell()[0] == other, 'the dialog did not close'
        menu(desk, 150, 190, 0)
        desk.xd('key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', 'Kept text')
        desk.click(60, 700)
        desk.shot('rename-kept')
        desk.xd('key', 'Return', 'sleep', '.6')
        assert 'Kept text' in names(desk).values()
        print('PASS: a click outside closes a dialog, and never loses what was typed')

        # Everything of a menu and of Settings is inside the smallest window.
        win = desk.windows()[0]
        desk.xd('windowsize', '--sync', win, 720, 480, 'sleep', 1)
        desk.click(150, 34)
        desk.shot('small-projects')
        desk.xd('key', 'Escape', 'sleep', '.3', 'key', 'ctrl+comma', 'sleep', '.5')
        desk.shot('small-general')
        desk.xd('key', 'Down', 'sleep', '.3')
        desk.shot('small-computers')
        desk.xd('key', 'Down', 'sleep', '.3')
        desk.shot('small-keys')
        desk.xd('key', 'Escape', 'sleep', '.3')
    finally:
        stop(host)


def persistent(desk):
    """Only its own confirmation ends a persistent session, running or not."""
    project, = folders(desk.tmp, 'mobile')
    desk.open()
    desk.create(project)
    session = reported(desk)[0]['terminal']
    here = lambda: {it['terminal']: it for it in reported(desk)}
    marked = lambda: here()[session]['meta'].get('persistent') is True
    end = lambda *more: sp.run(desk.command + ['end', session, *more], env=desk.env, timeout=20, capture_output=True, text=True)

    def mark(on):
        menu(desk, 150, 190, 1)
        wait_for(lambda: marked() == on, 'the mark', desk.window)
        desk.xd('sleep', '.4')
    mark(True)
    desk.shot('marked')
    menu(desk, 150, 190)
    desk.shot('menu')
    desk.xd('key', 'Escape', 'sleep', '.3')
    refused = end()
    assert refused.returncode and '--persistent' in refused.stderr, refused.stderr
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4')
    desk.shot('dialog')
    # What ends every other session does nothing here: Return, and the red button without the tick.
    desk.xd('key', 'Return', 'sleep', '.4')
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4', 'key', 'Tab', 'Return', 'Escape', 'sleep', '.4')
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4')
    desk.click(60, 700)
    assert marked() and here()[session].get('exitCode') is None
    assert desk.shell()[0] == project, 'the terminal has no keys after the question'
    print('PASS: a habit does not end a persistent session')

    # It is marked elsewhere while the usual question is open. The Host decides.
    mark(False)
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4')
    change = {'t': 'term.update', 'id': 1, 'terminal': session, 'meta': {'persistent': True}}
    reported(desk, 'res', 'ok', first=change)
    wait_for(marked, 'the mark of another device', desk.window)
    desk.xd('sleep', '.5', 'key', 'Tab', 'Return', 'sleep', '.8')
    desk.shot('asked-again')
    assert marked()
    desk.xd('key', 'Escape', 'sleep', '.3')
    print('PASS: a mark that comes while the usual question is open counts')

    desk.xd('type', '--delay', 8, '--', 'exit')
    desk.xd('key', 'Return', 'sleep', '1')
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4')
    desk.shot('dialog-ended')
    desk.xd('key', 'Tab', 'Return', 'sleep', '.4', 'key', 'Escape', 'sleep', '.3')
    assert session in here(), 'an ended one went without its question'
    # With the keyboard alone: back to the tick, then on to the button.
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.4', 'key', 'shift+Tab', 'space', 'sleep', '.2')
    desk.shot('ticked')
    desk.xd('key', 'Tab', 'Tab', 'Return', 'sleep', '.5')
    wait_for(lambda: session not in here(), 'the end after the tick', desk.window)
    print('PASS: the tick and the keyboard remove it, also after it ended')


def bar(desk):
    river, = folders(desk.tmp, 'river')
    repository(river)
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', river, server.server_port)
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def columns():
        file = desk.tmp/'columns'
        desk.ready()
        desk.submit(f'stty size > {file}.tmp; mv {file}.tmp {file}')
        wait_for(file.exists, 'the terminal size', desk.window)
        size = int(file.read_text().split()[1])
        file.unlink()
        return size

    try:
        desk.create(river)
        shell, = names(desk)
        wide = columns()
        time.sleep(1.5)
        desk.shot('bar-shell')
        # The two views share one panel. The icon of the one that is open closes it.
        desk.click(*CHANGES)
        time.sleep(1)
        desk.shot('bar-changes')
        desk.click(*FILES)
        time.sleep(1)
        desk.shot('bar-files')
        desk.click(600, 600)
        assert columns() < wide - 30
        desk.click(*CHANGES)
        desk.click(*CHANGES)
        assert columns() == wide, 'the second click did not close the panel'
        # A shell has no Options and no Access.
        desk.click(*OPTIONS)
        desk.click(*ACCESS)
        assert columns() == wide
        print('PASS: Changes and Files share one panel, and their icons open and close it')

        # Without a mouse: into the bar, up to the menu beside the title, then Rename.
        desk.xd('key', 'ctrl+shift+b', 'Up', 'sleep', '.4')
        desk.shot('bar-keys')
        desk.xd('key', 'Return', 'sleep', '.4')
        desk.shot('bar-title-menu')
        desk.xd('key', 'Down', 'Return', 'sleep', '.4')
        rename(desk, 'By key')
        wait_for(lambda: names(desk)[shell] == 'By key', 'the name', desk.window)
        desk.xd('key', 'ctrl+shift+b', 'Down', 'Return', 'sleep', '.8', 'key', 'Escape', 'sleep', '.4')
        assert columns() == wide, 'the keys did not return to the terminal'
        desk.xd('key', 'ctrl+shift+b', 'Down', 'Escape', 'sleep', '.3')
        assert columns() == wide
        desk.rename('By title')
        wait_for(lambda: names(desk)[shell] == 'By title', 'the name', desk.window)
        print('PASS: the bar and the menu of the title work with the keyboard')

        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', river)
        desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: len(names(desk)) == 2, 'an agent', desk.window)
        agent, = set(names(desk)) - {shell}
        time.sleep(5)
        row = lambda id: (150, 190 + 56 * list(names(desk)).index(id))
        desk.shot('bar-agent')
        desk.click(*ACCESS)
        time.sleep(.8)
        desk.shot('bar-access')
        heading = lambda: desk.ink(932, 204, 110, 20)
        shown = heading()
        # Opened by hand, it has the keys, and Shift+Tab goes round in it: last stop, Close.
        desk.xd('key', 'shift+Tab', 'shift+Tab', 'space', 'sleep', '.5')
        desk.shot('bar-access-closed')
        assert heading() != shown, 'Close was not reached with Shift+Tab'
        desk.click(*ACCESS)
        time.sleep(.8)
        # The terminal beside it takes keys, and nothing takes them away.
        desk.click(600, 600)
        desk.xd('type', '--delay', 20, '--', 'typed beside access')
        time.sleep(6)
        desk.xd('type', '--delay', 20, '--', ' and later')
        desk.shot('bar-access-typed')
        desk.xd('key', 'Return')
        wait_for(lambda: any('typed beside access and later' in prompt for prompt in Model.prompts), 'the prompt',
                 desk.window)
        # It belongs to the agent on the screen, so it goes away with it. Files take its place.
        desk.click(*row(shell))
        assert columns() == wide, 'Agent access stayed beside a shell'
        desk.click(*row(agent))
        # The same without a mouse, while the panel has the keys.
        desk.click(*ACCESS)
        desk.xd('sleep', '.5', 'key', 'ctrl+Page_Down', 'sleep', '.8')
        assert columns() == wide, 'the keys went away with the panel'
        desk.click(*row(agent))
        desk.click(*ACCESS)
        desk.xd('sleep', '.5', 'key', 'ctrl+1', 'sleep', '.4', 'key', 'ctrl+3', 'sleep', '.4')
        desk.click(*ACCESS)
        desk.click(*ACCESS)
        time.sleep(.5)
        desk.click(*FILES)
        time.sleep(1)
        desk.shot('bar-files-for-access')
        desk.click(*ACCESS)
        time.sleep(.5)
        desk.shot('bar-access-for-files')
        desk.xd('key', 'Escape', 'sleep', '.4')
        desk.click(*OPTIONS)
        desk.shot('bar-options')
        desk.xd('key', 'Escape', 'sleep', '.4')
        # The list's menu opens the same for a session that is not on the screen.
        desk.click(*row(shell))
        menu(desk, *row(agent), 2)
        time.sleep(.5)
        desk.shot('bar-access-elsewhere')
        desk.xd('key', 'Escape', 'sleep', '.4')
        assert columns() == wide
        print('PASS: Agent access opens beside its agent and leaves the keys to the terminal')

        # In a small window a panel covers the terminal and takes its keys. The bar stays.
        window = desk.windows()[0]
        desk.click(*row(agent))
        desk.xd('windowsize', '--sync', window, 720, 560, 'sleep', '.5')
        desk.shot('bar-small')
        Model.prompts.clear()
        desk.click(696, ACCESS[1])
        time.sleep(.6)
        desk.shot('bar-small-access')
        desk.xd('type', '--delay', 20, '--', 'blind to all this')
        desk.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab')
        desk.xd('type', '--delay', 20, '--', 'blind')
        desk.xd('key', 'Escape', 'sleep', '.5')
        desk.shot('bar-small-after')
        desk.submit('seen')
        wait_for(lambda: Model.prompts, 'a prompt', desk.window)
        assert not any('blind' in prompt for prompt in Model.prompts), Model.prompts
        print('PASS: a panel that covers the terminal takes its keys, and the bar stays')
    finally:
        server.shutdown()


def main():
    parts = {'top': top, 'menus': menus, 'persistent': persistent, 'bar': bar}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('part', choices=parts)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='ow-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            parts[args.part](desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
