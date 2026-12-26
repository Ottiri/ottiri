"""Linux only: start and restart the installed Claude Code CLI with options, in the workspace window.

The CLI gets a temporary home and a mock model server on loopback, as in agents.py."""
import argparse
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading
import time

from agents import Model, configure, reported
from pair import wait_for
from workspace import Desk, folders

OPTIONS = (1158, 107)
SKIP = '--dangerously-skip-permissions'


def options(desk):
    project, = folders(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, server.server_port)
    settings = desk.tmp/'home/.claude/settings.json'
    settings.write_text(json.dumps(json.loads(settings.read_text()) | {'skipDangerousModePermissionPrompt': True}))
    desk.command.insert(1, '--user-shell-env')
    desk.open()
    look = desk.profile/'xdg/config/window.json'

    def words(info):
        return Path(f'/proc/{info["pid"]}/cmdline').read_text().split('\0')

    def dialog(*keys):
        """New session with Claude chosen; `keys` start on it. Then come four more stops, the switch and the line."""
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', 'Tab', 'space', *keys)

    def started(before):
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new agent session', desk.window)
        return next(info for info in reported(desk) if info['terminal'] not in before)

    def listed(id):
        return next(info for info in reported(desk) if info['terminal'] == id)

    line = "--model opus --append-system-prompt 'say --hi'"
    dialog(*['Tab'] * 5, 'space', 'Tab')
    desk.xd('type', '--delay', 8, '--', line)
    desk.shot('new')
    desk.xd('key', 'Return')
    info = started([])
    assert info['spec']['startupParameters'] == ['--model opus', "--append-system-prompt 'say --hi'"], info
    argv = words(info)
    assert SKIP in argv and argv[argv.index('--model') + 1] == 'opus' and 'say --hi' in argv, argv
    time.sleep(5)
    desk.shot('skipping')
    desk.submit('please touch without-asking')
    time.sleep(.3)
    desk.xd('key', 'Return')
    wait_for((project/'without-asking').exists, 'a command without a prompt', desk.window)
    print('PASS: Claude starts with parameters and without permission prompts')

    # The next one gets the same parameters, but asks again.
    wait_for(look.exists, 'the remembered parameters', desk.window)
    assert json.loads(look.read_text())['parameters'] == {'claude': line}
    dialog(*['Tab'] * 7)  # One more: the first session is listed too.
    desk.shot('remembered')
    desk.xd('key', 'Return')
    asks = started([info['terminal']])
    assert asks['spec']['startupParameters'] == info['spec']['startupParameters'], asks
    assert not asks['spec'].get('skipPermissions') and SKIP not in words(asks), asks
    print('PASS: the parameters are proposed again, skipping prompts is not')

    dialog(*['Tab'] * 7, 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', '--resume something-else')
    desk.xd('key', 'Return', 'sleep', 2)
    desk.shot('refused')
    assert len(reported(desk)) == 2, 'started with a refused parameter'
    assert json.loads(look.read_text())['parameters'] == {'claude': line}, 'a refused parameter was remembered'
    desk.xd('key', 'Escape', 'sleep', '.3')
    print('PASS: a parameter that the Host refuses starts nothing and is not remembered')

    # Change the running first session. The rows have the order of the Host's list.
    desk.click(150, 190 + 56 * [other['terminal'] for other in reported(desk)].index(info['terminal']))
    time.sleep(1)
    desk.click(*OPTIONS)
    desk.shot('options')
    # Refused: the dialog stays and says why, and nothing typed next reaches the agent.
    desk.xd('key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', '--resume something-else')
    desk.xd('key', 'Return', 'sleep', 2)
    desk.xd('type', '--delay', 8, '--', ' --bogus')
    desk.shot('options-refused')
    assert listed(info['terminal'])['pid'] == info['pid'], 'restarted with a refused parameter'
    desk.xd('key', 'Escape', 'sleep', '.4')
    desk.shot('options-closed')
    desk.click(*OPTIONS)
    desk.xd('key', 'shift+Tab', 'space', 'Tab', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', '--model sonnet')
    desk.shot('options-changed')
    desk.xd('key', 'Return')
    id = info['terminal']
    wait_for(lambda: listed(id)['pid'] not in (None, info['pid']), 'restart', desk.window)
    again = listed(id)
    argv = words(again)
    assert SKIP not in argv and argv[argv.index('--model') + 1] == 'sonnet' and 'say --hi' not in argv, argv
    assert again['spec']['sessionId'] == info['spec']['sessionId'], again
    time.sleep(6)
    desk.shot('restarted')
    Model.prompts.clear()
    desk.submit('question after the restart')
    time.sleep(.3)
    desk.xd('key', 'Return')
    wait_for(lambda: any('question after the restart' in prompt for prompt in Model.prompts), 'the answer', desk.window)
    print('PASS: a running agent restarts with other options in the same conversation')

    # A parameter that only the agent knows to be wrong ends it at once.
    time.sleep(3)
    desk.click(*OPTIONS)
    desk.xd('key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', '--no-such-option')
    desk.xd('key', 'Return')
    wait_for(lambda: listed(id).get('exitCode') is not None, 'the agent refuses it', desk.window)
    time.sleep(1)
    desk.shot('ended')
    desk.click(*OPTIONS)
    desk.xd('key', 'ctrl+a', 'BackSpace')
    desk.shot('start-again')
    desk.xd('key', 'Return')
    wait_for(lambda: listed(id).get('exitCode') is None, 'started again', desk.window)
    time.sleep(6)
    desk.shot('started-again')
    assert not listed(id)['spec'].get('startupParameters'), listed(id)
    Model.prompts.clear()
    desk.submit('question to the repaired agent')
    time.sleep(.3)
    desk.xd('key', 'Return')
    wait_for(lambda: any('question to the repaired agent' in prompt for prompt in Model.prompts), 'the answer', desk.window)
    print('PASS: an agent that ended on a bad parameter starts again without it')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir='/tmp', ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            options(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
