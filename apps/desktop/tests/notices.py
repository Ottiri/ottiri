"""What a Host tells the user about its sessions (ADR-0021), in the real window: the notifications, the
list, the Board and the Inbox, and that what was seen on one device is gone on the others.

The Host is a debug build and runs with OTTIRID_TEST_NOTICES, so the test says itself what there is to
tell. The agents are the installed Claude Code with a mock model server, as in attention.py."""
import argparse
from http.server import ThreadingHTTPServer
from pathlib import Path
import tempfile
import threading
import time
import uuid

from agents import Model, configure, reported
from attention import listening
from host_client import ProtocolClient
from pair import wait_for
from workspace import LINUX, WINDOWS, Desk, folders

READY = 'The import is ready to try.'
LICENCE = 'Please accept the licence in <Xcode>.'


def notices(desk, server):
    project, = folders(desk.tmp, 'riverbank')
    model = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=model.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, model.server_port) | {'OTTIRID_TEST_NOTICES': '1'}
    desk.command.insert(1, '--user-shell-env')
    with listening(desk, server) as (calls, click, _):
        def session(id):
            return next(info for info in reported(desk) if info['terminal'] == id)

        def row(id):
            return 190 + 56 * [info['terminal'] for info in reported(desk)].index(id)

        def agent(name):
            before = {info['terminal'] for info in reported(desk)}
            desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
            desk.xd('type', '--delay', 8, '--', project)
            desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
            wait_for(lambda: len(reported(desk)) == len(before) + 1, name, desk.window)
            id, = {info['terminal'] for info in reported(desk)} - before
            time.sleep(5)
            desk.submit(f'slow question for {name}')
            wait_for(lambda: session(id).get('agentStatus') == 'finished', f'{name} answers', desk.window)
            desk.rename(name)
            return id

        desk.open()
        desk.create(project)
        shell, = desk.listing()
        lead, tester = agent('Import'), agent('Tester')
        desk.click(150, row(shell))
        # Another device of the user.
        phone = ProtocolClient(desk.profile/'xdg/runtime/ottirid.sock')
        assert 'notice' in phone.hello['capabilities'], phone.hello
        asked = iter(range(10, 1000))

        def tell(terminal, *list, **more):
            """The Host lists these from now on. Returns their ids."""
            at = int(time.time() * 1000)
            list = [{'id': str(uuid.uuid4()), 'at': at, **one} for one in list]
            params = {'terminal': terminal, 'notices': list, **more}
            phone.request(next(asked), {'t': 'call', 'method': 'test_notices', 'params': params})
            return [one['id'] for one in list]

        def listed(terminal):
            return {it['id']: it.get('seen', False) for it in session(terminal).get('notices', [])}

        def until(count, what):
            return wait_for(lambda: len(calls()) >= count and calls(), what, desk.window)

        time.sleep(2)
        assert not calls(), ('the end of a turn was announced although the Host tells nothing', calls())

        # Two at once: each with its own notification, in the words of the agent.
        needed, = tell(lead, {'kind': 'needed', 'text': LICENCE})
        over, = tell(tester, {'kind': 'finished', 'text': READY, 'worked': 2, 'tookMs': 2280000})
        shown = {call['title']: call for call in until(2, 'two notifications')}
        assert set(shown) == {'Import needs you', 'Tester'}, shown
        words = LICENCE.replace('<', '&lt;').replace('>', '&gt;') if LINUX else LICENCE
        assert shown['Import needs you']['body'] == f'{words}\nriverbank · This computer', shown
        assert shown['Tester']['body'] == f'{READY}\nriverbank · This computer', shown
        assert not LINUX or not any(call['silent'] for call in shown.values()), shown
        desk.shot('list')
        print('PASS: each notice has its own notification, in the words of the agent')

        # Seen on the phone: that one goes here, and no other.
        phone.request(next(asked), {'t': 'notice.seen', 'terminal': tester, 'notice': over})
        wait_for(lambda: calls('close'), 'the notification goes', desk.window)
        time.sleep(1)
        assert [it['close'] for it in calls('close')] == [shown['Tester']['show']], calls('close')
        desk.shot('list-seen')
        print('PASS: what was seen on another device goes here')

        # A session behind Settings is not seen.
        desk.click(150, row(tester))
        desk.xd('sleep', '.5', 'key', 'ctrl+comma', 'sleep', '1')
        behind, = tell(tester, {'kind': 'finished', 'text': READY})
        time.sleep(2.5)
        assert listed(tester) == {behind: False}, 'seen behind Settings'
        desk.shot('behind')
        desk.xd('key', 'Escape')
        wait_for(lambda: listed(tester) == {behind: True}, 'seen once Settings is closed', desk.window)
        covered = until(3, 'it was announced meanwhile')[2]['show']
        wait_for(lambda: covered in [it['close'] for it in calls('close')], 'its notification goes', desk.window)
        desk.click(150, row(shell))
        print('PASS: a session behind Settings was not seen')

        # Reading it in the Inbox is seeing it. It stays marked until it is done.
        gone = len(calls('close'))
        desk.xd('key', 'ctrl+1', 'sleep', '.5')
        desk.shot('board')
        assert listed(lead) == {needed: False}, 'the Board counts as seen'
        desk.xd('key', 'ctrl+2')
        wait_for(lambda: listed(lead) == {needed: True}, 'the Host learns that it was seen', desk.window)
        wait_for(lambda: len(calls('close')) == gone + 1, 'its notification goes', desk.window)
        time.sleep(.5)
        desk.shot('inbox')
        window, = desk.windows()
        desk.xd('windowsize', '--sync', window, 720, 480, 'sleep', '.6')
        desk.shot('inbox-small')
        desk.xd('key', 'ctrl+1', 'sleep', '.5')
        desk.shot('board-small')
        desk.xd('windowsize', '--sync', window, 1440, 900, 'sleep', '.6', 'key', 'ctrl+2', 'sleep', '.5')
        desk.click(*DONE)
        wait_for(lambda: listed(lead) == {}, '"Done" takes it away', desk.window)
        desk.shot('inbox-done')
        # Two things: each has its own "Done".
        told = len(calls())
        first, second = tell(lead, {'kind': 'needed', 'text': LICENCE}, {'kind': 'needed', 'text': 'Plug the phone in.'})
        wait_for(lambda: listed(lead) == {first: True, second: True}, 'both are seen', desk.window)
        time.sleep(.5)
        desk.shot('inbox-two')
        desk.click(*DONE)
        wait_for(lambda: listed(lead) == {second: True}, 'the first is done', desk.window)
        time.sleep(1)
        desk.click(*DONE)
        wait_for(lambda: listed(lead) == {}, 'the second is done', desk.window)
        assert len(calls()) == told, 'announced although it was in front'
        print('PASS: what an agent needs is marked until it is done')

        # It waits for others: not ready, and nothing is announced. Then no news, without a sound.
        desk.xd('key', 'ctrl+3', 'sleep', '.3')
        desk.click(150, row(shell))
        told = len(calls())
        waits = {'waitsFor': {'name': 'Tester', 'more': 1, 'text': READY}}
        tell(lead, **waits)
        time.sleep(2.5)
        assert len(calls()) == told, calls()
        desk.shot('waits')
        tell(lead, {'kind': 'no-news', 'who': {'name': 'Tester'}, 'more': 1, 'text': READY}, **waits)
        silent = until(told + 1, 'no news')[told]
        assert silent['title'] == 'Import: no news for 30 minutes', silent
        assert silent['body'].startswith(f'Waiting for Tester and 1 more\nIt said: {READY}\n'), silent
        assert not LINUX or silent['silent'], silent
        desk.xd('key', 'ctrl+2', 'sleep', '.5')
        desk.click(200, 205)
        desk.shot('inbox-waits')
        print('PASS: a session that waits for others is not ready')

        # A click on a notification opens the session, and the Host learns that it was seen.
        desk.xd('key', 'ctrl+3', 'sleep', '.3')
        desk.click(150, row(shell))
        stopped, = tell(lead, {'kind': 'stopped', 'why': 'failed'})
        call = until(told + 2, 'it stopped')[told + 1]
        assert (call['title'], call['body'].split('\n')[0]) == ('Import stopped', 'The agent reported an error'), call
        desk.shot('stopped')
        click.write_text(str(call['show']))
        wait_for(lambda: listed(lead) == {stopped: True}, 'a click is seen', desk.window)
        time.sleep(.5)
        desk.shot('clicked')
        print('PASS: a click opens the session and counts as seen')

        # Without the words of agents.
        desk.click(150, row(shell))
        desk.xd('key', 'ctrl+comma', 'sleep', '1')
        desk.shot('settings')
        desk.click(*WORDS)
        desk.shot('settings-off')
        desk.xd('windowsize', '--sync', window, 720, 480, 'sleep', '.6')
        desk.shot('settings-small')
        desk.xd('windowsize', '--sync', window, 1440, 900, 'sleep', '.4', 'key', 'Escape', 'sleep', '.3')
        tell(tester, {'kind': 'finished', 'text': READY})
        tell(lead, {'kind': 'needed', 'text': LICENCE})
        last = {call['title']: call['body'] for call in until(told + 4, 'both without words')[told + 2:]}
        place = 'riverbank · This computer'
        assert last == {'Tester: work finished': place, 'Import needs you': place}, last
        desk.xd('key', 'ctrl+1', 'sleep', '.5')
        desk.shot('board-off')
        print('PASS: without the words of agents the user still hears that something is over or needed')
        phone.close()


# In a window of 1440 x 900: "Done" in the Inbox, "Messages from agents" in Settings.
# Windows has a choice of shells above that.
DONE, WORDS = (1204, 284), (536, 531 if WINDOWS else 456)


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
            notices(desk, args.server and args.server.resolve(strict=True))
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
