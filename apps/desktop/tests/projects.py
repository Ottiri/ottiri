"""Linux only: the list by Project. Shells on this computer and on one behind a fake `ssh`.

One repository is at two paths on two Hosts, and one folder outside a repository has two sessions of
different Projects. What a person chose stays when the window and the Host start again."""
import argparse
import json
from pathlib import Path
import tempfile
import time

from agents import reported
from pair import state_of, stop, wait_for
from window import FIRST, STEP, menu
from workspace import Desk, add_host, folders, repositories, second_host

TOP, HEADING, ROW = 124, 40, 56
BY_HOST, BY_PROJECT = (238, 99), (290, 99)


def place(*before):
    """The middle of the row after these: `h` is a heading, `r` a session."""
    at = TOP + sum(HEADING if it == 'h' else ROW for it in ''.join(before)[:-1])
    return 150, at + (HEADING if before[-1][-1] == 'h' else ROW) // 2


def known(desk):
    """The names in the list of this computer's Host."""
    file = state_of(desk.profile/'home')/'daemon/projects.json'
    return {id: it for id, it in json.loads(file.read_text()).items()} if file.exists() else {}


def chosen(desk):
    """The name of the Project that was chosen for each session, in the order they were started."""
    names = known(desk)
    sessions = sorted(reported(desk), key=lambda it: it['createdAtMs'])
    ids = [it['meta'].get('project') for it in sessions]
    return [names[id].get('name') if id else id for id in ids]


def write(desk, text, *keys):
    desk.xd('key', 'ctrl+a')
    desk.xd('type', '--delay', 8, '--', text)
    desk.xd('sleep', '.3', 'key', *keys, 'sleep', '.8')


def listed(desk):
    river, = repositories(desk.tmp, 'river', remote='git@example.org:me/River.git')
    work, tower, tools = folders(desk.tmp, 'work', 'tower', 'tools')
    stream, = repositories(tower, 'stream', remote='https://token@example.org/me/River.git')
    host = second_host(desk, tower, tools)
    try:
        desk.open()
        desk.create(river)
        desk.create(work)
        add_host(desk, 'tower')
        desk.create_on(1, stream)
        desk.shot('p1-by-host')
        desk.click(*BY_PROJECT)
        desk.shot('p2-by-project')
        # "River" with a session of each Host, then what has no Project.
        for at, folder in (('hr', river), ('hrr', stream), ('hrrhr', work)):
            desk.click(*place(at))
            assert desk.shell()[0] == folder, at
        print('PASS: one repository at two paths on two Hosts is one Project, and the rest comes last')

        menu(desk, *place('hrrhr'), 2)
        desk.shot('p3-move')
        write(desk, 'Planning', 'Return')
        wait_for(lambda: chosen(desk) == [None, 'Planning'], 'the session in a new Project', desk.window)
        desk.xd('sleep', '.5')
        desk.shot('p4-moved')
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5')
        desk.shot('p5-new')
        desk.xd('key', 'shift+Tab', 'shift+Tab', 'space', 'sleep', '.3', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', work)
        desk.xd('sleep', 1, 'key', 'Tab')
        desk.xd('type', '--delay', 8, '--', 'Errands')
        desk.xd('sleep', '.4')
        desk.shot('p6-new-project')
        desk.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'space', 'Return', 'sleep', 1)
        assert desk.shell()[0] == work
        assert chosen(desk) == [None, 'Planning', 'Errands'], chosen(desk)
        print('PASS: two sessions in one folder are in two new Projects')

        # Errands, Planning, River. The first one gets another name, the second one goes.
        menu(desk, *place('h'), 1)
        write(desk, 'Zoo', 'Return')
        wait_for(lambda: chosen(desk)[2] == 'Zoo', 'the new name', desk.window)
        desk.xd('sleep', '.4')
        desk.shot('p7-renamed')
        menu(desk, *place('hrhrrh'))
        desk.shot('p8-menu')
        desk.xd('key', 'Escape', 'sleep', '.3')
        # A new session of River starts where its last one is.
        menu(desk, *place('hrh'), 0)
        desk.shot('p9-new-there')
        desk.xd('key', 'Escape', 'sleep', '.3')
        menu(desk, *place('h'), 2)
        desk.xd('type', '--delay', 8, '--', 'zoo')
        desk.xd('sleep', '.3')
        desk.shot('p10-join')
        desk.xd('key', 'Down', 'Return', 'sleep', '.8')
        desk.shot('p11-joined')
        joined = [it for it in known(desk).values() if it.get('into')]
        assert len(joined) == 1 and joined[0]['name'] == 'Planning', known(desk)
        for at, folder in (('hr', river), ('hrrhr', work), ('hrrhrr', work)):
            desk.click(*place(at))
            assert desk.shell()[0] == folder, at
        print('PASS: a Project is renamed and joined to another one')

        # Everything again after the window and its Host have started again.
        before = known(desk)
        stop(desk.window)
        desk.signal_host(15)
        assert desk.host_ended(10)
        desk.open()
        desk.xd('sleep', 4)
        desk.shot('p12-again')
        assert chosen(desk) == [None, 'Planning', 'Zoo'] and known(desk) == before
        desk.click(*place('hrrhr'))
        assert desk.shell()[0] == work
        print('PASS: the list and every choice are the same after a restart')

        menu(desk, *place('hrrh'))
        desk.click(210, place('hrrh')[1] + FIRST + 5 * STEP + 9)
        desk.shot('p13-delete')
        desk.xd('key', 'Tab', 'Return', 'sleep', '.8')
        desk.shot('p14-deleted')
        assert len(reported(desk)) == 3
        desk.click(*place('hrrhr'))
        assert desk.shell()[0] == work, 'a session of a deleted Project ended'
        desk.click(*BY_HOST)
        desk.shot('p15-by-host')
        win = desk.windows()[0]
        desk.xd('windowsize', '--sync', win, 720, 480, 'sleep', '.8')
        desk.click(220, 99)
        desk.shot('p16-small')
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'Tab', 'sleep', '.3')
        desk.shot('p17-small-new')
        desk.xd('key', 'shift+Tab', 'sleep', '.3')
        desk.shot('p17b-small-folder')
        desk.xd('windowsize', '--sync', win, 720, 420, 'sleep', '.8')
        desk.shot('p17c-smallest')
        desk.xd('key', 'Escape', 'sleep', '.3')
        stop(host)
        desk.xd('windowsize', '--sync', win, 1440, 900, 'sleep', 3)
        desk.click(*BY_PROJECT)
        desk.shot('p18-host-gone')
        menu(desk, *place('hrr'))
        desk.shot('p19-menu-away')
        desk.xd('key', 'Escape')
        print('PASS: a deleted Project ends no session, and a Host that is away keeps its rows')
    finally:
        stop(host)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='op-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(), args.daemon.resolve(), args.shots)
        try:
            listed(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
