"""Agent access in the workspace window: a real Claude Code CLI asks for a Link and for Control through
the Host's MCP server, a person decides in the window, and the Host lets the agent do exactly that.

A mock model server says what the agent does, as in agents.py. No account or remote service is used."""
import argparse
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import tempfile
import threading
import time

from agents import Model, configure, reported
from pair import wait_for
from workspace import ACCESS, Desk, folders


def call(tool, **given):
    return f'mcp__ottiri__ottiri_{tool}', given


def allow_tools(home):
    """Claude's own question before it uses a tool is not what is tested here."""
    file = home/'.claude/settings.json'
    settings = json.loads(file.read_text())
    settings['permissions']['allow'] = ['mcp__ottiri']
    settings['skipDangerousModePermissionPrompt'] = True
    file.write_text(json.dumps(settings))


def access(desk):
    project, = folders(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, server.server_port)
    allow_tools(desk.tmp/'home')
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def info(id):
        return next(it for it in reported(desk) if it['terminal'] == id)

    def rights(id):
        return info(id).get('rights') or {}

    def begin(name, *keys):
        before = {it['terminal'] for it in reported(desk)}
        desk.xd('key', 'ctrl+3', 'sleep', '.3', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', *keys, 'Return')
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new session', desk.window)
        id, = (it['terminal'] for it in reported(desk) if it['terminal'] not in before)
        time.sleep(5)
        desk.rename(name)
        wait_for(lambda: info(id)['meta'].get('customTitle') == name, 'its name', desk.window)
        return id

    def show(id):
        desk.xd('key', 'ctrl+3', 'sleep', '.3')
        desk.click(150, 190 + 56 * [it['terminal'] for it in reported(desk)].index(id))
        time.sleep(.5)

    def say(text):
        desk.xd('type', '--delay', 8, '--', text)
        desk.xd('sleep', '.4', 'key', 'Return')

    def requests(id):
        return rights(id).get('requests') or []

    # The first one skips permission prompts, so that it has both warnings later.
    writer, helper = begin('Writer', *['Tab'] * 5, 'space', 'Tab'), begin('Helper')
    Model.commands = {
        'getlink': call('request', right='link', targetHint='the Helper session', reason='I need its notes', answerPrompts=True),
        'getcontrol': call('request', right='control', reason='To start sessions for you'),
        'renameit': call('name', terminal=helper, name='Named by Writer'),
        'sendnote': call('send', target=helper, text='hello from the writer'),
    }
    show(writer)
    say('sendnote now')
    time.sleep(6)
    desk.shot('refused')
    assert not any('hello from the writer' in prompt for prompt in Model.prompts), 'a message without a Link'
    print('PASS: without a Link an agent reaches no other session')

    say('getlink please')
    wait_for(lambda: requests(writer), 'the request', desk.window)
    show(helper)
    desk.shot('asked')
    desk.xd('key', 'ctrl+2', 'sleep', '1')
    desk.shot('inbox')
    desk.click(684, 346)
    time.sleep(1)
    desk.shot('dialog')

    def back(tabs):
        """Press what is `tabs` Tab stops before the button that has the focus."""
        desk.xd('key', *['shift+Tab'] * tabs, 'space', 'sleep', '.5')

    def panel(tabs):
        """The same in the panel beside the terminal. It starts with no button chosen."""
        back(tabs + 2)

    def dialog(id):
        show(id)
        desk.click(*ACCESS)
        time.sleep(.8)

    def links(id=writer, side='links'):
        return [link['answerPrompts'] for link in rights(id).get(side) or []]

    # Choose session, Decline, Control, Add Link, Close.
    back(4)
    desk.shot('choose')
    back(1)
    desk.shot('question')
    assert not links() and requests(writer), 'given without a confirmation'
    # An impatient Return cancels.
    desk.xd('key', 'Return', 'sleep', '.5')
    assert not links() and requests(writer), 'Return gave the Link'
    back(4)
    back(1)
    desk.xd('key', 'Tab', 'Return')
    wait_for(lambda: links() == [False] and not requests(writer), 'the Link without answers', desk.window)
    time.sleep(.5)
    desk.shot('given')
    assert links(helper, 'inbound') == [False]
    desk.xd('key', 'Escape')
    show(writer)
    say('sendnote now')
    wait_for(lambda: any('hello from the writer' in prompt for prompt in Model.prompts), 'the message', desk.window)
    print('PASS: a request is given after a confirmation, without the extra it asked for, and works at once')

    # Claude Code shows the goal right above its input. That is not a menu that swallows a message.
    show(helper)
    say('/goal keep the river slow')
    time.sleep(4)
    desk.shot('goal')
    Model.commands['notegoal'] = call('send', target=helper, text='a word during the goal')
    show(writer)
    say('notegoal now')
    wait_for(lambda: any('a word during the goal' in prompt for prompt in Model.prompts), 'the message during a goal',
             desk.window, seconds=60)
    show(helper)
    desk.shot('goal-message')
    say('/goal clear')
    time.sleep(8)
    desk.shot('goal-over')
    print('PASS: a message reaches an agent with an active goal')

    # Control, May answer, Remove, Add Link, Close.
    dialog(writer)
    panel(3)
    desk.shot('question-answers')
    assert links() == [False]
    desk.xd('key', 'Escape', 'sleep', '.3')
    panel(3)
    desk.xd('key', 'Tab', 'Return')
    wait_for(lambda: links() == [True] and links(helper, 'inbound') == [True], 'answers allowed', desk.window)
    time.sleep(.5)
    desk.xd('key', 'Escape')
    dialog(helper)
    desk.shot('other-end')
    # Control, Add Link, May answer, Remove, Close.
    panel(2)
    wait_for(lambda: links() == [False], 'answers taken away', desk.window)
    desk.xd('key', 'Escape')
    print('PASS: more needs a confirmation, less works at once, from both ends')

    show(writer)
    say('getcontrol please')
    wait_for(lambda: requests(writer), 'the second request', desk.window)
    dialog(writer)
    desk.shot('asks-control')
    # Give Control, Decline, then as before.
    panel(6)
    desk.shot('question-control')
    desk.xd('key', 'Tab', 'Return')
    wait_for(lambda: rights(writer).get('control'), 'Control', desk.window)
    desk.xd('key', 'Escape', 'sleep', '.5')
    desk.shot('has-control')
    window = desk.windows()[0]
    desk.rename('Rewrite the timetable of the ferry for the winter')
    desk.xd('sleep', '.6', 'windowsize', '--sync', window, 720, 560, 'sleep', '.6')
    desk.shot('has-control-small')
    # The list is 265 pixels wide here, and the title starts 18 after it.
    assert desk.ink(283, 72, 50, 30) > 60, 'the title has no room beside two warnings'
    desk.xd('windowsize', '--sync', window, 1440, 900, 'sleep', '.6')
    desk.rename('Writer')
    desk.xd('sleep', '.6')
    say('renameit now')
    wait_for(lambda: info(helper)['meta'].get('customTitle') == 'Named by Writer', 'what Control allows', desk.window)
    dialog(writer)
    panel(4)
    wait_for(lambda: not rights(writer).get('control'), 'Control taken away', desk.window)
    desk.xd('key', 'Escape')
    Model.commands['renameit'] = call('name', terminal=helper, name='Named without Control')
    show(writer)
    say('renameit again')
    time.sleep(6)
    assert info(helper)['meta'].get('customTitle') == 'Named by Writer', 'Control still works'
    print('PASS: Control is given, used, and gone as soon as it is taken away')

    say('getcontrol once more')
    wait_for(lambda: requests(writer), 'the third request', desk.window)
    dialog(writer)
    panel(5)
    wait_for(lambda: not requests(writer), 'the refusal', desk.window)
    assert not rights(writer).get('control')
    panel(2)
    wait_for(lambda: not links() and not links(helper, 'inbound'), 'the Link removed', desk.window)
    time.sleep(.5)
    desk.shot('nothing-left')
    print('PASS: a request is declined and a Link removed')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            access(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
