"""Marks and desktop notifications for agents that finish or ask, in two workspace windows.

The installed Claude Code CLI runs with a temporary home and a mock model server, as in agents.py. A
private D-Bus and a notification service that only writes down its calls stand in for the desktop on Linux.
Windows shows the real notifications."""
import argparse
import contextlib
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import signal
import subprocess as sp
import tempfile
import threading
import time

from agents import Model, configure, reported
from pair import stop, wait_for
from workspace import LINUX, MAC, WINDOWS, Desk, folders


def owner_of(desk, sender):
    """The window that announced it."""
    if MAC:
        return str(sender)
    reply = sp.check_output(['dbus-send', '--session', '--print-reply=literal', '--dest=org.freedesktop.DBus', '/',
                             'org.freedesktop.DBus.GetConnectionUnixProcessID', f'string:{sender}'],
                            env=desk.env, text=True, timeout=10)
    shown, = [it for it in desk.windows() if desk.xd('getwindowpid', it) == reply.split()[-1]]
    return shown


@contextlib.contextmanager
def listening(desk, server):
    """What the window announces from here on: the calls of one kind, the file that clicks on one, and the
    service that writes them down on Linux."""
    log, click = desk.tmp/'notifications', desk.tmp/'click'
    bus = None if not LINUX else sp.Popen(['dbus-daemon', '--session', '--nofork', '--print-address=1'], stdout=sp.PIPE, text=True)
    service = watcher = None
    desk.env |= {'LOG': str(log), 'CLICK': str(click)}

    def calls(kind='show'):
        return [call for call in map(json.loads, log.read_text().splitlines()) if kind in call]
    try:
        if WINDOWS:
            import win
            watcher = win.notices(desk.tmp, log, click)
            wait_for(log.exists, 'the watcher of the notifications')
        elif MAC:
            log.touch()
        else:
            desk.env['DBUS_SESSION_BUS_ADDRESS'] = bus.stdout.readline().strip()
            service = sp.Popen([server], env=desk.env)
            wait_for(log.exists, 'notification service', service)
        yield calls, click, service
    finally:
        stop(service)
        stop(bus)
        if watcher:
            watcher.send(signal.SIGKILL)


def attention(desk, server):
    project, = folders(desk.tmp, 'riverbank')
    model = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, model.server_port)
    desk.command.insert(1, '--user-shell-env')
    second = None
    with listening(desk, server) as (calls, click, service):
        try:
            def session(id):
                return next(info for info in reported(desk) if info['terminal'] == id)

            def until(id, wanted):
                wait_for(lambda: session(id).get('agentStatus') == wanted, wanted, desk.window)

            def prompt(text):
                desk.submit(text)
                time.sleep(.3)
                # Again, for an agent that took the first one as part of a paste. Else it would answer its question.
                if not any(text in it for it in Model.prompts):
                    desk.xd('key', 'Return')

            def row(id):
                return 190 + 56 * [info['terminal'] for info in reported(desk)].index(id)

            desk.open()
            desk.create(project)
            shell, = desk.listing()
            desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
            desk.xd('type', '--delay', 8, '--', project)
            desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
            wait_for(lambda: len(reported(desk)) == 2, 'Claude', desk.window)
            claude, = (info['terminal'] for info in reported(desk) if info['terminal'] != shell)
            time.sleep(5)

            prompt('slow question one')
            until(claude, 'finished')
            time.sleep(3)
            assert not calls(), f'a notification about the session on the screen: {calls()}'
            print('PASS: no notification about the session a person looks at')

            prompt('slow question <b>two</b> & more')
            desk.click(150, row(shell))
            until(claude, 'finished')
            wait_for(calls, 'the notification', desk.window)
            time.sleep(1)
            desk.shot('finished')
            shown, = calls()
            assert shown['title'].endswith(': work finished') and shown['body'] == 'riverbank · This computer', shown
            # Only Linux reads tags in it, and shows the name of the program from the call.
            assert not LINUX or ('<' not in shown['body'] and (shown['app'], shown['actions']) == ('Ottiri', ['default', 'Open'])), shown
            assert 'mock answer' not in shown['body'], shown
            desk.click(150, row(claude))
            wait_for(lambda: calls('close') == [{'close': shown['show']}], 'it goes away once the session is seen', desk.window)
            time.sleep(.5)
            desk.shot('seen')
            print('PASS: a finished session is marked and announced until somebody looks at it')

            # A second window of the profile. Both show other things while Claude asks.
            desk.click(150, row(shell))
            before, first = desk.windows(), desk.window
            second = sp.Popen(desk.command, env=desk.env, cwd=desk.tmp, start_new_session=True)
            new, = wait_for(lambda: [win for win in desk.windows() if win not in before], 'second window', second)
            desk.xd('windowsize', '--sync', new, 1440, 900, 'windowraise', new, 'windowfocus', '--sync', new)
            time.sleep(3)
            assert len(calls()) == 1, ('the second window announced something old', calls())
            desk.click(150, row(claude))
            time.sleep(1)
            desk.shot('second')
            prompt('please touch asked-for')
            desk.shot('second-asked')
            desk.click(150, row(shell))
            until(claude, 'needs-you')
            wait_for(lambda: len(calls()) == 2, 'the question is announced', second)
            time.sleep(4)
            asks = calls()[1:]
            assert len(asks) == 1 and asks[0]['title'].endswith(' needs your input'), asks
            assert 'touch' not in asks[0]['title'] and 'Bash' not in asks[0]['body'], asks
            print('PASS: two windows announce a question once')

            click.write_text(str(asks[0]['show']))
            time.sleep(2)
            # Either window can be the one that announced it. This display has no window manager that
            # would bring that one to the front.
            if WINDOWS:  # The one that shows the question now.
                titles = lambda: [it for it in desk.windows() if 'Shell' not in desk.display.title(it)]
                shown, = wait_for(titles, 'the session after the click', second)
                desk.xd('windowfocus', '--sync', shown)
            else:
                shown = owner_of(desk, asks[0]['from'])
                desk.xd('windowraise', shown, 'windowfocus', '--sync', shown)
            time.sleep(.5)
            desk.shot('clicked')
            desk.xd('key', 'Return')
            wait_for((project/'asked-for').exists, 'the answer typed after the click', second)
            until(claude, 'finished')
            time.sleep(3)
            assert len(calls()) == 2, calls()
            print('PASS: a click on the notification opens the session, ready for the answer')

            # A restarted window keeps the marks and does not repeat old news.
            desk.click(150, row(shell))
            stop(second)
            stop(first)
            seen = json.loads((desk.profile/'xdg/config/seen-notices.json').read_text())
            notices = seen[f'local/{claude}'].values()
            assert notices and all(it['seen'] for it in notices), seen
            desk.open()
            time.sleep(4)
            desk.shot('restarted')
            assert len(calls()) == 2, 'a new window announced old news'
            print('PASS: a restarted window remembers what was seen')

            if not LINUX:
                return
            # Without a notification service everything else goes on.
            stop(service)
            desk.click(150, row(claude))
            time.sleep(1)
            prompt('slow question three')
            desk.click(150, row(shell))
            until(claude, 'finished')
            time.sleep(3)
            desk.submit('echo > still-works')
            wait_for((project/'still-works').exists, 'the shell', desk.window)
            desk.shot('no-service')
            print('PASS: a desktop without notifications changes nothing else')
        finally:
            stop(second)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('server', type=Path, nargs='?', help='the example notification_server of the desktop crate')
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            attention(desk, args.server and args.server.resolve(strict=True))
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
