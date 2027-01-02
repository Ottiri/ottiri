"""The project manager of a Project, in the workspace window: a real Claude Code that a person gave
that role starts an agent, hears that it finished, reads the result, answers its prompt and closes it.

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
HEADING, FIRST, SECOND = (150, 144), (150, 192), (150, 248)
TALK, ANSWERS, ROLE = 3, 4, 5
NO_ROLE, MANAGER = 0, 6


def manager(desk):
    project, = map(str, repositories(desk.tmp, 'riverbank'))
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, server.server_port) | {'ENABLE_TOOL_SEARCH': 'false'}
    allow_tools(desk.tmp/'home')
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def info(id):
        return next(it for it in reported(desk) if it['terminal'] == id)

    def say(where, text):
        desk.xd('key', 'ctrl+3', 'sleep', '.3')
        desk.click(*where)
        desk.xd('sleep', '.5', 'type', '--delay', 8, '--', text)
        desk.xd('sleep', '.4', 'key', 'Return')

    def give(where, role, shot):
        menu(desk, *where, ROLE)
        desk.xd('sleep', '.4')
        desk.shot(shot)
        desk.xd('key', 'Home', *['Down'] * role, 'Return', 'sleep', '.8')

    def got(text, what, seconds=40):
        wait_for(lambda: any(text in it for it in Model.prompts), what, desk.window, seconds=seconds)

    def answered(text, what):
        wait_for(lambda: any(text in it for it in Model.results), what, desk.window, seconds=40)

    def refused(what):
        # Without the right the tool is not even offered.
        wait_for(lambda: any('no_right' in it or 'No such tool' in it for it in Model.results), what, desk.window,
                 seconds=40)

    desk.xd('key', 'ctrl+3', 'sleep', '.3', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', project)
    desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
    wait_for(lambda: reported(desk), 'the first session', desk.window)
    lead = reported(desk)[0]['terminal']
    time.sleep(6)
    desk.click(*BY_PROJECT)

    give(FIRST, MANAGER, 'roles')
    desk.shot('manager-without-the-switch')
    menu(desk, *HEADING, TALK)
    time.sleep(1)
    menu(desk, *HEADING)
    desk.shot('project-menu')
    desk.xd('key', 'Escape', 'sleep', '.3')

    start = {'agent': 'claude', 'project': project, 'role': 'Programmer'}
    Model.commands = {
        'hireone': call('open', **start, firstMessage='Write a line about the new ferry'),
        'hiremanager': call('open', **(start | {'role': 'Project manager'})),
        'aboutme': call('whoami'),
    }
    Model.answers = {'line about the new ferry': 'The ferry runs again from Monday.'}
    say(FIRST, 'aboutme please')
    answered('"manager', 'its role')
    say(FIRST, 'hiremanager please')
    answered('person_only', 'the refusal of a second project manager')
    assert len(reported(desk)) == 1
    say(FIRST, 'hireone please')
    wait_for(lambda: len(reported(desk)) == 2, 'the session it started', desk.window, seconds=40)
    worker = next(it['terminal'] for it in reported(desk) if it['terminal'] != lead)
    Model.commands |= {
        'fetchit': call('read', target=worker),
        'closeit': call('close', terminal=worker),
        'closeme': call('close', terminal=lead),
    }
    # The report starts a turn of its own.
    got('finished its turn', 'the report that it finished', seconds=60)
    it = info(worker)
    assert it.get('quiet') and not it.get('notices'), it
    assert it['meta'].get('role') == 'programmer', it['meta']
    # The user hears the end once, from the one they asked, when it has read the report.
    wait_for(lambda: [n['kind'] for n in info(lead).get('notices', [])] == ['finished'], 'the end for the user', desk.window)
    assert not info(lead).get('quiet') and not info(worker).get('notices'), info(lead)
    time.sleep(2)
    say(FIRST, 'fetchit please')
    answered('runs again from Monday', 'the result')
    desk.shot('told')
    print('PASS: the project manager starts an agent, hears that it finished and reads the result')

    # A prompt is the user's, until the switch says otherwise.
    marker = Path(project)/'ferry.txt'
    say(SECOND, f'touch {marker.as_posix()}')
    wait_for(lambda: (info(worker).get('permissionPrompt') or {}).get('options'), 'the prompt', desk.window)
    assert not info(worker).get('quiet')
    asks = info(worker)['permissionPrompt']['id']
    Model.commands['allowit'] = call('answer', target=worker, prompt=asks, option=0)
    got('needs an answer from the user', 'the report of the prompt')
    time.sleep(2)
    Model.results.clear()
    say(FIRST, 'allowit please')
    refused('the refusal to answer')
    assert not marker.exists()
    menu(desk, *HEADING, ANSWERS)
    time.sleep(1)
    menu(desk, *HEADING)
    desk.shot('project-menu-answers')
    desk.xd('key', 'Escape', 'sleep', '.3')
    asks = info(worker)['permissionPrompt']['id']
    Model.commands['allowit'] = call('answer', target=worker, prompt=asks, option=0)
    say(FIRST, 'allowit again')
    wait_for(marker.exists, 'the answer of the project manager', desk.window)
    wait_for(lambda: info(worker)['meta'].get('managerAnswers'), 'what it answered', desk.window)
    desk.click(*SECOND)
    desk.click(*ACCESS)
    time.sleep(.8)
    desk.shot('started-by')
    desk.click(*ACCESS)
    print('PASS: it answers a prompt only once the switch is on, and the user sees what it answered')

    # The Host and the window start again.
    stop(desk.window)
    desk.signal_host(15)
    assert desk.host_ended(20)
    desk.open()
    wait_for(lambda: len(reported(desk)) == 2, 'both sessions again', desk.window)
    time.sleep(8)
    lead, worker = (next(it['terminal'] for it in reported(desk) if bool(it['meta'].get('startedBy')) is of)
                    for of in (False, True))
    Model.commands |= {'closeit': call('close', terminal=worker), 'closeme': call('close', terminal=lead)}
    Model.results.clear()
    say(FIRST, 'closeme please')
    refused('the refusal to close what it did not start')
    give(FIRST, NO_ROLE, 'role-taken')
    Model.results.clear()
    say(FIRST, 'closeit now')
    refused('the refusal without the role')
    give(FIRST, MANAGER, 'role-again')
    time.sleep(3)
    say(FIRST, 'closeit again')
    wait_for(lambda: len(reported(desk)) == 1, 'the closed session', desk.window)
    desk.shot('closed')
    print('PASS: after a restart it closes what it started, and only while it has the role')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            manager(desk)
        except BaseException:
            print('the last results:', Model.results[-3:], flush=True)
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
