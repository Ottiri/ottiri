"""Linux only: one search over open sessions, past sessions and projects of two Hosts.

A real Claude Code CLI, answered by a model server on this machine, makes the history that is
continued. The other Host has a longer, written one."""
import argparse
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading
import time
import uuid

from agents import Model, configure, reported
from pair import stop, wait_for
from workspace import Desk, add_host, folders, second_host


def history(home, project, count):
    """Sessions as Claude Code stores them."""
    folder = home/'.claude/projects'/''.join(c if c.isascii() and c.isalnum() else '-' for c in str(project))
    folder.mkdir(parents=True)
    for n in range(count):
        id = str(uuid.uuid4())
        when = f'2026-10-{n % 28 + 1:02}T{n % 24:02}:00:00.000Z'
        common = {'cwd': str(project), 'sessionId': id, 'version': '2.1.358', 'timestamp': when, 'gitBranch': 'main',
                  'isSidechain': False, 'userType': 'external'}
        lines = [common | {'type': 'user', 'uuid': str(uuid.uuid4()), 'parentUuid': None,
                           'message': {'role': 'user', 'content': f'Measure bridge {n} of {project.name}'}},
                 common | {'type': 'assistant', 'uuid': str(uuid.uuid4()), 'parentUuid': None,
                           'message': {'role': 'assistant', 'model': 'claude-opus-5-6',
                                       'content': [{'type': 'text', 'text': 'done'}],
                                       'usage': {'input_tokens': 1, 'output_tokens': 1}}}]
        (folder/f'{id}.jsonl').write_text(''.join(json.dumps(line) + '\n' for line in lines))


def search(desk):
    river, tower, tools = folders(desk.tmp, 'riverbank', 'tower', 'tools')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', river, server.server_port)
    desk.command.insert(1, '--user-shell-env')
    lake, canal = folders(tower, 'lake', 'canal')
    history(tower, lake, 120)
    history(tower, canal, 30)
    host = second_host(desk, tower, tools, '--user-shell-env')

    def find(text):
        desk.xd('key', 'ctrl+shift+k', 'sleep', '.5')
        desk.xd('type', '--delay', 12, '--', text)
        time.sleep(1)

    try:
        desk.open()
        # A session with a conversation, ended. Then a shell.
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', river)
        desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(desk), 'a Claude session', desk.window)
        time.sleep(5)
        desk.submit('Where does the ferry land')
        time.sleep(.3)
        desk.xd('key', 'Return')
        wait_for(lambda: reported(desk)[0].get('agentStatus') == 'finished', 'its answer', desk.window)
        ended = reported(desk)[0]['spec']['sessionId']
        desk.xd('key', 'ctrl+shift+w', 'sleep', '.5', 'key', 'Tab', 'Return')
        wait_for(lambda: not reported(desk), 'its end', desk.window)
        desk.create(str(river))
        shell = desk.shell()

        # A program in the terminal gets Ctrl+K. The shortcut with Shift works anywhere.
        keys = desk.tmp/'keys'
        desk.submit(f'stty raw; dd bs=1 count=1 of={keys} 2>/dev/null; stty sane')
        time.sleep(.5)
        desk.xd('key', 'control+k')
        wait_for(lambda: keys.exists() and keys.read_bytes(), 'Ctrl+K in the terminal', desk.window)
        assert keys.read_bytes() == b'\x0b'
        desk.xd('key', 'ctrl+1', 'sleep', '.4', 'key', 'ctrl+k', 'sleep', 1.5)
        desk.shot('s1-empty')
        desk.xd('key', 'Escape', 'ctrl+3', 'sleep', '.4')
        assert desk.shell() == shell
        print('PASS: Ctrl+K stays with the terminal that has the keys')

        find('ferry land')
        desk.shot('s2-past')
        desk.xd('key', 'Return', 'sleep', 2)
        desk.shot('s3-continue')
        # Used a moment ago in this window, so there is nothing to warn about.
        desk.xd('key', 'Return')
        wait_for(lambda: len(reported(desk)) == 2, 'the continued session', desk.window)
        assert ended in [it['spec'].get('sessionId') for it in reported(desk)]
        time.sleep(4)
        desk.shot('s4-continued')
        find('ferry')
        desk.shot('s5-open-now')
        desk.xd('key', 'Escape', 'sleep', '.5')
        print('PASS: a past session is found and continued, and is then an open one')

        find('shell')
        desk.xd('key', 'Return', 'sleep', 1)
        assert desk.shell() == shell
        print('PASS: an open session is shown at once')

        # Beside the dialog, on the row of the other session: only the dialog closes.
        find('ferry')
        desk.click(150, 246)
        time.sleep(.5)
        desk.shot('s5-clicked-beside')
        assert desk.shell() == shell
        find('ferry')
        desk.click(900, 168)
        desk.xd('type', '--delay', 12, '--', ' touch leaked')
        desk.xd('key', 'Return', 'sleep', '.5')
        desk.shot('s5-clicked-inside')
        desk.xd('key', 'ctrl+a')
        desk.xd('type', '--delay', 12, '--', '; touch leaked')
        desk.xd('key', 'Return', 'sleep', '.5', 'key', 'Escape', 'sleep', '.5')
        assert not (river/'leaked').exists()
        assert desk.shell() == shell
        print('PASS: a click beside the dialog closes only the dialog, one on its empty space does not')

        add_host(desk, 'tower')
        find('lake 7')
        desk.shot('s6-other-host')
        desk.xd('key', 'Down', 'Down', 'sleep', '.3')
        desk.shot('s7-third')
        desk.xd('key', 'ctrl+a')
        desk.xd('type', '--delay', 12, '--', 'measure bridge 0 lake')
        time.sleep(1)
        desk.xd('key', 'Return', 'sleep', 2)
        # Older than the hundred sessions that the dialog lists. It must still be the chosen one.
        desk.shot('s8-old-session')
        desk.xd('key', 'Escape', 'sleep', '.5')
        find('canal')
        desk.xd('key', *['Next'] * 8, 'sleep', '.3')
        desk.shot('s9-project')
        desk.xd('key', 'Return', 'sleep', 2)
        desk.shot('s10-new-there')
        desk.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab', 'space', 'Return', 'sleep', 2)
        where, _ = desk.shell()
        assert where == canal, where
        print('PASS: sessions and projects of another Host are found, and a new session starts there')

        find('nothing like this')
        desk.shot('s11-nothing')
        desk.xd('key', 'Return', 'sleep', '.5')
        desk.xd('key', 'Escape', 'sleep', '.5')
        stop(host)
        time.sleep(2)
        find('canal')
        desk.shot('s12-host-gone')
        desk.xd('key', 'Escape')
        print('PASS: nothing found, and a Host that is gone')
    finally:
        stop(host)
        server.shutdown()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='os-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            search(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
