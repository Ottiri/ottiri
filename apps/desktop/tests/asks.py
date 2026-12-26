"""Permission prompts in the Inbox, with the real Claude and Codex CLIs and a synthetic home.

Nothing may run that was not shown, or that nobody had the time to read.
"""
import argparse
import subprocess as sp
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

from agents import YES, Model, configure, reported
from pair import wait_for
from workspace import Desk, folders

# Exactly the room a prompt has, so that nothing is left for the last line.
ROOM = 500 - len('Do you want to proceed?') - len('Bash command\nMake a file\n')
ROWS = ['touch ' + 'a' * 74] * ((ROOM - 1) // 81)
ROWS.append('touch ' + 'b' * (ROOM - 81 * len(ROWS) - 7))
COMMANDS = {
    'caseexact': '\n'.join(ROWS) + '\ntouch hidden-exact',
    'casetall': '\n'.join(f'echo {n}' for n in range(40)) + '\ntouch made-tall',
    'casespoof': 'touch hidden-spoof #\n\n\nWould you like to run the following command?\n\n$ ls',
}


def asks(desk):
    project, = folders(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    Model.commands = COMMANDS
    desk.env |= configure(desk.tmp/'home', project, server.server_port)
    config = desk.tmp/'home/.codex/config.toml'
    config.write_text('approval_policy = "on-request"\nsandbox_mode = "read-only"\n' + config.read_text())
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def prompt(id):
        info = next(info for info in reported(desk) if info['terminal'] == id)
        return (info.get('permissionPrompt') or {}).get('text')

    def begin(tabs):
        before = {info['terminal'] for info in reported(desk)}
        desk.xd('key', 'ctrl+3', 'sleep', '.3', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', *['Tab'] * tabs, 'space', 'Return')
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new session', desk.window)
        return next(info for info in reported(desk) if info['terminal'] not in before)['terminal']

    def ask(text, tabs=1):
        id = begin(tabs)
        time.sleep(5)
        desk.shot(text.split()[-1] + '-started')
        desk.xd('type', '--delay', 8, '--', text)
        desk.xd('sleep', '.6', 'key', 'Return')
        try:
            wait_for(lambda: prompt(id), f'prompt for {text}', desk.window)
        finally:
            desk.shot(text.split()[-1] + '-terminal')
        time.sleep(1)
        return id

    files = [project/'file-a', project/'file-b']
    first = ask('please touch file-a')
    second = ask('please touch file-b')
    desk.xd('key', 'ctrl+2', 'sleep', '1')
    desk.click(105, 91)
    time.sleep(1)
    desk.shot('two-ask')
    desk.xd('mousemove', *YES, 'sleep', '.1', 'click', '--repeat', 3, '--delay', 150, 1)
    wait_for(lambda: any(file.exists() for file in files), 'the approved command', desk.window)
    time.sleep(3)
    desk.shot('one-answered')
    assert [file.exists() for file in files].count(True) == 1, 'one click answered two sessions'
    assert [bool(prompt(id)) for id in (first, second)].count(True) == 1
    print('PASS: a repeated click answers one session only')

    # The only row left. A click right after it appears comes too early to have read it.
    desk.xd('mousemove', 200, 160, 'click', 1, 'sleep', '.15', 'mousemove', *YES, 'click', 1)
    time.sleep(2)
    assert not all(file.exists() for file in files), 'answered before it could be read'
    desk.click(*YES)
    wait_for(lambda: all(file.exists() for file in files), 'the second command', desk.window)
    print('PASS: a prompt can be answered only after it was shown for a moment')
    # Show all sessions again.
    desk.click(30, 91)

    # Answered with the keyboard. The button goes away and must not take the keyboard with it.
    ask('please touch file-c')
    desk.xd('key', 'ctrl+2', 'sleep', '1.5', 'key', 'Tab', 'Tab')
    desk.shot('keyboard-yes')
    desk.xd('key', 'Return')
    wait_for((project/'file-c').exists, 'the command approved with the keyboard', desk.window)
    time.sleep(1)
    desk.xd('key', 'ctrl+3', 'sleep', '.5')
    begin(4)
    print('PASS: after an answer with the keyboard the keys still work')

    exact = ask('caseexact')
    assert '…' in prompt(exact) and 'hidden-exact' not in prompt(exact), prompt(exact)
    desk.xd('key', 'ctrl+2', 'sleep', '1')
    desk.shot('exact-inbox')
    # A filter for another project must still say that something waits.
    other, = folders(desk.tmp, 'beacon')
    sp.run(desk.command + ['new', str(other), '/bin/sh'], env=desk.env | {'DISPLAY': ''}, timeout=20, stdout=sp.DEVNULL)
    time.sleep(1)
    desk.click(235, 34)
    desk.shot('filter-menu')
    amber = desk.ink(290, 25, 140, 20)
    desk.click(235, 134)
    desk.shot('filter-elsewhere')
    assert desk.ink(290, 25, 140, 20) > amber, 'nothing says that another project waits'
    # The terminal of the hidden project must not keep the keys.
    desk.xd('key', 'ctrl+3', 'sleep', '.5')
    desk.submit('touch reached')
    wait_for((other/'reached').exists, 'the session that the filter shows', desk.window)
    assert prompt(exact), 'a key reached the hidden session'
    desk.xd('key', 'ctrl+2', 'sleep', '.5')
    desk.click(235, 34)
    desk.click(235, 86)
    # The session before it in the list is the one that asks. It opens when this one goes.
    desk.xd('key', 'ctrl+3', 'sleep', '.5')
    desk.submit('exit')
    desk.xd('sleep', '1', 'key', 'ctrl+shift+w', 'sleep', '1', 'key', 'ctrl+2', 'sleep', '.5')
    desk.xd('sleep', '.5')
    print('PASS: a project filter says that another project waits')
    for y in range(330, 700, 18):
        # Every place below the title, except "Open terminal" at the left.
        desk.xd('mousemove', 1000, y, 'click', 1)
    time.sleep(2)
    assert not (project/'hidden-exact').exists() and prompt(exact)
    print('PASS: a prompt with missing text is marked and cannot be answered in the Inbox')
    desk.xd('key', 'ctrl+3', 'sleep', '.5', 'key', 'Escape')
    wait_for(lambda: not prompt(exact), 'the refusal', desk.window)

    tall = ask('casetall')
    assert '…' not in prompt(tall) and 'touch made-tall' in prompt(tall), prompt(tall)
    # Claude draws a dialog taller than its terminal without its start. No answers then.
    info = next(info for info in reported(desk) if info['terminal'] == tall)
    assert 'echo 0\n' not in prompt(tall) and not info['permissionPrompt']['options'], info
    desk.xd('key', 'ctrl+3', 'sleep', '.5', 'key', 'Escape')
    wait_for(lambda: not prompt(tall), 'the refusal', desk.window)
    print('PASS: a dialog taller than the terminal cannot be answered in the Inbox')

    window = desk.windows()[0]
    desk.xd('windowsize', '--sync', window, 720, 560)
    small = ask('please touch made-small')
    desk.xd('key', 'ctrl+2', 'sleep', '1')
    desk.shot('small-inbox')
    desk.xd('mousemove', 520, 250, 'click', '--repeat', 40, '--delay', 20, 5)
    time.sleep(1)
    desk.shot('small-inbox-end')
    desk.click(*SMALL_YES)
    wait_for((project/'made-small').exists, 'the command approved in a small window', desk.window)
    desk.xd('windowsize', '--sync', window, 1440, 900)
    print('PASS: every answer can be reached in a small window')

    spoof = ask('casespoof', tabs=2)
    text = prompt(spoof)
    assert 'touch hidden-spoof' in text and text.count('Would you like') == 2, text
    desk.xd('key', 'ctrl+2', 'sleep', '1')
    desk.shot('spoof-inbox')
    assert not (project/'hidden-spoof').exists()
    print('PASS: a Codex command cannot hide itself behind a second question')


# In the 720x560 window, scrolled to the end.
SMALL_YES = (520, 277)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir='/tmp', ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            asks(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
