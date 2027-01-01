"""The agents of one Project as a team, in the workspace window: real Claude Code, Codex and Pi
CLIs, each with a role that a person gave it, find each other, hand over work and read the result.

A mock model server says what the agents do, as in agents.py. No account or remote service is used."""
import argparse
from http.server import ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
import time

from access import allow_tools, call
from agents import Model, configure, reported
from pair import stop, wait_for
from window import menu
from workspace import ACCESS, Desk, repositories

BY_PROJECT = 290, 99
HEADING, FIRST, SECOND, THIRD = (150, 144), (150, 192), (150, 248), (150, 304)
TALK, ROLE = 3, 5


def team(desk):
    project, = repositories(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, server.server_port) | {'ENABLE_TOOL_SEARCH': 'false'}
    allow_tools(desk.tmp/'home')
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def info(id):
        return next(it for it in reported(desk) if it['terminal'] == id)

    def begin(agent, *keys):
        before = {it['terminal'] for it in reported(desk)}
        desk.xd('key', 'ctrl+3', 'sleep', '.3', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', *['Tab'] * (agent + 2), 'space', *keys)
        desk.shot(f'new-{agent}')
        desk.xd('key', 'Return')
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new session', desk.window)
        id, = (it['terminal'] for it in reported(desk) if it['terminal'] not in before)
        time.sleep(6)
        return id

    def say(where, text):
        desk.xd('key', 'ctrl+3', 'sleep', '.3')
        desk.click(*where)
        desk.xd('sleep', '.5', 'type', '--delay', 8, '--', text)
        desk.xd('sleep', '.4', 'key', 'Return')

    def got(text, what, seconds=40):
        wait_for(lambda: any(text in it for it in Model.prompts), what, desk.window, seconds=seconds)

    def answered(text, what):
        wait_for(lambda: any(text in it for it in Model.results) or text in Model.asked, what, desk.window)

    # In the dialog: No role, Programmer. Then past Cancel to Start.
    builder = begin(0, *['Tab'] * 7, 'space', 'sleep', '.3', 'key', 'Down', 'Down', 'Return', 'sleep', '.3', 'key', 'Tab', 'Tab')
    writer = begin(1)
    assert info(builder)['meta'].get('role') == 'programmer', info(builder)['meta']
    assert 'role' not in info(writer)['meta']
    desk.click(*BY_PROJECT)
    Model.commands = {
        'lookaround': call('terminals'),
        'handover': call('send', target=writer, text='Write a line about the new ferry'),
        'fetchit': call('read', target=writer),
        # Codex has the tools of a server under that name alone.
        'askback': ('ottiri_send', {'target': builder, 'text': 'Is the ferry ready to announce?'}),
        'aboutme': call('whoami'),
    }
    Model.answers = {'line about the new ferry': 'The ferry runs again from Monday.'}
    say(FIRST, 'aboutme please')
    got('aboutme', 'the question')
    assert 'YOUR ROLE' in Model.asked and 'Programmer' in Model.asked, 'the agent was not told its role'
    answered('rolePurpose', 'its own role')
    say(FIRST, 'handover now')
    time.sleep(6)
    assert not any('line about the new ferry' in it for it in Model.prompts), 'a message with the switch off'
    print('PASS: an agent starts with the role chosen for it, and reaches nobody while the switch is off')

    menu(desk, *SECOND, ROLE)
    desk.xd('sleep', '.4')
    desk.shot('roles')
    desk.xd('key', 'Home', *['Down'] * 4, 'Return', 'sleep', '.8')
    desk.shot('role-given')
    assert info(writer)['meta'].get('role') == 'marketing', info(writer)['meta']
    got('Your role is Marketing now', 'the line about the new role')
    print('PASS: a running agent is told its new role')

    time.sleep(3)
    menu(desk, *HEADING)
    desk.shot('project-menu')
    desk.xd('key', 'Escape', 'sleep', '.3')
    menu(desk, *HEADING, TALK)
    time.sleep(2)
    say(FIRST, 'lookaround please')
    answered('Marketing', 'the team')
    say(FIRST, 'handover again')
    got('line about the new ferry', 'the work that was handed over')
    time.sleep(4)
    say(FIRST, 'fetchit please')
    answered('runs again from Monday', 'the result')
    desk.shot('handed-over')
    # Codex started before the switch was on.
    say(SECOND, 'askback please')
    time.sleep(4)
    desk.shot('codex-asks')
    got('Is the ferry ready', 'the question of Codex')
    print('PASS: the two agents hand over work and ask back, with no Link')

    # Pi joins while the switch is on, and is told its role.
    reader = begin(2)
    Model.commands |= {
        'handtopi': call('send', target=reader, text='Read the line about the harbour'),
        'fetchpi': call('read', target=reader),
        'askcodex': ('ottiri_send', {'target': writer, 'text': 'Who wrote the line about the harbour?'}),
    }
    Model.answers['line about the harbour'] = 'The harbour line reads well.'
    menu(desk, *THIRD, ROLE)
    desk.xd('sleep', '.4', 'key', 'Home', 'Down', 'Down', 'Return', 'sleep', '.8')
    got('Your role is Reviewer now', 'the role of Pi')
    say(FIRST, 'handtopi please')
    got('Read the line about the harbour', 'the work for Pi')
    time.sleep(4)
    say(FIRST, 'fetchpi please')
    answered('harbour line reads well', 'the result of Pi')
    say(THIRD, 'askcodex please')
    got('Who wrote the line about the harbour?', 'the question of Pi')
    desk.shot('pi-in-the-team')
    print('PASS: Pi is in the team: told its role, gets work, and asks Codex')

    desk.click(*FIRST)
    desk.click(*ACCESS)
    time.sleep(.8)
    desk.shot('access')
    desk.click(*ACCESS)
    desk.xd('sleep', '.3', 'key', 'ctrl+comma', 'sleep', '.5', 'key', 'Down', 'Down', 'sleep', '.5')
    desk.shot('settings-roles')
    # Close is before the list, Add before Close.
    desk.xd('key', 'Tab', 'space', 'sleep', '.5')
    desk.xd('type', '--delay', 8, '--', 'Programmer')
    desk.xd('key', 'Tab', 'sleep', '.1')
    desk.xd('type', '--delay', 8, '--', 'You answer what users write.')
    desk.xd('key', 'shift+Tab', 'Return', 'sleep', '.5')
    desk.shot('role-name-taken')
    desk.xd('key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', 'Support')
    desk.xd('key', 'Return', 'sleep', '.8')
    desk.shot('role-added')
    desk.xd('key', 'Escape', 'sleep', '.5')
    menu(desk, *SECOND, ROLE)
    desk.xd('sleep', '.4')
    desk.shot('roles-with-own')
    desk.xd('key', 'Home', *['Down'] * 6, 'Return', 'sleep', '.8')
    got('Your role is Support now. You answer what users write.', 'the own role')
    print('PASS: a role of their own is made and given')

    # The Host and the window start again.
    roles = [info(id)['meta'].get('role') for id in (builder, writer, reader)]
    stop(desk.window)
    desk.signal_host(15)
    assert desk.host_ended(20)
    desk.open()
    wait_for(lambda: len(reported(desk)) == 3, 'all sessions again', desk.window)
    time.sleep(8)
    assert [info(id)['meta'].get('role') for id in (builder, writer, reader)] == roles
    before = len(Model.prompts)
    Model.results.clear()
    say(FIRST, 'lookaround again')
    answered('Support', 'the team after a restart')
    assert not any('Your role is' in it for it in Model.prompts[before:]), 'told again what it knew'
    menu(desk, *HEADING, TALK)
    time.sleep(1)
    Model.commands['handover'] = call('send', target=writer, text='One more word about ducks')
    say(FIRST, 'handover at last')
    time.sleep(6)
    desk.shot('switched-off')
    assert not any('word about ducks' in it for it in Model.prompts), 'a message after the switch was turned off'
    print('PASS: roles and team are there after a restart, and nothing gets through once it is off')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            team(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
