"""Linux only: an update asks before it interrupts sessions, with the real Claude CLI, a synthetic
home and a model server on this machine. The newer build is a copy with another build stamp."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer

from agents import Model, configure, reported
from pair import wait_for
from settings import build, host_program, offer, runs, update
from workspace import Desk, folders


def interrupts(desk):
    project, = folders(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    Model.commands = {'lookaround': 'sleep 200', 'lighthouse': 'touch asked-first'}
    desk.env |= configure(desk.tmp/'home', project, server.server_port)
    file = desk.tmp/'home/.claude/settings.json'
    kept = json.loads(file.read_text())
    kept['permissions']['allow'] = ['Bash(sleep:*)']
    file.write_text(json.dumps(kept))
    desk.command.insert(1, '--user-shell-env')
    pair = desk.daemon.parent
    desk.open()

    def status(id):
        return next((info.get('agentStatus') for info in reported(desk) if info['terminal'] == id), None)

    def begin(text, wanted):
        before = {info['terminal'] for info in reported(desk)}
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', 'Tab', 'space', 'Return')
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new session', desk.window)
        id = next(info for info in reported(desk) if info['terminal'] not in before)['terminal']
        time.sleep(5)
        desk.xd('type', '--delay', 8, '--', text)
        desk.xd('sleep', '.6', 'key', 'Return')
        wait_for(lambda: status(id) == wanted, f'{text}: {wanted}', desk.window)
        return id

    works = begin('lookaround in the harbour', 'working')
    waits = begin('lighthouse in the fog', 'needs-you')
    # A shell is no work of an agent.
    sp.run(desk.command + ['new', str(project), '/bin/sh'], env=desk.env | {'DISPLAY': ''}, timeout=20,
           stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    wait_for(lambda: len(reported(desk)) == 3, 'the shell', desk.window)
    newer = build(pair, desk.tmp/'newer', b'0123456789ab', 5000)
    host = desk.host_pid()

    def nothing_happened():
        time.sleep(1.5)
        assert desk.host_pid() == host and host_program(desk) == pair/'ottirid'
        assert (status(works), status(waits)) == ('working', 'needs-you')

    # Escape, and Return on the button that has the focus, both leave everything as it is.
    for key in ('Escape', 'Return'):
        offer(desk, f'i0-{key}')
        update(desk)
        desk.says('1 session is working, and 1 waits for you. The update interrupts them. Their conversations stay.')
        desk.shot(f'i1-{key}')
        desk.xd('key', key)
        nothing_happened()
        desk.shot(f'i2-{key}')
        # Escape closed all of Settings; another one would reach the agent.
        if key == 'Return':
            desk.xd('key', 'Escape', 'sleep', '.3')
    print('PASS: the update names the sessions it interrupts, and nothing starts before the answer')

    # The smallest window.
    offer(desk, 'i3')
    win = desk.windows()[0]
    update(desk)
    desk.xd('windowsize', '--sync', win, 720, 480, 'sleep', 1)
    desk.shot('i3-small')
    desk.xd('windowsize', '--sync', win, 1440, 900, 'sleep', 1)

    # The question follows the sessions, and still waits for an answer.
    for info in (works, waits):
        sp.run(desk.command + ['end', info], env=desk.env | {'DISPLAY': ''}, timeout=20, stdout=sp.DEVNULL, check=True)
    desk.says('No session is working any more. The update interrupts nothing.')
    desk.shot('i4-over')
    time.sleep(1.5)
    assert desk.host_pid() == host, 'it started without an answer'
    desk.xd('key', 'shift+Tab', 'sleep', '.2', 'key', 'Return')
    runs(desk, newer, 'the update')
    print('PASS: the question follows the sessions, and the update starts with the answer')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='oi-', dir='/tmp') as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            interrupts(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
