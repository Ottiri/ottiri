"""The page in Settings about the agents of a computer: the command of a person updates one, a
failure says why, and an open session says that it is older.

The agent is a script and the npm server is on this computer. No real agent is touched."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import tempfile
import threading

from agents import reported
from pair import wait_for
from workspace import WINDOWS, Desk, device_menu, folders


class Npm(BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({'latest': '1.1.0' if 'codex' in self.path else '1.0.0'}).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def agent(file, version):
    """A program that says its version, and otherwise waits as an agent does."""
    if WINDOWS:
        file.write_text(f'@if "%1"=="--version" (echo codex-cli {version}) else (pause)\r\n')
    else:
        file.write_text(f'#!/bin/sh\n[ "$1" = --version ] && echo codex-cli {version} && exit\nread line\n')
        file.chmod(0o755)


def page(desk):
    river, tools = folders(desk.tmp, 'river', 'tools')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Npm)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    end = '.cmd' if WINDOWS else ''
    # These hide the agents that are installed here.
    for name in ('claude', 'codex', 'pi'):
        agent(Path(tools)/f'{name}{end}', '1.0.0')
    codex, newer = Path(tools)/f'codex{end}', Path(desk.tmp)/f'codex{end}'
    agent(newer, '1.1.0')
    desk.env |= {'PATH': f'{tools}{os.pathsep}{os.environ["PATH"]}', 'TEST_NPM_OF_OTTIRI': f'http://127.0.0.1:{server.server_port}'}
    desk.open()
    # Folder, Claude, Codex.
    desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', river)
    desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'Tab', 'space', 'Return')
    session = wait_for(lambda: reported(desk), 'an agent', desk.window)[0]
    kept = lambda: json.loads(next(Path(desk.profile).rglob('agent-updates.json')).read_text())

    desk.xd('key', 'ctrl+comma', 'sleep', '.5', 'key', 'Down', 'sleep', '.5')
    desk.shot('computers')
    device_menu(desk, 0)
    desk.shot('menu')
    desk.xd('key', 'Down', 'Down', 'Return', 'sleep', 2)
    desk.shot('page')

    def command(line):
        """The second agent is Codex. Its commands have the keys, then Cancel and Save follow."""
        desk.click(1038, 368)
        desk.xd('sleep', '.4', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', line)
        desk.shot('command')
        desk.xd('key', 'Tab', 'Tab', 'Return')

    command('echo no such mirror&& exit 1')
    desk.says('failed: no such mirror')
    desk.shot('failed-update')
    assert 'codex-cli 1.0.0' in codex.read_text()
    desk.xd('key', 'Escape', 'sleep', '.6')
    desk.shot('computers-failed')
    device_menu(desk, 0, 1)
    print('PASS: a command that fails says why, also in the list of computers')

    move = f'copy /y "{newer}" "{codex}"' if WINDOWS else f'mv "{newer}" "{codex}"'
    command(move)
    wait_for(lambda: 'codex-cli 1.1.0' in codex.read_text(), 'the update', desk.window)
    desk.says('1.1.0 · newest')
    desk.shot('updated')
    assert kept()['commands'] == {'codex': [move]} and kept()['on'] is True
    desk.click(620, 234)
    wait_for(lambda: kept()['on'] is False, 'the switch', desk.window)
    print('PASS: the command of a person updates the agent, and the switch is kept')

    desk.xd('windowsize', '--sync', desk.windows()[0], 720, 480, 'sleep', 1)
    desk.shot('small')
    desk.xd('windowsize', '--sync', desk.windows()[0], 1440, 900, 'sleep', 1)
    desk.xd('key', 'Escape', 'sleep', '.4', 'key', 'Escape', 'sleep', '.6')
    desk.xd('mousemove', 420, 88, 'sleep', 1)
    desk.shot('older')
    now, = reported(desk)
    assert now['terminal'] == session['terminal'] and now.get('exitCode') is None, 'the open session ended'
    assert now['olderAgent'] == {'runs': '1.0.0', 'installed': '1.1.0'}, now
    print('PASS: the open session goes on and says that it is older')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='ou-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            page(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
